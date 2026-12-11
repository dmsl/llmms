//! A small OpenAI-style HTTP API on this machine only, for programs that want to ask.
//! No authentication: it is bound to the loopback address and checks the Host header.
use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::{SystemTime, UNIX_EPOCH}};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request as HttpRequest, State, rejection::JsonRejection},
    http::{StatusCode, header, HeaderValue, Method},
    middleware::{self, Next},
    response::{IntoResponse, Response, sse::{Event, KeepAlive, Sse}},
    routing::{get, post},
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::{mpsc, watch}, task::JoinHandle};

use crate::{
    select::SIZE_PREFERENCE,
    lookup::{Event as Told, Question},
    serve::Node,
    wire::{Found, Message, NO_LIMIT, Sampling, Selection},
};

#[derive(Deserialize)]
struct Chat {
    /// A file name, several separated by commas, or "auto" (the default) for Select.
    model: Option<String>,
    messages: Vec<Given>,
    max_tokens: Option<usize>,
    size_preference: Option<f64>,
    stream: Option<bool>,
    /// 0 (the default) always takes the most likely word.
    temperature: Option<f32>,
    top_p: Option<f32>,
    top_k: Option<i32>,
    repeat_penalty: Option<f32>,
    seed: Option<u32>,
    /// Words to guess ahead; only without sampling.
    guess: Option<usize>,
    tools: Option<Vec<Value>>,
    /// Thinking on or off. "reasoning_effort": "none" means off too.
    think: Option<bool>,
    reasoning_effort: Option<String>,
}

/// A message as programs send it: its text as one string, or as a list of parts.
#[derive(Deserialize)]
struct Given {
    role: String,
    #[serde(default)]
    content: Value,
    tool_calls: Option<Value>,
    tool_call_id: Option<String>,
    name: Option<String>,
}

fn message_of(given: Given) -> Result<Message, &'static str> {
    let tool_calls = given.tool_calls.filter(|c| c.as_array().is_some_and(|c| !c.is_empty())).map(|c| c.to_string());
    let (mut texts, mut images) = (Vec::new(), Vec::new());
    match given.content {
        Value::String(text) => texts.push(text),
        Value::Array(parts) => for p in parts {
            match p["type"].as_str() {
                Some("text") => texts.push(p["text"].as_str().ok_or("a text part without text")?.to_string()),
                // Only the picture itself: an engine must not be sent to fetch an address.
                Some("image_url") => match p["image_url"]["url"].as_str().filter(|u| u.starts_with("data:image/")) {
                    Some(url) => images.push(url.to_string()),
                    None => return Err("a picture must be a data:image/ address"),
                },
                _ => return Err("this node takes text and pictures only: audio and files are not supported"),
            }
        },
        Value::Null if tool_calls.is_some() => {}
        _ => return Err("a message without text"),
    }
    Ok(Message { role: given.role, content: texts.join("\n"), images, tool_calls,
                 tool_call_id: given.tool_call_id, name: given.name })
}

fn problem(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": {"message": message.into()}}))).into_response()
}

