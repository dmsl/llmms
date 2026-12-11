//! What a node does with each request.
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use futures::future::join_all;
use libp2p::PeerId;
use tokio::sync::mpsc;

use crate::{
    lookup::Question,
    engine::{CHUNK, CTX, Job, Part, Store},
    net::{Net, peer_of},
    select::Selector,
    wire::{Answer, Frame, GUESSES, NO_LIMIT, Hop, Message, Pong, Reply, Request, Sampling, Spent},
};

pub struct Node {
    pub net: Net,
    pub store: Arc<Store>,
    /// Present when the node can run Select.
    pub selector: Option<Arc<Selector>>,
    /// Anyone may join (no network key), so what others may do is limited.
    pub open: bool,
    /// Requests each peer has under way here, per kind of request.
    pub busy_with: Mutex<HashMap<(PeerId, u8), u32>>,
    /// Answers being written here, each with who asked and its "stop" flag.
    pub running: Mutex<HashMap<u64, (PeerId, Arc<AtomicBool>)>>,
    /// Answers asked for here, each with the peer writing it and where its words go.
    pub listening: Mutex<HashMap<u64, (PeerId, mpsc::UnboundedSender<(Vec<i32>, String, String)>)>>,
    /// Downloads from other devices under way, by checksum.
    pub fetching: Mutex<HashMap<String, Arc<crate::share::Fetching>>>,
    /// What Hugging Face said about (repository, checksum): the ModelDB name, and until when
    /// that answer is believed.
    pub confirmed: Mutex<HashMap<(String, String), (Option<String>, Instant)>>,
    /// Bytes per second given to others copying files (0: no limit), and when the next piece
    /// may start.
    pub upload: std::sync::atomic::AtomicU64,
    pub upload_next: Mutex<Instant>,
    /// Keys given to us as the last device of a route, to hide the words we pick.
    pub secrets: Mutex<HashMap<u64, ([u8; 32], Instant)>>,
    /// Another engine on this machine, whose models are offered whole.
    pub other: Option<Arc<crate::other::Other>>,
    /// Believe others' names for models that nothing can check (the owner's choice).
    pub trust_names: bool,
    /// The nodes this one joined through: the only strangers whose tool calls are taken.
    pub seeds: HashSet<PeerId>,
    /// Take tool calls from any peer (--peer-tools).
    pub peer_tools: bool,
}

/// One computation passed along a route.
#[derive(Clone, Copy)]
pub struct Kind {
    pub session: u64,
    /// Tokens of the request already computed.
    pub past: usize,
    pub step: bool,
    pub verify: bool,
    pub sampling: Option<Sampling>,
}

/// What an answer is asked to be.
pub struct Wanted {
    pub session: u64,
    pub max_tokens: usize,
    pub tools: Option<String>,
    pub think: Option<bool>,
    /// Tokens every part of the route holds (0: the small default).
    pub context: u32,
    pub sampling: Option<Sampling>,
    pub guess: usize,
    pub done: Vec<i32>,
    pub from: String,
}

/// The words that followed the same last two or three words earlier in the text.
fn guesses(history: &[i32], most: usize) -> Vec<i32> {
    for n in [3, 2] {
        if history.len() <= n {
            continue;
        }
        let end = &history[history.len() - n..];
        if let Some(i) = (0..history.len() - n).rev().find(|&i| &history[i..i + n] == end) {
            return history[i + n..].iter().take(most).copied().collect();
        }
    }
    Vec::new()
}

