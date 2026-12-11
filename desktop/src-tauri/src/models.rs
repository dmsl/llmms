//! The Models window: what is on this computer, what can be downloaded from Hugging Face,
//! and what other devices hold. The node does the work; these only pass it on.
use std::{collections::HashMap, path::{Path, PathBuf},
          sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}};

use llmms_node::{hub::{self, Hub}, serve::Node, share};
use serde_json::json;
use tauri::State;

use crate::p2p::Running;

/// Downloads of this run, by file name.
#[derive(Default)]
pub struct Downloads(Mutex<HashMap<String, Arc<Download>>>);

struct Download {
    repo: String,
    /// Set when it is copied from other devices.
    sha256: Option<String>,
    devices: AtomicU64,
    size: AtomicU64,
    have: AtomicU64,
    stop: AtomicBool,
    /// "downloading", "preparing", "done", "stopped", or what went wrong.
    state: Mutex<String>,
}

async fn running(running: &State<'_, Running>) -> Result<(Arc<Node>, PathBuf), String> {
    running.node().await.ok_or_else(|| "press Peer2Peer first: the node is not running".to_string())
}


/// Run something that waits for the internet away from the window.
async fn away<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"))
}

fn text(error: impl std::fmt::Display) -> String {
    format!("{error:#}")
}

/// This device's models, the downloads, and the free space.
#[tauri::command]
pub async fn my_models(node_state: State<'_, Running>, downloads_state: State<'_, Downloads>) -> Result<serde_json::Value, String> {
    let (node, folder) = running(&node_state).await?;
    let mut downloads: Vec<serde_json::Value> = Vec::new();
    let mut listed = Vec::new();
    for (file, d) in downloads_state.0.lock().expect("downloads").iter() {
        let state = d.state.lock().expect("state").clone();
        if state != "done" {
            downloads.push(json!({"file": file, "repo": d.repo, "sha256": d.sha256, "size": d.size.load(Ordering::Relaxed),
                                  "have": d.have.load(Ordering::Relaxed), "devices": d.devices.load(Ordering::Relaxed),
                                  "state": state}));
        }
        listed.push(file.clone());
    }
    // Unfinished downloads of earlier runs: ".part" from Hugging Face, ".pieces" from devices.
    for entry in std::fs::read_dir(&folder).map_err(text)?.flatten() {
        let path = entry.path();
        let Some(full) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Some((file, kind)) = full.rsplit_once('.').filter(|(_, k)| ["part", "pieces"].contains(k)) else { continue };
        if !hub::usable(file) || listed.iter().any(|l| l.eq_ignore_ascii_case(file)) {
            continue;
        }
        let read = |name: String| -> Option<serde_json::Value> {
            std::fs::read(folder.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok())
        };
        // Pieces of a download from Hugging Face and devices at once are continued from
        // Hugging Face: its note comes first.
        let note = read(format!("{file}.part.json")).or_else(|| read(format!("{full}.json"))).unwrap_or_default();
        // A file from devices has its full size from the start: its length says nothing.
        let have = if kind == "part" { entry.metadata().map_or(0, |m| m.len()) } else { 0 };
        downloads.push(json!({"file": file, "repo": note["source"].as_str().or(note["repo"].as_str()),
                              "sha256": note["sha256"], "size": note["size"], "have": have, "state": "stopped"}));
    }
    downloads.sort_by_key(|d| d["file"].to_string());
    let engine: Vec<serde_json::Value> = node.other.iter()
        .flat_map(|other| other.offered("").into_iter().map(|(name, info, _)| {
            let shared = other.shared(&name);
            json!({"name": name, "known": info.catalog_id.is_some(), "shared": shared})
        }))
        .collect();
    Ok(json!({"engine": engine, "models": node.local_models(), "downloads": downloads, "folder": folder,
              "free_mb": hub::free_space(&folder).map_err(text)? >> 20, "memory_mb": node.store.memory_mb}))
}

#[tauri::command]
pub async fn network_models(node_state: State<'_, Running>) -> Result<serde_json::Value, String> {
    let (node, _) = running(&node_state).await?;
    let found = node.network_models().await.map_err(text)?;
    let mine: Vec<String> = node.store.files().into_iter().map(|(_, f)| f.info.sha256).collect();
    Ok(found.into_iter()
        .map(|m| json!({"here": mine.contains(&m.sha256), "name": m.name, "megabytes": m.megabytes,
                        "devices": m.devices, "known": m.known, "sha256": m.sha256, "source": m.source}))
        .collect())
}

