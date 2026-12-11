//! libp2p: Kademlia and identify to know peers, one request-response protocol for the work.
//! For the global network also: mDNS (devices on the same local network), AutoNAT (can others
//! reach us?), circuit relay and hole punching (for devices behind routers).
//! One task owns the swarm; everything else talks to it through `Net`.
use std::{collections::HashMap, str::FromStr, sync::{Arc, RwLock}, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use futures::{AsyncRead, AsyncWrite, StreamExt, future::Either};
use libp2p::{
    Multiaddr, PeerId, StreamProtocol, Transport,
    autonat,
    core::{muxing::StreamMuxerBox, transport::{Boxed, OrTransport, timeout::TransportTimeout}, upgrade},
    dcutr, identity, kad, mdns, noise,
    multiaddr::Protocol,
    pnet::{PnetConfig, PreSharedKey},
    relay,
    request_response::{self, ProtocolSupport},
    swarm::{NetworkBehaviour, SwarmEvent, behaviour::toggle::Toggle},
    tcp, yamux,
};
use tokio::sync::{mpsc, oneshot};

use crate::wire::{Reply, Request};

/// Activations of a long prompt are far larger than the library's 1 MB default.
const LIMIT: u64 = 64 << 20;
/// Messages in flight with one peer. The libraries' defaults (100 and 512) were reached by a
/// few hundred questions at once; a refused ping then hid a holder and a copy was loaded.
const STREAMS: usize = 4096;
/// Longest any request may take; each kind of request also has its own shorter limit.
const TIMEOUT: Duration = Duration::from_secs(3600);

type Codec = request_response::cbor::codec::Codec<Request, Reply>;

#[derive(NetworkBehaviour)]
struct Behaviour {
    work: request_response::Behaviour<Codec>,
    dht: kad::Behaviour<kad::store::MemoryStore>,
    identify: libp2p::identify::Behaviour,
    mdns: Toggle<mdns::tokio::Behaviour>,
    autonat: Toggle<autonat::Behaviour>,
    relay: relay::client::Behaviour,
    /// Passing traffic on for devices that cannot be reached: for the meeting-point servers.
    relay_server: Toggle<relay::Behaviour>,
    dcutr: dcutr::Behaviour,
}

type Channel = request_response::ResponseChannel<Reply>;

enum Command {
    Send(Option<Multiaddr>, PeerId, Request, oneshot::Sender<Result<Reply>>),
    Provide(String),
    Unprovide(String),
    Peers(oneshot::Sender<Vec<PeerId>>),
    Providers(String, oneshot::Sender<Vec<PeerId>>),
    /// Ask the DHT for a peer's addresses.
    Resolve(PeerId, oneshot::Sender<()>),
    Answer(Channel, Reply),
    /// How many peers we are connected to.
    Count(oneshot::Sender<usize>),
}

#[derive(Clone)]
pub struct Net {
    pub me: PeerId,
    /// Our own address with the peer id, once listening: what other peers are told.
    pub address: Arc<RwLock<String>>,
    commands: mpsc::Sender<Command>,
}

/// A request from another peer, to be answered once.
pub struct Incoming {
    /// Who sent it: proven by the connection's keys.
    pub from: PeerId,
    pub request: Request,
    channel: Channel,
    commands: mpsc::Sender<Command>,
}

impl Incoming {
    async fn answer(commands: mpsc::Sender<Command>, channel: Channel, reply: Reply) {
        let _ = commands.send(Command::Answer(channel, reply)).await;
    }
    pub fn split(self) -> (Request, impl FnOnce(Reply) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>>) {
        let (commands, channel) = (self.commands, self.channel);
        (self.request, move |reply| Box::pin(Self::answer(commands, channel, reply)))
    }
}

pub fn peer_of(address: &str) -> Result<(Multiaddr, PeerId)> {
    let full: Multiaddr = address.parse().with_context(|| format!("bad address {address}"))?;
    match full.iter().last() {
        Some(Protocol::P2p(peer)) => Ok((full, peer)),
        _ => bail!("the address must end in /p2p/<peer id>: {address}"),
    }
}

fn limit(request: &Request) -> Duration {
    Duration::from_secs(match request {
        Request::Ping => 3,
        Request::Reach { .. } => 8,
        Request::End { .. } | Request::Unload { .. } | Request::Cancel { .. } | Request::Piece { .. }
        | Request::Secret { .. } => 10,
        Request::Run { .. } | Request::Chunk { .. } => 120,
        Request::Offer { .. } => 30,
        Request::Load { .. } => 180,
        Request::Ask { .. } | Request::Generate { .. } => 3600,
    })
}

impl Net {
    async fn once(&self, full: Option<Multiaddr>, peer: PeerId, request: Request) -> Result<Reply> {
        let (tx, rx) = oneshot::channel();
        let time = limit(&request);
        self.commands.send(Command::Send(full, peer, request, tx)).await.map_err(|_| anyhow!("network stopped"))?;
        tokio::time::timeout(time, rx).await.context("timed out")?.context("network stopped")?
    }

    pub async fn send(&self, address: &str, request: Request) -> Result<Reply> {
        let (full, peer) = peer_of(address)?;
        self.once(Some(full), peer, request).await
    }

    /// Reach a peer by its id. A ping that finds no address asks the DHT and tries again.
    pub async fn call(&self, peer: PeerId, address: Option<&str>, request: Request) -> Result<Reply> {
        let full = address.map(peer_of).transpose()?.map(|(full, _)| full);
        let ping = matches!(request, Request::Ping);
        match self.once(full, peer, request).await {
            Err(_) if ping => {
                let (tx, rx) = oneshot::channel();
                self.commands.send(Command::Resolve(peer, tx)).await.map_err(|_| anyhow!("network stopped"))?;
                let _ = tokio::time::timeout(Duration::from_secs(3), rx).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                self.once(None, peer, Request::Ping).await
            }
            other => other,
        }
    }

    /// Stop telling the DHT that we offer this key.
    pub async fn unprovide(&self, key: String) {
        let _ = self.commands.send(Command::Unprovide(key)).await;
    }

    /// Everyone we are connected to now.
    pub async fn peers(&self) -> Vec<PeerId> {
        let (tx, rx) = oneshot::channel();
        if self.commands.send(Command::Peers(tx)).await.is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    /// Tell the DHT that we offer this key.
    pub async fn provide(&self, key: String) {
        let _ = self.commands.send(Command::Provide(key)).await;
    }

    /// Everyone the DHT knows to offer this key: all answers merged, not just the first.
    pub async fn connected(&self) -> usize {
        let (tx, rx) = oneshot::channel();
        if self.commands.send(Command::Count(tx)).await.is_err() {
            return 0;
        }
        rx.await.unwrap_or(0)
    }

    pub async fn providers(&self, key: &str) -> Result<Vec<PeerId>> {
        let (tx, rx) = oneshot::channel();
        self.commands.send(Command::Providers(key.into(), tx)).await.map_err(|_| anyhow!("network stopped"))?;
        Ok(tokio::time::timeout(Duration::from_secs(8), rx).await.context("DHT lookup timed out")??)
    }
}

/// The node's identity, kept in a file so that its address survives a restart.
pub fn identity(path: &str) -> Result<identity::Keypair> {
    use std::io::Write;
    if let Ok(bytes) = std::fs::read(path) {
        return identity::Keypair::from_protobuf_encoding(&bytes).with_context(|| format!("bad identity file {path}"));
    }
    let keys = identity::Keypair::generate_ed25519();
    let mut file = crate::system::create_private(std::path::Path::new(path))
        .with_context(|| format!("create {path}"))?;
    file.write_all(&keys.to_protobuf_encoding()?)?;
    Ok(keys)
}

fn is_web(address: &Multiaddr) -> bool {
    address.iter().any(|p| matches!(p, Protocol::Ws(_) | Protocol::Wss(_)))
}

fn local(address: &Multiaddr) -> bool {
    address.iter().any(|p| matches!(p, Protocol::Ip4(ip) if ip.is_loopback()))
}

/// The QUIC address beside a TCP one: same machine, same port number, over UDP. None for
/// anything else.
fn beside(address: &Multiaddr) -> Option<Multiaddr> {
    let mut parts = address.iter();
    match (parts.next()?, parts.next()?, parts.next()) {
        (ip @ (Protocol::Ip4(_) | Protocol::Ip6(_)), Protocol::Tcp(port), None) =>
            Some(Multiaddr::empty().with(ip).with(Protocol::Udp(port)).with(Protocol::QuicV1)),
        _ => None,
    }
}

fn is_quic(address: &Multiaddr) -> bool {
    address.iter().any(|p| matches!(p, Protocol::QuicV1))
}

/// TCP, then (with a network key) a shared-secret layer that keeps strangers out, or a
/// relayed circuit; both then noise encryption with each peer's own identity. Without a
/// network key also QUIC (over UDP, encrypted by itself), which cannot carry that key.
fn transport(keys: &identity::Keypair, secret: Option<PreSharedKey>, circuits: relay::client::Transport)
             -> Result<Boxed<(PeerId, StreamMuxerBox)>> {
    fn finish<T>(raw: T, keys: &identity::Keypair) -> Result<Boxed<(PeerId, StreamMuxerBox)>>
    where
        T: Transport + Send + Unpin + 'static,
        T::Output: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        T::Error: Send + Sync + 'static,
        T::Dial: Send + 'static,
        T::ListenerUpgrade: Send + 'static,
    {
        let mut streams = yamux::Config::default();
        streams.set_max_num_streams(STREAMS);
        Ok(raw.upgrade(upgrade::Version::V1)
            .authenticate(noise::Config::new(keys)?)
            .multiplex(streams)
            .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)))
            .boxed())
    }
    let open_to_quic = secret.is_none();
    // Names (dns4) are looked up, so that a node can be given as a web host.
    let named = || -> Result<_> {
        Ok(libp2p::dns::tokio::Transport::system(tcp::tokio::Transport::new(tcp::Config::default().nodelay(true)))?)
    };
    let direct = match secret {
        None => {
            // Also over WebSocket: a node behind a web server is reached through its port 443.
            let web = finish(libp2p::websocket::Config::new(named()?), keys)?;
            OrTransport::new(web, finish(named()?, keys)?)
                .map(|either, _| match either { Either::Left(v) | Either::Right(v) => v })
                .boxed()
        }
        Some(key) => finish(named()?.and_then(move |socket, _| PnetConfig::new(key).handshake(socket)), keys)?,
    };
    let secured = OrTransport::new(finish(circuits, keys)?, direct)
        .map(|either, _| match either { Either::Left(v) | Either::Right(v) => v });
    let secured = match open_to_quic {
        false => secured.boxed(),
        true => OrTransport::new(
            libp2p::quic::tokio::Transport::new(libp2p::quic::Config::new(keys))
                .map(|(peer, connection), _| (peer, StreamMuxerBox::new(connection))),
            secured,
        )
        .map(|either, _| match either { Either::Left(v) | Either::Right(v) => v })
        .boxed(),
    };
    // Without a limit, a peer with the wrong key can leave a handshake waiting for ever.
    Ok(TransportTimeout::new(secured, Duration::from_secs(10)).boxed())
}

