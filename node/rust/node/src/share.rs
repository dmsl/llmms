//! Model files between devices. A file is known by its SHA-256 and cut into pieces; pieces
//! come from several holders at once, each checked, and a device that is still downloading
//! already passes on what it has. Only the owner of a node starts a download.
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures::{future::join_all, stream::{FuturesUnordered, StreamExt}};
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{hub, serve::Node, wire::{Reply, Request}};

pub const PIECE: u64 = 4 << 20;
/// Largest file taken from others.
const LARGEST: u64 = 200 << 30;
/// Pieces asked for at once: in all, and from one device.
const AT_ONCE: usize = 8;
const PER_PEER: u32 = 2;
/// A piece that would have to wait longer for the upload limit is refused as busy.
const LONGEST_WAIT: Duration = Duration::from_secs(45);
/// A device is dropped after this many failed requests.
const FAILURES: u32 = 3;

pub fn key(sha256: &str) -> String {
    format!("llmms/file/{sha256}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The checksum of the whole file and of each piece.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Digests {
    pub size: u64,
    pub modified: u64,
    pub sha256: String,
    pub pieces: Vec<String>,
}

fn piece_of(file: &mut fs::File, buffer: &mut Vec<u8>) -> Result<usize> {
    buffer.clear();
    Ok(file.take(PIECE).read_to_end(buffer)?)
}

/// Kept next to the file, so that a large model is read through only once.
pub fn digests(path: &Path) -> Result<Digests> {
    let meta = fs::metadata(path)?;
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let cache = path.with_extension("hashes.json");
    if let Some(known) = fs::read(&cache).ok().and_then(|b| serde_json::from_slice::<Digests>(&b).ok())
        && known.size == meta.len() && known.modified == modified
    {
        return Ok(known);
    }
    let mut file = fs::File::open(path)?;
    let (mut whole, mut pieces, mut buffer) = (Sha256::new(), Vec::new(), Vec::new());
    while piece_of(&mut file, &mut buffer)? > 0 {
        whole.update(&buffer);
        pieces.push(hex(&Sha256::digest(&buffer)));
    }
    let found = Digests { size: meta.len(), modified, sha256: hex(&whole.finalize()), pieces };
    // A folder that cannot be written only means reading the file again next time.
    let _ = fs::write(cache, serde_json::to_vec(&found)?);
    Ok(found)
}

/// What a device says about a file it has, wholly or in part.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Offer {
    pub file: String,
    pub size: u64,
    pub pieces: Vec<String>,
    /// Which of them it has.
    pub have: Vec<bool>,
}

/// A download under way, whose pieces others may already take.
pub struct Fetching {
    file: String,
    size: u64,
    path: PathBuf,
    pieces: Vec<String>,
    have: Mutex<Vec<bool>>,
    shared: bool,
}

/// What to fetch.
pub struct Want {
    pub sha256: String,
    /// Whether others may take pieces while it is downloading.
    pub shared: bool,
    /// Where it is said to come from: written next to the unfinished file, for a later try.
    pub source: Option<String>,
}

