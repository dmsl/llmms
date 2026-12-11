//! The parts a node holds. Each part has its own thread, so parts compute independently
//! and the network never waits for native code.
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use skippy_runtime::{
    ActivationFrame, ChatReasoningFormat, ChatTemplateJsonOptions, ChatTemplateMessage, MediaInput, RuntimeConfig,
    RuntimeLoadMode, SamplingConfig, StageModel, StageSession,
    plan_gguf_stage_runtime_plan_for_range,
};
use tokio::sync::oneshot;

use crate::wire::{Abilities, GUESSES, Held, Message, ModelInfo, Sampling};

/// The smallest context a part is loaded with, and the one older nodes have. Newer nodes
/// use as much of the model's own context as their memory allows.
pub const CTX: u32 = 1024;
/// Tokens of text sent in one computation.
pub const CHUNK: usize = 128;
/// The engine's batch size. It aborts the whole process above it, so what other peers send
/// is checked against this first. Pictures arrive in pieces of up to this many tokens.
pub const BATCH: usize = 512;
/// A part serves one request at a time. Interleaving several in one context changed their
/// later words (seen in test_node.py), so the others wait their turn.
const LANES: u32 = 1;
/// A session whose asker disappeared is freed after this long. It must be shorter than
/// WAIT, or requests waiting for the part give up first.
const IDLE: Duration = Duration::from_secs(30);
/// How long a request waits for its turn. Parts are entered in layer order, so two
/// requests can never wait on each other.
const WAIT: Duration = Duration::from_secs(60);

/// The common yardstick: seconds per MiB of a layer and token. It is not meant to be right
/// for any computer. Every peer derives the same figure from the same file, so how much
/// slower or faster each one is can be compared between peers, with nothing to calibrate.
const SECONDS_PER_MIB: f64 = 2e-4;

#[derive(Clone)]
pub struct ModelFile {
    /// Number of tokens the model knows: others' token numbers are checked against it.
    pub vocab: u32,
    pub path: PathBuf,
    /// The path in the model folder (the one above has links followed).
    pub given: PathBuf,
    pub info: ModelInfo,
    /// Offered to others. Otherwise only its owner's questions use it.
    pub shared: bool,
    /// Size in bytes and the checksums of its pieces, for passing it on.
    pub size: u64,
    pub pieces: Arc<Vec<String>>,
    /// The same for the picture reader, if there is one.
    pub projector: Option<Arc<crate::share::Digests>>,
}

/// One model file, with its notes if it has them. Named by file name.
pub fn read_model(path: &Path) -> Result<(String, ModelFile)> {
    let name = path.file_stem().context("model name")?.to_string_lossy().to_lowercase();
    let notes: serde_json::Value = std::fs::read(path.with_extension("model.json")).ok()
        .and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let given = path.to_path_buf();
    let path = path.canonicalize()?;
    let (mut info, vocab) = describe(&path)?;
    let digests = crate::share::digests(&given)?;
    info.revision = digests.sha256[..16].to_string();
    info.sha256 = digests.sha256;
    info.source = notes["source"].as_str().map(String::from);
    info.catalog_id = notes["catalog_id"].as_str().map(String::from);
    let shared = notes["shared"].as_bool().unwrap_or(true);
    let (size, pieces) = (digests.size, Arc::new(digests.pieces));
    if let Ok(reader) = std::fs::metadata(projector(&given))
        && let Some(abilities) = info.abilities.as_mut()
    {
        abilities.vision = true;
        info.megabytes += reader.len().div_ceil(1 << 20);
    }
    let reader = Some(projector(&given)).filter(|p| p.exists());
    let projector = reader.map(|p| crate::share::digests(&p)).transpose()?.map(Arc::new);
    Ok((name, ModelFile { path, given, info, vocab, shared, size, pieces, projector }))
}

/// Every *.gguf in the folder.
pub fn scan(folder: &Path) -> Result<HashMap<String, ModelFile>> {
    let mut found = HashMap::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "gguf") {
            continue;
        }
        // One broken file must not stop the node: skip it and say so.
        match read_model(&path) {
            Ok((name, file)) => { found.insert(name, file); }
            Err(error) => eprintln!("skipping {}: {error:#}", path.display()),
        }
    }
    Ok(found)
}

