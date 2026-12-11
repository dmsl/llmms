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
/// Pieces asked of Hugging Face at once, when it is one of the sources.
const HUB_AT_ONCE: u32 = 3;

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
    // A model and its picture reader differ only in the ending: each has its own notes.
    let cache = path.with_extension(if path.extension().is_some_and(|e| e == "mmproj") { "mmproj.hashes.json" } else { "hashes.json" });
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
    /// For a model that reads pictures: the checksum of its second file.
    #[serde(default)]
    pub projector: Option<String>,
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
    /// What to call the file here, instead of what the others call it.
    pub keep_as: Option<String>,
    /// Hugging Face as one more source. It says what the file is; others give pieces of it.
    pub hub: Option<FromHub>,
    /// For a model that reads pictures: the second files accepted from others. Not given:
    /// whichever they name.
    pub readers: Option<Vec<String>>,
}

/// One file of a Hugging Face repository.
#[derive(Clone)]
pub struct FromHub {
    pub hub: Arc<hub::Hub>,
    pub repo: String,
    pub name: String,
    pub size: u64,
}

impl FromHub {
    async fn piece(&self, index: usize) -> Result<Vec<u8>> {
        let (from, at) = (self.clone(), index as u64 * PIECE);
        tokio::task::spawn_blocking(move || from.hub.range(&from.repo, &from.name, at, PIECE.min(from.size - at))).await?
    }
}

