//! LLM-MS+ node in Rust: Lookup over a libp2p DHT, parts of models loaded and unloaded
//! where needed, a route sent with each request, and LLMMS Select on the asking node.
//! The command-line program and an app both start a node with `start`.
pub mod api;
pub mod engine;
pub mod hub;
pub mod library;
pub mod lookup;
pub mod net;
pub mod other;
pub mod select;
pub mod serve;
pub mod share;
pub mod system;
pub mod wire;

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};

pub fn load_engine(folder: &str) -> Result<()> {
    let files = system::ENGINE;
    // SAFETY: the folder holds the Skippy 0.80.0 runtime bundle that matches these bindings.
    unsafe { skippy_ffi::load_native_runtime_libraries(files.map(|f| format!("{folder}/{f}")))? };
    Ok(())
}

pub struct Settings {
    /// None: the node holds no model and only asks and routes.
    pub models: Option<PathBuf>,
    pub listen: String,
    pub advertise: Option<String>,
    pub join: Vec<String>,
    pub memory_mb: u64,
    pub threads: Option<u32>,
    /// Select's data; without it the model has to be named.
    pub select: Option<PathBuf>,
    pub network_key: Option<libp2p::pnet::PreSharedKey>,
    /// File that keeps the peer id over restarts.
    pub identity: Option<PathBuf>,
    /// Join without a network key although others can reach us: the open, global network.
    pub open: bool,
    pub mdns: bool,
    pub relay_server: bool,
    pub behind_nat: bool,
    /// Where peers met earlier are remembered.
    pub peers_file: Option<PathBuf>,
    /// Kilobytes per second others may take from us when copying model files; 0: no limit.
    pub upload_kbps: u64,
    /// Another engine on this machine whose models are offered too, whole only.
    pub engine: Option<String>,
    /// What that engine calls a model -> its ModelDB name, for Select.
    pub engine_names: std::collections::HashMap<String, String>,
    /// Models of that engine that are not offered to others.
    pub engine_private: Vec<String>,
    /// Believe the ModelDB names others give for their engines' models, which nothing can check.
    pub trust_names: bool,
    /// Take tool calls from any peer, not only from the nodes joined through.
    pub peer_tools: bool,
    /// Single peers whose tool calls are taken (--tool-peer).
    pub tool_peers: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { models: None, listen: "/ip4/127.0.0.1/tcp/0".into(), advertise: None, join: Vec::new(),
                   memory_mb: 2048, threads: None, select: None, network_key: None, identity: None,
                   open: false, mdns: false, relay_server: false, behind_nat: false, peers_file: None, upload_kbps: 0,
                   engine: None, engine_names: Default::default(), trust_names: false, engine_private: Vec::new(),
                   peer_tools: true, tool_peers: Vec::new() }
    }
}

/// Join the network and serve it until the program ends. The engine must be loaded, and
/// this must run inside a tokio runtime.
pub async fn start(settings: Settings) -> Result<Arc<serve::Node>> {
    let Settings { models, listen, advertise, join, memory_mb, threads, select, network_key, identity,
                   open, mdns, relay_server, behind_nat, peers_file, upload_kbps, engine, engine_names, trust_names, engine_private,
                   peer_tools, tool_peers } = settings;
    // Letting strangers in must be said, not happen by forgetting the key.
    if network_key.is_none() && !open && !listen.starts_with("/ip4/127.") {
        bail!("--network-key is required when listening beyond 127.0.0.1 (make one with keygen), or --public");
    }
    // More compute threads than cores makes them wait on each other: very slow.
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get() as u32);
    let files = models.map(|m| engine::scan(&m)).transpose()?.unwrap_or_default();
    let selector = select.map(|d| select::Selector::open(&d)).transpose()?.map(Arc::new);
    let store = engine::Store::new(files, memory_mb, threads.unwrap_or(cores.min(4)));
    let keys = identity.map(|p| net::identity(&p.to_string_lossy())).transpose()?;
    let mut seeds: std::collections::HashSet<_> =
        join.iter().filter_map(|a| net::peer_of(a).ok()).map(|(_, peer)| peer).collect();
    for id in tool_peers {
        seeds.insert(id.parse().map_err(|_| anyhow::anyhow!("--tool-peer needs a peer ID, not {id:?}"))?);
    }
    let mut started = net::start(net::Options {
        listen: Some(&listen), advertise: advertise.as_deref(), join: &join, secret: network_key, keys,
        mdns, nat: open, behind_nat, relay_server, peers_file,
    })?;
    tokio::time::timeout(Duration::from_secs(30), started.address).await
        .context("no address: is the relay reachable?")?.context("could not listen")?;
    // Listening on every interface reports them one by one; wait for all of them.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let node = Arc::new(serve::Node { net: started.net, store, selector, running: Default::default(),
                                      open, busy_with: Default::default(),
                                      listening: Default::default(), fetching: Default::default(), confirmed: Default::default(),
                                      upload: (upload_kbps * 1024).into(),
                                      upload_next: std::time::Instant::now().into(),
                                      secrets: Default::default(),
                                      other: engine.map(|url| {
                                          let other = other::Other::new(&url, engine_names);
                                          engine_private.iter().for_each(|name| other.share(name, false));
                                          Arc::new(other)
                                      }),
                                      trust_names, seeds, peer_tools });
    let announcer = node.clone();
    tokio::spawn(async move {
        // Soon after joining, when the first peers are known, then regularly.
        let mut wait = 300;
        loop {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            announcer.announce().await;
            wait = (wait * 3).min(20_000);
        }
    });
    // For tests only: pretend to be this many milliseconds (round trip) away.
    let delay = std::env::var("LLMMS_TEST_DELAY_MS").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis);
    let serving = node.clone();
    tokio::spawn(async move {
        while let Some(incoming) = started.incoming.recv().await {
            let node = serving.clone();
            let from = incoming.from;
            let (request, answer) = incoming.split();
            tokio::spawn(async move {
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                answer(node.handle(from, request).await).await
            });
        }
    });
    Ok(node)
}