fn describe(path: &Path) -> Result<(ModelInfo, u32)> {
    let (header, template) = header(path)?;
    let field = |suffix: &str| header.iter().find(|(k, _)| k.ends_with(suffix)).map(|(_, v)| *v);
    let layers = field(".block_count").context("no block_count")?;
    let vocab = field("tokenizer.ggml.tokens").context("no vocabulary")?;
    let megabytes = std::fs::metadata(path)?.len().div_ceil(1 << 20);
    // KV cache of one layer for CTX tokens, keys and values in 16 bits.
    let native = field(".context_length").unwrap_or(CTX).max(1);
    let heads = field(".attention.head_count").unwrap_or(1).max(1);
    let kv_heads = field(".attention.head_count_kv").unwrap_or(heads);
    let width = field(".embedding_length").unwrap_or(0) / heads;
    let kv_kb = u64::from(CTX) * 2 * u64::from(kv_heads) * u64::from(width) * 2 / 1024;
    let rough = SECONDS_PER_MIB * megabytes as f64 / f64::from(layers);
    Ok((ModelInfo {
        revision: String::new(), sha256: String::new(), source: None, layers, megabytes, kv_kb,
        prompt_s: rough / 8.0, token_s: rough, calibrated: false,
        catalog_id: None, whole: false,
        // What the chat template knows about, the model can be asked for.
        abilities: Some(Abilities {
            tools: template.contains("tools"),
            thinking: template.contains("enable_thinking") || template.contains("<think>"),
            vision: false,
            context: native,
        }),
        native_context: native }, vocab))
}

/// The contexts worth trying for a model, largest first.
pub fn levels(full: u32) -> Vec<u32> {
    let mut found = vec![full];
    while found[found.len() - 1] / 2 > CTX {
        found.push(found[found.len() - 1] / 2);
    }
    if full > CTX {
        found.push(CTX);
    }
    found
}

/// The model's sizes with a context of this many tokens.
pub fn at(info: &ModelInfo, context: u32) -> ModelInfo {
    ModelInfo { kv_kb: (info.kv_kb * u64::from(context)).div_ceil(u64::from(CTX)), ..info.clone() }
}

/// Where a model's picture reader is kept: next to the model file.
pub fn projector(path: &Path) -> PathBuf {
    path.with_extension("mmproj")
}

