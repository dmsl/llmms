//! LLMMS Select on the asking node: which capabilities the question needs (D2), then which
//! offered models suit it (ModelDB lite). The question does not leave the machine for this.
//! D2's MiniLM runs in llama.cpp (select/embed.c); its attention head is computed here.
use std::{collections::HashMap, ffi::{CString, c_char, c_int, c_void}, path::Path, sync::Mutex};

use anyhow::{Context, Result, bail};
use libloading::{Library, Symbol};
use serde::Deserialize;

const MAX_TOKENS: usize = 512;
pub const SIZE_PREFERENCE: f64 = 0.25;
const TOP: usize = 5;

struct Encoder {
    embed: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut f32, c_int) -> c_int,
    handle: *mut c_void,
    width: usize,
    _library: Library,
}
// The handle is only used behind the mutex in `Selector`.
unsafe impl Send for Encoder {}

impl Encoder {
    fn open(folder: &Path) -> Result<Self> {
        let library_path = folder.join(crate::system::EMBED);
        let model = CString::new(folder.join("minilm.gguf").to_string_lossy().as_bytes())?;
        // SAFETY: the library is built from select/embed.c; the signatures below are its.
        unsafe {
            let library = Library::new(&library_path).with_context(|| format!("load {}", library_path.display()))?;
            let open: Symbol<unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void> = library.get(b"llmms_embed_open")?;
            let width: Symbol<unsafe extern "C" fn(*const c_void) -> c_int> = library.get(b"llmms_embed_width")?;
            let handle = open(model.as_ptr(), 4);
            if handle.is_null() {
                bail!("cannot open the Select encoder");
            }
            let width = usize::try_from(width(handle))?;
            let embed = *library.get(b"llmms_embed")?;
            Ok(Encoder { embed, handle, width, _library: library })
        }
    }

    /// One vector per token, row by row.
    fn run(&self, text: &str) -> Result<Vec<f32>> {
        // More than enough characters for MAX_TOKENS; the bridge cuts at the token limit.
        let text: String = text.chars().filter(|c| *c != '\0').take(20_000).collect();
        let mut out = vec![0.0f32; MAX_TOKENS * self.width];
        // SAFETY: `out` holds `capacity` floats and the text pointer is valid for its length.
        let tokens = unsafe {
            (self.embed)(self.handle, text.as_ptr().cast(), c_int::try_from(text.len())?, out.as_mut_ptr(),
                         c_int::try_from(out.len())?)
        };
        if tokens <= 0 {
            bail!("the Select encoder failed ({tokens})");
        }
        out.truncate(tokens as usize * self.width);
        Ok(out)
    }
}

#[derive(Deserialize)]
struct Array {
    offset: usize,
    shape: Vec<usize>,
}

#[derive(Deserialize)]
struct Header {
    capabilities: Vec<String>,
    models: Vec<String>,
    min_coverage: f64,
    arrays: HashMap<String, Array>,
}

/// A weight matrix (rows x columns) with its bias.
struct Linear {
    weight: Vec<f32>,
    bias: Vec<f32>,
    inputs: usize,
}

impl Linear {
    fn apply(&self, x: &[f32]) -> Vec<f32> {
        self.weight.chunks_exact(self.inputs).zip(&self.bias).map(|(row, b)| dot(row, x) + b).collect()
    }
}

/// Summed in eight separate lanes so the compiler can use vector instructions.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    let (a8, b8) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f32 = a8.remainder().iter().zip(b8.remainder()).map(|(x, y)| x * y).sum();
    for (x, y) in a8.zip(b8) {
        for i in 0..8 {
            lanes[i] += x[i] * y[i];
        }
    }
    lanes.iter().sum::<f32>() + rest
}

fn softmax(values: &mut [f32]) {
    let top = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    values.iter_mut().for_each(|v| *v = (*v - top).exp());
    let sum: f32 = values.iter().sum();
    values.iter_mut().for_each(|v| *v /= sum);
}

/// The attention head of D2 (attention_head in train_v3_prototype_guided).
struct Head {
    align_query: Linear,
    align_capability: Linear,
    key: Linear,
    probe: Linear,
    norm_weight: Vec<f32>,
    norm_bias: Vec<f32>,
    first: Linear,
    second: Linear,
    /// Capability prototypes, one row per capability.
    prototypes: Vec<Vec<f32>>,
    width: usize,
}

