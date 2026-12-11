//! The LLM-MS+ node inside the app. It starts the first time Peer2Peer is pressed, after the
//! person has chosen: join the network, or use only this device. The page talks to it over
//! the node's own API, which listens on this machine only.
use llmms_node::{api, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri::{async_runtime::spawn_blocking, AppHandle, Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};

/// The page's own address inside the app: the only site the node lets call it.
#[cfg(windows)]
const PAGE: &str = "http://tauri.localhost";
#[cfg(not(windows))]
const PAGE: &str = "tauri://localhost";

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    /// "network", "local", or empty while the person has not chosen.
    pub mode: String,
    /// Memory this device offers to hold layers.
    pub memory_mb: u64,
    /// A folder of model files; empty means the app's own "models" folder.
    pub models: String,
    /// Ollama or vLLM on this machine, such as http://127.0.0.1:11434; empty for none.
    pub engine: String,
    /// JSON: what that engine calls a model -> its ModelDB name.
    pub engine_names: String,
    /// Believe others' names for their engines' models, which nothing can check.
    pub trust_names: bool,
    /// Addresses of public nodes, one per line.
    pub bootstrap: String,
    /// Models of the engine that are not offered to others.
    pub engine_private: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { mode: String::new(), memory_mb: 2000, models: String::new(), engine: String::new(),
                 engine_names: String::new(), trust_names: false, bootstrap: String::new(), engine_private: Vec::new() }
    }
}

/// The node, its API's address and its model folder, once it runs.
#[derive(Default)]
pub struct Running(tokio::sync::Mutex<Option<(String, std::sync::Arc<llmms_node::serve::Node>, PathBuf)>>);

impl Running {
    pub async fn node(&self) -> Option<(std::sync::Arc<llmms_node::serve::Node>, PathBuf)> {
        self.0.lock().await.as_ref().map(|(_, node, models)| (node.clone(), models.clone()))
    }
}

fn folder(app: &AppHandle) -> Result<PathBuf, String> {
    let folder = app.path().app_data_dir().map_err(|e| e.to_string())?.join("p2p");
    std::fs::create_dir_all(folder.join("models")).map_err(|e| e.to_string())?;
    Ok(folder)
}