/// The 32-bit integer fields of the GGUF header, up to the end of the metadata, and the
/// length of each list.
fn header(path: &Path) -> Result<(Vec<(String, u32)>, String)> {
    use std::io::Read;
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    fn bytes<const N: usize>(f: &mut impl Read) -> Result<[u8; N]> {
        let mut b = [0; N];
        f.read_exact(&mut b)?;
        Ok(b)
    }
    fn number(f: &mut impl Read) -> Result<u64> {
        Ok(u64::from_le_bytes(bytes::<8>(f)?))
    }
    fn text(f: &mut impl Read) -> Result<String> {
        let n = number(f)?;
        if n > 1 << 24 {
            bail!("string too long");
        }
        let mut b = vec![0; n as usize];
        f.read_exact(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    /// Reads one value, returning it when it is a 32-bit integer.
    fn value(f: &mut impl Read, kind: u32, depth: u8) -> Result<Option<u32>> {
        match kind {
            0 | 1 | 7 => { bytes::<1>(f)?; }
            2 | 3 => { bytes::<2>(f)?; }
            4 | 5 => return Ok(Some(u32::from_le_bytes(bytes::<4>(f)?))),
            6 => { bytes::<4>(f)?; }
            8 => { text(f)?; }
            10..=12 => { bytes::<8>(f)?; }
            9 if depth < 2 => {
                let inner = u32::from_le_bytes(bytes::<4>(f)?);
                for _ in 0..number(f)? {
                    value(f, inner, depth + 1)?;
                }
            }
            _ => bail!("unknown value type {kind}"),
        }
        Ok(None)
    }
    if &bytes::<4>(&mut file)? != b"GGUF" {
        bail!("not a GGUF file");
    }
    bytes::<4>(&mut file)?; // version
    number(&mut file)?; // tensor count
    let mut found = Vec::new();
    let mut template = String::new();
    for _ in 0..number(&mut file)? {
        let key = text(&mut file)?;
        let kind = u32::from_le_bytes(bytes::<4>(&mut file)?);
        if kind == 8 && key.starts_with("tokenizer.chat_template") {
            template.push_str(&text(&mut file)?);
        } else if kind == 9 {
            let inner = u32::from_le_bytes(bytes::<4>(&mut file)?);
            let count = number(&mut file)?;
            for _ in 0..count {
                value(&mut file, inner, 1)?;
            }
            found.push((key, u32::try_from(count)?));
        } else if let Some(v) = value(&mut file, kind, 0)? {
            found.push((key, v));
        }
    }
    Ok((found, template))
}

/// What one computation is asked to do.
pub struct Job {
    pub session: u64,
    pub past: usize,
    pub tokens: Vec<i32>,
    pub input: Option<ActivationFrame>,
    /// One word (or, with `verify`, a word and guesses) instead of reading text.
    pub step: bool,
    pub verify: bool,
    pub sampling: Option<Sampling>,
    /// Where each token of a picture sits (empty for text).
    pub positions: Vec<i32>,
    /// With the last piece of a picture: where the next token goes.
    pub then: Option<u64>,
    /// The start of a prompt with pictures: its text, with a marker for each, and the files.
    pub media: Option<(String, Vec<Vec<u8>>)>,
}

/// A prompt made by the model's chat template.
pub struct Prompted {
    /// The part up to the last picture, to be read with the pictures.
    pub media: Option<String>,
    /// The tokens after it (all of them without pictures).
    pub tokens: Vec<i32>,
    /// What is needed to read the answer: reasoning and tool calls.
    pub metadata: String,
}

/// One piece of a picture prompt, on its way to the next layers.
pub struct Piece {
    pub tokens: usize,
    pub positions: Vec<i32>,
    pub frame: ActivationFrame,
}

enum Work {
    Run { job: Job, reply: oneshot::Sender<Result<Output>> },
    /// Chat template plus tokenizer.
    Prompt { messages: Vec<Message>, reply: oneshot::Sender<Result<Vec<i32>>> },
    /// The same for a conversation with tools, pictures or thinking.
    Chat { messages: Vec<Message>, tools: Option<String>, think: Option<bool>,
           reply: oneshot::Sender<Result<Prompted>> },
    /// Read the written words as an answer: text, reasoning and tool calls, as JSON.
    Parse { tokens: Vec<i32>, metadata: Arc<String>, partial: bool, reply: oneshot::Sender<Result<String>> },
    IsEnd { token: i32, reply: oneshot::Sender<Result<bool>> },
    Text { tokens: Vec<i32>, reply: oneshot::Sender<Result<String>> },
    End { session: u64 },
}

pub struct Output {
    pub tokens: Vec<i32>,
    pub frame: Option<ActivationFrame>,
    pub micros: u64,
    /// For a picture prompt: the tokens it took, and its pieces if layers follow.
    pub count: usize,
    pub pieces: Vec<Piece>,
    /// For a picture prompt: where the next token goes.
    pub position: Option<u64>,
}

/// What a part's thread tells the others without being asked.
pub struct State {
    pub busy: AtomicBool,
    pub used: Mutex<Instant>,
    /// Tokens the part can hold.
    pub context: u32,
}

/// Handle to one loaded part. Dropping the last handle unloads it.
#[derive(Clone)]
pub struct Part(mpsc::Sender<Work>, Arc<State>);

impl Part {
    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<Result<T>>) -> Work) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.0.send(make(tx)).map_err(|_| anyhow!("the part was unloaded"))?;
        rx.await.context("the part stopped")?
    }
    pub async fn run(&self, job: Job) -> Result<Output> {
        self.ask(|reply| Work::Run { job, reply }).await
    }
    pub async fn prompt(&self, messages: Vec<Message>) -> Result<Vec<i32>> {
        self.ask(|reply| Work::Prompt { messages, reply }).await
    }
    pub async fn chat(&self, messages: Vec<Message>, tools: Option<String>, think: Option<bool>) -> Result<Prompted> {
        self.ask(|reply| Work::Chat { messages, tools, think, reply }).await
    }
    pub async fn parse(&self, tokens: Vec<i32>, metadata: Arc<String>, partial: bool) -> Result<String> {
        self.ask(|reply| Work::Parse { tokens, metadata, partial, reply }).await
    }
    pub fn context(&self) -> u32 {
        self.1.context
    }
    pub async fn is_end(&self, token: i32) -> Result<bool> {
        self.ask(|reply| Work::IsEnd { token, reply }).await
    }
    pub async fn text(&self, tokens: Vec<i32>) -> Result<String> {
        self.ask(|reply| Work::Text { tokens, reply }).await
    }
    pub fn end(&self, session: u64) {
        let _ = self.0.send(Work::End { session });
    }
}