/// Text that can be shown: not ending in the middle of a character.
/// Hide (or reveal) words the last device picked, on their way back through the others.
/// Each position of an answer gets its own bytes from the key.
fn mask(tokens: &mut [i32], key: &[u8; 32], past: usize) {
    for (i, token) in tokens.iter_mut().enumerate() {
        let mut digest = Sha256::new();
        digest.update(key);
        digest.update((past as u64).to_le_bytes());
        digest.update((i as u64).to_le_bytes());
        let bytes = digest.finalize();
        *token ^= i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
}

/// For the tests only: report what this device gets to see of others' words.
fn seen() -> bool {
    std::env::var_os("LLMMS_TEST_SEEN").is_some()
}

async fn shown(tokenizer: &Part, tokens: &[i32]) -> Option<String> {
    tokenizer.text(tokens.to_vec()).await.ok().filter(|t| !t.ends_with('\u{fffd}'))
}

/// An answer read from the written words.
#[derive(Default)]
struct Said {
    content: String,
    reasoning: String,
    calls: Vec<serde_json::Value>,
}

async fn said(tokenizer: &Part, tokens: &[i32], metadata: &Arc<String>, partial: bool) -> Option<Said> {
    if tokens.is_empty() {
        return Some(Said::default());
    }
    tokenizer.text(tokens.to_vec()).await.ok().filter(|t| !partial || !t.ends_with('\u{fffd}'))?;
    let read = tokenizer.parse(tokens.to_vec(), metadata.clone(), partial).await.ok()?;
    let read: serde_json::Value = serde_json::from_str(&read).ok()?;
    let text = |name: &str| read[name].as_str().unwrap_or_default().to_string();
    Some(Said { content: text("content"), reasoning: text("reasoning_content"),
                calls: read["tool_calls"].as_array().cloned().unwrap_or_default() })
}

/// The bytes of a "data:image/...;base64," address.
fn picture(address: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let (head, data) = address.split_once(',').context("not a data address")?;
    if !head.ends_with(";base64") {
        bail!("a picture must be sent as base64");
    }
    base64::engine::general_purpose::STANDARD.decode(data.trim()).context("a picture that is not base64")
}

/// Where picture tokens sit, and (with a picture's last piece) where the next one goes.
type Place = (Vec<i32>, Option<u64>);

/// What a prompt is made of, ready to be computed.
struct Ready {
    media: Option<(String, Vec<Vec<u8>>)>,
    tokens: Vec<i32>,
    /// To read reasoning and tool calls from the answer.
    metadata: Option<Arc<String>>,
}

/// Gives a peer's slot back when its request is done.
struct Turn(Arc<Node>, (PeerId, u8));

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(count) = self.0.busy_with.lock().expect("busy").get_mut(&self.1) {
            *count = count.saturating_sub(1);
        }
    }
}

/// A failure that names the peer it happened on.
#[derive(Debug)]
pub struct Blame(pub String, pub String);

impl std::fmt::Display for Blame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "peer {}: {}", self.0, self.1)
    }
}
impl std::error::Error for Blame {}

impl Node {
    fn mine(&self, hop: &Hop) -> bool {
        peer_of(&hop.address).is_ok_and(|(_, peer)| peer == self.net.me)
    }

    /// Run one step along `route`, which starts at this node. Consecutive parts held here
    /// are chained in memory; the rest of the route is passed on with the activations.
    async fn pass(&self, kind: Kind, model: &str, tokens: Vec<i32>, mut frame: Option<Frame>, place: Place,
                  route: &[Hop]) -> Result<(Vec<i32>, Vec<Spent>)> {
        let me = self.net.me.to_string();
        let mut spent = Vec::new();
        let mut at = 0;
        while at < route.len() && self.mine(&route[at]) {
            let hop = &route[at];
            let part = self.store.part(model, hop.start, hop.end)?;
            let input = frame.take().map(Frame::activation).transpose()?;
            if input.is_none() && hop.start > 0 {
                bail!("layers {}..{} need the previous layers' output", hop.start, hop.end);
            }
            let out = part.run(Job { session: kind.session, past: kind.past, tokens: tokens.clone(), input,
                                     step: kind.step, verify: kind.verify, sampling: kind.sampling,
                                     positions: place.0.clone(), then: place.1, media: None }).await?;
            spent.push(Spent { peer: me.clone(), layers: hop.end - hop.start, micros: out.micros });
            at += 1;
            if at == route.len() {
                return Ok((out.tokens, spent));
            }
            frame = out.frame.map(Frame::from);
        }
        if at == 0 {
            bail!("the route does not start here");
        }
        let (tokens, more) = self.onward(kind, model, tokens, frame, place, &route[at..]).await?;
        spent.extend(more);
        Ok((tokens, spent))
    }