impl Head {
    fn logits(&self, hidden: &[f32]) -> Vec<f32> {
        let tokens: Vec<&[f32]> = hidden.chunks_exact(self.width).collect();
        let keys: Vec<Vec<f32>> = tokens.iter().map(|h| self.key.apply(h)).collect();
        let scale = (self.width as f32).sqrt();
        self.prototypes.iter().map(|x| {
            // This capability's attention over the tokens.
            let probe = self.probe.apply(x);
            let mut attention: Vec<f32> = keys.iter().map(|k| dot(k, &probe) / scale).collect();
            softmax(&mut attention);
            let mut seen = vec![0.0f32; self.width];
            for (a, h) in attention.iter().zip(&tokens) {
                seen.iter_mut().zip(*h).for_each(|(s, v)| *s += a * v);
            }
            let q = self.align_query.apply(&seen);
            let v = self.align_capability.apply(x);
            let cosine = dot(&q, &v) / (dot(&q, &q).sqrt().max(1e-8) * dot(&v, &v).sqrt().max(1e-8));
            let mut features = q.clone();
            features.extend(&v);
            features.extend(q.iter().zip(&v).map(|(a, b)| a * b));
            features.extend(q.iter().zip(&v).map(|(a, b)| (a - b).abs()));
            features.push(cosine);
            // Layer normalisation, then the two-layer network with an exact GELU.
            let n = features.len() as f32;
            let mean = features.iter().sum::<f32>() / n;
            let variance = features.iter().map(|f| (f - mean) * (f - mean)).sum::<f32>() / n;
            let inverse = 1.0 / (variance + 1e-5).sqrt();
            for ((f, w), b) in features.iter_mut().zip(&self.norm_weight).zip(&self.norm_bias) {
                *f = (*f - mean) * inverse * w + b;
            }
            let hidden: Vec<f32> = self.first.apply(&features).iter()
                .map(|z| 0.5 * z * (1.0 + libm::erff(z / std::f32::consts::SQRT_2)))
                .collect();
            self.second.apply(&hidden)[0]
        }).collect()
    }
}

/// ModelDB lite: per model its capability scores, size and whether its weights are open.
pub struct Table {
    pub capabilities: Vec<String>,
    pub models: Vec<String>,
    row: HashMap<String, usize>,
    scores: Vec<f64>,
    parameters: Vec<f64>,
    open: Vec<u8>,
    min_coverage: f64,
}

#[derive(Debug, Clone)]
pub struct Ranked {
    pub model: String,
    pub score: f64,
    pub matched: f64,
    pub coverage: f64,
}

impl Table {
    /// The offered models with enough evidence, best first.
    pub fn rank(&self, weights: &[f64], offered: &[String], size_preference: f64) -> Vec<Ranked> {
        let sum: f64 = weights.iter().map(|w| w.max(0.0)).sum();
        let w: Vec<f64> = weights.iter().map(|w| w.max(0.0) / sum).collect();
        let n = self.capabilities.len();
        let mut rows: Vec<usize> = offered.iter().filter_map(|m| self.row.get(m).copied()).collect();
        rows.sort_unstable();
        rows.dedup();
        // (row, capability match, coverage); a score that was not measured counts as zero.
        let kept: Vec<(usize, f64, f64)> = rows.into_iter().filter_map(|r| {
            let scores = &self.scores[r * n..(r + 1) * n];
            let coverage: f64 = scores.iter().zip(&w).filter(|(s, _)| !s.is_nan()).map(|(_, w)| w).sum();
            if coverage < self.min_coverage - 1e-9 {
                return None;
            }
            let total: f64 = scores.iter().zip(&w).filter(|(s, _)| !s.is_nan()).map(|(s, w)| s * w).sum();
            let matched = (total / coverage.max(1e-12) * 1e4).round_ties_even() / 1e4;
            Some((r, matched, coverage))
        }).collect();
        let bounds = |values: &mut dyn Iterator<Item = f64>| {
            values.fold(None, |b: Option<(f64, f64)>, v| Some(b.map_or((v, v), |(lo, hi)| (lo.min(v), hi.max(v)))))
        };
        let (low, high) = bounds(&mut kept.iter().map(|k| k.1)).unwrap_or((0.0, 0.0));
        let (small, large) = bounds(&mut kept.iter().map(|k| self.parameters[k.0]).filter(|p| !p.is_nan())).unwrap_or((0.0, 1.0));
        let mut ranked: Vec<(f64, f64, Ranked)> = kept.into_iter().map(|(r, matched, coverage)| {
            let relative = if high > low { (matched - low) / (high - low) } else { 1.0 };
            let size = self.parameters[r];
            let size_term = if size.is_nan() {
                f64::from(u8::from(self.open[r] == 0))
            } else if large > small {
                (large - size) / (large - small)
            } else {
                1.0
            };
            let score = size_preference * size_term + (1.0 - size_preference) * relative;
            (score, relative, Ranked { model: self.models[r].clone(), score, matched, coverage })
        }).collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)).then(a.2.model.cmp(&b.2.model)));
        ranked.into_iter().take(TOP).map(|r| r.2).collect()
    }
}