fn open(file: &ModelFile, start: u32, end: u32, threads: u32, context: u32) -> Result<StageModel> {
    let mut config = RuntimeConfig::default();
    config.layer_start = start;
    config.layer_end = end;
    config.stage_index = u32::from(start > 0) + u32::from(end == file.info.layers && start > 0);
    config.ctx_size = context;
    config.n_batch = Some(BATCH as u32);
    config.n_ubatch = Some(BATCH as u32);
    // Only the first layers read pictures.
    let reader = projector(&file.given);
    if start == 0 && reader.exists() {
        config.projector_path = Some(reader.to_string_lossy().into_owned());
    }
    config.lane_count = LANES;
    config.n_threads = Some(threads);
    config.n_threads_batch = Some(threads);
    config.n_gpu_layers = 0;
    if (start, end) != (0, file.info.layers) {
        config.load_mode = RuntimeLoadMode::RuntimeSlice;
        // Planned alone, so parts loaded at different times on different peers can be joined.
        plan_gguf_stage_runtime_plan_for_range(&file.path, (start, end), context, LANES)?.apply_to(&mut config);
    }
    StageModel::open(&file.path, &config)
}

struct Queued {
    job: Job,
    reply: oneshot::Sender<Result<Output>>,
    since: Instant,
}

/// How fast this peer is: its compute time over the reference time. None until measured.
pub type Speed = Arc<Mutex<Option<f64>>>;

/// One request being served.
struct Current {
    session: u64,
    stage: StageSession,
    used: Instant,
    /// Tokens in this part's memory of the request.
    held: usize,
    /// The last checked window of guesses: where it starts and its length.
    window: Option<(usize, usize)>,
    /// Compute time and the work it covers, to learn this peer's speed.
    micros: u64,
    prompt_tokens: usize,
    steps: usize,
}

struct Reference {
    vocab: u32,
    layers: u32,
    prompt_s: f64,
    token_s: f64,
}

/// After a request, compare the time this part computed with the yardstick's time for the
/// same work: that ratio is the peer's slowdown. Only the latest request counts.
fn learn(done: Option<Current>, reference: &Reference, speed: &Speed) {
    let Some(done) = done else { return };
    let expected = f64::from(reference.layers)
        * (reference.prompt_s * done.prompt_tokens as f64 + reference.token_s * done.steps as f64);
    if done.steps > 1 && expected > 0.0 {
        *speed.lock().expect("speed") = Some(done.micros as f64 / 1e6 / expected);
    }
}