    /// Hand the work to the peer holding the next layers.
    async fn onward(&self, kind: Kind, model: &str, tokens: Vec<i32>, frame: Option<Frame>, place: Place,
                    route: &[Hop]) -> Result<(Vec<i32>, Vec<Spent>)> {
        let next = route.first().context("no layers left")?;
        // The devices further on compute on numbers, not on the words: they are sent blanks.
        // Two options need the words there (checking guesses, and a repeat penalty).
        let needed = kind.verify || kind.sampling.is_some_and(|s| s.repeat_penalty != 1.0);
        let tokens = if needed { tokens } else { vec![0; tokens.len()] };
        if seen() {
            eprintln!("SEEN sends {} words, {} not blank", tokens.len(), tokens.iter().filter(|t| **t != 0).count());
        }
        let request = Request::Run { session: kind.session, past: kind.past, model: model.into(), tokens, step: kind.step,
                                     frame, route: route.to_vec(), verify: kind.verify, sampling: kind.sampling, positions: place.0, then: place.1 };
        let theirs = peer_of(&next.address)?.1.to_string();
        match self.net.send(&next.address, request).await {
            Ok(Reply::Token { tokens, spent }) => Ok((tokens, spent)),
            Ok(Reply::Failed { peer, reason }) => Err(Blame(peer, reason).into()),
            Ok(_) => Err(Blame(theirs, "unexpected reply".into()).into()),
            Err(error) => Err(Blame(theirs, format!("unreachable: {error}")).into()),
        }
    }

    /// Free the session in this peer's parts of the route.
    fn end_here(&self, session: u64, model: &str, route: &[Hop]) {
        for hop in route.iter().filter(|h| self.mine(h)) {
            if let Ok(part) = self.store.part(model, hop.start, hop.end) {
                part.end(session);
            }
        }
    }

    /// Tell every peer of the route directly: a dead one must not keep the news from the
    /// others. Peers that cannot be told free the session themselves after a while.
    pub async fn end_all(self: &Arc<Self>, session: u64, model: &str, route: &[Hop]) {
        let mut peers: Vec<_> = route.iter().filter_map(|h| peer_of(&h.address).ok().map(|(_, id)| (id, &h.address))).collect();
        peers.sort();
        peers.dedup_by_key(|p| p.0);
        join_all(peers.into_iter().map(|(id, address)| {
            let request = Request::End { session, model: model.into(), route: route.to_vec() };
            async move { self.call(id, Some(address), request).await }
        }))
        .await;
    }

    /// A route must cover all layers once, in order.
    fn check(&self, model: &str, route: &[Hop]) -> Result<()> {
        let layers = match self.other.as_ref().is_some_and(|o| o.has(model)) {
            true => 1,
            false => self.store.file(model).with_context(|| format!("no file for {model}"))?.info.layers,
        };
        let mut at = 0;
        for hop in route {
            if hop.start != at || hop.end <= hop.start {
                bail!("the route has a gap or overlap at layer {at}");
            }
            at = hop.end;
        }
        if at != layers {
            bail!("the route stops at layer {at} of {layers}");
        }
        Ok(())
    }

