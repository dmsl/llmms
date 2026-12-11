//! Models served by another engine on this machine (Ollama, vLLM, anything that speaks the
//! OpenAI API). Such a model can only be run whole: it is offered with one "layer", and is
//! never part of a chain with others.
use std::{collections::{HashMap, HashSet}, io::{BufRead, BufReader}, sync::{RwLock, atomic::{AtomicBool, Ordering}}, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::wire::{Abilities, Message, ModelInfo, NO_LIMIT, Sampling};

#[derive(Clone)]
struct Model {
    /// What the engine calls it.
    id: String,
    /// The engine says it is in memory.
    ready: bool,
    abilities: Abilities,
}

pub struct Other {
    url: String,
    /// Engine's name -> ModelDB name, given by the owner.
    names: HashMap<String, String>,
    /// By the name we offer it under (lower case).
    models: RwLock<HashMap<String, Model>>,
    /// What Ollama said about each model, asked once.
    known: RwLock<HashMap<String, Abilities>>,
    /// Of those, the ones kept to ourselves.
    private: RwLock<HashSet<String>>,
}

/// What an answer came to.
#[derive(Default)]
pub struct Written {
    pub finish: String,
    pub text: String,
    pub reasoning: String,
    /// A JSON list of the tools asked for.
    pub tool_calls: Option<String>,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
}

/// What is asked of the engine.
pub struct Ask<'a> {
    pub messages: &'a [Message],
    pub tools: Option<&'a str>,
    pub think: Option<bool>,
    pub max_tokens: usize,
    pub sampling: Option<Sampling>,
}

/// A message the way the OpenAI API writes it.
fn written_as(m: &Message) -> Value {
    let content = match m.images.is_empty() {
        true => Value::from(m.content.clone()),
        false => std::iter::once(json!({"type": "text", "text": m.content}))
            .chain(m.images.iter().map(|url| json!({"type": "image_url", "image_url": {"url": url}})))
            .collect(),
    };
    let mut out = json!({"role": m.role, "content": content});
    if let Some(calls) = m.tool_calls.as_deref().and_then(|c| serde_json::from_str::<Value>(c).ok()) {
        out["tool_calls"] = calls;
    }
    if let Some(id) = &m.tool_call_id {
        out["tool_call_id"] = id.clone().into();
    }
    if let Some(name) = &m.name {
        out["name"] = name.clone().into();
    }
    out
}

