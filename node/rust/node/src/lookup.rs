//! LLMMS Lookup: find who offers a model, pick a route over what is held, load only the
//! missing layers, and try again, or the next model, when something fails.
//! The rules follow the Python node (node/node.py), except for which peers may load.
use std::{collections::{BTreeMap, HashMap, HashSet}, sync::Arc, time::{Duration, Instant}};

use anyhow::{Result, anyhow, bail};
use futures::future::join_all;
use libp2p::PeerId;
use tokio::sync::{mpsc, watch};

use crate::{
    engine::part_mb,
    serve::Node,
    wire::{Found, Held, Hop, Message, ModelInfo, Pong, Reply, Request, Sampling, Selection},
};

/// Layers are cut at multiples of this, so that parts always fit together.
const CUT: u32 = 4;
/// Tries per model before moving to the next one.
const ATTEMPTS: usize = 3;
/// How long to wait for a holder that is still loading.
const WAIT: Duration = Duration::from_secs(60);
/// Input and output tokens assumed when comparing routes.
const TYPICAL: (f64, f64) = (128.0, 64.0);
/// Peers considered for loading missing layers: this many of the quickest, counting the
/// delay to them, and as many again of those with the most room. (At most 16: a bit each.)
const QUICKEST: usize = 6;
const LARGEST: usize = 6;
/// Ping delays are counted in whole steps of this many seconds. Two askers that ask at the
/// same moment then plan alike despite timing noise, and the holders load each part once.
const DELAY_STEP: f64 = 0.005;

fn in_steps(delay: f64) -> f64 {
    (delay / DELAY_STEP).floor() * DELAY_STEP
}
/// Most providers asked at once. A large network has more than is worth asking.
const ASKED: usize = 48;

/// All providers if they are few, otherwise a random choice of them, with ourselves kept.
pub(crate) fn some_of(mut providers: Vec<PeerId>, me: PeerId) -> Vec<PeerId> {
    if providers.len() > ASKED {
        let mine = providers.contains(&me);
        providers.sort_by_cached_key(|_| rand::random::<u64>());
        providers.truncate(ASKED);
        if mine && !providers.contains(&me) {
            providers[0] = me;
        }
    }
    providers
}

/// What is being asked.
pub struct Question {
    /// Tried in order; none means Select chooses.
    pub models: Vec<String>,
    pub messages: Vec<Message>,
    pub max_tokens: usize,
    pub size_preference: f64,
    pub sampling: Option<Sampling>,
    pub guess: usize,
}

/// Where new words go while an answer is written: (model, text).
pub type Stream = mpsc::UnboundedSender<(String, String)>;

/// The words received so far, so that another route can continue them.
#[derive(Default)]
struct Written {
    model: String,
    revision: String,
    tokens: Vec<i32>,
    text: String,
}

impl Written {
    fn add(&mut self, tokens: Vec<i32>, text: &str, to: Option<&Stream>) {
        self.tokens.extend(tokens);
        self.text.push_str(text);
        if let Some(to) = to.filter(|_| !text.is_empty()) {
            let _ = to.send((self.model.clone(), text.to_string()));
        }
    }
}

pub struct Candidate {
    pub id: PeerId,
    pub pong: Pong,
    pub info: ModelInfo,
    /// Seconds a ping took: how far away the peer is, as seen by the asker.
    pub delay: f64,
}

impl Candidate {
    fn free_mb(&self) -> u64 {
        self.pong.memory_mb.saturating_sub(self.pong.held.iter().map(|h| h.megabytes).sum())
    }
    fn reachable_mb(&self) -> u64 {
        self.free_mb() + self.pong.held.iter().filter(|h| h.ready && !h.busy).map(|h| h.megabytes).sum::<u64>()
    }
    fn slowdown(&self) -> f64 {
        self.pong.speed.unwrap_or(1.0)
    }
}

#[derive(Clone, Debug)]
pub struct Step {
    /// Index into the candidates.
    pub peer: usize,
    pub start: u32,
    pub end: u32,
    /// The part already there, or none: it has to be loaded.
    pub held: Option<Held>,
}

/// Compared in this order: layers loaded although another peer holds them, layers loaded
/// at all, steps on busy or loading parts, estimated compute time.
type Cost = (u32, u32, u32, f64);

