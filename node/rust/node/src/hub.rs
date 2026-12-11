//! Models from Hugging Face: search, list the files of a repository, download one and check
//! it. Only the owner of a node does this; no request from the network leads here.
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// A download goes in pieces of this size, so that a stalled connection is noticed and a
/// stopped download continues where it was.
const PIECE: u64 = 8 << 20;
/// Disk left free after a download.
const SPARE: u64 = 500 << 20;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Repo {
    pub id: String,
    pub downloads: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Details {
    pub repo: String,
    pub license: String,
    /// What the uploader says the files were made from.
    pub base: Vec<String>,
    /// Needs an account that accepted the terms: not supported.
    pub gated: bool,
    pub files: Vec<File>,
}

fn plain(part: &str) -> bool {
    !part.is_empty() && part.len() < 200 && !part.starts_with('.')
        && part.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// A picture reader as it is kept next to its model.
pub fn reader(name: &str) -> bool {
    plain(name) && name.ends_with(".mmproj")
}

/// One whole model file with a harmless name; not a piece of a split model or an add-on.
pub fn usable(name: &str) -> bool {
    let low = name.to_lowercase();
    plain(name) && name.ends_with(".gguf") && !low.contains("mmproj") && !low.contains("-of-0") && !low.contains("imatrix")
}

fn check_repo(repo: &str) -> Result<()> {
    match repo.split_once('/') {
        Some((owner, name)) if plain(owner) && plain(name) => Ok(()),
        _ => bail!("not a repository name: {repo}"),
    }
}

/// Words a repository may add to a model's name without it being another model.
fn packaging(word: &str, owner: &str) -> bool {
    let quantized = word.len() >= 2 && (word.starts_with('q') || word.starts_with("iq") || word.starts_with('f'))
        && word.chars().any(|c| c.is_ascii_digit());
    ["gguf", "imatrix", "i1", "mtp"].contains(&word) || quantized || owner.split(['-', '_']).any(|o| o == word)
}

/// Whether `repo` is this model's name with nothing but packaging around it. A modified model
/// ("abliterated", "uncensored", a new name) is not the model that was tested.
fn names(repo: &str, id: &str) -> bool {
    let low = repo.to_lowercase();
    let (owner, model) = id.split_once('/').map_or((String::new(), id.to_lowercase()), |(o, m)| (o.to_lowercase(), m.to_lowercase()));
    let words: Vec<&str> = low.split(['-', '_']).collect();
    let wanted: Vec<&str> = model.split(['-', '_']).collect();
    words.windows(wanted.len()).enumerate().any(|(at, window)| {
        window == wanted.as_slice()
            && words[..at].iter().chain(&words[at + wanted.len()..]).all(|w| packaging(w, &owner))
    })
}

/// The ModelDB name for files of this repository, if the evidence is about this model: the
/// uploader names it as the origin, or it is the publisher's own repository for it, and the
/// repository carries just its name.
pub fn catalog_id(details: &Details, known: &[String]) -> Option<String> {
    let (owner, repo) = details.repo.split_once('/')?;
    let own = repo.to_lowercase();
    let own = format!("{owner}/{}", own.strip_suffix("-gguf").or_else(|| own.strip_suffix("_gguf")).unwrap_or(&own));
    details.base.iter().chain([&own])
        .filter_map(|b| known.iter().find(|k| k.eq_ignore_ascii_case(b)))
        .find(|k| names(repo, k))
        .cloned()
}

/// Whether Hugging Face lists exactly this file in this repository: then it is what its
/// publisher put there, whoever passed it on, and its ModelDB name is known.
pub fn confirm(repo: &str, sha256: &str, known: &[String]) -> Result<Option<(File, Option<String>)>> {
    let details = Hub::default().details(repo)?;
    let name = catalog_id(&details, known);
    Ok(details.files.into_iter().find(|f| f.sha256 == sha256 && !details.gated).map(|f| (f, name)))
}

pub struct Hub {
    base: String,
    agent: ureq::Agent,
}

impl Default for Hub {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent("llmms-node")
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(300)))
            .build();
        // The variable is for the tests, which have their own small server.
        let base = std::env::var("LLMMS_HUB").unwrap_or_else(|_| "https://huggingface.co".into());
        Hub { base, agent: config.into() }
    }
}