/// Cancels the work when the client goes away before the answer is ready.
struct CancelOnDrop(watch::Sender<bool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

fn status_of(text: &str) -> StatusCode {
    let client = ["too long", "no messages", "unknown role", "no user message", "bad sampling", "cannot take", "can take this"].iter().any(|m| text.contains(m));
    if client { StatusCode::BAD_REQUEST } else { StatusCode::BAD_GATEWAY }
}

async fn chat(State(node): State<Arc<Node>>, body: Result<Json<Chat>, JsonRejection>) -> Response {
    let Json(chat) = match body {
        Ok(body) => body,
        Err(rejection) => return problem(StatusCode::BAD_REQUEST, rejection.body_text()),
    };
    let temperature = chat.temperature.unwrap_or(0.0);
    let sampling = (temperature != 0.0).then(|| Sampling {
        temperature, top_p: chat.top_p.unwrap_or(0.95), top_k: chat.top_k.unwrap_or(40),
        repeat_penalty: chat.repeat_penalty.unwrap_or(1.0), seed: chat.seed.unwrap_or_else(rand::random),
    });
    let messages = match chat.messages.into_iter().map(message_of).collect::<Result<Vec<_>, _>>() {
        Ok(messages) => messages,
        Err(reason) => return problem(StatusCode::BAD_REQUEST, reason),
    };
    let question = Question {
        models: chat.model.as_deref().unwrap_or("auto").split(',')
            .filter(|m| !m.is_empty() && *m != "auto").map(String::from).collect(),
        messages,
        max_tokens: chat.max_tokens.unwrap_or(NO_LIMIT),
        tools: chat.tools.filter(|t| !t.is_empty()).map(|t| Value::from(t).to_string()),
        think: chat.think.or_else(|| chat.reasoning_effort.map(|e| e != "none")),
        size_preference: chat.size_preference.unwrap_or(SIZE_PREFERENCE),
        sampling,
        guess: chat.guess.unwrap_or(0),
    };
    let (cancel, cancelled) = watch::channel(false);
    let guard = CancelOnDrop(cancel);
    let (words, arriving) = mpsc::unbounded_channel();
    let stream = chat.stream == Some(true);
    // A separate task: if this handler is dropped, the task still ends the request cleanly.
    let to = stream.then_some(words);
    let work = tokio::spawn(async move { node.ask(&question, cancelled, to).await });
    if stream {
        return events(arriving, work, guard).await;
    }
    match work.await {
        Ok(Ok(found)) => Json(completion(found)).into_response(),
        Ok(Err(error)) => {
            let text = format!("{error:#}");
            problem(status_of(&text), text)
        }
        Err(error) => problem(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

type Work = JoinHandle<anyhow::Result<Found>>;

fn chunk(id: &str, model: &str, delta: Value, finish: Value) -> Value {
    json!({"id": id, "object": "chat.completion.chunk", "model": model,
           "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

/// The answer as server-sent events. A failure before the first word is an ordinary error.
async fn events(mut arriving: mpsc::UnboundedReceiver<Told>, work: Work, guard: CancelOnDrop) -> Response {
    let id = format!("chatcmpl-{:016x}", rand::random::<u64>());
    let first = arriving.recv().await;
    // No word at all: the work is over.
    let (first, work) = match first {
        Some(first) => (Some(first), work),
        None => match work.await {
            Ok(Err(error)) => {
                let text = format!("{error:#}");
                return problem(status_of(&text), text);
            }
            other => (None, tokio::spawn(async move { other? })),
        },
    };
    // The guard lives as long as the stream: a client that leaves cancels the work.
    let state = (first, arriving, Some(work), guard, id, false);
    let stream = futures::stream::unfold(state, |(first, mut arriving, work, guard, id, done)| async move {
        if done {
            return None;
        }
        let next = match first {
            Some(first) => Some(first),
            None => arriving.recv().await,
        };
        if let Some(told) = next {
            let data = match told {
                Told::Selected(selection) => {
                    let mut data = chunk(&id, "", json!({}), Value::Null);
                    data["llmms"] = json!({"selection": selected(&selection)});
                    data
                }
                Told::Words { model, text, reasoning } => {
                    let mut delta = json!({});
                    if !text.is_empty() {
                        delta["content"] = text.into();
                    }
                    if !reasoning.is_empty() {
                        delta["reasoning"] = reasoning.into();
                    }
                    chunk(&id, &model, delta, Value::Null)
                }
            };
            return Some((vec![data.to_string()], (None, arriving, work, guard, id, false)));
        }
        let data = match work?.await {
            Ok(Ok(found)) => {
                let mut full = completion(found);
                let model = full["model"].as_str().unwrap_or("").to_string();
                let finish = full["choices"][0]["finish_reason"].take();
                let mut data = Vec::new();
                // The tool calls come whole, in one piece before the end.
                if let Some(calls) = full["choices"][0]["message"]["tool_calls"].as_array() {
                    let calls: Vec<Value> = calls.iter().enumerate()
                        .map(|(i, c)| { let mut c = c.clone(); c["index"] = i.into(); c })
                        .collect();
                    data.push(chunk(&id, &model, json!({"tool_calls": calls}), Value::Null).to_string());
                }
                let mut end = chunk(&id, &model, json!({}), finish);
                end["usage"] = full["usage"].take();
                end["llmms"] = full["llmms"].take();
                data.push(end.to_string());
                data
            }
            Ok(Err(error)) => vec![json!({"error": {"message": format!("{error:#}")}}).to_string()],
            Err(error) => vec![json!({"error": {"message": error.to_string()}}).to_string()],
        };
        let mut data = data;
        data.push("[DONE]".into());
        Some((data, (None, arriving, None, guard, id, true)))
    });
    let events = stream.flat_map(|data| futures::stream::iter(data.into_iter()
        .map(|d| Ok::<_, Infallible>(Event::default().data(d)))));
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}

fn selected(s: &Selection) -> Value {
    json!({
        "needs": s.needs, "offered": s.offered, "seconds": s.seconds,
        "ranked": s.ranked.iter().map(|(model, score, matched, coverage)|
            json!({"model": model, "score": score, "match": matched, "coverage": coverage})).collect::<Vec<_>>(),
    })
}

fn completion(found: Found) -> Value {
    let created = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let a = &found.answer;
    let selection = found.selection.as_ref().map(selected);
    let mut message = json!({"role": "assistant", "content": a.text});
    if !a.reasoning.is_empty() {
        message["reasoning"] = a.reasoning.clone().into();
    }
    if let Some(calls) = a.tool_calls.as_deref().and_then(|c| serde_json::from_str::<Value>(c).ok()) {
        message["tool_calls"] = calls;
    }
    let written = a.completion_tokens.max(a.tokens.len());
    json!({
        "id": format!("chatcmpl-{:016x}", rand::random::<u64>()),
        "object": "chat.completion",
        "created": created,
        "model": found.model,
        "choices": [{"index": 0, "finish_reason": a.finish, "message": message}],
        "usage": {"prompt_tokens": a.prompt_tokens, "completion_tokens": written,
                  "total_tokens": a.prompt_tokens + written},
        "llmms": {"route": found.route, "loaded_now": found.loaded_now, "failed": found.failed,
                  "seconds": found.seconds, "selection": selection,
                  "guessed": a.guessed, "guessed_right": a.guessed_right, "per_token_ms": a.per_token_ms},
    })
}

async fn models(State(node): State<Arc<Node>>) -> Response {
    match node.offered_models().await {
        Ok(models) => {
            // "auto": LLMMS Select chooses, if this node can run it.
            let auto = node.selector.is_some().then(|| json!({"id": "auto", "object": "model"}));
            let data: Vec<Value> = auto.into_iter()
                .chain(models.into_iter().map(|m| {
                    let mut model = json!({"id": m.name, "object": "model", "catalog_id": m.catalog_id});
                    // Only what is known; without it a model counts as text only.
                    let a = m.abilities;
                    let can: Vec<&str> = [("tools", a.tools), ("vision", a.vision), ("thinking", a.thinking)]
                        .into_iter().filter(|c| c.1).map(|c| c.0).collect();
                    if !can.is_empty() {
                        model["capabilities"] = can.into();
                    }
                    if a.context > 0 {
                        model["context_length"] = a.context.into();
                    }
                    model
                }))
                .collect();
            Json(json!({"object": "list", "data": data})).into_response()
        }
        Err(error) => problem(StatusCode::BAD_GATEWAY, format!("{error:#}")),
    }
}

async fn status(State(node): State<Arc<Node>>) -> Json<Value> {
    let p = node.pong();
    Json(json!({
        "address": p.address, "memory_mb": p.memory_mb, "speed": p.speed,
        "files": p.models.iter().map(|(name, i)| json!({"model": name, "layers": i.layers, "megabytes": i.megabytes,
                                                      "catalog_id": i.catalog_id})).collect::<Vec<_>>(),
        "held": p.held.iter().map(|h| json!({"model": h.model, "start": h.start, "end": h.end, "megabytes": h.megabytes,
                                           "ready": h.ready, "busy": h.busy})).collect::<Vec<_>>(),
    }))
}

/// A web page elsewhere must not reach this API by pointing its own name at 127.0.0.1.
async fn local_host_only(request: HttpRequest, next: Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    if !["127.0.0.1", "localhost", "[::1]"].contains(&name) {
        return problem(StatusCode::FORBIDDEN, "only requests addressed to localhost are accepted");
    }
    next.run(request).await
}

/// A browser lets a page of another site call this API only if we say so. We say so for the
/// one site the owner named, and for no other.
async fn allow_page(State(allowed): State<Arc<Option<HeaderValue>>>, request: HttpRequest, next: Next) -> Response {
    let from_it = allowed.as_ref().as_ref().filter(|a| request.headers().get(header::ORIGIN) == Some(*a)).cloned();
    let asking_first = request.method() == Method::OPTIONS;
    let mut response = match (&from_it, asking_first) {
        (Some(_), true) => StatusCode::NO_CONTENT.into_response(),
        _ => next.run(request).await,
    };
    if let Some(origin) = from_it {
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        if asking_first {
            headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST"));
            headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, authorization"));
            // Asked by browsers before a public page may reach this machine.
            headers.insert("access-control-allow-private-network", HeaderValue::from_static("true"));
        }
    }
    response
}

pub async fn start(node: Arc<Node>, address: &str, allow_origin: Option<&str>) -> Result<SocketAddr> {
    let allowed = Arc::new(allow_origin.map(|o| HeaderValue::from_str(o.trim_end_matches('/'))).transpose()
        .context("--allow-origin")?);
    let address: SocketAddr = address.parse().context("--api IP:PORT")?;
    if !address.ip().is_loopback() {
        bail!("--api has no password, so it only listens on this machine (127.0.0.1)");
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    let bound = listener.local_addr()?;
    let app = Router::new()
        // Pictures: more than the 2 MB allowed by default, less than one message between nodes.
        .route("/v1/chat/completions", post(chat).layer(DefaultBodyLimit::max(48 << 20)))
        .route("/v1/models", get(models))
        .route("/status", get(status))
        .route("/health", get(|| async { "ok" }))
        .layer(middleware::from_fn_with_state(allowed, allow_page))
        .layer(middleware::from_fn(local_host_only))
        .with_state(node);
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            eprintln!("the HTTP API stopped: {error}");
        }
    });
    Ok(bound)
}