fn good_sha(sha256: &str) -> bool {
    sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A claim from another device is checked before anything is made of it.
fn sane(offer: &Offer) -> bool {
    hub::usable(&offer.file) && offer.size > 0 && offer.size <= LARGEST
        && offer.pieces.len() as u64 == offer.size.div_ceil(PIECE) && offer.have.len() == offer.pieces.len()
        && offer.pieces.iter().all(|p| good_sha(p))
}

impl Node {
    /// The shared file with this checksum, or the download of it: for another device.
    fn held_file(&self, from: PeerId, sha256: &str) -> Result<(PathBuf, Offer)> {
        let mine = from == self.net.me;
        if let Some((_, f)) = self.store.files().into_iter().find(|(_, f)| f.info.sha256 == sha256 && (f.shared || mine)) {
            let file = f.given.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let have = vec![true; f.pieces.len()];
            return Ok((f.path, Offer { file, size: f.size, pieces: f.pieces.to_vec(), have }));
        }
        let fetching = self.fetching.lock().expect("fetching").get(sha256).cloned();
        let f = fetching.filter(|f| f.shared || mine).context("that file is not offered here")?;
        let have = f.have.lock().expect("have").clone();
        Ok((f.path.clone(), Offer { file: f.file.clone(), size: f.size, pieces: f.pieces.clone(), have }))
    }

    pub(crate) fn offer(&self, from: PeerId, sha256: &str) -> Result<Offer> {
        Ok(self.held_file(from, sha256)?.1)
    }

    pub(crate) async fn piece(&self, from: PeerId, sha256: &str, index: u32) -> Result<Vec<u8>> {
        let (path, offer) = self.held_file(from, sha256)?;
        let index = index as usize;
        if !offer.have.get(index).copied().unwrap_or(false) {
            bail!("that piece is not here");
        }
        let rate = self.upload.load(Ordering::Relaxed);
        if from != self.net.me && rate > 0 {
            // Pieces go out one after another at the given rate, whoever asks for them.
            let wait = {
                let mut next = self.upload_next.lock().expect("upload");
                let now = Instant::now();
                let start = (*next).max(now);
                if start - now > LONGEST_WAIT {
                    bail!("busy: the upload limit is reached");
                }
                *next = start + Duration::from_secs_f64(PIECE.min(offer.size - index as u64 * PIECE) as f64 / rate as f64);
                *next - now
            };
            tokio::time::sleep(wait).await;
        }
        tokio::task::spawn_blocking(move || {
            let at = index as u64 * PIECE;
            let mut bytes = vec![0; PIECE.min(offer.size - at) as usize];
            crate::system::read_exact_at(&fs::File::open(path)?, &mut bytes, at)?;
            Ok(bytes)
        })
        .await?
    }

    /// Everyone who has the file or a part of it, with what they say about it.
    async fn holders(self: &Arc<Self>, sha256: &str) -> Vec<(PeerId, Offer)> {
        let mut peers = self.net.providers(&key(sha256)).await.unwrap_or_default();
        peers.extend(self.net.peers().await);
        peers.retain(|p| *p != self.net.me);
        peers.sort();
        peers.dedup();
        let peers = crate::lookup::some_of(peers, self.net.me);
        let answers = peers.iter().map(|&id| async move {
            // A ping first: it finds the address of a device known only by its id.
            let Ok(Reply::Pong(_)) = self.call(id, None, Request::Ping).await else { return None };
            match self.call(id, None, Request::Offer { sha256: sha256.to_string() }).await {
                Ok(Reply::Offer(offer)) if sane(&offer) => Some((id, offer)),
                _ => None,
            }
        });
        join_all(answers).await.into_iter().flatten().collect()
    }

    /// Fetch a model file from other devices into `folder`; the result has exactly the
    /// checksum asked for, or there is none. `progress` is told (bytes here, size, devices).
    pub async fn fetch_file(self: &Arc<Self>, want: &Want, folder: &Path, stop: &AtomicBool,
                            progress: &(dyn Fn(u64, u64, usize) + Sync)) -> Result<PathBuf> {
        let sha256 = want.sha256.as_str();
        if !good_sha(sha256) {
            bail!("not a checksum");
        }
        if self.store.files().iter().any(|(_, f)| f.info.sha256 == sha256) {
            bail!("this file is already here");
        }
        let mut holders = self.holders(sha256).await;
        // The description of the file most devices agree on.
        let mut votes: HashMap<(&str, u64, &[String]), usize> = HashMap::new();
        for (_, o) in &holders {
            *votes.entry((&o.file, o.size, &o.pieces)).or_default() += 1;
        }
        let (file, size, pieces) = votes.into_iter().max_by_key(|v| v.1)
            .map(|((f, s, p), _)| (f.to_string(), s, p.to_vec()))
            .context("no device offers that file")?;
        let name = file.trim_end_matches(".gguf").to_lowercase();
        let done = folder.join(&file);
        if done.exists() || self.store.file(&name).is_some() {
            bail!("a model called {name} is already here");
        }
        let part = folder.join(format!("{file}.pieces"));
        let out = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&part)?;
        let have_before = out.metadata()?.len();
        let needed = size.saturating_sub(have_before) + (500 << 20);
        let free = hub::free_space(folder)?;
        if free < needed {
            bail!("not enough disk space: {} MB needed, {} MB free", needed >> 20, free >> 20);
        }
        out.set_len(size)?;
        let note = folder.join(format!("{file}.pieces.json"));
        fs::write(&note, serde_json::json!({"sha256": sha256, "size": size, "source": want.source}).to_string())?;
        // What is left of an earlier try is kept where it checks out.
        let mut have = vec![false; pieces.len()];
        if have_before > 0 {
            let (mut file, mut buffer) = (fs::File::open(&part)?, Vec::new());
            for (i, expected) in pieces.iter().enumerate() {
                piece_of(&mut file, &mut buffer)?;
                have[i] = hex(&Sha256::digest(&buffer)) == *expected;
            }
        }
        let fetching = Arc::new(Fetching { file: file.clone(), size, path: part.clone(), pieces: pieces.clone(),
                                           have: Mutex::new(have), shared: want.shared });
        if self.fetching.lock().expect("fetching").insert(sha256.to_string(), fetching.clone()).is_some() {
            bail!("already downloading this file");
        }
        let guard = Forget(self, sha256.to_string());
        if want.shared {
            self.net.provide(key(sha256)).await;
        }

        let length = |i: usize| PIECE.min(size - i as u64 * PIECE);
        let mut got: u64 = fetching.have.lock().expect("have").iter().enumerate().filter(|h| *h.1).map(|h| length(h.0)).sum();
        let mut waiting: Vec<usize> = (0..pieces.len()).filter(|&i| !fetching.have.lock().expect("have")[i]).collect();
        waiting.sort_by_cached_key(|_| rand::random::<u64>()); // devices downloading together get different pieces
        let mut banned: HashSet<PeerId> = HashSet::new();
        let mut failures: HashMap<PeerId, u32> = HashMap::new();
        let mut busy: HashMap<PeerId, u32> = HashMap::new();
        let mut asked = FuturesUnordered::new();
        let mut dry = 0; // rounds in a row without anyone to ask
        while !waiting.is_empty() || !asked.is_empty() {
            if stop.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            holders.retain(|(id, o)| !banned.contains(id) && o.pieces == pieces && o.size == size);
            while asked.len() < AT_ONCE {
                let choice = waiting.iter().enumerate().find_map(|(at, &i)| {
                    holders.iter()
                        .filter(|(id, o)| o.have[i] && busy.get(id).copied().unwrap_or(0) < PER_PEER)
                        .min_by_key(|(id, _)| (busy.get(id).copied().unwrap_or(0), rand::random::<u64>()))
                        .map(|(id, _)| (at, i, *id))
                });
                let Some((at, i, peer)) = choice else { break };
                waiting.swap_remove(at);
                *busy.entry(peer).or_default() += 1;
                let request = Request::Chunk { sha256: sha256.to_string(), index: i as u32 };
                asked.push(async move { (i, peer, self.call(peer, None, request).await) });
            }
            // Wake up now and then, so that "stop" is noticed while pieces are on their way.
            let next = tokio::select! {
                next = asked.next() => next,
                () = tokio::time::sleep(Duration::from_millis(500)), if !asked.is_empty() => continue,
            };
            let Some((i, peer, reply)) = next else {
                // Nobody to ask: look again, a few times.
                dry += 1;
                if dry > 5 {
                    bail!("no device has the rest of the file right now");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                holders = self.holders(sha256).await;
                continue;
            };
            *busy.entry(peer).or_default() -= 1;
            match reply {
                Ok(Reply::Chunk(bytes)) if bytes.len() as u64 == length(i) && hex(&Sha256::digest(&bytes)) == pieces[i] => {
                    crate::system::write_all_at(&out, &bytes, i as u64 * PIECE)?;
                    fetching.have.lock().expect("have")[i] = true;
                    got += length(i);
                    dry = 0;
                    progress(got, size, holders.len());
                }
                // A holder that is only at its limit is asked again, and not counted against it.
                Ok(Reply::Failed { reason, .. }) if reason.contains("busy") || reason.contains("too many") => {
                    waiting.push(i);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Ok(Reply::Chunk(_)) => {
                    banned.insert(peer); // sent something else than it described
                    waiting.push(i);
                }
                _ => {
                    waiting.push(i);
                    let count = failures.entry(peer).or_default();
                    *count += 1;
                    if *count >= FAILURES {
                        banned.insert(peer);
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            // Devices that were downloading too may have more by now.
            if !waiting.is_empty() && asked.is_empty() && !holders.iter().any(|(_, o)| waiting.iter().any(|&i| o.have[i])) {
                dry += 1;
                if dry > 5 {
                    bail!("no device has the rest of the file right now");
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                holders = self.holders(sha256).await;
            }
        }
        drop(asked);
        let checked = part.clone();
        let whole = tokio::task::spawn_blocking(move || -> Result<String> {
            let mut digest = Sha256::new();
            std::io::copy(&mut fs::File::open(checked)?, &mut digest)?;
            Ok(hex(&digest.finalize()))
        })
        .await??;
        if whole != sha256 {
            fs::remove_file(&part)?;
            let _ = fs::remove_file(&note);
            bail!("the file did not arrive intact (wrong checksum): removed");
        }
        drop(guard);
        fs::rename(&part, &done)?;
        let _ = fs::remove_file(&note);
        Ok(done)
    }
}

/// Stops offering a download that ended, however it ended.
struct Forget<'a>(&'a Arc<Node>, String);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.fetching.lock().expect("fetching").remove(&self.1);
    }
}