    async fn generate(self: &Arc<Self>, model: &str, messages: Vec<Message>, mut wanted: Wanted, route: &[Hop])
                      -> Result<Reply> {
        self.check(model, route)?;
        let first = route.first().context("empty route")?;
        if !self.mine(first) {
            bail!("send the question to the first peer of the route");
        }
        if let Some(other) = self.other.clone().filter(|o| o.has(model)) {
            return self.generate_elsewhere(other, model, messages, wanted).await;
        }
        // The first part of the route makes the prompt and reads the answer, whether it
        // holds the whole model or only its first layers.
        let tokenizer: Part = self.store.part(model, first.start, first.end)?;
        let abilities = self.store.file(model).and_then(|f| f.info.abilities).unwrap_or_default();
        let pictures: Vec<String> = messages.iter().flat_map(|m| m.images.iter().cloned()).collect();
        let tooling = wanted.tools.is_some() || messages.iter().any(|m| m.tool_calls.is_some() || m.role == "tool");
        if tooling && !abilities.tools {
            bail!("{model} cannot take tools");
        }
        if !pictures.is_empty() && !abilities.vision {
            bail!("{model} cannot take pictures here: there is no .mmproj file next to it");
        }
        wanted.context = wanted.context.max(CTX).min(tokenizer.context());
        let ready = if tooling || !pictures.is_empty() || wanted.think.is_some() || abilities.thinking {
            let made = tokenizer.chat(messages, wanted.tools.clone(), wanted.think).await?;
            let files = pictures.iter().map(|p| picture(p)).collect::<Result<Vec<_>>>()?;
            Ready { media: made.media.map(|text| (text, files)), tokens: made.tokens,
                    metadata: Some(Arc::new(made.metadata)) }
        } else {
            Ready { media: None, tokens: tokenizer.prompt(messages).await?, metadata: None }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let session = wanted.session;
        let asker_id: PeerId = wanted.from.parse().unwrap_or(self.net.me);
        self.running.lock().expect("running").insert(session, (asker_id, stop.clone()));
        // Words are sent from their own task, so writing never waits for the asker.
        let (words, mut queue) = mpsc::unbounded_channel::<(Vec<i32>, String, String)>();
        let asker: Option<PeerId> = wanted.from.parse().ok();
        let node = self.clone();
        let sender = tokio::spawn(async move {
            while let Some((mut tokens, mut text, mut reasoning)) = queue.recv().await {
                while let Ok((more, rest, thought)) = queue.try_recv() {
                    tokens.extend(more);
                    text.push_str(&rest);
                    reasoning.push_str(&thought);
                }
                if let Some(asker) = asker {
                    let _ = node.call(asker, None, Request::Piece { session, tokens, text, reasoning }).await;
                }
            }
        });
        let result = self.words(model, ready, &wanted, route, &tokenizer, &stop, words).await;
        let _ = sender.await; // every word arrives before the finished answer
        self.running.lock().expect("running").remove(&session);
        self.end_all(session, model, route).await;
        result
    }

    /// The whole answer from the other engine, its pieces passed on to the asker.
    async fn generate_elsewhere(self: &Arc<Self>, other: Arc<crate::other::Other>, model: &str, messages: Vec<Message>,
                                wanted: Wanted) -> Result<Reply> {
        let stop = Arc::new(AtomicBool::new(false));
        let session = wanted.session;
        let asker: Option<PeerId> = wanted.from.parse().ok();
        self.running.lock().expect("running").insert(session, (asker.unwrap_or(self.net.me), stop.clone()));
        let (words, mut queue) = mpsc::unbounded_channel::<(String, String)>();
        let node = self.clone();
        let sender = tokio::spawn(async move {
            while let Some((mut text, mut reasoning)) = queue.recv().await {
                while let Ok((more, thought)) = queue.try_recv() {
                    text.push_str(&more);
                    reasoning.push_str(&thought);
                }
                if let Some(asker) = asker {
                    let _ = node.call(asker, None, Request::Piece { session, tokens: Vec::new(), text, reasoning }).await;
                }
            }
        });
        let started = Instant::now();
        let (name, stopped) = (model.to_string(), stop.clone());
        let written = tokio::task::spawn_blocking(move || {
            let ask = crate::other::Ask { messages: &messages, tools: wanted.tools.as_deref(), think: wanted.think,
                                          max_tokens: wanted.max_tokens, sampling: wanted.sampling };
            other.chat(&name, &ask, &stopped, &mut |piece, thought| {
                let _ = words.send((piece.to_string(), thought.to_string()));
            })
        })
        .await;
        let _ = sender.await;
        self.running.lock().expect("running").remove(&session);
        let written = written??;
        Ok(Reply::Answer(Answer { finish: written.finish, prompt_tokens: written.prompt_tokens, text: written.text, tokens: Vec::new(),
                                  reasoning: written.reasoning, tool_calls: written.tool_calls,
                                  completion_tokens: written.completion_tokens,
                                  prompt_ms: started.elapsed().as_secs_f64() * 1000.0, per_token_ms: 0.0,
                                  spent: Vec::new(), guessed: 0, guessed_right: 0 }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn words(self: &Arc<Self>, model: &str, ready: Ready, wanted: &Wanted, route: &[Hop], tokenizer: &Part,
                   stop: &AtomicBool, send: mpsc::UnboundedSender<(Vec<i32>, String, String)>) -> Result<Reply> {
        let Ready { media, tokens: prompt, metadata } = ready;
        let stopped = || if stop.load(Ordering::Relaxed) { Err(anyhow::anyhow!("cancelled")) } else { Ok(()) };
        // Words written earlier are read like the prompt.
        let mut history = prompt.clone();
        history.extend(&wanted.done);
        let mut tokens = wanted.done.clone();
        let (mut sent, mut sent_text) = (tokens.len(), 0);
        let mut told = Said::default();
        match &metadata {
            Some(metadata) => told = said(tokenizer, &tokens, metadata, true).await.unwrap_or_default(),
            None => sent_text = shown(tokenizer, &tokens).await.unwrap_or_default().len(),
        }
        // Positions in a picture are not one per token, so nothing is guessed (and taken
        // back) after one.
        let guess = if wanted.sampling.is_some() || media.is_some() { 0 } else { wanted.guess.min(GUESSES) };
        let mut kind = Kind { session: wanted.session, past: 0, step: false, verify: false, sampling: wanted.sampling };

        let (head, last) = history.split_at(history.len().checked_sub(1).context("empty prompt")?);
        // With devices between us and the last one, it hides each word it picks.
        let end = route.last().context("empty route")?;
        let (_, end_peer) = peer_of(&end.address)?;
        let between = route.iter().filter_map(|h| peer_of(&h.address).ok()).any(|(_, p)| p != self.net.me && p != end_peer);
        let key: Option<[u8; 32]> = between.then(rand::random);
        if let Some(key) = key {
            let request = Request::Secret { session: wanted.session, key };
            match self.call(end_peer, Some(&end.address), request).await {
                Ok(Reply::Done(_)) => {}
                _ => return Err(Blame(end_peer.to_string(), "could not be given the key".into()).into()),
            }
        }
        let reveal = |mut tokens: Vec<i32>, past: usize| {
            if let Some(key) = &key {
                mask(&mut tokens, key, past);
            }
            tokens
        };
        let started = Instant::now();
        let mut token = None;
        // Pictures are read by the first part; what it computes goes on piece by piece.
        let mut seen_in_pictures = 0;
        if let Some((text, files)) = media {
            let out = tokenizer.run(Job { session: wanted.session, past: 0, tokens: Vec::new(), input: None,
                                          step: false, verify: false, sampling: None, positions: Vec::new(),
                                          then: None, media: Some((text, files)) }).await?;
            seen_in_pictures = out.count;
            let rest = &route[1..];
            if rest.is_empty() {
                kind.past = out.count;
            }
            let last_piece = out.pieces.len().saturating_sub(1);
            for (i, piece) in out.pieces.into_iter().enumerate() {
                stopped()?;
                let (blank, frame) = (vec![0; piece.tokens], Some(Frame::from(piece.frame)));
                let place = (piece.positions, out.position.filter(|_| i == last_piece));
                if self.mine(&rest[0]) {
                    self.pass(kind, model, blank, frame, place, rest).await?;
                } else {
                    self.onward(kind, model, blank, frame, place, rest).await?;
                }
                kind.past += piece.tokens;
            }
        }
        let prompt_tokens = seen_in_pictures + prompt.len();
        // No limit: as much as the context holds.
        let context = wanted.context as usize;
        let max_tokens = match wanted.max_tokens {
            NO_LIMIT => context.saturating_sub(prompt_tokens).max(1),
            n => n,
        };
        if prompt_tokens.saturating_add(max_tokens.max(wanted.done.len())) > context {
            bail!("too long: {prompt_tokens} prompt tokens plus {max_tokens} exceed {context}");
        }
        if tokens.len() < max_tokens {
            for chunk in head.chunks(CHUNK) {
                stopped()?;
                self.pass(kind, model, chunk.to_vec(), None, Place::default(), route).await?;
                kind.past += chunk.len();
            }
            kind.step = true;
            token = reveal(self.pass(kind, model, last.to_vec(), None, Place::default(), route).await?.0, kind.past).first().copied();
            kind.past += 1;
        }
        let prompt_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = Instant::now();
        let mut total: Vec<Spent> = Vec::new();
        let mut right: Vec<i32> = Vec::new(); // guesses already confirmed, still to be taken
        let (mut guessed, mut guessed_right) = (0, 0);
        let mut finish = "length";
        let mut right_at = 0;
        while tokens.len() < max_tokens {
            stopped()?;
            let confirmed = right.get(right_at).copied();
            let next = match confirmed {
                Some(t) => { right_at += 1; t }
                None => token.context("the last peer returned no token")?,
            };
            if tokenizer.is_end(next).await? {
                finish = "stop";
                break;
            }
            tokens.push(next);
            history.push(next);
            if let Some(metadata) = &metadata {
                if let Some(now) = said(tokenizer, &tokens, metadata, true).await {
                    let new = |now: &str, before: &str| now.strip_prefix(before).unwrap_or_default().to_string();
                    let (text, thought) = (new(&now.content, &told.content), new(&now.reasoning, &told.reasoning));
                    let _ = send.send((tokens[sent..].to_vec(), text.clone(), thought.clone()));
                    sent = tokens.len();
                    told.content.push_str(&text);
                    told.reasoning.push_str(&thought);
                }
            } else if let Some(text) = shown(tokenizer, &tokens).await
                && let Some(new) = text.get(sent_text..)
            {
                let _ = send.send((tokens[sent..].to_vec(), new.to_string(), String::new()));
                (sent, sent_text) = (tokens.len(), text.len());
            }
            if tokens.len() == max_tokens {
                break;
            }
            if confirmed.is_some() {
                // After the last confirmed guess comes `token`, not yet computed on.
                if right_at == right.len() {
                    right.clear();
                    right_at = 0;
                }
                continue;
            }
            // Nothing confirmed waiting: compute on `next`, with guesses after it if any.
            let more = guesses(&history, guess.min(max_tokens - tokens.len() - 1));
            let spent;
            if more.is_empty() {
                kind.verify = false;
                let (found, work) = self.pass(kind, model, vec![next], None, Place::default(), route).await?;
                let found = reveal(found, kind.past);
                kind.past += 1;
                token = found.first().copied();
                spent = work;
            } else {
                kind.verify = true;
                let mut window = vec![next];
                window.extend(&more);
                let (found, work) = self.pass(kind, model, window, None, Place::default(), route).await?;
                let found = reveal(found, kind.past);
                // The engine stops after the first wrong guess: its last word is the next one.
                if found.is_empty() || found.len() > more.len() + 1 {
                    bail!("the last peer returned {} words for {} sent", found.len(), more.len() + 1);
                }
                let correct = more.iter().zip(&found).take_while(|(a, b)| a == b).count().min(found.len() - 1);
                guessed += more.len();
                guessed_right += correct;
                kind.past += 1 + correct;
                right = more[..correct].to_vec();
                right_at = 0;
                token = Some(found[correct]);
                spent = work;
            }
            if total.is_empty() {
                total = spent;
            } else {
                total.iter_mut().zip(spent).for_each(|(sum, one)| sum.micros += one.micros);
            }
        }
        let written = (tokens.len() - wanted.done.len()).max(1);
        let per_token_ms = started.elapsed().as_secs_f64() * 1000.0 / written as f64;
        let text;
        let (mut reasoning, mut calls) = (String::new(), Vec::new());
        match &metadata {
            Some(metadata) => {
                // A cut-off answer can only be read as an unfinished one.
                let whole = if finish == "stop" { said(tokenizer, &tokens, metadata, false).await } else { None };
                match match whole { Some(read) => Some(read), None => said(tokenizer, &tokens, metadata, true).await } {
                    Some(read) => {
                        (text, reasoning) = (read.content, read.reasoning);
                        if finish == "stop" {
                            calls = read.calls;
                        }
                    }
                    None => text = tokenizer.text(tokens.clone()).await?,
                }
            }
            None => text = tokenizer.text(tokens.clone()).await?,
        }
        let tool_calls = (!calls.is_empty()).then(|| {
            finish = "tool_calls";
            for (i, call) in calls.iter_mut().enumerate() {
                if call["id"].as_str().is_none_or(str::is_empty) {
                    call["id"] = format!("call_{:08x}_{i}", wanted.session as u32).into();
                }
            }
            serde_json::Value::from(calls).to_string()
        });
        Ok(Reply::Answer(Answer { finish: finish.into(), prompt_tokens, text, tokens, prompt_ms,
                                  per_token_ms, spent: total, guessed, guessed_right,
                                  reasoning, tool_calls, completion_tokens: 0 }))
    }

    /// What this node has, as told to its owner.
    pub fn pong(&self) -> Pong {
        self.pong_for(self.net.me)
    }

    /// Others are told only about shared models.
    fn pong_for(&self, from: PeerId) -> Pong {
        let hidden: std::collections::HashSet<String> = self.store.files().into_iter()
            .filter(|(_, f)| !f.shared && from != self.net.me)
            .map(|(n, _)| n)
            .collect();
        let mut models: Vec<_> = self.store.files().into_iter()
            .filter(|(n, _)| !hidden.contains(n))
            .map(|(n, m)| (n, m.info))
            .collect();
        models.sort_by(|a, b| a.0.cmp(&b.0));
        let mut held: Vec<_> = self.store.held().into_iter().filter(|h| !hidden.contains(&h.model)).collect();
        for (name, info, ready) in self.other.iter().flat_map(|o| {
            let offered = o.offered(&self.net.me.to_string()).into_iter();
            offered.filter(|(n, ..)| from == self.net.me || o.shared(n))
        }) {
            if ready {
                held.push(crate::wire::Held { model: name.clone(), start: 0, end: 1, megabytes: 0, ready: true, busy: false, context: 0 });
            }
            models.push((name, info));
        }
        Pong {
            address: self.net.address.read().expect("address").clone(),
            speed: *self.store.speed.lock().expect("speed"),
            memory_mb: self.store.memory_mb,
            models,
            held,
        }
    }

    /// A request to any peer, this one included.
    pub async fn call(self: &Arc<Self>, peer: PeerId, address: Option<&str>, request: Request) -> Result<Reply> {
        if peer == self.net.me {
            Ok(self.handle(self.net.me, request).await)
        } else {
            self.net.call(peer, address, request).await
        }
    }

    /// In an open network strangers may only ask this node to hold and run layers.
    fn allow(self: &Arc<Self>, from: PeerId, request: &Request) -> Result<Option<Turn>> {
        // A model that is not shared is loaded and asked only by its owner. (Run stays
        // allowed: it is how the owner's own route reaches a part held here.)
        if from != self.net.me
            && let Request::Load { model, .. } | Request::Generate { model, .. } = request
            && (self.store.file(model).is_some_and(|f| !f.shared)
                || self.other.as_ref().is_some_and(|o| o.has(model) && !o.shared(model)))
        {
            bail!("no file for {model}");
        }
        if !self.open || from == self.net.me {
            return Ok(None);
        }
        let (kind, most) = match request {
            Request::Unload { .. } => bail!("only the owner of a node unloads its models"),
            Request::Ask { .. } => bail!("a node asks questions only for its owner"),
            Request::Load { .. } => (1, 4),
            Request::Chunk { .. } => (4, 4),
            Request::Offer { .. } => (5, 4),
            Request::Generate { .. } => (2, 4),
            Request::Run { .. } => (3, 64),
            Request::Reach { .. } => (6, 8),
            _ => return Ok(None),
        };
        let mut busy = self.busy_with.lock().expect("busy");
        let count = busy.entry((from, kind)).or_default();
        if *count >= most {
            bail!("too many requests at once from one peer");
        }
        *count += 1;
        Ok(Some(Turn(self.clone(), (from, kind))))
    }

    pub fn handle<'a>(self: &'a Arc<Self>, from: PeerId, request: Request)
                      -> Pin<Box<dyn Future<Output = Reply> + Send + 'a>> {
        Box::pin(async move {
            let result: Result<Reply> = async {
                let _turn = self.allow(from, &request)?;
                Ok(match request {
                    Request::Load { model, start, end, keep, context } => {
                        // The other engine loads its models itself, at the first question.
                        if self.other.as_ref().is_some_and(|o| o.has(&model)) {
                            return Ok(Reply::Done("loaded by its own engine".into()));
                        }
                        Reply::Done(self.store.load(&model, start, end, &keep, context).await?)
                    }
                    Request::Unload { model, start, end } => Reply::Done(self.store.unload(&model, start, end)?),
                    Request::Ping => Reply::Pong(self.pong_for(from)),
                    Request::Reach { address } => {
                        let (_, peer) = peer_of(&address)?;
                        // For tests only: peers this node pretends it cannot reach.
                        let cut = std::env::var("LLMMS_TEST_CANNOT_REACH").is_ok_and(|v| v.contains(&peer.to_string()));
                        if cut || !matches!(self.net.send(&address, Request::Ping).await, Ok(Reply::Pong(_))) {
                            bail!("cannot reach {peer}");
                        }
                        Reply::Done("reachable".into())
                    }
                    Request::Offer { sha256 } => Reply::Offer(self.offer(from, &sha256)?),
                    Request::Chunk { sha256, index } => Reply::Chunk(self.piece(from, &sha256, index).await?.into()),
                    Request::Ask { models, messages, max_tokens, size_preference, sampling, guess, tools, think } => {
                        let (_keep, never) = tokio::sync::watch::channel(false);
                        let question = Question { models, messages, max_tokens, size_preference, sampling, guess, tools, think };
                        Reply::Found(self.ask(&question, never, None).await?)
                    }
                    Request::Generate { session, model, messages, max_tokens, route, sampling, guess, done, from: wants, tools, think, context } => {
                        // The words go to whoever asked, never to a third party it names.
                        let back = if wants.is_empty() { String::new() } else { from.to_string() };
                        let wanted = Wanted { session, max_tokens, sampling, guess, done, from: back, tools, think, context };
                        self.generate(&model, messages, wanted, &route).await?
                    }
                    Request::Piece { session, tokens, text, reasoning } => {
                        if let Some((writer, to)) = self.listening.lock().expect("listening").get(&session)
                            && *writer == from
                        {
                            let _ = to.send((tokens, text, reasoning));
                        }
                        Reply::Done("received".into())
                    }
                    Request::Run { session, past, model, tokens, step, frame, route, verify, sampling, positions, then } => {
                        let kind = Kind { session, past, step, verify, sampling };
                        // Our layers are the last ones: hide what we picked from those it passes.
                        let ours = route.iter().all(|h| self.mine(h));
                        let (mut picked, spent) = self.pass(kind, &model, tokens, frame, (positions, then), &route).await?;
                        if ours && let Some((key, _)) = self.secrets.lock().expect("secrets").get(&session) {
                            mask(&mut picked, key, past);
                        } else if seen() && !ours {
                            eprintln!("SEEN passes back {picked:?}");
                        }
                        Reply::Token { tokens: picked, spent }
                    }
                    Request::Cancel { session } => {
                        if let Some((asker, stop)) = self.running.lock().expect("running").get(&session)
                            && (!self.open || *asker == from || from == self.net.me)
                        {
                            stop.store(true, Ordering::Relaxed);
                        }
                        Reply::Done("cancelled".into())
                    }
                    Request::Secret { session, key } => {
                        let mut secrets = self.secrets.lock().expect("secrets");
                        secrets.retain(|_, (_, since)| since.elapsed().as_secs() < 3600);
                        if secrets.contains_key(&session) || secrets.len() >= 4096 {
                            bail!("a key for this answer cannot be taken");
                        }
                        secrets.insert(session, (key, Instant::now()));
                        Reply::Done("kept".into())
                    }
                    Request::End { session, model, route } => {
                        self.secrets.lock().expect("secrets").remove(&session);
                        self.end_here(session, &model, &route);
                        Reply::Done("ended".into())
                    }
                })
            }
            .await;
            result.unwrap_or_else(|error| match error.downcast::<Blame>() {
                Ok(Blame(peer, reason)) => Reply::Failed { peer, reason },
                Err(error) => Reply::Failed { peer: self.net.me.to_string(), reason: format!("{error:#}") },
            })
        })
    }
}