#[tauri::command]
pub async fn search_models(words: String) -> Result<Vec<hub::Repo>, String> {
    away(move || Hub::default().search(&words)).await
}

/// The files of a repository, with what is worth knowing before downloading one.
#[tauri::command]
pub async fn model_files(node_state: State<'_, Running>, repo: String) -> Result<serde_json::Value, String> {
    let (node, folder) = running(&node_state).await?;
    let others = node.network_models().await.unwrap_or_default();
    let details = away(move || Hub::default().details(&repo)).await?;
    let known = node.selector.as_ref().and_then(|s| hub::catalog_id(&details, &s.table.models));
    let free = hub::free_space(&folder).map_err(text)?;
    let files: Vec<serde_json::Value> = details.files.iter().map(|f| {
        let name = f.name.trim_end_matches(".gguf").to_lowercase();
        let revision = &f.sha256[..16];
        json!({"name": f.name, "size": f.size,
               "here": node.store.file(&name).is_some(),
               // One layer's share of memory is all a device needs; the whole needs this much.
               "fits_memory": (f.size >> 20) <= node.store.memory_mb,
               "fits_disk": f.size < free,
               "devices": others.iter().filter(|m| m.revision == revision).map(|m| m.devices).sum::<usize>()})
    }).collect();
    Ok(json!({"repo": details.repo, "license": details.license, "gated": details.gated, "known": known, "files": files}))
}

fn fetch(node: &Arc<Node>, folder: &Path, download: &Arc<Download>, name: &str, peers: bool, shared: bool) -> anyhow::Result<()> {
    let hub = Arc::new(Hub::default());
    let details = hub.details(&download.repo)?;
    if details.gated {
        anyhow::bail!("this model needs a Hugging Face account, which is not supported");
    }
    let file = details.files.iter().find(|f| f.name == name)
        .ok_or_else(|| anyhow::anyhow!("the repository has no such model file"))?;
    let note = folder.join(format!("{name}.part.json"));
    std::fs::write(&note, json!({"repo": download.repo, "size": file.size}).to_string())?;
    let path = tauri::async_runtime::block_on(node.download(hub, &download.repo, file, folder, peers, shared, &download.stop, &|have, _, devices| {
        download.have.store(have, Ordering::Relaxed);
        download.devices.store(devices as u64, Ordering::Relaxed);
    }))?;
    let _ = std::fs::remove_file(note);
    *download.state.lock().expect("state") = "preparing".into();
    let known = node.selector.as_ref().and_then(|s| hub::catalog_id(&details, &s.table.models));
    let added = tauri::async_runtime::block_on(node.add_model(&path, known, &download.repo, shared));
    if added.is_err() {
        discard(&path);
    }
    added.map(drop)
}

/// Start one download in the background; only one runs at a time.
fn begin(state: &Downloads, file: String, repo: String, sha256: Option<String>, size: u64,
         work: impl FnOnce(&Arc<Download>) -> anyhow::Result<()> + Send + 'static) -> Result<(), String> {
    let download = Arc::new(Download { repo, sha256, devices: AtomicU64::new(0), size: AtomicU64::new(size),
                                       have: AtomicU64::new(0), stop: AtomicBool::new(false),
                                       state: Mutex::new("downloading".into()) });
    {
        let mut downloads = state.0.lock().expect("downloads");
        let busy = |d: &Arc<Download>| matches!(d.state.lock().expect("state").as_str(), "downloading" | "preparing");
        if downloads.values().any(busy) {
            return Err("one download at a time: wait for the other, or stop it".into());
        }
        downloads.insert(file, download.clone());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let result = work(&download);
        *download.state.lock().expect("state") = match result {
            Ok(()) => "done".into(),
            Err(_) if download.stop.load(Ordering::Relaxed) => "stopped".into(),
            Err(error) => format!("{error:#}"),
        };
    });
    Ok(())
}

/// From Hugging Face, with `peers` from other devices that have the same file as well.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn download_model(node_state: State<'_, Running>, downloads_state: State<'_, Downloads>, repo: String, file: String, size: u64, shared: bool,
                            peers: Option<bool>) -> Result<(), String> {
    let (node, folder) = running(&node_state).await?;
    if !hub::usable(&file) {
        return Err("not a model file name".into());
    }
    if node.store.file(&file.trim_end_matches(".gguf").to_lowercase()).is_some() {
        return Err("a model with this name is already here".into());
    }
    let name = file.clone();
    begin(&downloads_state, file, repo, None, size, move |download| fetch(&node, &folder, download, &name, peers.unwrap_or(false), shared))
}