pub fn read_key(path: &str) -> Result<PreSharedKey> {
    PreSharedKey::from_str(&std::fs::read_to_string(path)?).map_err(|e| anyhow!("bad network key: {e}"))
}

pub struct Started {
    pub net: Net,
    pub incoming: mpsc::Receiver<Incoming>,
    /// The first address we listen on, with our peer id; none for a client.
    pub address: oneshot::Receiver<String>,
}

/// What a node, or a client, starts with.
#[derive(Default)]
pub struct Options<'a> {
    pub listen: Option<&'a str>,
    /// Told to other peers instead of an address we listen on (behind NAT, several interfaces).
    pub advertise: Option<&'a str>,
    pub join: &'a [String],
    pub secret: Option<PreSharedKey>,
    pub keys: Option<identity::Keypair>,
    /// Find devices on the same local network.
    pub mdns: bool,
    /// Ask others whether we can be reached, and use a relay if not.
    pub nat: bool,
    /// Treat this device as unreachable (used by tests, and when AutoNAT is wrong).
    pub behind_nat: bool,
    /// Relay traffic for unreachable devices.
    pub relay_server: bool,
    /// Where peers met earlier are remembered, to find the network again.
    pub peers_file: Option<std::path::PathBuf>,
}

pub fn start(options: Options) -> Result<Started> {
    let Options { listen, advertise, join, secret, keys, mdns: nearby_too, nat, behind_nat, relay_server, peers_file } = options;
    let keys = keys.unwrap_or_else(identity::Keypair::generate_ed25519);
    let me = keys.public().to_peer_id();
    let mut settings = kad::Config::new(StreamProtocol::new("/llmms/kad/1"));
    // A node that left drops out of the DHT after this; live ones renew well before.
    settings.set_provider_record_ttl(Some(Duration::from_secs(120)));
    settings.set_provider_publication_interval(Some(Duration::from_secs(40)));
    settings.set_query_timeout(Duration::from_secs(5));
    // The library keeps only 20 providers per key by default; Lookup needs all of them.
    let mut records = kad::store::MemoryStoreConfig::default();
    records.max_providers_per_key = 1000;
    let mut dht = kad::Behaviour::with_config(me, kad::store::MemoryStore::with_config(me, records), settings);
    if listen.is_some() {
        dht.set_mode(Some(kad::Mode::Server));
    }
    let (circuits, relay_client) = relay::client::new(me);
    // Generous limits: activations are far larger than the library's 128 KiB per circuit.
    let passing = relay::Config {
        max_circuit_bytes: 1 << 30,
        max_circuit_duration: Duration::from_secs(3600),
        max_reservations: 512,
        max_circuits: 256,
        max_circuits_per_peer: 16,
        ..Default::default()
    };
    let nearby = nearby_too.then(|| mdns::tokio::Behaviour::new(mdns::Config::default(), me)).transpose()?;
    let quic_too = secret.is_none();
    let behaviour = Behaviour {
        mdns: nearby.into(),
        autonat: nat.then(|| autonat::Behaviour::new(me, autonat::Config {
            boot_delay: Duration::from_secs(5), ..Default::default()
        })).into(),
        relay: relay_client,
        relay_server: relay_server.then(|| relay::Behaviour::new(me, passing)).into(),
        dcutr: dcutr::Behaviour::new(me),
        work: request_response::Behaviour::with_codec(
            Codec::default().set_request_size_maximum(LIMIT).set_response_size_maximum(LIMIT),
            [(StreamProtocol::new("/llmms/work/2"), ProtocolSupport::Full)],
            request_response::Config::default().with_request_timeout(TIMEOUT).with_max_concurrent_streams(STREAMS),
        ),
        dht,
        identify: libp2p::identify::Behaviour::new(libp2p::identify::Config::new("/llmms/1".into(), keys.public())),
    };
    let config = libp2p::swarm::Config::with_tokio_executor().with_idle_connection_timeout(Duration::from_secs(60));
    let mut swarm = libp2p::Swarm::new(transport(&keys, secret, circuits)?, behaviour, me, config);
    if let Some(listen) = listen {
        let listen: Multiaddr = listen.parse()?;
        swarm.listen_on(listen.clone())?;
        // A UDP port that is taken must not stop the node: TCP is enough.
        if quic_too && let Some(quic) = beside(&listen) && let Err(error) = swarm.listen_on(quic) {
            eprintln!("no QUIC: {error}");
        }
    }
    let mut seeds = Vec::new();
    for address in join {
        // Every seed is tried: one dead seed must not stop a node from joining.
        let (full, peer) = peer_of(address)?;
        swarm.behaviour_mut().dht.add_address(&peer, full.clone());
        let _ = swarm.dial(full.clone());
        seeds.push(full);
    }
    // Peers met earlier: the network can be found again even if the seeds are gone.
    if let Some(known) = peers_file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
        for (full, peer) in known.lines().take(32).filter_map(|l| peer_of(l).ok()) {
            if peer != me {
                swarm.behaviour_mut().dht.add_address(&peer, full.clone());
                let _ = swarm.dial(full);
            }
        }
    }
    let (commands, mut command_rx) = mpsc::channel::<Command>(256);
    let (incoming_tx, incoming) = mpsc::channel(STREAMS);
    let (address_tx, address) = oneshot::channel();
    let own = Arc::new(RwLock::new(String::new()));
    let advertised: Option<Multiaddr> = advertise.map(|a| a.parse()).transpose()?;
    if let Some(a) = &advertised {
        swarm.add_external_address(a.clone());
        if quic_too && let Some(quic) = beside(a) {
            swarm.add_external_address(quic);
        }
        *own.write().expect("address") = format!("{a}/p2p/{me}");
    }
    let own_is_fixed = advertised.is_some();
    let net = Net { me, address: own.clone(), commands: commands.clone() };
    // Behind a router: ask the seeds to pass traffic on to us, and give that address out.
    // Only once connected: asking while the dial is still under way is dropped.
    let mut relayed: HashMap<PeerId, libp2p::core::transport::ListenerId> = HashMap::new();
    tokio::spawn(async move {
        let mut address_tx = Some(address_tx);
        let mut own_is_local = true;
        let mut searches: HashMap<kad::QueryId, (Vec<PeerId>, oneshot::Sender<Vec<PeerId>>)> = HashMap::new();
        let mut resolving: HashMap<kad::QueryId, (PeerId, oneshot::Sender<()>)> = HashMap::new();
        let mut waiting: HashMap<request_response::OutboundRequestId, oneshot::Sender<Result<Reply>>> = HashMap::new();
        // A node reached through a web server cannot tell us our public address or whether
        // others can call us. Assume they cannot, and ask it to pass their calls on.
        let mut hidden = behind_nat || (nat && seeds.iter().any(is_web));
        let mut remember = tokio::time::interval(Duration::from_secs(30));
        // Addresses we dialled and that answered: worth trying again next time.
        let mut good: Vec<String> = Vec::new();
        loop {
            if hidden {
                for (peer, seed) in seeds.iter().filter_map(|s| peer_of(&s.to_string()).ok().map(|(a, p)| (p, a))) {
                    if swarm.is_connected(&peer)
                        && !relayed.contains_key(&peer)
                        && let Ok(listener) = swarm.listen_on(seed.with(Protocol::P2pCircuit))
                    {
                        relayed.insert(peer, listener);
                    }
                }
            }
            tokio::select! {
                _ = remember.tick() => {
                    // A seed that was restarted is joined again.
                    for seed in &seeds {
                        if let Some(Protocol::P2p(peer)) = seed.iter().last() && !swarm.is_connected(&peer) {
                            let _ = swarm.dial(seed.clone());
                        }
                    }
                    if let Some(file) = peers_file.as_ref().filter(|_| !good.is_empty()) {
                        let _ = std::fs::write(file, good.join("\n"));
                    }
                }
                command = command_rx.recv() => match command {
                    Some(Command::Send(full, peer, request, back)) => {
                        if let Some(full) = full { swarm.add_peer_address(peer, full); }
                        let id = swarm.behaviour_mut().work.send_request(&peer, request);
                        waiting.insert(id, back);
                    }
                    Some(Command::Provide(key)) => {
                        let _ = swarm.behaviour_mut().dht.start_providing(kad::RecordKey::new(&key));
                    }
                    Some(Command::Providers(key, back)) => {
                        let id = swarm.behaviour_mut().dht.get_providers(kad::RecordKey::new(&key));
                        searches.insert(id, (Vec::new(), back));
                    }
                    Some(Command::Resolve(peer, back)) => {
                        let id = swarm.behaviour_mut().dht.get_closest_peers(peer);
                        resolving.insert(id, (peer, back));
                    }
                    Some(Command::Answer(channel, reply)) => {
                        let _ = swarm.behaviour_mut().work.send_response(channel, reply);
                    }
                    Some(Command::Unprovide(key)) => swarm.behaviour_mut().dht.stop_providing(&kad::RecordKey::new(&key)),
                    Some(Command::Peers(back)) => { let _ = back.send(swarm.connected_peers().copied().collect()); }
                    Some(Command::Count(back)) => { let _ = back.send(swarm.connected_peers().count()); }
                    None => break,
                },
                event = swarm.select_next_some() => match event {
                    SwarmEvent::ConnectionEstablished { peer_id, endpoint, .. } if endpoint.is_dialer() => {
                        if std::env::var_os("LLMMS_TEST_TRANSPORT").is_some() {
                            let remote = endpoint.get_remote_address();
                            let way = if remote.iter().any(|p| p == Protocol::P2pCircuit) { "relayed" }
                                      else if is_quic(remote) { "quic" } else { "tcp" };
                            eprintln!("CONNECTED {way} {peer_id}");
                        }
                        let mut address = endpoint.get_remote_address().clone();
                        if !matches!(address.iter().last(), Some(Protocol::P2p(_))) {
                            address.push(Protocol::P2p(peer_id));
                        }
                        let address = address.to_string();
                        if !good.contains(&address) {
                            good.insert(0, address);
                            good.truncate(32);
                        }
                    }
                    // Hole punching: did the two sides get a direct connection?
                    SwarmEvent::Behaviour(BehaviourEvent::Dcutr(event)) if std::env::var_os("LLMMS_TEST_TRANSPORT").is_some() => {
                        eprintln!("PUNCH {} {}", if event.result.is_ok() { "direct" } else { "failed" }, event.remote_peer_id);
                    }
                    SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Discovered(found))) => {
                        for (peer, address) in found {
                            swarm.behaviour_mut().dht.add_address(&peer, address.clone());
                            if !swarm.is_connected(&peer) {
                                let _ = swarm.dial(address);
                            }
                        }
                    }
                    SwarmEvent::Behaviour(BehaviourEvent::Autonat(autonat::Event::StatusChanged { new, .. })) => {
                        hidden |= matches!(new, autonat::NatStatus::Private);
                    }
                    SwarmEvent::NewListenAddr { address, .. } => {
                        // The address we hand out stays the TCP one; others learn the QUIC one
                        // from identify, and a connection takes whichever answers first.
                        if is_quic(&address) && !address.iter().any(|p| p == Protocol::P2pCircuit) {
                            if !own_is_fixed && !(hidden && behind_nat) {
                                swarm.add_external_address(address);
                            }
                        } else if address.iter().any(|p| p == Protocol::P2pCircuit) {
                            // Reachable through a relay from now on: tell others that address.
                            swarm.add_external_address(address.clone());
                            let mut full = address.clone();
                            if !matches!(full.iter().last(), Some(Protocol::P2p(p)) if p == me) {
                                full.push(Protocol::P2p(me));
                            }
                            *own.write().expect("address") = full.to_string();
                            own_is_local = false;
                            if let Some(tx) = address_tx.take() { let _ = tx.send(full.to_string()); }
                        } else if !own_is_fixed && !(hidden && behind_nat) {
                            swarm.add_external_address(address.clone());
                            // Listening on every interface reports several addresses: one that
                            // other machines can reach is better than 127.0.0.1.
                            let first = own.read().expect("address").is_empty();
                            if first || (own_is_local && !local(&address)) {
                                own_is_local = local(&address);
                                *own.write().expect("address") = format!("{address}/p2p/{me}");
                            }
                        }
                        // An unreachable node has no address until the relay gives it one.
                        let full = own.read().expect("address").clone();
                        if !full.is_empty() && let Some(tx) = address_tx.take() { let _ = tx.send(full); }
                    }
                    SwarmEvent::Behaviour(BehaviourEvent::Identify(libp2p::identify::Event::Received { peer_id, info, .. })) => {
                        for a in info.listen_addrs { swarm.behaviour_mut().dht.add_address(&peer_id, a); }
                    }
                    SwarmEvent::Behaviour(BehaviourEvent::Dht(kad::Event::OutboundQueryProgressed { id, result, step, .. })) => {
                        match result {
                            kad::QueryResult::GetProviders(result) => {
                                if let (Some((found, _)), Ok(kad::GetProvidersOk::FoundProviders { providers, .. })) =
                                    (searches.get_mut(&id), result) {
                                    for p in providers {
                                        if !found.contains(&p) { found.push(p); }
                                    }
                                }
                                if step.last && let Some((found, back)) = searches.remove(&id) {
                                    let _ = back.send(found);
                                }
                            }
                            kad::QueryResult::GetClosestPeers(result) => {
                                if let (Some((wanted, _)), Ok(ok)) = (resolving.get(&id), result) {
                                    for info in ok.peers.into_iter().filter(|i| i.peer_id == *wanted) {
                                        for a in info.addrs { swarm.add_peer_address(info.peer_id, a); }
                                    }
                                }
                                if step.last && let Some((_, back)) = resolving.remove(&id) {
                                    let _ = back.send(());
                                }
                            }
                            _ => {}
                        }
                    }
                    SwarmEvent::Behaviour(BehaviourEvent::Work(request_response::Event::Message { peer, message, .. })) => match message {
                        request_response::Message::Request { request, channel, .. } => {
                            // try_send: a full queue must never block the network loop.
                            let _ = incoming_tx.try_send(Incoming { from: peer, request, channel, commands: commands.clone() });
                        }
                        request_response::Message::Response { request_id, response } => {
                            if let Some(back) = waiting.remove(&request_id) { let _ = back.send(Ok(response)); }
                        }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Work(request_response::Event::OutboundFailure { request_id, error, .. })) => {
                        if let Some(back) = waiting.remove(&request_id) { let _ = back.send(Err(anyhow!("{error}"))); }
                    }
                    // A lost relay is asked again once its seed is connected.
                    SwarmEvent::ListenerClosed { listener_id, .. } => relayed.retain(|_, l| *l != listener_id),
                    _ => {}
                }
            }
        }
    });
    Ok(Started { net, incoming, address })
}
