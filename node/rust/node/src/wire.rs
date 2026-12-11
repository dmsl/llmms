//! Messages between nodes. Everything travels in libp2p request-response streams.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use skippy_runtime::{
    ACTIVATION_IDENTITY_BYTES, ACTIVATION_MAX_DIMS, ACTIVATION_MAX_PARTS, ActivationDesc,
    ActivationFrame, ActivationPartDesc,
};

/// One part of a route: the peer to reach and the layers it runs.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Hop {
    /// Multiaddress ending in /p2p/<peer id>.
    pub address: String,
    pub start: u32,
    pub end: u32,
}

/// One turn of a conversation.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Message {
    /// "system", "user", "assistant" or "tool".
    pub role: String,
    pub content: String,
    /// Pictures of this turn, each a "data:image/...;base64," address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// The tools the model asked for in this turn, as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<String>,
    /// With role "tool": which call this is the result of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What a model can take besides text. Nodes of an older version send none of this and are
/// only ever sent plain conversations.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default)]
pub struct Abilities {
    pub tools: bool,
    pub vision: bool,
    pub thinking: bool,
    /// Tokens of prompt and answer together.
    pub context: u32,
}

/// How the next word is picked. Without it the most likely word is taken.
#[derive(Serialize, Deserialize, Debug, Clone, Copy)]
pub struct Sampling {
    pub temperature: f32,
    pub top_p: f32,
    pub top_k: i32,
    pub repeat_penalty: f32,
    pub seed: u32,
}

/// `max_tokens` when the asker set none.
pub const NO_LIMIT: usize = usize::MAX;

/// Most words guessed ahead in one trip.
pub const GUESSES: usize = 8;