/// From other devices. A model file from a stranger can attack the program reading it, so
/// it is taken without asking only if Hugging Face lists exactly this file; otherwise the
/// person has to say that they trust it.
#[tauri::command]
pub async fn copy_model(node_state: State<'_, Running>, downloads_state: State<'_, Downloads>, name: String, sha256: String, megabytes: u64,
                    source: Option<String>, trust: bool, shared: bool) -> Result<(), String> {
    let (node, folder) = running(&node_state).await?;
    let file = format!("{name}.gguf");
    if !hub::usable(&file) {
        return Err("not a model file name".into());
    }
    if node.store.file(&name.to_lowercase()).is_some() {
        return Err("a model with this name is already here".into());
    }
    let known: Vec<String> = node.selector.as_ref().map(|s| s.table.models.clone()).unwrap_or_default();
    let (repo, expected) = (source.clone(), sha256.clone());
    let confirmed = away(move || Ok(match repo {
        Some(repo) => hub::confirm(&repo, &expected, &known).unwrap_or(None).map(|c| {
            // The picture readers Hugging Face lists there: no other one is taken.
            let readers: Vec<String> = Hub::default().projectors(&repo).unwrap_or_default().into_iter().map(|f| f.sha256).collect();
            (repo, c.1, readers)
        }),
        None => None,
    }))
    .await?;
    if confirmed.is_none() && !trust {
        return Err("unverified".into());
    }
    let (repo, catalog, readers) = confirmed.map_or((String::new(), None, None), |(repo, catalog, readers)| (repo, catalog, Some(readers)));
    let want = share::Want { sha256: sha256.clone(), shared, source, keep_as: None, hub: None, readers };
    let from = if repo.is_empty() { "another device".to_string() } else { repo.clone() };
    begin(&downloads_state, file, repo, Some(sha256), megabytes << 20, move |download| {
        tauri::async_runtime::block_on(async {
            let path = node.fetch_file(&want, &folder, &download.stop, &|have, size, devices| {
                download.have.store(have, Ordering::Relaxed);
                download.size.store(size, Ordering::Relaxed);
                download.devices.store(devices as u64, Ordering::Relaxed);
            })
            .await?;
            *download.state.lock().expect("state") = "preparing".into();
            let added = node.add_model(&path, catalog, &from, shared).await;
            if added.is_err() {
                discard(&path);
            }
            added.map(drop)
        })
    })
}

fn discard(path: &Path) {
    for extra in ["gguf", "model.json", "rust-costs.json", "hashes.json", "mmproj", "mmproj.hashes.json"] {
        let _ = std::fs::remove_file(path.with_extension(extra));
    }
}

#[tauri::command]
pub fn stop_download(downloads_state: State<'_, Downloads>, file: String) {
    if let Some(d) = downloads_state.0.lock().expect("downloads").get(&file) {
        d.stop.store(true, Ordering::Relaxed);
    }
}

/// Forget an unfinished download and free its space.
#[tauri::command]
pub async fn discard_download(node_state: State<'_, Running>, downloads_state: State<'_, Downloads>, file: String)
                              -> Result<(), String> {
    let (_, folder) = running(&node_state).await?;
    if !hub::usable(&file) {
        return Err("not a model file name".into());
    }
    let mut downloads = downloads_state.0.lock().expect("downloads");
    if downloads.get(&file).is_some_and(|d| matches!(d.state.lock().expect("state").as_str(), "downloading" | "preparing")) {
        return Err("stop it first".into());
    }
    downloads.remove(&file);
    let unwanted: Vec<String> = ["part", "part.json", "pieces", "pieces.json"].iter()
        .map(|end| format!("{file}.{end}").to_lowercase())
        .collect();
    for entry in std::fs::read_dir(&folder).map_err(text)?.flatten() {
        if unwanted.contains(&entry.file_name().to_string_lossy().to_lowercase()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn share_model(app: tauri::AppHandle, node_state: State<'_, Running>, name: String, shared: bool) -> Result<(), String> {
    let node = running(&node_state).await?.0;
    // A model of Ollama or vLLM: nothing on disk of ours to mark, so the app remembers it.
    if let Some(other) = node.other.as_ref().filter(|o| o.has(&name)) {
        other.share(&name, shared);
        crate::p2p::keep_private(&app, &name, shared)?;
        node.announce().await;
        return Ok(());
    }
    node.share_model(&name, shared).await.map_err(text)
}

#[tauri::command]
pub async fn remove_model(node_state: State<'_, Running>, name: String) -> Result<(), String> {
    running(&node_state).await?.0.remove_model(&name).await.map_err(text)
}