fn good_sha(sha256: &str) -> bool {
    sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A claim from another device is checked before anything is made of it.
fn sane(offer: &Offer) -> bool {
    (hub::usable(&offer.file) || hub::reader(&offer.file)) && offer.projector.as_deref().is_none_or(good_sha) && offer.size > 0 && offer.size <= LARGEST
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
            let projector = f.projector.map(|p| p.sha256.clone());
            return Ok((f.path, Offer { file, size: f.size, pieces: f.pieces.to_vec(), have, projector }));
        }
        let reader = self.store.files().into_iter()
            .find(|(_, f)| f.projector.as_ref().is_some_and(|p| p.sha256 == sha256) && (f.shared || mine));
        if let Some((_, f)) = reader
            && let Some(known) = f.projector
        {
            let path = crate::engine::projector(&f.given);
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let have = vec![true; known.pieces.len()];
            return Ok((path, Offer { file, size: known.size, pieces: known.pieces.clone(), have, projector: None }));
        }
        let fetching = self.fetching.lock().expect("fetching").get(sha256).cloned();
        let f = fetching.filter(|f| f.shared || mine).context("that file is not offered here")?;
        let have = f.have.lock().expect("have").clone();
        Ok((f.path.clone(), Offer { file: f.file.clone(), size: f.size, pieces: f.pieces.clone(), have, projector: None }))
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
        if let Some(from) = &want.hub {
            holders.retain(|(_, o)| o.size == from.size);
        }
        // The description of the file most devices agree on.
        let mut votes: HashMap<(&str, u64, &[String]), usize> = HashMap::new();
        for (_, o) in &holders {
            *votes.entry((&o.file, o.size, &o.pieces)).or_default() += 1;
        }
        let (file, size, pieces) = votes.into_iter().max_by_key(|v| v.1)
            .map(|((f, s, p), _)| (f.to_string(), s, p.to_vec()))
            .context("no device offers that file")?;
        let file = match &want.keep_as {
            Some(name) => name.clone(),
            None if hub::usable(&file) => file,
            None => bail!("that is not a model file"),
        };
        // Hugging Face gives no checksums of pieces: they come from the others, so one piece
        // is compared first. (The whole file is checked at the end in any case.)
        if let Some(from) = &want.hub {
            let i = rand::random::<u32>() as usize % pieces.len();
            if from.piece(i).await.is_ok_and(|bytes| hex(&Sha256::digest(&bytes)) != pieces[i]) {
                bail!("the other devices' list of pieces is wrong");
            }
        }
        // A model that reads pictures is never here without its second file.
        let reader = holders.iter().find_map(|(_, o)| o.projector.clone()).filter(|_| want.hub.is_none());
        if let Some(sha256) = reader {
            if want.readers.as_ref().is_some_and(|known| !known.contains(&sha256)) {
                bail!("the others' picture reader for this model is not one Hugging Face lists");
            }
            let kept = crate::engine::projector(&folder.join(&file));
            if !kept.exists() {
                let keep_as = kept.file_name().map(|n| n.to_string_lossy().into_owned());
                let second = Want { sha256, shared: want.shared, source: want.source.clone(), keep_as, hub: None, readers: None };
                Box::pin(self.fetch_file(&second, folder, stop, &|_, _, _| {})).await?;
            }
        }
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
        // A source is a device, or (none) Hugging Face.
        let mut banned: HashSet<Option<PeerId>> = HashSet::new();
        let mut failures: HashMap<Option<PeerId>, u32> = HashMap::new();
        let mut busy: HashMap<Option<PeerId>, u32> = HashMap::new();
        let mut asked = FuturesUnordered::new();
        let mut dry = 0; // rounds in a row without anyone to ask
        while !waiting.is_empty() || !asked.is_empty() {
            if stop.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            holders.retain(|(id, o)| !banned.contains(&Some(*id)) && o.pieces == pieces && o.size == size);
            while asked.len() < AT_ONCE {
                let choice = waiting.iter().enumerate().find_map(|(at, &i)| {
                    let under_way = |source: &Option<PeerId>| busy.get(source).copied().unwrap_or(0);
                    let hub = want.hub.is_some() && !banned.contains(&None) && under_way(&None) < HUB_AT_ONCE;
                    holders.iter()
                        .filter(|(id, o)| o.have[i] && under_way(&Some(*id)) < PER_PEER)
                        .map(|(id, _)| Some(*id))
                        .chain(hub.then_some(None))
                        .min_by_key(|source| (under_way(source), rand::random::<u64>()))
                        .map(|source| (at, i, source))
                });
                let Some((at, i, peer)) = choice else { break };
                waiting.swap_remove(at);
                *busy.entry(peer).or_default() += 1;
                let request = Request::Chunk { sha256: sha256.to_string(), index: i as u32 };
                let from = want.hub.clone();
                asked.push(async move {
                    let reply = match (peer, from) {
                        (Some(peer), _) => self.call(peer, None, request).await,
                        (None, Some(from)) => from.piece(i).await.map(|bytes| Reply::Chunk(bytes.into())),
                        (None, None) => Err(anyhow::anyhow!("no such source")),
                    };
                    (i, peer, reply)
                });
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
                // Hugging Face and the list disagree: the list is not to be trusted.
                Ok(Reply::Chunk(_)) if peer.is_none() => bail!("the other devices' list of pieces is wrong"),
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
            if !waiting.is_empty() && asked.is_empty() && (want.hub.is_none() || banned.contains(&None))
                && !holders.iter().any(|(_, o)| waiting.iter().any(|&i| o.have[i])) {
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

    /// A file from Hugging Face, with `peers` taking pieces from other devices as well. When
    /// that does not work, Hugging Face alone.
    #[allow(clippy::too_many_arguments)]
    pub async fn download(self: &Arc<Self>, hub: Arc<hub::Hub>, repo: &str, file: &hub::File, folder: &Path, peers: bool,
                          shared: bool, stop: &AtomicBool, progress: &(dyn Fn(u64, u64, usize) + Sync)) -> Result<PathBuf> {
        let done = folder.join(&file.name);
        if peers && hub::usable(&file.name) && !done.exists() {
            let wanted = |file: &hub::File, keep_as: &str| Want {
                readers: None,
                sha256: file.sha256.clone(), shared, source: Some(repo.to_string()), keep_as: Some(keep_as.to_string()),
                hub: Some(FromHub { hub: hub.clone(), repo: repo.to_string(), name: file.name.clone(), size: file.size }),
            };
            // The picture reader first, so that the model is never here without it. If this
            // does not work, the plain download below fetches it.
            if let Some(reader) = tokio::task::block_in_place(|| hub.projector(repo, &file.name))? {
                let kept = crate::engine::projector(&done);
                if let Some(keep_as) = kept.file_name().and_then(|n| n.to_str()).filter(|_| !kept.exists()) {
                    if self.fetch_file(&wanted(&reader, keep_as), folder, stop, &|_, _, _| {}).await.is_err() {
                        discard_pieces(folder, keep_as);
                    }
                }
            }
            match self.fetch_file(&wanted(file, &file.name), folder, stop, progress).await {
                Ok(path) => {
                    let _ = fs::remove_file(folder.join(format!("{}.part", file.name))); // of an earlier try
                    return Ok(path);
                }
                Err(error) if stop.load(Ordering::Relaxed) => return Err(error),
                Err(error) => {
                    eprintln!("not from other devices ({error:#}): from Hugging Face alone");
                    discard_pieces(folder, &file.name);
                }
            }
        }
        let path = tokio::task::block_in_place(|| hub.download(repo, file, folder, stop, &|have| progress(have, file.size, 0)))?;
        discard_pieces(folder, &file.name);
        Ok(path)
    }
}

/// What an attempt with other devices left behind.
fn discard_pieces(folder: &Path, file: &str) {
    for left in ["pieces", "pieces.json"] {
        let _ = fs::remove_file(folder.join(format!("{file}.{left}")));
    }
}

/// Stops offering a download that ended, however it ended.
struct Forget<'a>(&'a Arc<Node>, String);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.fetching.lock().expect("fetching").remove(&self.1);
    }
}