#[derive(Serialize, Deserialize, Debug)]
pub enum Request {
    /// `keep` lists parts that must not be unloaded to make room.
    /// `context`: tokens the part must hold (0: as many as this node can).
    Load { model: String, start: u32, end: u32, keep: Vec<(String, u32, u32)>, #[serde(default)] context: u32 },
    Unload { model: String, start: u32, end: u32 },
    /// What do you offer and hold right now?
    Ping,
    /// Can you reach this device? Asked before it is put next to you in a chain.
    Reach { address: String },
    /// A conversation without a route: Lookup finds one. Models are tried in order.
    /// With no models given, Select chooses among the offered ones.
    Ask {
        models: Vec<String>, messages: Vec<Message>, max_tokens: usize, size_preference: f64,
        #[serde(default)] sampling: Option<Sampling>,
        /// Words to guess ahead (0: off). Only used without sampling.
        #[serde(default)] guess: usize,
        #[serde(default)] tools: Option<String>,
        #[serde(default)] think: Option<bool>,
    },
    /// Sent to the first peer of the route, which tokenizes and drives it.
    /// The asker picks `session`, so that it can free it if the first peer dies.
    Generate {
        session: u64, model: String, messages: Vec<Message>, max_tokens: usize, route: Vec<Hop>,
        #[serde(default)] sampling: Option<Sampling>,
        #[serde(default)] guess: usize,
        /// Words an earlier route already wrote: read them and continue.
        #[serde(default)] done: Vec<i32>,
        /// The asking peer, which is sent the words as they are written; empty for none.
        #[serde(default)] from: String,
        /// Tools the model may call, as JSON. Only sent to a model that can.
        #[serde(default)] tools: Option<String>,
        /// Thinking on or off; none: the model's own way.
        #[serde(default)] think: Option<bool>,
        /// Tokens every part of the route can hold (0: the small default).
        #[serde(default)] context: u32,
    },
    /// New words of an answer, from the writing peer to the asking one.
    Piece { session: u64, tokens: Vec<i32>, text: String, #[serde(default)] reasoning: String },
    /// The asker no longer wants the answer: stop writing it.
    Cancel { session: u64 },
    /// One step. `route` starts with the receiving peer: the route travels with the request.
    /// `past` is how many tokens of this request came before: a part that does not hold them
    /// refuses, instead of quietly starting a fresh memory.
    Run { session: u64, past: usize, model: String, tokens: Vec<i32>, step: bool, frame: Option<Frame>,
          route: Vec<Hop>,
          /// With `step`: `tokens` are the next word and guesses after it, checked in one go.
          #[serde(default)] verify: bool,
          #[serde(default)] sampling: Option<Sampling>,
          /// Where each token of a picture sits. Empty for text.
          #[serde(default, skip_serializing_if = "Vec::is_empty")] positions: Vec<i32>,
          /// With the last piece of a picture: where the next token goes. Not the number of
          /// tokens read, for models that place a picture's tokens in two dimensions.
          #[serde(default, skip_serializing_if = "Option::is_none")] then: Option<u64> },
    /// Do you have (part of) the model file with this checksum?
    Offer { sha256: String },
    /// One piece of that file.
    Chunk { sha256: String, index: u32 },
    /// Free the session in the receiving peer's parts of the route.
    End { session: u64, model: String, route: Vec<Hop> },
    /// From the first device of a route straight to the last: a key for this answer.
    Secret { session: u64, key: [u8; 32] },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ModelInfo {
    /// Start of the file's SHA-256: parts of different versions are never mixed.
    pub revision: String,
    /// The whole checksum: what the file is asked for by.
    #[serde(default)]
    pub sha256: String,
    /// The repository the owner says it came from.
    #[serde(default)]
    pub source: Option<String>,
    pub layers: u32,
    pub megabytes: u64,
    /// KV cache of one layer.
    pub kv_kb: u64,
    /// Reference seconds per layer and token.
    pub prompt_s: f64,
    pub token_s: f64,
    pub calibrated: bool,
    /// The model's name in ModelDB, from <file>.model.json; without it Select skips the file.
    pub catalog_id: Option<String>,
    /// Cannot be split: the peer runs it whole or not at all (another engine serves it).
    #[serde(default)]
    pub whole: bool,
    #[serde(default)]
    pub abilities: Option<Abilities>,
    /// The context the model itself was made for. 0: a node that holds only the small
    /// default (an older version, or another engine's model).
    #[serde(default)]
    pub native_context: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Pong {
    pub address: String,
    pub speed: Option<f64>,
    pub memory_mb: u64,
    pub models: Vec<(String, ModelInfo)>,
    pub held: Vec<Held>,
}

/// Compute time one hop spent: later used to learn peer speeds.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Spent {
    pub peer: String,
    pub layers: u32,
    pub micros: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Held {
    pub model: String,
    pub start: u32,
    pub end: u32,
    pub megabytes: u64,
    pub ready: bool,
    pub busy: bool,
    /// Tokens this part can hold (0: the small default).
    #[serde(default)]
    pub context: u32,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Answer {
    /// "stop" (the model finished) or "length" (the word limit).
    pub finish: String,
    pub prompt_tokens: usize,
    pub text: String,
    pub tokens: Vec<i32>,
    pub prompt_ms: f64,
    pub per_token_ms: f64,
    pub spent: Vec<Spent>,
    /// Words guessed ahead, and how many of those guesses were right.
    pub guessed: usize,
    pub guessed_right: usize,
    /// What the model thought before answering, kept apart from the answer.
    #[serde(default)]
    pub reasoning: String,
    /// The tools the model asks to be run, as a JSON list.
    #[serde(default)]
    pub tool_calls: Option<String>,
    /// Tokens written, when the engine counts them (then `tokens` is empty).
    #[serde(default)]
    pub completion_tokens: usize,
}

/// An answer found through Lookup, with what it took.
#[derive(Serialize, Deserialize, Debug)]
pub struct Found {
    pub model: String,
    /// (peer, first layer, end layer)
    pub route: Vec<(String, u32, u32)>,
    pub loaded_now: Vec<(String, u32, u32)>,
    pub failed: Vec<String>,
    pub selection: Option<Selection>,
    pub seconds: f64,
    pub answer: Answer,
}

/// What Select saw and chose.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Selection {
    pub needs: Vec<(String, f64)>,
    /// (file name, final score, capability match, coverage), best first.
    pub ranked: Vec<(String, f64, f64, f64)>,
    pub offered: usize,
    pub seconds: f64,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Reply {
    Done(String),
    Offer(crate::share::Offer),
    Chunk(serde_bytes::ByteBuf),
    Pong(Pong),
    /// From the last part: the next word, or with `verify` the word after each one sent.
    Token { tokens: Vec<i32>, spent: Vec<Spent> },
    Answer(Answer),
    Found(Found),
    /// `peer` is the one that failed, so the asker can route around it.
    Failed { peer: String, reason: String },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Part {
    identity: serde_bytes::ByteBuf,
    ggml_type: u32,
    rank: u32,
    token_axis: i32,
    flags: u32,
    dimensions: Vec<i64>,
    byte_strides: Vec<u64>,
    payload_offset: u64,
    payload_bytes: u64,
}

/// An activation frame as it goes over the wire.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Frame {
    head: (u32, i32, i32, i32, u32, u32, u32, u64),
    identity: serde_bytes::ByteBuf,
    parts: Vec<Part>,
    payload: serde_bytes::ByteBuf,
}

impl From<ActivationFrame> for Frame {
    fn from(f: ActivationFrame) -> Self {
        let d = f.desc;
        let parts = d.parts[..d.part_count as usize].iter().map(|p| Part {
            identity: serde_bytes::ByteBuf::from(p.identity.to_vec()),
            ggml_type: p.ggml_type,
            rank: p.rank,
            token_axis: p.token_axis,
            flags: p.flags,
            dimensions: p.dimensions.to_vec(),
            byte_strides: p.byte_strides.to_vec(),
            payload_offset: p.payload_offset,
            payload_bytes: p.payload_bytes,
        });
        Frame {
            head: (d.version, d.producer_stage_index, d.layer_start, d.layer_end, d.token_count,
                   d.sequence_count, d.part_count, d.payload_bytes),
            identity: serde_bytes::ByteBuf::from(d.frontier_identity.to_vec()),
            parts: parts.collect(),
            payload: serde_bytes::ByteBuf::from(f.payload),
        }
    }
}

impl Frame {
    /// The data comes from another peer, so every size is checked before use.
    pub fn activation(self) -> Result<ActivationFrame> {
        let h = self.head;
        if self.parts.len() > ACTIVATION_MAX_PARTS || h.6 as usize != self.parts.len() {
            bail!("bad number of activation parts");
        }
        if h.7 != self.payload.len() as u64 {
            bail!("activation size does not match its description");
        }
        let mut parts = [ActivationPartDesc::default(); ACTIVATION_MAX_PARTS];
        for (slot, p) in parts.iter_mut().zip(&self.parts) {
            if p.payload_offset.checked_add(p.payload_bytes).is_none_or(|end| end > h.7) {
                bail!("activation part outside the data");
            }
            *slot = ActivationPartDesc {
                identity: <[u8; ACTIVATION_IDENTITY_BYTES]>::try_from(&p.identity[..])?,
                ggml_type: p.ggml_type,
                rank: p.rank,
                token_axis: p.token_axis,
                flags: p.flags,
                dimensions: <[i64; ACTIVATION_MAX_DIMS]>::try_from(&p.dimensions[..])?,
                byte_strides: <[u64; ACTIVATION_MAX_DIMS]>::try_from(&p.byte_strides[..])?,
                payload_offset: p.payload_offset,
                payload_bytes: p.payload_bytes,
            };
        }
        Ok(ActivationFrame {
            desc: ActivationDesc {
                version: h.0, producer_stage_index: h.1, layer_start: h.2, layer_end: h.3,
                token_count: h.4, sequence_count: h.5, part_count: h.6, payload_bytes: h.7,
                frontier_identity: <[u8; ACTIVATION_IDENTITY_BYTES]>::try_from(&self.identity[..])?,
                parts,
            },
            payload: self.payload.into_vec(),
        })
    }
}