pub struct Selector {
    encoder: Mutex<Encoder>,
    head: Head,
    pub table: Table,
}

impl Selector {
    pub fn open(folder: &Path) -> Result<Self> {
        let bytes = std::fs::read(folder.join("select.bin")).context("read select.bin")?;
        let length = usize::try_from(u64::from_le_bytes(bytes.get(..8).context("short select.bin")?.try_into()?))?;
        let header: Header = serde_json::from_slice(bytes.get(8..8 + length).context("short select.bin")?)?;
        let data = &bytes[8 + length..];
        let raw = |name: &str, item: usize| -> Result<(&[u8], Vec<usize>)> {
            let a = header.arrays.get(name).with_context(|| format!("select.bin has no {name}"))?;
            let size = a.shape.iter().product::<usize>() * item;
            Ok((data.get(a.offset..a.offset + size).context("short select.bin")?, a.shape.clone()))
        };
        let floats = |name: &str| -> Result<(Vec<f32>, Vec<usize>)> {
            let (b, shape) = raw(name, 4)?;
            Ok((b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().expect("4"))).collect(), shape))
        };
        let doubles = |name: &str| -> Result<Vec<f64>> {
            Ok(raw(name, 8)?.0.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().expect("8"))).collect())
        };
        let linear = |name: &str| -> Result<Linear> {
            let (weight, shape) = floats(&format!("{name}.weight"))?;
            Ok(Linear { weight, bias: floats(&format!("{name}.bias"))?.0, inputs: shape[1] })
        };
        let (prototypes, shape) = floats("prototypes")?;
        let width = shape[1];
        let encoder = Encoder::open(folder)?;
        if encoder.width != width || shape[0] != header.capabilities.len() {
            bail!("select.bin does not match the encoder");
        }
        let head = Head {
            align_query: linear("align_query")?,
            align_capability: linear("align_capability")?,
            key: linear("key")?,
            probe: linear("probe")?,
            norm_weight: floats("norm.weight")?.0,
            norm_bias: floats("norm.bias")?.0,
            first: linear("mlp.0")?,
            second: linear("mlp.3")?,
            prototypes: prototypes.chunks_exact(width).map(<[f32]>::to_vec).collect(),
            width,
        };
        let table = Table {
            row: header.models.iter().enumerate().map(|(i, m)| (m.clone(), i)).collect(),
            scores: doubles("scores")?,
            parameters: doubles("parameters")?,
            open: raw("open_weight", 1)?.0.to_vec(),
            min_coverage: header.min_coverage,
            capabilities: header.capabilities,
            models: header.models,
        };
        Ok(Selector { encoder: Mutex::new(encoder), head, table })
    }

    /// Weight per capability: the softmax of D2's outputs.
    pub fn weights(&self, question: &str) -> Result<Vec<f64>> {
        let hidden = self.encoder.lock().expect("encoder").run(question)?;
        let logits: Vec<f64> = self.head.logits(&hidden).into_iter().map(f64::from).collect();
        let top = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let exp: Vec<f64> = logits.iter().map(|z| (z - top).exp()).collect();
        let sum: f64 = exp.iter().sum();
        Ok(exp.into_iter().map(|e| e / sum).collect())
    }

    /// The three capabilities the question needs most, for showing.
    pub fn needs(&self, weights: &[f64]) -> Vec<(String, f64)> {
        let mut all: Vec<(String, f64)> = self.table.capabilities.iter().cloned().zip(weights.iter().copied()).collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1));
        all.truncate(3);
        all
    }
}