impl Hub {
    fn json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut request = self.agent.get(format!("{}{path}", self.base));
        for (name, value) in query {
            request = request.query(name, value);
        }
        let mut reply = request.call().context("Hugging Face")?;
        Ok(serde_json::from_str(&reply.body_mut().read_to_string()?)?)
    }

    /// Repositories with GGUF files matching these words, most downloaded first.
    pub fn search(&self, words: &str) -> Result<Vec<Repo>> {
        let found = self.json("/api/models", &[("search", words.trim()), ("filter", "gguf"), ("sort", "downloads"),
                                               ("limit", "25")])?;
        Ok(found.as_array().context("unexpected answer")?.iter()
            .filter_map(|m| Some(Repo { id: m["id"].as_str()?.to_string(), downloads: m["downloads"].as_u64().unwrap_or(0) }))
            .filter(|r| check_repo(&r.id).is_ok())
            .collect())
    }

    pub fn details(&self, repo: &str) -> Result<Details> {
        check_repo(repo)?;
        let found = self.json(&format!("/api/models/{repo}"), &[("blobs", "true")])?;
        let tags: Vec<&str> = found["tags"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        // "base_model:X" or "base_model:quantized:X"; a finetune of X is not X.
        let base = tags.iter().filter_map(|t| t.strip_prefix("base_model:"))
            .filter_map(|t| t.strip_prefix("quantized:").or_else(|| (!t.contains(':')).then_some(t)))
            .map(String::from)
            .collect();
        let mut files: Vec<File> = found["siblings"].as_array().context("no file list")?.iter()
            .filter_map(|f| {
                let name = f["rfilename"].as_str().filter(|n| usable(n))?.to_string();
                let sha256 = f["lfs"]["sha256"].as_str().filter(|h| h.len() == 64)?.to_lowercase();
                Some(File { name, size: f["size"].as_u64()?, sha256 })
            })
            .collect();
        files.sort_by_key(|f| f.size);
        Ok(Details {
            repo: repo.to_string(),
            license: tags.iter().find_map(|t| t.strip_prefix("license:")).unwrap_or("not stated").to_string(),
            base,
            gated: found["gated"] != Value::Bool(false) && !found["gated"].is_null(),
            files,
        })
    }

    /// Exactly these bytes of one file, unchecked: for a download that takes pieces from
    /// other devices too.
    pub(crate) fn range(&self, repo: &str, name: &str, first: u64, length: u64) -> Result<Vec<u8>> {
        check_repo(repo)?;
        if !plain(name) {
            bail!("not a file name: {name}");
        }
        let reply = self.agent.get(format!("{}/{repo}/resolve/main/{name}", self.base))
            .header("range", format!("bytes={first}-{}", first + length - 1)).call().context("Hugging Face")?;
        if reply.status() != 206 && !(reply.status() == 200 && first == 0) {
            bail!("the server cannot send a part of a file (status {})", reply.status());
        }
        let mut bytes = Vec::with_capacity(length as usize);
        reply.into_body().into_reader().take(length).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != length {
            bail!("the connection broke");
        }
        Ok(bytes)
    }

    /// Fetch one file into `folder`. What was fetched earlier stays in "<name>.part". The
    /// result has exactly the published checksum, or there is none.
    pub fn download(&self, repo: &str, file: &File, folder: &Path, stop: &AtomicBool, progress: &dyn Fn(u64))
                    -> Result<PathBuf> {
        check_repo(repo)?;
        if !usable(&file.name) {
            bail!("not a model file name: {}", file.name);
        }
        let done = folder.join(&file.name);
        if done.exists() {
            bail!("{} is already here", file.name);
        }
        // A model that reads pictures comes with a second file, kept as <model>.mmproj. It
        // comes first, so that a model is never here without it.
        if let Some(reader) = self.projector(repo, &file.name)? {
            let kept = crate::engine::projector(&done);
            if !kept.exists() {
                self.fetch(repo, &reader, &kept, folder, stop, &|_| {})?;
            }
        }
        self.fetch(repo, file, &done, folder, stop, progress)?;
        Ok(done)
    }

    /// The picture reader a repository offers for its models, if any: the one packed like the
    /// model, else in half precision, else the smallest.
    pub(crate) fn projector(&self, repo: &str, model: &str) -> Result<Option<File>> {
        let readers = self.projectors(repo)?;
        let packing = model.trim_end_matches(".gguf").rsplit(['-', '.']).next().unwrap_or_default().to_lowercase();
        let like = |word: &str| readers.iter().find(|r| r.name.to_lowercase().contains(word)).cloned();
        Ok(like(&packing).or_else(|| like("f16")).or_else(|| readers.iter().min_by_key(|r| r.size).cloned()))
    }

    /// All the picture readers a repository offers.
    pub fn projectors(&self, repo: &str) -> Result<Vec<File>> {
        check_repo(repo)?;
        let found = self.json(&format!("/api/models/{repo}"), &[("blobs", "true")])?;
        let readers: Vec<File> = found["siblings"].as_array().context("no file list")?.iter()
            .filter_map(|f| {
                let name = f["rfilename"].as_str().filter(|n| plain(n) && n.ends_with(".gguf"))?.to_string();
                if !name.to_lowercase().contains("mmproj") {
                    return None;
                }
                let sha256 = f["lfs"]["sha256"].as_str().filter(|h| h.len() == 64)?.to_lowercase();
                Some(File { name, size: f["size"].as_u64()?, sha256 })
            })
            .collect();
        Ok(readers)
    }

    /// Fetch one file of a repository to `done`, checking it.
    pub(crate) fn fetch(&self, repo: &str, file: &File, done: &Path, folder: &Path, stop: &AtomicBool, progress: &dyn Fn(u64))
             -> Result<()> {
        let part = PathBuf::from(format!("{}.part", done.display()));
        let mut have = fs::metadata(&part).map_or(0, |m| m.len());
        if have > file.size {
            have = 0;
        }
        let free = free_space(folder)?;
        if free < file.size - have + SPARE {
            bail!("not enough disk space: {} MB needed, {} MB free", (file.size - have + SPARE) >> 20, free >> 20);
        }
        let mut digest = Sha256::new();
        let mut out = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&part)?;
        out.set_len(have)?;
        std::io::Seek::seek(&mut out, std::io::SeekFrom::Start(have))?;
        std::io::copy(&mut fs::File::open(&part)?, &mut digest)?;
        let url = format!("{}/{repo}/resolve/main/{}", self.base, file.name);
        let mut block = vec![0u8; 256 << 10];
        while have < file.size {
            progress(have);
            let last = (have + PIECE).min(file.size) - 1;
            let reply = self.agent.get(&url).header("range", format!("bytes={have}-{last}")).call()
                .context("download failed")?;
            if reply.status() != 206 && !(reply.status() == 200 && have == 0) {
                bail!("the server cannot continue a download (status {})", reply.status());
            }
            let mut body = reply.into_body().into_reader();
            let before = have;
            loop {
                if stop.load(Ordering::Relaxed) {
                    bail!("stopped");
                }
                let n = body.read(&mut block).context("the connection broke")?;
                if n == 0 {
                    break;
                }
                if have + n as u64 > file.size {
                    drop(out);
                    fs::remove_file(&part)?;
                    bail!("the server sent more than the file's size");
                }
                out.write_all(&block[..n])?;
                digest.update(&block[..n]);
                have += n as u64;
                progress(have);
            }
            if have == before {
                bail!("the connection broke");
            }
        }
        let got: String = digest.finalize().iter().map(|b| format!("{b:02x}")).collect();
        drop(out);
        if got != file.sha256 {
            fs::remove_file(&part)?;
            bail!("the file did not arrive intact (wrong checksum): removed");
        }
        fs::rename(&part, done)?;
        Ok(())
    }
}

