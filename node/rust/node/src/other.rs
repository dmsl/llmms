//! Models served by another engine on this machine (Ollama, vLLM, anything that speaks the
//! OpenAI API). Such a model can only be run whole: it is offered with one "layer", and is
//! never part of a chain with others.
use std::{collections::HashMap, io::{BufRead, BufReader}, sync::{RwLock, atomic::{AtomicBool, Ordering}}, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::wire::{Message, ModelInfo, Sampling};

#[derive(Clone)]
struct Model {
    /// What the engine calls it.
    id: String,
    /// The engine says it is in memory.
    ready: bool,
}

pub struct Other {
    url: String,
    /// Engine's name -> ModelDB name, given by the owner.
    names: HashMap<String, String>,
    /// By the name we offer it under (lower case).
    models: RwLock<HashMap<String, Model>>,
}

/// What an answer came to.
pub struct Written {
    pub finish: String,
    pub text: String,
}

fn agent(limit: Duration) -> ureq::Agent {
    // The engine is on this machine: never through a proxy.
    ureq::Agent::config_builder().proxy(None).timeout_global(Some(limit)).build().into()
}

fn get(url: &str) -> Result<Value> {
    let text = agent(Duration::from_secs(5)).get(url).call()?.body_mut().read_to_string()?;
    Ok(serde_json::from_str(&text)?)
}

impl Other {
    pub fn new(url: &str, names: HashMap<String, String>) -> Other {
        let url = url.trim_end_matches('/').trim_end_matches("/v1").to_string();
        Other { url, names, models: RwLock::default() }
    }

    /// Ask the engine what it offers. An engine that does not answer offers nothing.
    pub fn refresh(&self) {
        let found = || -> Result<HashMap<String, Model>> {
            let listed = get(&format!("{}/v1/models", self.url))?;
            // Ollama says what is in memory; an engine that cannot say has its models loaded.
            let loaded: Option<Vec<String>> = get(&format!("{}/api/ps", self.url)).ok().and_then(|v| {
                Some(v["models"].as_array()?.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect())
            });
            Ok(listed["data"].as_array().context("no model list")?.iter()
                .filter_map(|m| m["id"].as_str())
                .filter(|id| id.len() <= 200 && !id.contains(',') && !id.contains("embed") && *id != "auto")
                .take(100)
                .map(|id| {
                    let ready = loaded.as_ref().is_none_or(|l| l.iter().any(|n| n == id));
                    (id.to_lowercase(), Model { id: id.to_string(), ready })
                })
                .collect())
        };
        let found = found().unwrap_or_else(|error| {
            eprintln!("the engine at {} did not answer: {error}", self.url);
            HashMap::new()
        });
        *self.models.write().expect("models") = found;
    }

    /// The name we offer it under, also when asked for as "rev:engine:<its own name>".
    pub fn local(model: &str) -> String {
        model.strip_prefix("rev:engine:").map_or_else(|| model.to_string(), str::to_lowercase)
    }

    pub fn has(&self, name: &str) -> bool {
        self.models.read().expect("models").contains_key(&Other::local(name))
    }

    /// (name, description, in memory) of each. `owner` keeps one device's claim about its
    /// engine apart from another's: nothing here can be checked against a checksum.
    pub fn offered(&self, owner: &str) -> Vec<(String, ModelInfo, bool)> {
        self.models.read().expect("models").iter().map(|(name, model)| {
            // A name with a slash is taken to be a Hugging Face name, as vLLM uses them.
            let catalog_id = self.names.get(&model.id).cloned()
                .or_else(|| model.id.contains('/').then(|| model.id.clone()));
            let info = ModelInfo { revision: format!("engine:{}", model.id), sha256: format!("engine:{owner}:{}", model.id),
                                   source: None, layers: 1, megabytes: 0, kv_kb: 0, prompt_s: 0.0001, token_s: 0.001,
                                   calibrated: false, catalog_id, whole: true };
            (name.clone(), info, model.ready)
        }).collect()
    }

    /// One answer, word by word. `say` gets each new piece.
    pub fn chat(&self, name: &str, messages: &[Message], max_tokens: usize, sampling: Option<Sampling>,
                stop: &AtomicBool, say: &mut dyn FnMut(&str)) -> Result<Written> {
        let id = self.models.read().expect("models").get(&Other::local(name)).context("the engine no longer has this model")?.id.clone();
        let mut body = json!({"model": id, "messages": messages, "max_tokens": max_tokens, "stream": true,
                              "temperature": 0.0});
        if let Some(s) = sampling {
            body["temperature"] = s.temperature.into();
            body["top_p"] = s.top_p.into();
            body["seed"] = s.seed.into();
        }
        let mut response = agent(Duration::from_secs(540))
            .post(format!("{}/v1/chat/completions", self.url))
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(|e| anyhow!("the engine refused: {e}"))?;
        let mut written = Written { finish: String::new(), text: String::new() };
        for line in BufReader::new(response.body_mut().as_reader()).lines() {
            if stop.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let line = line?;
            let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
            if data == "[DONE]" {
                break;
            }
            let event: Value = serde_json::from_str(data)?;
            let choice = &event["choices"][0];
            if let Some(piece) = choice["delta"]["content"].as_str().filter(|p| !p.is_empty()) {
                written.text.push_str(piece);
                say(piece);
            }
            if let Some(finish) = choice["finish_reason"].as_str() {
                written.finish = finish.to_string();
            }
        }
        if written.finish.is_empty() {
            bail!("the engine stopped in the middle of the answer");
        }
        Ok(written)
    }
}
