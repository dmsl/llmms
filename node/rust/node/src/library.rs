//! The models of this node, changed while it runs: add, remove, share, and what others have.
use std::{collections::HashMap, path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use futures::future::join_all;
use serde::Serialize;

use crate::{engine, lookup, serve::Node, share, wire::{Reply, Request}};

#[derive(Serialize, Clone, Debug)]
pub struct Local {
    pub name: String,
    pub file: String,
    pub revision: String,
    pub megabytes: u64,
    pub layers: u32,
    /// Its ModelDB name: Select may choose it.
    pub catalog_id: Option<String>,
    pub shared: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Remote {
    pub name: String,
    pub revision: String,
    pub megabytes: u64,
    pub devices: usize,
    pub known: bool,
    pub sha256: String,
    /// The repository a holder says it came from (checked before it is believed).
    pub source: Option<String>,
}

fn notes(path: &Path) -> serde_json::Value {
    std::fs::read(path.with_extension("model.json")).ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

fn write_notes(path: &Path, notes: &serde_json::Value) -> Result<()> {
    std::fs::write(path.with_extension("model.json"), notes.to_string()).context("cannot write the model's notes")
}

impl Node {
    pub fn local_models(&self) -> Vec<Local> {
        let mut models: Vec<Local> = self.store.files().into_iter()
            .map(|(name, f)| Local {
                name,
                file: f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                revision: f.info.revision,
                megabytes: f.info.megabytes,
                layers: f.info.layers,
                catalog_id: f.info.catalog_id,
                shared: f.shared,
            })
            .collect();
        models.sort_by(|a, b| a.name.cmp(&b.name));
        models
    }

    /// Tell the network what is offered now.
    pub async fn announce(&self) {
        let files = self.store.files();
        let mut catalog = false;
        if let Some(other) = self.other.clone() {
            let asked = other.clone();
            let _ = tokio::task::spawn_blocking(move || asked.refresh()).await;
            for (name, info, _) in other.offered(&self.net.me.to_string()) {
                if !other.shared(&name) {
                    self.net.unprovide(lookup::key(&name)).await;
                    continue;
                }
                self.net.provide(lookup::key(&name)).await;
                if let Some(id) = &info.catalog_id {
                    self.net.provide(lookup::key(id)).await;
                }
                catalog = true;
            }
        }
        for (name, file) in &files {
            // Passing the file on needs no memory for models.
            let files = std::iter::once(&file.info.sha256).chain(file.projector.as_ref().map(|p| &p.sha256));
            for sha256 in files {
                if file.shared {
                    self.net.provide(share::key(sha256)).await;
                } else {
                    self.net.unprovide(share::key(sha256)).await;
                }
            }
            if file.shared && self.store.memory_mb > 0 {
                self.net.provide(lookup::key(name)).await;
                // Also under its ModelDB name, which is what Select asks Lookup for.
                if let Some(id) = &file.info.catalog_id {
                    self.net.provide(lookup::key(id)).await;
                }
                catalog = true;
            } else {
                self.net.unprovide(lookup::key(name)).await;
            }
        }
        if catalog {
            self.net.provide(lookup::CATALOG.into()).await;
        } else {
            self.net.unprovide(lookup::CATALOG.into()).await;
        }
    }

    /// Take in a model file that is complete on disk. It is loaded once to measure its speed
    /// (if it fits in the memory given), which also shows that the engine can run it.
    pub async fn add_model(self: &Arc<Self>, path: &Path, catalog_id: Option<String>, source: &str, shared: bool)
                           -> Result<String> {
        let expected = path.file_stem().context("model name")?.to_string_lossy().to_lowercase();
        if self.store.file(&expected).is_some() {
            bail!("a model called {expected} is already here");
        }
        let mut about = serde_json::json!({"source": source, "shared": shared});
        if let Some(id) = catalog_id {
            about["catalog_id"] = id.into();
        }
        write_notes(path, &about)?;
        let owned = path.to_path_buf();
        let (name, file) = tokio::task::spawn_blocking(move || engine::read_model(&owned)).await??;
        if engine::part_mb(&file.info, file.info.layers) <= self.store.memory_mb {
            let (trial, threads, named) = (path.to_path_buf(), self.store.threads, name.clone());
            tokio::task::spawn_blocking(move || engine::calibrate_file(&named, &trial, threads)).await?
                .context("this engine cannot run the model")?;
        }
        let owned = path.to_path_buf();
        let (name, file) = tokio::task::spawn_blocking(move || engine::read_model(&owned)).await??;
        self.store.insert(name.clone(), file);
        self.announce().await;
        Ok(name)
    }

    pub async fn share_model(&self, name: &str, shared: bool) -> Result<()> {
        let file = self.store.file(name).context("there is no such model here")?;
        let mut about = notes(&file.path);
        about["shared"] = shared.into();
        write_notes(&file.path, &about)?;
        self.store.set_shared(name, shared);
        self.announce().await;
        Ok(())
    }

    /// Delete the model's files. Refused while a part of it is answering.
    pub async fn remove_model(&self, name: &str) -> Result<()> {
        let file = self.store.forget(name)?;
        self.net.unprovide(lookup::key(name)).await;
        self.net.unprovide(share::key(&file.info.sha256)).await;
        if let Some(reader) = &file.projector {
            self.net.unprovide(share::key(&reader.sha256)).await;
        }
        self.announce().await;
        // The path the node was given, which may be a link: the link goes, not its target.
        std::fs::remove_file(&file.given).context("cannot delete the model file")?;
        for extra in ["model.json", "rust-costs.json", "hashes.json", "mmproj", "mmproj.hashes.json"] {
            let _ = std::fs::remove_file(file.given.with_extension(extra));
        }
        Ok(())
    }

    /// Model files that devices we can see offer, ourselves left out.
    pub async fn network_models(self: &Arc<Self>) -> Result<Vec<Remote>> {
        let mut peers = self.net.peers().await;
        peers.extend(self.net.providers(lookup::CATALOG).await.unwrap_or_default());
        peers.retain(|p| *p != self.net.me);
        peers.sort();
        peers.dedup();
        let peers = lookup::some_of(peers, self.net.me);
        let pings = peers.into_iter().map(|id| self.call(id, None, Request::Ping));
        let mut found: HashMap<(String, String), Remote> = HashMap::new();
        for reply in join_all(pings).await {
            let Ok(Reply::Pong(pong)) = reply else { continue };
            // Only files can be copied: a model of Ollama or vLLM is none.
                for (name, info) in pong.models.into_iter().filter(|(_, i)| !i.whole).take(200) {
                found.entry((name.clone(), info.sha256.clone()))
                    .or_insert(Remote { name, revision: info.revision, megabytes: info.megabytes, devices: 0,
                                        // strangers' labels count only if they say where the file is from (checked when asked)
                                        known: info.catalog_id.is_some() && (!self.open || info.source.is_some()),
                                        sha256: info.sha256, source: info.source })
                    .devices += 1;
            }
        }
        let mut found: Vec<Remote> = found.into_values().collect();
        found.sort_by(|a, b| b.devices.cmp(&a.devices).then(a.name.cmp(&b.name)));
        Ok(found)
    }
}