fn read(folder: &Path) -> Config {
    std::fs::read(folder.join("p2p.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write(folder: &Path, config: &Config) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(folder.join("p2p.json"), text).map_err(|e| e.to_string())
}

/// A folder or file that came with the program: next to the folder the program is in.
fn shipped(variable: &str, name: &str) -> Option<PathBuf> {
    if let Some(given) = std::env::var_os(variable) {
        return Some(given.into());
    }
    let here = std::env::current_exe().ok()?;
    let here = here.parent()?;
    [here.join(name), here.parent()?.join(name)].into_iter().find(|p| p.exists())
}

/// Asked in a native window, which nothing running in the page can answer.
async fn choose(app: AppHandle) -> Result<Option<&'static str>, String> {
    spawn_blocking(move || {
        let pressed = app.dialog()
            .message("Peer2Peer asks a network of devices instead of the ChatUCY server.\n\n\
                      If you join, strangers' devices may read your questions and answers, and may use \
                      the memory you offer. Do not send private text.\n\n\
                      \"Only this device\" connects to nobody and uses your own models.")
            .title("ChatUCY Peer2Peer")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::YesNoCancelCustom("Join the network".into(), "Only this device".into(), "Cancel".into()))
            .blocking_show_with_result();
        match pressed {
            MessageDialogResult::Custom(label) if label == "Join the network" => Some("network"),
            MessageDialogResult::Custom(label) if label == "Only this device" => Some("local"),
            _ => None,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

fn settings(folder: &Path, config: &Config) -> Result<Settings, String> {
    let models = match config.models.trim() {
        "" => folder.join("models"),
        given => PathBuf::from(given),
    };
    if !models.is_dir() {
        return Err(format!("there is no folder {}", models.display()));
    }
    let mut settings = Settings {
        models: Some(models),
        memory_mb: config.memory_mb,
        select: shipped("LLMMS_SELECT", "select"),
        identity: Some(folder.join("identity")),
        engine: Some(config.engine.trim().to_string()).filter(|e| !e.is_empty()),
        trust_names: config.trust_names,
        engine_private: config.engine_private.clone(),
        upload_kbps: 4096,
        ..Default::default()
    };
    if !config.engine_names.trim().is_empty() {
        settings.engine_names = serde_json::from_str(config.engine_names.trim())
            .map_err(|e| format!("the model names are not valid JSON: {e}"))?;
    }
    if config.mode == "network" {
        // LLMMS_LOCAL: for trying it on a shared machine, nothing is opened to other machines.
        let local = std::env::var_os("LLMMS_LOCAL").is_some();
        settings.open = true;
        settings.mdns = !local;
        settings.listen = format!("/ip4/{}/tcp/0", if local { "127.0.0.1" } else { "0.0.0.0" });
        settings.peers_file = Some(folder.join("peers.txt"));
        let shipped = shipped("LLMMS_BOOTSTRAP", "bootstrap.txt").and_then(|f| std::fs::read_to_string(f).ok());
        for line in shipped.unwrap_or_default().lines().chain(config.bootstrap.lines()).map(str::trim) {
            if !line.is_empty() {
                llmms_node::net::peer_of(line).map_err(|e| format!("public node address: {e}"))?;
                settings.join.push(line.to_string());
            }
        }
    } else {
        // Only this device: a network of its own, with a key that is never given out.
        let secret: [u8; 32] = rand::random();
        let hex: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let key = format!("/key/swarm/psk/1.0.0/\n/base16/\n{hex}\n");
        settings.network_key = Some(std::str::FromStr::from_str(&key).map_err(|e| format!("{e:?}"))?);
        settings.listen = "/ip4/127.0.0.1/tcp/0".into();
    }
    Ok(settings)
}

/// Start the node, if it does not run yet, and say where its API is.
#[tauri::command]
pub async fn p2p_start(app: AppHandle, running: State<'_, Running>) -> Result<Value, String> {
    let mut url = running.0.lock().await;
    let folder = folder(&app)?;
    let mut config = read(&folder);
    if config.mode.is_empty() {
        config.mode = match std::env::var("LLMMS_MODE") {
            Ok(given) => given, // for tests, which cannot press a native button
            Err(_) => choose(app.clone()).await?.ok_or("Peer2Peer was not started")?.to_string(),
        };
        write(&folder, &config)?;
    }
    if url.is_none() {
        let engine = shipped("LLMMS_ENGINE", "lib").ok_or("the engine folder is missing")?;
        llmms_node::load_engine(&engine.display().to_string()).map_err(|e| format!("engine: {e:#}"))?;
        let settings = settings(&folder, &config)?;
        let models = settings.models.clone().ok_or("there is no model folder")?;
        let node = llmms_node::start(settings).await.map_err(|e| format!("{e:#}"))?;
        let bound = api::start(node.clone(), "127.0.0.1:0", Some(PAGE)).await.map_err(|e| format!("{e:#}"))?;
        *url = Some((format!("http://{bound}"), node, models));
    }
    Ok(json!({"url": url.as_ref().map(|u| u.0.clone()), "mode": config.mode}))
}

/// Remember which of the engine's models are kept to ourselves.
pub fn keep_private(app: &AppHandle, name: &str, shared: bool) -> Result<(), String> {
    let folder = folder(app)?;
    let mut config = read(&folder);
    config.engine_private.retain(|n| n != name);
    if !shared {
        config.engine_private.push(name.to_string());
    }
    write(&folder, &config)
}

#[tauri::command]
pub fn p2p_get(app: AppHandle) -> Result<Value, String> {
    let folder = folder(&app)?;
    Ok(json!({"config": read(&folder), "models_folder": folder.join("models").display().to_string()}))
}

/// Save new settings. The node reads them when it starts, so the app starts again.
#[tauri::command]
pub fn p2p_set(app: AppHandle, config: Config) -> Result<(), String> {
    if !["", "network", "local"].contains(&config.mode.as_str()) {
        return Err("unknown mode".into());
    }
    let folder = folder(&app)?;
    let mut config = config;
    config.engine_private = read(&folder).engine_private;
    write(&folder, &config)?;
    app.restart();
}