fn cheaper(a: &Cost, b: &Cost) -> bool {
    (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then(a.3.total_cmp(&b.3)).is_lt()
}

/// The best order of parts covering all layers that every peer can really fit.
///
/// A peer's idle parts count as room, but not those the same route uses. So a plan that
/// does not fit is planned again, once with that peer keeping all its parts of this model,
/// and once with them not used (and so free to go).
pub fn route(model: &str, peers: &[Candidate]) -> Result<Vec<Step>> {
    route_avoiding(model, peers, &HashSet::new())
}

/// Pairs (from, to) of candidates that cannot reach each other.
pub type Cut = HashSet<(usize, usize)>;

pub fn route_avoiding(model: &str, peers: &[Candidate], cut: &Cut) -> Result<Vec<Step>> {
    let mut best: Option<(Cost, Vec<Step>)> = None;
    let mut open = vec![(0u64, 0u64)]; // (peers keeping their parts, peers whose parts are unused)
    let mut seen = HashSet::new();
    while let Some((kept, unused)) = open.pop() {
        if !seen.insert((kept, unused)) || seen.len() > 64 {
            continue;
        }
        let Some((cost, steps)) = plan(model, peers, kept, unused, cut)? else { continue };
        if best.as_ref().is_some_and(|(b, _)| !cheaper(&cost, b)) {
            continue;
        }
        match overfull(model, peers, &steps) {
            None => best = Some((cost, steps)),
            Some(peer) => {
                let bit = 1u64 << (peer % 64);
                if (kept | unused) & bit == 0 {
                    open.push((kept | bit, unused));
                    open.push((kept, unused | bit));
                }
            }
        }
    }
    best.map(|(_, steps)| steps).ok_or_else(|| anyhow!("no peers can serve {model}"))
}

/// A peer whose new parts do not fit once the parts this route uses are kept.
fn overfull(model: &str, peers: &[Candidate], steps: &[Step]) -> Option<usize> {
    steps.iter().filter(|s| s.held.is_none()).map(|s| s.peer).find(|&p| {
        let mine = || steps.iter().filter(move |s| s.peer == p);
        let need: u64 = mine().filter(|s| s.held.is_none()).map(|s| part_mb(&peers[p].info, s.end - s.start)).sum();
        let used: u64 = peers[p].pong.held.iter()
            .filter(|h| h.ready && !h.busy && h.model == model && mine().any(|s| (s.start, s.end) == (h.start, h.end)))
            .map(|h| h.megabytes)
            .sum();
        need + used > peers[p].reachable_mb()
    })
}

/// The peers that may be asked to load layers. Speed alone would leave out the only ones
/// with room; room alone, the quick ones.
fn to_load(peers: &[Candidate], token_s: f64) -> Vec<usize> {
    // Time for the smallest part, with the trips to it for every word written.
    let quick = |p: usize| peers[p].slowdown() * f64::from(CUT) * token_s + peers[p].delay * TYPICAL.1;
    let mut order: Vec<usize> = (0..peers.len()).collect();
    order.sort_by(|&a, &b| {
        quick(a).total_cmp(&quick(b))
            .then(peers[b].reachable_mb().cmp(&peers[a].reachable_mb()))
            .then(peers[a].id.cmp(&peers[b].id))
    });
    let mut rest = order.split_off(QUICKEST.min(order.len()));
    // A stable sort: of equal room, the quicker one comes first.
    rest.sort_by_key(|&p| std::cmp::Reverse(peers[p].reachable_mb()));
    order.extend(rest.into_iter().take(LARGEST));
    order
}

/// Dynamic programming over layer positions.
fn plan(model: &str, peers: &[Candidate], kept: u64, unused: u64, cut: &Cut) -> Result<Option<(Cost, Vec<Step>)>> {
    let info = &peers.first().ok_or_else(|| anyhow!("no peer offers {model}"))?.info;
    let layers = info.layers;
    let token_s = info.prompt_s * TYPICAL.0 + info.token_s * TYPICAL.1;
    // Compute time plus travel. The first peer is reached once per answer; every part after it
    // adds a trip for each word written. The asker's own ping stands in for the delay
    // between the peers themselves, which is not measured.
    let time = |p: usize, start: u32, end: u32| {
        let trips = if start > 0 { TYPICAL.1 } else { 1.0 };
        peers[p].slowdown() * f64::from(end - start) * token_s + peers[p].delay * trips
    };
    let room_of = |p: usize| {
        let ours: u64 = peers[p].pong.held.iter().filter(|h| h.ready && !h.busy && h.model == model).map(|h| h.megabytes).sum();
        peers[p].reachable_mb().saturating_sub(if kept & (1 << (p % 64)) != 0 { ours } else { 0 })
    };
    let mut held: HashMap<u32, Vec<(usize, &Held)>> = HashMap::new();
    let mut covered = vec![false; layers as usize];
    for (p, candidate) in peers.iter().enumerate() {
        for part in candidate.pong.held.iter().filter(|h| h.model == model && h.start < h.end && h.end <= layers) {
            if unused & (1 << (p % 64)) == 0 {
                held.entry(part.start).or_default().push((p, part));
            }
            covered[part.start as usize..part.end as usize].fill(true);
        }
    }
    let room = to_load(peers, token_s);
    // (layers done, bit set of peers asked to load, first and last peer) -> (cost, steps)
    // The peers matter only when some links are cut; otherwise they are left at 0.
    let ends = |steps: &[Step]| match (cut.is_empty(), steps.first(), steps.last()) {
        (false, Some(first), Some(last)) => (first.peer + 1, last.peer + 1),
        _ => (0, 0),
    };
    let mut best: BTreeMap<(u32, u16, (usize, usize)), (Cost, Vec<Step>)> = BTreeMap::new();
    best.insert((0, 0, (0, 0)), ((0, 0, 0, 0.0), Vec::new()));
    for position in 0..layers {
        let all = (usize::MAX, usize::MAX);
        let here: Vec<_> = best.range((position, 0, (0, 0))..=(position, u16::MAX, all)).map(|(k, v)| (k.1, v.clone())).collect();
        for (loading, (cost, steps)) in here {
            let mut options: Vec<(Cost, u16, Step)> = Vec::new();
            for &(p, part) in held.get(&position).into_iter().flatten() {
                let wait = u32::from(part.busy || !part.ready);
                options.push(((0, 0, wait, time(p, part.start, part.end)), loading,
                              Step { peer: p, start: part.start, end: part.end, held: Some(part.clone()) }));
            }
            if position % CUT == 0 {
                for end in (position + 1..=layers).filter(|e| e % CUT == 0 || *e == layers) {
                    let copies = covered[position as usize..end as usize].iter().filter(|c| **c).count() as u32;
                    for (bit, &p) in room.iter().enumerate() {
                        if loading & (1 << bit) == 0 && part_mb(info, end - position) <= room_of(p) {
                            options.push(((copies, end - position, 0, time(p, position, end)), loading | (1 << bit),
                                          Step { peer: p, start: position, end, held: None }));
                        }
                    }
                }
            }
            for (extra, now, step) in options {
                let total = (cost.0 + extra.0, cost.1 + extra.1, cost.2 + extra.2, cost.3 + extra.3);
                if steps.last().is_some_and(|l: &Step| cut.contains(&(l.peer, step.peer))) {
                    continue;
                }
                let mut path = steps.clone();
                path.push(step);
                // The first device also sends straight to the last one.
                if path.len() > 2 && path[path.len() - 1].end == layers
                    && cut.contains(&(path[0].peer, path[path.len() - 1].peer)) {
                    continue;
                }
                let key = (path[path.len() - 1].end, now, ends(&path));
                if best.get(&key).is_none_or(|(old, _)| cheaper(&total, old)) {
                    best.insert(key, (total, path));
                }
            }
        }
    }
    Ok(best.range((layers, 0, (0, 0))..=(layers, u16::MAX, (usize::MAX, usize::MAX)))
        .map(|(_, v)| v)
        .reduce(|a, b| if cheaper(&b.0, &a.0) { b } else { a })
        .cloned())
}

pub fn key(model: &str) -> String {
    format!("llmms/model/{model}")
}

/// Most claims checked against Hugging Face for one question.
const CHECKS: usize = 24;

struct Offered {
    models: HashMap<String, Vec<String>>,
    checksums: HashMap<String, HashSet<String>>,
}

/// Everyone with a model that Select can judge provides this key.
pub const CATALOG: &str = "llmms/catalog";

impl Node {
    /// The ModelDB name Hugging Face bears out for this file: the repository it is said to
    /// come from lists exactly this checksum. It does not prove what a peer computes with,
    /// only that its label is not simply made up.
    async fn proven(self: &Arc<Self>, source: String, sha256: String) -> Option<String> {
        let key = (source.clone(), sha256.clone());
        if let Some((name, until)) = self.confirmed.lock().expect("confirmed").get(&key)
            && *until > Instant::now()
        {
            return name.clone();
        }
        let known = self.selector.as_ref()?.table.models.clone();
        let asked = tokio::task::spawn_blocking(move || crate::hub::confirm(&source, &sha256, &known));
        // An answer is kept for the run; no answer is asked for again after a minute.
        let (name, keep) = match tokio::time::timeout(Duration::from_secs(15), asked).await {
            Ok(Ok(Ok(found))) => (found.and_then(|f| f.1), Duration::from_secs(24 * 3600)),
            _ => (None, Duration::from_secs(60)),
        };
        self.confirmed.lock().expect("confirmed").insert(key, (name.clone(), Instant::now() + keep));
        name
    }

    /// ModelDB name -> the file names it is offered under (the most widely held first), for
    /// the models that live peers offer; and for each file name the checksums that stand for
    /// that model. In the open network what strangers claim is checked first.
    async fn offered(self: &Arc<Self>) -> Result<Offered> {
        let mut providers = self.net.providers(CATALOG).await?;
        if !providers.contains(&self.net.me) {
            providers.push(self.net.me);
        }
        let providers = some_of(providers, self.net.me);
        let pings = providers.iter().map(|&id| self.call(id, None, Request::Ping));
        // (name, checksum, ModelDB name claimed, repository claimed, one of our own)
        let mut claims = Vec::new();
        for (id, reply) in providers.iter().zip(join_all(pings).await) {
            let Ok(Reply::Pong(pong)) = reply else { continue };
            let trusted = !self.open || *id == self.net.me;
            let taken = self.trust_names;
            claims.extend(pong.models.into_iter().filter(|(_, i)| i.catalog_id.is_some()).take(200)
                .map(|(name, i)| (name, i.sha256, i.catalog_id, i.source, trusted || (taken && i.whole))));
        }
        let mut unproven: Vec<(String, String)> = claims.iter()
            .filter(|c| !c.4)
            .filter_map(|c| Some((c.3.clone()?, c.1.clone())))
            .collect();
        unproven.sort();
        unproven.dedup();
        unproven.truncate(CHECKS);
        let proven: HashMap<String, String> = join_all(unproven.into_iter().map(|(source, sha256)| async move {
            self.proven(source, sha256.clone()).await.map(|name| (sha256, name))
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
        let mut holders: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let mut checksums: HashMap<String, HashSet<String>> = HashMap::new();
        for (name, sha256, claimed, _, trusted) in claims {
            let id = if trusted { claimed } else { proven.get(&sha256).cloned() };
            let Some(id) = id else { continue };
            *holders.entry(id).or_default().entry(name.clone()).or_default() += 1;
            checksums.entry(name).or_default().insert(sha256);
        }
        let models = holders.into_iter().map(|(id, names)| {
            let mut names: Vec<(String, usize)> = names.into_iter().collect();
            names.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            (id, names.into_iter().map(|n| n.0).collect())
        }).collect();
        Ok(Offered { models, checksums })
    }

    /// (file name, ModelDB name or empty) of every model some live peer offers.
    pub async fn offered_models(self: &Arc<Self>) -> Result<Vec<(String, String)>> {
        let mut found: Vec<(String, String)> = self.offered().await?.models.into_iter()
            .flat_map(|(c, names)| names.into_iter().map(move |n| (n, c.clone())))
            .collect();
        found.sort();
        Ok(found)
    }

    /// LLMMS Select over the offered models: file names, best first.
    async fn select(self: &Arc<Self>, question: &str, size_preference: f64)
                    -> Result<(Selection, Vec<String>, Offered)> {
        let selector = self.selector.clone().ok_or_else(|| anyhow!("this node was started without --select"))?;
        let Offered { models: offered, checksums } = self.offered().await?;
        let names: Vec<String> = offered.keys().cloned().collect();
        let question = question.to_string();
        let working: Arc<_> = selector.clone();
        let started = Instant::now();
        let weights = tokio::task::spawn_blocking(move || working.weights(&question)).await??;
        let ranked = selector.table.rank(&weights, &names, size_preference.clamp(0.0, 1.0));
        let order: Vec<String> = ranked.iter().map(|r| r.model.clone()).collect();
        // The checksums that stand for each ModelDB name: those of all its offered files.
        let checksums: HashMap<String, HashSet<String>> = order.iter().map(|id| {
            let all = offered[id].iter().flat_map(|name| checksums.get(name).into_iter().flatten().cloned()).collect();
            (id.clone(), all)
        }).collect();
        let selection = Selection {
            needs: selector.needs(&weights),
            ranked: ranked.into_iter()
                .flat_map(|r| offered[&r.model].iter().map(move |name| (name.clone(), r.score, r.matched, r.coverage)))
                .collect(),
            offered: offered.len(),
            seconds: started.elapsed().as_secs_f64(),
        };
        if selection.ranked.is_empty() {
            bail!("none of the {} offered models has enough benchmark evidence for this question (needs {:?})",
                  selection.offered, selection.needs);
        }
        Ok((selection, order, Offered { models: offered, checksums }))
    }

    /// Ask the DHT who offers the model, ping them all at once, keep one version of it. The
    /// model is a file name, or a ModelDB name (with a "/"): then holders may call the file
    /// what they like. Returns the name a route uses, the file name to show, and the peers.
    ///
    /// With `only` (Select's choice) the peers are those with one of these checksums, whatever
    /// name they claim; `files` are the file names they were offered under.
    async fn lookup(self: &Arc<Self>, model: &str, only: Option<&HashSet<String>>, files: &[String])
                    -> Result<(String, String, Vec<Candidate>)> {
        let canonical = model.contains('/');
        let mut providers = self.net.providers(&key(model)).await?;
        for name in files.iter().take(8) {
            providers.extend(self.net.providers(&key(name)).await?);
        }
        providers.sort();
        providers.dedup();
        let mine = match canonical {
            true => self.pong().models.iter().any(|(_, i)| i.catalog_id.as_deref() == Some(model)),
            false => self.store.file(model).is_some() || self.other.as_ref().is_some_and(|o| o.has(model)),
        };
        if mine && !providers.contains(&self.net.me) {
            providers.push(self.net.me);
        }
        let mut providers = some_of(providers, self.net.me);
        providers.sort();
        let pings = providers.iter().map(|&id| async move {
            let sent = Instant::now();
            let reply = self.call(id, None, Request::Ping).await;
            (id, reply, if id == self.net.me { 0.0 } else { sent.elapsed().as_secs_f64() })
        });
        // Parts of different versions of a file are never mixed: group by version.
        let mut versions: BTreeMap<String, Vec<(String, Candidate)>> = BTreeMap::new();
        for (id, reply, delay) in join_all(pings).await {
            let Ok(Reply::Pong(pong)) = reply else { continue };
            let wanted = |n: &str, i: &ModelInfo| match (only, canonical) {
                (Some(only), _) => only.contains(&i.sha256),
                (None, true) => i.catalog_id.as_deref() == Some(model),
                (None, false) => n == model,
            };
            let found: Vec<(String, ModelInfo)> = pong.models.iter().filter(|(n, i)| wanted(n, i)).take(8).cloned().collect();
            for (name, info) in found {
                if info.layers == 0 || info.layers > 1024 {
                    continue; // a peer's claim, not something to allocate for
                }
                let delay = in_steps(delay);
                let mut pong = pong.clone();
                if canonical {
                    // What this peer holds of its file goes by the version's name.
                    pong.held.retain(|h| h.model == name);
                    pong.held.iter_mut().for_each(|h| h.model = format!("rev:{}", info.revision));
                }
                let group = versions.entry(info.revision.clone()).or_default();
                if !group.iter().any(|(_, c)| c.id == id) {
                    group.push((name, Candidate { id, pong, info, delay }));
                }
            }
        }
        // The version held most widely among those that can be served at all.
        let mut versions: Vec<(String, Vec<(String, Candidate)>)> = versions.into_iter().collect();
        versions.sort_by_key(|v| std::cmp::Reverse(v.1.len()));
        let mut all: Vec<(String, String, Vec<Candidate>)> = versions.into_iter().map(|(revision, group)| {
            let shown = group.iter().map(|(n, _)| n.clone()).min().unwrap_or_default();
            let wire = if canonical { format!("rev:{revision}") } else { model.to_string() };
            (wire, shown, group.into_iter().map(|(_, c)| c).collect())
        }).collect();
        if all.is_empty() {
            bail!("no peer offers {model}");
        }
        let usable = all.iter().position(|(wire, _, peers)| route(wire, peers).is_ok()).unwrap_or(0);
        Ok(all.swap_remove(usable))
    }

    /// The pairs of a route's devices that cannot reach each other. Each device sends to the
    /// next one, and the first also to the last.
    async fn broken_links(self: &Arc<Self>, peers: &[Candidate], steps: &[Step]) -> Vec<(usize, usize)> {
        let mut links: Vec<(usize, usize)> = steps.windows(2).map(|w| (w[0].peer, w[1].peer)).collect();
        if steps.len() > 2 {
            links.push((steps[0].peer, steps[steps.len() - 1].peer));
        }
        links.retain(|&(a, b)| a != b);
        links.sort();
        links.dedup();
        let asked = links.iter().map(|&(a, b)| {
            let request = Request::Reach { address: peers[b].pong.address.clone() };
            self.call(peers[a].id, Some(&peers[a].pong.address), request)
        });
        join_all(asked).await.into_iter().zip(&links)
            .filter(|(reply, _)| !matches!(reply, Ok(Reply::Done(_))))
            .map(|(_, &link)| link)
            .collect()
    }

    /// One try with one route.
    #[allow(clippy::too_many_arguments)]
    async fn serve_once(self: &Arc<Self>, model: &str, question: &Question, deadline: Instant,
                        loaded: &mut Vec<(String, u32, u32)>, cancelled: &mut watch::Receiver<bool>,
                        written: &mut Written, stream: Option<&Stream>,
                        only: Option<&HashSet<String>>, files: &[String]) -> Result<Found> {
        loop {
            let (wire, shown, peers) = self.lookup(model, only, files).await?;
            let model = wire.as_str();
            let mut steps = route(model, &peers)?;
            // Only a chain whose neighbours reach each other will do.
            let mut cut = Cut::new();
            loop {
                let broken = self.broken_links(&peers, &steps).await;
                if broken.is_empty() {
                    break;
                }
                cut.extend(broken);
                steps = route_avoiding(model, &peers, &cut)?;
            }
            let wait = |why: &str| {
                if Instant::now() >= deadline { Err(anyhow!("{why} for {} s", WAIT.as_secs())) } else { Ok(()) }
            };
            if steps.iter().any(|s| s.held.as_ref().is_some_and(|h| !h.ready)) {
                wait("a holder stayed loading")?; // wait for it rather than load a copy
                tokio::time::sleep(Duration::from_millis(300)).await;
                continue;
            }
            // The missing parts are independent, so they load at the same time.
            let loads = steps.iter().filter(|s| s.held.is_none()).map(|step| {
                let (id, address) = (peers[step.peer].id, peers[step.peer].pong.address.clone());
                let keep = steps.iter().filter(|s| s.peer == step.peer)
                    .map(|s| (model.to_string(), s.start, s.end)).collect();
                let request = Request::Load { model: model.into(), start: step.start, end: step.end, keep };
                async move { (id, step.start, step.end, self.call(id, Some(&address), request).await) }
            });
            let (mut replan, mut failure) = (false, None);
            for (id, start, end, reply) in join_all(loads).await {
                match reply {
                    Ok(Reply::Done(text)) if text.starts_with("loaded") => loaded.push((id.to_string(), start, end)),
                    Ok(Reply::Done(text)) if text == "already loading" => replan = true,
                    Ok(Reply::Done(_)) => {}
                    Ok(Reply::Failed { reason, .. }) => failure = Some(format!("peer {id} could not load: {reason}")),
                    Ok(_) => failure = Some(format!("peer {id}: unexpected reply")),
                    Err(error) => failure = Some(format!("peer {id} unreachable: {error}")),
                }
            }
            if let Some(failure) = failure {
                bail!("{failure}");
            }
            if replan {
                wait("another asker's load did not finish")?;
                tokio::time::sleep(Duration::from_millis(300)).await;
                continue;
            }
            let hops: Vec<Hop> = steps.iter()
                .map(|s| Hop { address: peers[s.peer].pong.address.clone(), start: s.start, end: s.end })
                .collect();
            let first = &peers[steps[0].peer];
            let session: u64 = rand::random();
            // Words of another model or version cannot be continued, nor can those of an
            // engine that only takes a conversation.
            if written.model != shown || written.revision != peers[0].info.revision || peers[0].info.whole {
                if stream.is_some() && !written.text.is_empty() {
                    bail!("the answer broke off and cannot be continued by another model");
                }
                *written = Written { model: shown.clone(), revision: peers[0].info.revision.clone(), ..Default::default() };
            }
            let request = Request::Generate { session, model: model.into(), messages: question.messages.clone(),
                                              max_tokens: question.max_tokens, route: hops.clone(),
                                              sampling: question.sampling, guess: question.guess,
                                              done: written.tokens.clone(), from: self.net.me.to_string() };
            let (words, mut arriving) = mpsc::unbounded_channel();
            self.listening.lock().expect("listening").insert(session, (first.id, words));
            let started = Instant::now();
            let address = Some(first.pong.address.as_str());
            let writing = self.call(first.id, address, request);
            tokio::pin!(writing);
            let mut asked_to_stop = false;
            let reply = loop {
                tokio::select! {
                    reply = &mut writing => break reply,
                    Some((tokens, text)) = arriving.recv() => written.add(tokens, &text, stream),
                    // A closed channel without a "true" means nobody can cancel.
                    Ok(()) = async { cancelled.wait_for(|c| *c).await.map(drop) }, if !asked_to_stop => {
                        asked_to_stop = true;
                        let _ = self.call(first.id, address, Request::Cancel { session }).await;
                    }
                }
            };
            self.listening.lock().expect("listening").remove(&session);
            while let Ok((tokens, text)) = arriving.try_recv() {
                written.add(tokens, &text, stream);
            }
            if let Ok(Reply::Answer(answer)) = &reply
                && let Some(rest) = answer.text.get(written.text.len()..)
            {
                written.add(Vec::new(), rest, stream);
            }
            if !matches!(reply, Ok(Reply::Answer(_))) {
                // The first peer may be the one that died: free the other parts ourselves.
                self.end_all(session, model, &hops).await;
            }
            return match reply? {
                Reply::Answer(answer) => Ok(Found {
                    model: shown.clone(),
                    route: steps.iter().map(|s| (peers[s.peer].id.to_string(), s.start, s.end)).collect(),
                    loaded_now: Vec::new(),
                    failed: Vec::new(),
                    selection: None,
                    seconds: started.elapsed().as_secs_f64(),
                    answer,
                }),
                Reply::Failed { peer, reason } => Err(anyhow!("peer {peer}: {reason}")),
                _ => Err(anyhow!("unexpected reply")),
            };
        }
    }

    /// Try the models one at a time: those given, or else Select's ranking.
    pub async fn ask(self: &Arc<Self>, asked: &Question, mut cancelled: watch::Receiver<bool>,
                     stream: Option<Stream>) -> Result<Found> {
        let Question { models, messages, size_preference, sampling, .. } = asked;
        if let Some(s) = sampling
            && !(s.temperature > 0.0 && s.temperature <= 5.0 && s.top_p > 0.0 && s.top_p <= 1.0 && s.top_k >= 0
                 && s.repeat_penalty > 0.0 && s.repeat_penalty <= 5.0)
        {
            bail!("bad sampling values");
        }
        if messages.is_empty() {
            bail!("no messages");
        }
        if let Some(m) = messages.iter().find(|m| !["system", "user", "assistant"].contains(&m.role.as_str())) {
            bail!("unknown role {:?}", m.role);
        }
        // Select judges what is being asked now: the last thing the user said.
        let question = &messages.iter().rev().find(|m| m.role == "user").ok_or_else(|| anyhow!("no user message"))?.content;
        let (selection, models, offered) = match models.is_empty() {
            true => {
                let (selection, order, offered) = self.select(question, *size_preference).await?;
                (Some(selection), order, offered)
            }
            false => (None, models.to_vec(), Offered { models: HashMap::new(), checksums: HashMap::new() }),
        };
        let (mut failed, mut loaded) = (Vec::new(), Vec::new());
        let mut written = Written::default();
        for model in &models {
            let deadline = Instant::now() + WAIT;
            for attempt in 1..=ATTEMPTS {
                if *cancelled.borrow() {
                    bail!("cancelled");
                }
                let only = offered.checksums.get(model);
                let files = offered.models.get(model).map(Vec::as_slice).unwrap_or_default();
                match self.serve_once(model, asked, deadline, &mut loaded, &mut cancelled, &mut written, stream.as_ref(), only, files)
                    .await {
                    Ok(mut found) => {
                        found.failed = failed;
                        found.loaded_now = loaded;
                        found.selection = selection;
                        return Ok(found);
                    }
                    Err(error) => {
                        let text = format!("{error:#}");
                        failed.push(format!("{model} try {attempt}: {text}"));
                        // Trying the same too-long conversation again cannot help.
                        if text.contains("too long") {
                            break;
                        }
                        if text.contains("broke off") {
                            bail!("{}", failed.join(" | "));
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        bail!("no model of the list could answer: {}", failed.join(" | "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer holding nothing, offering a model of 16 layers and 100 MB each.
    fn peer(memory_mb: u64, slowdown: f64, delay: f64) -> Candidate {
        let info = ModelInfo { revision: "r".into(), sha256: String::new(), source: None, layers: 16, megabytes: 1600,
                               kv_kb: 0, prompt_s: 0.0001, token_s: 0.001, calibrated: true, catalog_id: None, whole: false };
        Candidate { id: PeerId::random(), delay, info,
                    pong: Pong { address: String::new(), speed: Some(slowdown), memory_mb, models: Vec::new(), held: Vec::new() } }
    }

    /// The only peers with room are slow ones, behind many fast ones without any.
    #[test]
    fn large_slow_peers_are_considered() {
        let mut peers: Vec<_> = (0..20).map(|_| peer(50, 1.0, 0.001)).collect();
        peers.extend([peer(900, 5.0, 0.001), peer(900, 5.0, 0.001)]);
        let steps = route("m", &peers).expect("the two large peers can serve it together");
        assert!(steps.iter().all(|s| s.peer >= 20));
    }

    /// No peer holds the whole model. A later part is reached for every word, so a slower
    /// peer close by beats a faster one far away.
    #[test]
    fn near_peers_are_considered() {
        let mut peers: Vec<_> = (0..20).map(|_| peer(900, 1.0, 0.15)).collect();
        peers.push(peer(850, 2.0, 0.002));
        let steps = route("m", &peers).expect("a plan");
        assert!(steps.len() == 2 && steps[1].peer == 20, "{steps:?}");
    }

    #[test]
    fn timing_noise_does_not_change_the_plan() {
        assert_eq!(in_steps(0.0004), in_steps(0.0031));
        assert!(in_steps(0.002) < in_steps(0.020));
    }

    /// All three peers are needed: a cut link must change the order, not drop a peer.
    #[test]
    fn a_cut_link_only_changes_the_order() {
        let peers = vec![peer(900, 1.0, 0.001), peer(500, 1.0, 0.001), peer(500, 1.0, 0.001)];
        let first: Vec<_> = route("m", &peers).unwrap().iter().map(|s| s.peer).collect();
        let cut: Cut = [(first[0], first[1])].into();
        let steps = route_avoiding("m", &peers, &cut).expect("another order works");
        assert!(steps.len() == 3 && !steps.windows(2).any(|w| cut.contains(&(w[0].peer, w[1].peer))), "{steps:?}");
    }
}