pub use crate::system::free_space;

#[cfg(test)]
mod tests {
    use super::*;

    fn matched(repo: &str, base: &[&str]) -> Option<String> {
        let known: Vec<String> = ["meta-llama/Llama-3.1-8B-Instruct", "HuggingFaceTB/SmolLM2-135M-Instruct", "Qwen/Qwen3.6-35B-A3B",
                                  "microsoft/phi-4", "microsoft/Phi-4-mini-instruct", "mistralai/Mistral-7B-v0.1"]
            .map(String::from).to_vec();
        let details = Details { repo: repo.into(), license: String::new(), base: base.iter().map(|b| b.to_string()).collect(),
                                gated: false, files: Vec::new() };
        catalog_id(&details, &known)
    }

    #[test]
    fn repositories_that_only_repackage_a_model() {
        for (repo, base) in [("bartowski/Meta-Llama-3.1-8B-Instruct-GGUF", "meta-llama/Llama-3.1-8B-Instruct"),
                             ("unsloth/SmolLM2-135M-Instruct-GGUF", "HuggingFaceTB/SmolLM2-135M-Instruct"),
                             ("unsloth/Qwen3.6-35B-A3B-MTP-GGUF", "Qwen/Qwen3.6-35B-A3B"),
                             ("bartowski/microsoft_Phi-4-mini-instruct-GGUF", "microsoft/Phi-4-mini-instruct")] {
            assert_eq!(matched(repo, &[base]).as_deref(), Some(base), "{repo}");
        }
        // the publisher's own repository needs no stated origin
        assert_eq!(matched("microsoft/phi-4-gguf", &[]).as_deref(), Some("microsoft/phi-4"));
    }

    #[test]
    fn modified_or_other_models() {
        for (repo, base) in [("huihui-ai/Huihui-Qwen3.6-35B-A3B-abliterated-MTP-GGUF", "Qwen/Qwen3.6-35B-A3B"),
                             ("x/Meta-Llama-3.1-8B-Instruct-Uncensored-GGUF", "meta-llama/Llama-3.1-8B-Instruct"),
                             ("dcostenco/smollm2-135m-aac-watch", "HuggingFaceTB/SmolLM2-135M-Instruct"),
                             ("NousResearch/Hermes-2-Pro-Mistral-7B-GGUF", "mistralai/Mistral-7B-v0.1"),
                             ("bartowski/phi-4-reasoning-GGUF", "microsoft/phi-4")] {
            assert_eq!(matched(repo, &[base]), None, "{repo}");
        }
        assert_eq!(matched("someone/phi-4-gguf", &[]), None, "another publisher with no stated origin");
    }
}