/// The part's thread. `current` is a local and `model` a parameter, so the session is
/// always freed before its model.
fn serve(model: StageModel, last: bool, work: mpsc::Receiver<Work>, state: Arc<State>, reference: Reference,
         speed: Speed) {
    let mut current: Option<Current> = None;
    let mut line: VecDeque<Queued> = VecDeque::new();
    loop {
        match work.recv_timeout(Duration::from_secs(1)) {
            Ok(Work::Run { job, reply }) => {
                line.push_back(Queued { job, reply, since: Instant::now() });
                state.busy.store(true, Ordering::Relaxed);
            }
            Ok(Work::Prompt { messages, reply }) => {
                let turns: Vec<ChatTemplateMessage> =
                    messages.into_iter().map(|m| ChatTemplateMessage::new(m.role, m.content)).collect();
                let result = model
                    .apply_chat_template(&turns, true)
                    .and_then(|prompt| model.tokenize(&prompt, true));
                let _ = reply.send(result);
            }
            Ok(Work::Chat { messages, tools, think, reply }) => {
                let _ = reply.send(prompted(&model, messages, tools, think));
            }
            Ok(Work::Parse { tokens, metadata, partial, reply }) => {
                let known = tokens.iter().all(|t| u32::try_from(*t).is_ok_and(|t| t < reference.vocab));
                let result = if known { model.detokenize(&tokens) } else { Err(anyhow!("unknown token")) };
                let _ = reply.send(result.and_then(|text| model.parse_chat_response_json(&text, &metadata, partial)));
            }
            Ok(Work::IsEnd { token, reply }) => {
                let known = u32::try_from(token).is_ok_and(|t| t < reference.vocab);
                let _ = reply.send(if known { model.token_is_eog(token) } else { Err(anyhow!("unknown token {token}")) });
            }
            Ok(Work::Text { tokens, reply }) => {
                let known = tokens.iter().all(|t| u32::try_from(*t).is_ok_and(|t| t < reference.vocab));
                let _ = reply.send(if known { model.detokenize(&tokens) } else { Err(anyhow!("unknown token")) });
            }
            Ok(Work::End { session }) => {
                learn(current.take_if(|c| c.session == session), &reference, &speed);
                line.retain(|q| q.job.session != session);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        current.take_if(|c| c.used.elapsed() >= IDLE);
        // Run whatever may run now: the current session's step, or the next in line.
        while let Some(i) = line.iter().position(|q| current.as_ref().is_none_or(|c| c.session == q.job.session)) {
            let q = line.remove(i).expect("queued");
            let result = match q.job.tokens.iter().find(|t| u32::try_from(**t).is_err() || **t as u32 >= reference.vocab) {
                Some(bad) => Err(anyhow!("there is no token {bad}")),
                None => compute(&model, &mut current, last, state.context, &q.job),
            };
            *state.used.lock().expect("used") = Instant::now();
            let _ = q.reply.send(result);
        }
        while line.front().is_some_and(|q| q.since.elapsed() >= WAIT) {
            let q = line.pop_front().expect("queued");
            let _ = q.reply.send(Err(anyhow!("busy for more than {} s", WAIT.as_secs())));
        }
        state.busy.store(current.is_some() || !line.is_empty(), Ordering::Relaxed);
    }
}

/// The conversation in the form the chat template takes (that of the OpenAI API).
fn conversation(messages: Vec<Message>, marker: &str) -> Result<String> {
    let turns = messages.into_iter().map(|m| {
        let mut turn = serde_json::json!({"role": m.role, "content": marker.repeat(m.images.len()) + &m.content});
        if let Some(calls) = m.tool_calls {
            turn["tool_calls"] = serde_json::from_str(&calls).context("tool calls that are not JSON")?;
        }
        if let Some(id) = m.tool_call_id {
            turn["tool_call_id"] = id.into();
        }
        if let Some(name) = m.name {
            turn["name"] = name.into();
        }
        Ok(turn)
    }).collect::<Result<Vec<_>>>()?;
    Ok(serde_json::Value::from(turns).to_string())
}

fn prompted(model: &StageModel, messages: Vec<Message>, tools: Option<String>, think: Option<bool>) -> Result<Prompted> {
    let pictures = messages.iter().any(|m| !m.images.is_empty());
    let marker = model.media_marker();
    let options = ChatTemplateJsonOptions {
        tools_json: tools, enable_thinking: think,
        reasoning_format: Some(ChatReasoningFormat::Deepseek), ..Default::default()
    };
    let made = model.apply_chat_template_json(&conversation(messages, if pictures { &marker } else { "" })?, options)?;
    let (media, tokens) = if pictures {
        let after = made.prompt.rfind(&marker).context("this model's chat template cannot take pictures")? + marker.len();
        (Some(made.prompt[..after].to_string()), model.tokenize(&made.prompt[after..], false)?)
    } else {
        (None, model.tokenize(&made.prompt, true)?)
    };
    Ok(Prompted { media, tokens, metadata: made.metadata_json })
}

fn sampling(s: Option<Sampling>) -> Option<SamplingConfig> {
    s.map(|s| SamplingConfig {
        enabled: true, temperature: s.temperature, top_p: s.top_p, top_k: s.top_k,
        repeat_penalty: s.repeat_penalty, seed: s.seed, ..Default::default()
    })
}

fn compute(model: &StageModel, current: &mut Option<Current>, last: bool, context: u32, q: &Job) -> Result<Output> {
    let most = match (q.step, q.verify) { (_, true) => 1 + GUESSES, (true, false) => 1, (false, false) => BATCH };
    if !q.positions.is_empty() && (q.step || (q.positions.len() != q.tokens.len() && q.positions.len() != 4 * q.tokens.len())) {
        bail!("{} positions for {} tokens", q.positions.len(), q.tokens.len());
    }
    if q.media.is_none() && (q.tokens.is_empty() || q.tokens.len() > most) || (q.verify && (!q.step || q.sampling.is_some())) {
        bail!("{} tokens in one {}", q.tokens.len(), if q.step { "step" } else { "piece" });
    }
    if q.input.as_ref().is_some_and(|f| f.desc.token_count as usize != q.tokens.len()) {
        bail!("the activations do not match the tokens");
    }
    // After a window of guesses, the next request says how much of it was right.
    if let Some(now) = current.as_mut()
        && let Some((start, count)) = now.window.take()
    {
        if q.past == now.held {
            now.stage.retire_verify_checkpoint(start as u64, count as u64)?;
        } else if q.past > start && q.past < now.held {
            now.stage.trim_session(q.past as u64)?;
            now.held = q.past;
        }
    }
    let so_far = current.as_ref().map_or(0, |c| c.held);
    if so_far != q.past {
        bail!("this part holds {so_far} earlier tokens of the request, not {}: its memory was lost", q.past);
    }
    if so_far + q.tokens.len() > context as usize {
        bail!("too long: the session is longer than {context} tokens");
    }
    if current.is_none() {
        *current = Some(Current { session: q.session, stage: model.create_session()?, used: Instant::now(),
                                  held: 0, window: None, micros: 0, prompt_tokens: 0, steps: 0 });
    }
    let now = current.as_mut().context("session")?;
    now.used = Instant::now();
    let started = Instant::now();
    let input = q.input.as_ref();
    let choose = sampling(q.sampling);
    let (mut count, mut pieces, mut position) = (q.tokens.len(), Vec::new(), None);
    let (tokens, frame) = if let Some((text, files)) = &q.media {
        let files: Vec<MediaInput> = files.iter().map(|bytes| MediaInput { bytes: bytes.clone() }).collect();
        if last {
            count = model.prefill_media(&mut now.stage, text, &files, None)?.token_count;
        } else {
            let read = model.prefill_media_frame(&mut now.stage, text, &files)?;
            count = read.token_count;
            // Only these models send positions; for others it is the number of tokens.
            position = (!read.positions.is_empty()).then_some(read.position);
            pieces = read.chunks.into_iter()
                .map(|c| Piece { tokens: c.token_count, positions: c.positions, frame: c.output })
                .collect();
        }
        (Vec::new(), None)
    } else if !q.positions.is_empty() {
        let frame = now.stage.prefill_chunk_frame_with_positions(&q.tokens, &q.positions, input, 0)?;
        if let Some(next) = q.then {
            if next > u64::from(context) {
                bail!("no such position {next}");
            }
            now.stage.set_position(next)?;
        }
        (Vec::new(), (!last).then_some(frame))
    } else if q.verify {
        let (tokens, _, frame) = now.stage.verify_tokens_frame(&q.tokens, input, 0)?;
        now.window = Some((now.held, q.tokens.len()));
        if last { (tokens, None) } else { (Vec::new(), Some(frame)) }
    } else if q.step {
        let (token, frame) = now.stage.decode_step_frame_sampled(q.tokens[0], choose.as_ref(), input, 0)?;
        if last { (vec![token], None) } else { (Vec::new(), Some(frame)) }
    } else {
        let frame = now.stage.prefill_chunk_frame(&q.tokens, input, 0)?;
        (Vec::new(), (!last).then_some(frame))
    };
    // For tests only: pretend this computer takes longer for each piece of work.
    if let Some(ms) = std::env::var("LLMMS_TEST_SLOW_MS").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let micros = started.elapsed().as_micros() as u64;
    now.held += count;
    // Checking a window costs differently from single words: not used to learn the speed.
    if !q.verify {
        now.micros += micros;
        if q.step { now.steps += 1 } else { now.prompt_tokens += count }
    }
    Ok(Output { tokens, frame, micros, count, pieces, position })
}

type Key = (String, u32, u32);

enum Slot {
    /// Being loaded, with this context.
    Loading(u32),
    Ready(Part),
}

impl Slot {
    fn context(&self) -> u32 {
        match self {
            Slot::Loading(context) => *context,
            Slot::Ready(part) => part.context(),
        }
    }
}

/// Memory one part needs: its share of the weights plus its KV cache.
pub fn part_mb(info: &ModelInfo, layers: u32) -> u64 {
    (info.megabytes * u64::from(layers)).div_ceil(u64::from(info.layers.max(1)))
        + (info.kv_kb * u64::from(layers)).div_ceil(1024)
}

/// What this node holds, within its memory limit.
pub struct Store {
    models: RwLock<HashMap<String, ModelFile>>,
    pub memory_mb: u64,
    pub speed: Speed,
    pub threads: u32,
    slots: Mutex<HashMap<Key, Slot>>,
}

impl Store {
    pub fn new(models: HashMap<String, ModelFile>, memory_mb: u64, threads: u32) -> Arc<Self> {
        Arc::new(Store { models: RwLock::new(models), memory_mb, speed: Speed::default(), threads, slots: Mutex::default() })
    }

    fn size(&self, key: &Key, context: u32) -> u64 {
        self.models.read().expect("models").get(&key.0).map_or(0, |m| part_mb(&at(&m.info, context), key.2 - key.1))
    }

    /// The name of our own file for a model: as given, or of the version "rev:<revision>"
    /// asks for, whatever we call that file.
    pub fn local(&self, model: &str) -> String {
        let Some(revision) = model.strip_prefix("rev:") else { return model.to_string() };
        let models = self.models.read().expect("models");
        models.iter().filter(|(_, f)| f.info.revision == revision).map(|(n, _)| n).min()
            .cloned().unwrap_or_else(|| model.to_string())
    }

    pub fn file(&self, name: &str) -> Option<ModelFile> {
        let name = &self.local(name);
        self.models.read().expect("models").get(name).cloned()
    }

    pub fn files(&self) -> Vec<(String, ModelFile)> {
        self.models.read().expect("models").iter().map(|(n, f)| (n.clone(), f.clone())).collect()
    }

    pub fn insert(&self, name: String, file: ModelFile) {
        self.models.write().expect("models").insert(name, file);
    }

    pub fn set_shared(&self, name: &str, shared: bool) {
        if let Some(file) = self.models.write().expect("models").get_mut(name) {
            file.shared = shared;
        }
    }

    /// Unload every part of the model and drop it from the list, unless one is in use.
    pub fn forget(&self, name: &str) -> Result<ModelFile> {
        let mut slots = self.slots.lock().expect("slots");
        let in_use = slots.iter().any(|(key, slot)| key.0 == name && match slot {
            Slot::Ready(p) => p.1.busy.load(Ordering::Relaxed),
            Slot::Loading(_) => true,
        });
        if in_use {
            bail!("{name} is in use right now: try again in a moment");
        }
        let file = self.models.write().expect("models").remove(name).context("there is no such model here")?;
        slots.retain(|key, _| key.0 != name);
        Ok(file)
    }

    /// Loads a part. A part already held or loading is never loaded a second time.
    /// If memory is short, the least recently used idle parts go first, except those in `keep`.
    /// `context`: tokens it must hold (0: as many as fit in the memory given).
    pub async fn load(&self, model: &str, start: u32, end: u32, keep: &[Key], context: u32) -> Result<String> {
        let model = &self.local(model);
        let keep: Vec<Key> = keep.iter().map(|(m, a, b)| (self.local(m), *a, *b)).collect();
        let keep = keep.as_slice();
        let file = self.file(model).with_context(|| format!("no file for {model}"))?;
        let layers = file.info.layers;
        if start >= end || end > layers {
            bail!("bad layer range {start}..{end}: {model} has {layers} layers");
        }
        let key = (model.to_string(), start, end);
        let native = file.info.native_context.max(1);
        let context = match context {
            0 => levels(native).into_iter()
                .find(|&c| part_mb(&at(&file.info, c), end - start) <= self.memory_mb)
                .unwrap_or(CTX.min(native)),
            asked => asked.min(native),
        };
        {
            let mut slots = self.slots.lock().expect("slots");
            match slots.get(&key) {
                Some(slot) if slot.context() >= context => {
                    return Ok(match slot { Slot::Ready(_) => "already held", _ => "already loading" }.into());
                }
                // Held with too small a context: loaded again once it is idle.
                Some(Slot::Ready(p)) if !p.1.busy.load(Ordering::Relaxed) => { slots.remove(&key); }
                Some(_) => return Ok("already loading".into()),
                None => {}
            }
            let mut used: u64 = slots.iter().map(|(k, s)| self.size(k, s.context())).sum();
            let need = self.size(&key, context);
            let mut idle: Vec<(Instant, Key)> = slots.iter()
                .filter_map(|(k, s)| match s {
                    Slot::Ready(p) if !p.1.busy.load(Ordering::Relaxed) && !keep.contains(k) => {
                        Some((*p.1.used.lock().expect("used"), k.clone()))
                    }
                    _ => None,
                })
                .collect();
            let freeable: u64 = idle.iter().map(|(_, k)| self.size(k, slots[k].context())).sum();
            if used - freeable + need > self.memory_mb {
                bail!("not enough memory: needs {need} MB, {} MB can be free",
                      (self.memory_mb + freeable).saturating_sub(used));
            }
            idle.sort();
            let mut oldest = idle.into_iter();
            while used + need > self.memory_mb {
                let (_, victim) = oldest.next().context("nothing left to unload")?;
                used -= self.size(&victim, slots[&victim].context());
                slots.remove(&victim);
            }
            slots.insert(key.clone(), Slot::Loading(context));
        }
        let (work_tx, work_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        let state = Arc::new(State { busy: AtomicBool::new(false), used: Mutex::new(Instant::now()), context });
        let (threads, speed, theirs) = (self.threads, self.speed.clone(), state.clone());
        let reference = Reference { vocab: file.vocab, layers: end - start, prompt_s: file.info.prompt_s, token_s: file.info.token_s };
        std::thread::spawn(move || match open(&file, start, end, threads, context) {
            Ok(model) => {
                let _ = ready_tx.send(Ok(()));
                serve(model, end == layers, work_rx, theirs, reference, speed);
            }
            Err(error) => { let _ = ready_tx.send(Err(error)); }
        });
        let started = Instant::now();
        let result = ready_rx.await.context("loading stopped").and_then(|r| r);
        let mut slots = self.slots.lock().expect("slots");
        match result {
            Ok(()) => {
                slots.insert(key, Slot::Ready(Part(work_tx, state)));
                Ok(format!("loaded in {:.2} s", started.elapsed().as_secs_f64()))
            }
            Err(error) => {
                slots.remove(&key);
                Err(error)
            }
        }
    }

    pub fn unload(&self, model: &str, start: u32, end: u32) -> Result<String> {
        let model = &self.local(model);
        let key = (model.to_string(), start, end);
        let mut slots = self.slots.lock().expect("slots");
        match slots.get(&key) {
            Some(Slot::Ready(_)) => { slots.remove(&key); Ok("unloaded".into()) }
            Some(Slot::Loading(_)) => bail!("still loading"),
            None => bail!("not held"),
        }
    }

    pub fn part(&self, model: &str, start: u32, end: u32) -> Result<Part> {
        let model = &self.local(model);
        match self.slots.lock().expect("slots").get(&(model.to_string(), start, end)) {
            Some(Slot::Ready(part)) => Ok(part.clone()),
            Some(Slot::Loading(_)) => bail!("layers {start}..{end} of {model} are still loading"),
            None => bail!("layers {start}..{end} of {model} are not loaded here"),
        }
    }

    pub fn held(&self) -> Vec<Held> {
        let slots = self.slots.lock().expect("slots");
        let mut held: Vec<Held> = slots.iter().map(|(key, slot)| {
            let busy = matches!(slot, Slot::Ready(p) if p.1.busy.load(Ordering::Relaxed));
            Held { model: key.0.clone(), start: key.1, end: key.2, megabytes: self.size(key, slot.context()),
                   ready: matches!(slot, Slot::Ready(_)), busy, context: slot.context() }
        }).collect();
        held.sort_by(|a, b| (&a.model, a.start).cmp(&(&b.model, b.start)));
        held
    }
}

/// Measure the model's per-layer time on this machine and write it next to the file.
pub fn calibrate_file(name: &str, path: &Path, threads: u32) -> Result<()> {
    let (_, file) = read_model(path)?;
    let layers = file.info.layers;
    let model = open(&file, 0, layers, threads, CTX)?;
    let question = "The harbour was quiet and the sailors waited for the morning tide. ".repeat(8)
        + "Write a long story.";
    let tokens = model.tokenize(&model.apply_chat_template(&[ChatTemplateMessage::new("user", question)], true)?, true)?;
    let (mut prompt, mut token) = (Vec::new(), Vec::new());
    for round in 0..6 {
        let mut session = model.create_session()?;
        let started = Instant::now();
        session.prefill_chunk_frame(&tokens[..tokens.len() - 1], None, 0)?;
        let first = started.elapsed().as_secs_f64() / (tokens.len() - 1) as f64;
        let mut next = tokens[tokens.len() - 1];
        let started = Instant::now();
        for _ in 0..32 {
            next = session.decode_step_frame(next, None, 0)?.0;
        }
        if round > 0 {
            // The first round only warms up.
            prompt.push(first);
            token.push(started.elapsed().as_secs_f64() / 32.0);
        }
    }
    prompt.sort_by(f64::total_cmp);
    token.sort_by(f64::total_cmp);
    let result = serde_json::json!({"prompt_s": prompt[2] / f64::from(layers),
                                    "token_s": token[2] / f64::from(layers), "threads": threads});
    std::fs::write(path.with_extension("rust-costs.json"), result.to_string())?;
    println!("{name} {result}");
    Ok(())
}

pub fn calibrate(folder: &Path, threads: u32) -> Result<()> {
    for (name, file) in scan(folder)? {
        calibrate_file(&name, &file.given, threads)?;
    }
    Ok(())
}