/// Tool calls arrive in pieces, matched by their index.
fn add_call(calls: &mut Vec<Value>, piece: &Value) {
    let index = piece["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
    if index >= 64 {
        return;
    }
    let id = piece["id"].as_str().filter(|i| !i.is_empty());
    // Some engines number every call 0: a new id then means a new call.
    let at = match calls.get(index) {
        Some(c) if id.is_some_and(|id| c["id"] != id) => calls.len(),
        _ => index,
    };
    while calls.len() <= at {
        calls.push(json!({"id": "", "type": "function", "function": {"name": "", "arguments": ""}}));
    }
    let call = &mut calls[at];
    if let Some(id) = id {
        call["id"] = id.into();
    }
    for key in ["name", "arguments"] {
        if let Some(more) = piece["function"][key].as_str() {
            let so_far = call["function"][key].as_str().unwrap_or("").to_string();
            call["function"][key] = (so_far + more).into();
        }
    }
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
        Other { url, names, models: RwLock::default(), known: RwLock::default(), private: RwLock::default() }
    }

    /// What the engine reports about a model; nothing is guessed. The context is the one
    /// Ollama really uses (of a model in memory, or set for it), or vLLM's.
    fn abilities(&self, id: &str, listed: &Value, running: Option<&Value>) -> Abilities {
        let cached = self.known.read().expect("known").get(id).copied();
        let mut abilities = cached.unwrap_or_else(|| {
            let shown = (|| -> Result<Value> {
                let text = agent(Duration::from_secs(5)).post(format!("{}/api/show", self.url))
                    .header("content-type", "application/json").send(json!({"model": id}).to_string())?
                    .body_mut().read_to_string()?;
                Ok(serde_json::from_str(&text)?)
            })();
            // Only Ollama has this; another engine's models count as text only.
            let Ok(shown) = shown else {
                return Abilities { context: listed["max_model_len"].as_u64().map_or(0, |n| n as u32), ..Default::default() };
            };
            let can = |what: &str| shown["capabilities"].as_array().is_some_and(|c| c.iter().any(|v| v == what));
            let set = shown["parameters"].as_str().and_then(|p| p.lines()
                .find_map(|l| l.strip_prefix("num_ctx")?.trim().parse::<u32>().ok()));
            let abilities = Abilities { tools: can("tools"), vision: can("vision"), thinking: can("thinking"),
                                        context: set.unwrap_or(0) };
            self.known.write().expect("known").insert(id.to_string(), abilities);
            abilities
        });
        // Kept after the model leaves memory.
        if let Some(used) = running.and_then(|r| r["context_length"].as_u64()) {
            abilities.context = used as u32;
            self.known.write().expect("known").entry(id.to_string()).and_modify(|a| a.context = used as u32);
        }
        abilities
    }

    /// Ask the engine what it offers. An engine that does not answer offers nothing.
    pub fn refresh(&self) {
        let found = || -> Result<HashMap<String, Model>> {
            let listed = get(&format!("{}/v1/models", self.url))?;
            // Ollama says what is in memory; an engine that cannot say has its models loaded.
            let loaded: Option<Vec<Value>> = get(&format!("{}/api/ps", self.url)).ok()
                .and_then(|v| v["models"].as_array().cloned());
            Ok(listed["data"].as_array().context("no model list")?.iter()
                .filter_map(|m| Some((m["id"].as_str()?, m)))
                .filter(|(id, _)| id.len() <= 200 && !id.contains(',') && !id.contains("embed") && *id != "auto")
                .take(100)
                .map(|(id, listed)| {
                    let running = loaded.as_ref().and_then(|l| l.iter().find(|m| m["name"] == id));
                    let ready = loaded.is_none() || running.is_some();
                    (id.to_lowercase(), Model { id: id.to_string(), ready, abilities: self.abilities(id, listed, running) })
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

    /// Whether others see this model and may ask it. We always may.
    pub fn shared(&self, name: &str) -> bool {
        !self.private.read().expect("private").contains(&Other::local(name))
    }

    pub fn share(&self, name: &str, shared: bool) {
        let mut private = self.private.write().expect("private");
        match shared {
            true => private.remove(&Other::local(name)),
            false => private.insert(Other::local(name)),
        };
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
            let info = ModelInfo { native_context: 0, revision: format!("engine:{}", model.id), sha256: format!("engine:{owner}:{}", model.id),
                                   source: None, layers: 1, megabytes: 0, kv_kb: 0, prompt_s: 0.0001, token_s: 0.001,
                                   calibrated: false, catalog_id, whole: true, abilities: Some(model.abilities) };
            (name.clone(), info, model.ready)
        }).collect()
    }

    /// One answer, word by word. `say` gets each new piece of (answer, reasoning).
    pub fn chat(&self, name: &str, ask: &Ask, stop: &AtomicBool, say: &mut dyn FnMut(&str, &str)) -> Result<Written> {
        let model = self.models.read().expect("models").get(&Other::local(name)).context("the engine no longer has this model")?.clone();
        let messages: Vec<Value> = ask.messages.iter().map(written_as).collect();
        let mut body = json!({"model": model.id, "messages": messages, "stream": true, "temperature": 0.0,
                              "stream_options": {"include_usage": true}});
        if ask.max_tokens != NO_LIMIT {
            body["max_tokens"] = ask.max_tokens.into();
        }
        if let Some(tools) = ask.tools {
            body["tools"] = serde_json::from_str(tools).context("the tools are not valid JSON")?;
        }
        if let Some(think) = ask.think.filter(|_| model.abilities.thinking) {
            body["reasoning_effort"] = if think { "medium" } else { "none" }.into();
            body["chat_template_kwargs"] = json!({"enable_thinking": think}); // vLLM's way
        }
        if let Some(s) = ask.sampling {
            body["temperature"] = s.temperature.into();
            body["top_p"] = s.top_p.into();
            body["seed"] = s.seed.into();
        }
        let mut response = agent(Duration::from_secs(3500))
            .post(format!("{}/v1/chat/completions", self.url))
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(|e| anyhow!("the engine refused: {e}"))?;
        let mut written = Written::default();
        let mut calls = Vec::new();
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
            if let Some(usage) = event["usage"].as_object() {
                let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0) as usize;
                (written.prompt_tokens, written.completion_tokens) = (count("prompt_tokens"), count("completion_tokens"));
            }
            let choice = &event["choices"][0];
            let delta = &choice["delta"];
            let piece = delta["content"].as_str().unwrap_or("");
            // Ollama calls it "reasoning", vLLM "reasoning_content".
            let thought = delta["reasoning"].as_str().or_else(|| delta["reasoning_content"].as_str()).unwrap_or("");
            if !piece.is_empty() || !thought.is_empty() {
                written.text.push_str(piece);
                written.reasoning.push_str(thought);
                say(piece, thought);
            }
            delta["tool_calls"].as_array().into_iter().flatten().for_each(|c| add_call(&mut calls, c));
            if let Some(finish) = choice["finish_reason"].as_str() {
                written.finish = finish.to_string();
            }
        }
        if written.finish.is_empty() {
            bail!("the engine stopped in the middle of the answer");
        }
        if !calls.is_empty() {
            for (i, call) in calls.iter_mut().enumerate() {
                if call["id"] == "" {
                    call["id"] = format!("call_{i}").into();
                }
            }
            written.tool_calls = Some(Value::from(calls).to_string());
            written.finish = "tool_calls".into();
        }
        Ok(written)
    }
}
