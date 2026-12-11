//! The command-line program of the node.
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use llmms_node::{api, engine, hub, net, select, share, wire};
use wire::{Hop, Reply, Request};

const USAGE: &str = "llmms-node keygen FILE
llmms-node serve --models DIR [--listen /ip4/127.0.0.1/tcp/0] [--join ADDR]... [--memory-mb N]
                 [--threads N] [--network-key FILE] [--select DIR]
                 [--identity FILE] [--advertise /ip4/IP/tcp/PORT] [--api 127.0.0.1:PORT]
                 [--allow-origin URL]  (a web page of that site may call --api from this machine's browser)
                 [--public] [--relay-server] [--mdns] [--behind-nat] [--peers FILE]
                 [--fetch SHA256]...   (copy these model files from other devices into --models)
                 [--fetch-both OWNER/REPO/FILE]...  (download from Hugging Face and other devices at once)
                 [--upload-kbps N]     (most others may copy from us per second; 0: no limit)
                 [--engine URL]        (also offer the models of Ollama or vLLM at URL, whole only)
                 [--engine-names FILE] (JSON: engine's model name -> ModelDB name)
                 [--private NAME]...   (do not offer this model of the engine to others)
                 [--trust-names]       (believe others' names for their engines' models)
                 [--no-peer-tools]     (take tool calls only from --join and --tool-peer peers, not from any)
                 [--tool-peer ID]...   (also take tool calls from this one peer)
                 (--public: the open network, no key. A meeting-point server: --public --relay-server)
                                                     (engine folder in LLMMS_ENGINE)
llmms-node select --select DIR QUESTIONS.json     (a list of texts; prints weights and ranking)
llmms-node calibrate --models DIR [--threads N]
llmms-node search WORDS                           (models on Hugging Face)
llmms-node files OWNER/REPO [--select DIR]        (its model files and ModelDB name)
llmms-node download OWNER/REPO FILE --models DIR [--select DIR]
llmms-node id IDENTITY_FILE
llmms-node rank --select DIR CASES.json           (for tests: ranking only)
llmms-node ctl [--network-key FILE] ADDR raw REQUEST-JSON   (for tests)
llmms-node ctl [--network-key FILE] ADDR status
llmms-node ctl [--network-key FILE] ADDR ask auto|MODEL[,MODEL...] QUESTION MAX_TOKENS
                     [--temperature T] [--seed N] [--guess N]
llmms-node ctl [--network-key FILE] ADDR load|unload MODEL START END
llmms-node ctl [--network-key FILE] ADDR generate MODEL QUESTION MAX_TOKENS HOP...   (HOP = ADDR@START:END)";

fn take(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        bail!("{name} needs a value");
    }
    args.remove(i);
    Ok(Some(args.remove(i)))
}

fn load_engine() -> Result<()> {
    llmms_node::load_engine(&std::env::var("LLMMS_ENGINE").context("set LLMMS_ENGINE to the engine library folder")?)
}

fn keygen(path: &str) -> Result<()> {
    use std::io::Write;
    let secret: [u8; 32] = rand::random();
    let hex: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let mut file = llmms_node::system::create_private(std::path::Path::new(path))?;
    write!(file, "/key/swarm/psk/1.0.0/\n/base16/\n{hex}\n")?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let secret = take(&mut args, "--network-key")?.map(|p| net::read_key(&p)).transpose()?;
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(args.get(1).context(USAGE)?),
        // The peer ID a node has with this identity file: what --tool-peer takes.
        Some("id") => {
            let file = args.get(1).context(USAGE)?;
            if !Path::new(file).is_file() {
                bail!("there is no identity file {file}: start the node once first");
            }
            println!("{}", net::identity(file)?.public().to_peer_id());
            Ok(())
        }
        Some("calibrate") => {
            let models = take(&mut args, "--models")?.context("--models DIR")?;
            let threads = take(&mut args, "--threads")?.map_or(Ok(4), |v| v.parse())?;
            load_engine()?;
            engine::calibrate(Path::new(&models), threads)
        }
        Some("search") => {
            for repo in hub::Hub::default().search(args.get(1).context(USAGE)?)? {
                println!("REPO {} downloads {}", repo.id, repo.downloads);
            }
            Ok(())
        }
        Some("files") => {
            let table = take(&mut args, "--select")?;
            let details = hub::Hub::default().details(args.get(1).context(USAGE)?)?;
            if let Some(folder) = table {
                load_engine()?;
                let known = select::Selector::open(Path::new(&folder))?.table.models.clone();
                println!("MODELDB {}", hub::catalog_id(&details, &known).unwrap_or_default());
            }
            println!("LICENSE {} gated {} base {}", details.license, details.gated, details.base.join(","));
            for file in details.files {
                println!("FILE {} {} {}", file.name, file.size, file.sha256);
            }
            Ok(())
        }
        Some("download") => {
            let models = take(&mut args, "--models")?.context("--models DIR")?;
            let table = take(&mut args, "--select")?;
            let [_, repo, name] = &args[..] else { bail!("{USAGE}") };
            let hub = hub::Hub::default();
            let details = hub.details(repo)?;
            let file = details.files.iter().find(|f| f.name == *name).context("the repository has no such model file")?;
            let path = hub.download(repo, file, Path::new(&models), &Default::default(), &|_| {})?;
            let mut about = serde_json::json!({"source": repo});
            if let Some(folder) = table {
                load_engine()?;
                if let Some(id) = hub::catalog_id(&details, &select::Selector::open(Path::new(&folder))?.table.models) {
                    about["catalog_id"] = id.into();
                }
            }
            std::fs::write(path.with_extension("model.json"), about.to_string())?;
            println!("SAVED {} {about}", path.display());
            Ok(())
        }
        Some("rank") => {
            #[derive(serde::Deserialize)]
            struct Case { weights: Vec<f64>, offered: Vec<String>, size_preference: f64 }
            let folder = take(&mut args, "--select")?.context("--select DIR")?;
            load_engine()?;
            let selector = select::Selector::open(Path::new(&folder))?;
            let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(args.get(1).context(USAGE)?)?)?;
            for case in cases {
                let ranked: Vec<_> = selector.table.rank(&case.weights, &case.offered, case.size_preference)
                    .into_iter().map(|r| (r.model, r.score)).collect();
                println!("{}", serde_json::to_string(&ranked)?);
            }
            Ok(())
        }
        Some("select") => {
            let folder = take(&mut args, "--select")?.context("--select DIR")?;
            load_engine()?;
            let selector = select::Selector::open(Path::new(&folder))?;
            let questions: Vec<String> = serde_json::from_slice(&std::fs::read(args.get(1).context(USAGE)?)?)?;
            for question in questions {
                let started = std::time::Instant::now();
                let weights = selector.weights(&question)?;
                let seconds = started.elapsed().as_secs_f64();
                let top: Vec<String> = selector.table.rank(&weights, &selector.table.models, select::SIZE_PREFERENCE)
                    .into_iter().map(|r| r.model).collect();
                println!("{}", serde_json::json!({"weights": weights, "top": top, "seconds": seconds}));
            }
            Ok(())
        }
        Some("serve") => {
            let mut settings = llmms_node::Settings { network_key: secret, ..Default::default() };
            // A node without --models only asks and routes.
            settings.models = take(&mut args, "--models")?.map(Into::into);
            if let Some(listen) = take(&mut args, "--listen")? {
                settings.listen = listen;
            }
            if let Some(memory) = take(&mut args, "--memory-mb")? {
                settings.memory_mb = memory.parse()?;
            }
            settings.threads = take(&mut args, "--threads")?.map(|v| v.parse()).transpose()?;
            settings.select = take(&mut args, "--select")?.map(Into::into);
            let api = take(&mut args, "--api")?;
            let page = take(&mut args, "--allow-origin")?;
            settings.advertise = take(&mut args, "--advertise")?;
            settings.identity = take(&mut args, "--identity")?.map(Into::into);
            while let Some(address) = take(&mut args, "--join")? {
                settings.join.push(address);
            }
            settings.peers_file = take(&mut args, "--peers")?.map(Into::into);
            settings.engine = take(&mut args, "--engine")?;
            while let Some(name) = take(&mut args, "--private")? {
                settings.engine_private.push(name);
            }
            if let Some(file) = take(&mut args, "--engine-names")? {
                settings.engine_names = serde_json::from_slice(&std::fs::read(&file)?).with_context(|| format!("bad {file}"))?;
            }
            while let Some(id) = take(&mut args, "--tool-peer")? {
                settings.tool_peers.push(id);
            }
            settings.upload_kbps = take(&mut args, "--upload-kbps")?.map_or(Ok(0), |v| v.parse())?;
            for (name, flag) in [("--public", &mut settings.open), ("--relay-server", &mut settings.relay_server),
                                 ("--mdns", &mut settings.mdns), ("--behind-nat", &mut settings.behind_nat),
                                 ("--trust-names", &mut settings.trust_names),
                                 ] {
                if let Some(i) = args.iter().position(|a| a == name) {
                    args.remove(i);
                    *flag = true;
                }
            }
            if let Some(i) = args.iter().position(|a| a == "--no-peer-tools") {
                args.remove(i);
                settings.peer_tools = false;
            }
            let mut both = Vec::new();
            while let Some(wanted) = take(&mut args, "--fetch-both")? {
                let (repo, name) = wanted.rsplit_once('/').context("--fetch-both OWNER/REPO/FILE")?;
                both.push((repo.to_string(), name.to_string()));
            }
            let mut fetch = Vec::new();
            while let Some(sha256) = take(&mut args, "--fetch")? {
                fetch.push(sha256);
            }
            if args.len() > 1 {
                bail!("unknown argument {}", args[1]);
            }
            let folder = settings.models.clone();
            if (!fetch.is_empty() || !both.is_empty()) && folder.is_none() {
                bail!("--fetch needs --models");
            }
            load_engine()?;
            let node = llmms_node::start(settings).await?;
            println!("LISTENING {}", node.net.address.read().expect("address"));
            if let Some(address) = api {
                println!("API http://{}", api::start(node.clone(), &address, page.as_deref()).await?);
            }
            for (repo, name) in both {
                let folder = folder.clone().expect("checked");
                let node = node.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await; // meet the others first
                    let devices = std::sync::atomic::AtomicUsize::new(0);
                    let result = async {
                        let hub = std::sync::Arc::new(hub::Hub::default());
                        let details = tokio::task::block_in_place(|| hub.details(&repo))?;
                        let file = details.files.iter().find(|f| f.name == name).context("the repository has no such model file")?;
                        let path = node.download(hub, &repo, file, &folder, true, true, &Default::default(), &|_, _, n| {
                            devices.fetch_max(n, std::sync::atomic::Ordering::Relaxed);
                        }).await?;
                        node.add_model(&path, None, &repo, true).await
                    }
                    .await;
                    match result {
                        Ok(name) => println!("FETCHED {name} from Hugging Face and {} devices", devices.into_inner()),
                        Err(error) => println!("FETCH-FAILED {name} {error:#}"),
                    }
                });
            }
            for sha256 in fetch {
                let folder = folder.clone().expect("checked");
                let node = node.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await; // meet the others first
                    let devices = std::sync::atomic::AtomicUsize::new(0);
                    let want = share::Want { sha256: sha256.clone(), shared: true, source: None, keep_as: None, hub: None, readers: None };
                    let result = async {
                        let path = node.fetch_file(&want, &folder, &Default::default(), &|_, _, n| {
                            devices.fetch_max(n, std::sync::atomic::Ordering::Relaxed);
                        }).await?;
                        node.add_model(&path, None, "another device", true).await
                    }
                    .await;
                    match result {
                        Ok(name) => println!("FETCHED {name} from {} devices", devices.into_inner()),
                        Err(error) => println!("FETCH-FAILED {sha256} {error:#}"),
                    }
                });
            }
            std::future::pending().await
        }
        Some("ctl") => ctl(&args[1..], secret).await,
        _ => bail!("{USAGE}"),
    }
}

fn user(content: &str) -> wire::Message {
    wire::Message { role: "user".into(), content: content.into(), ..Default::default() }
}

async fn ctl(args: &[String], secret: Option<libp2p::pnet::PreSharedKey>) -> Result<()> {
    let mut args = args.to_vec();
    let temperature = take(&mut args, "--temperature")?.map(|v| v.parse::<f32>()).transpose()?;
    let seed = take(&mut args, "--seed")?.map(|v| v.parse::<u32>()).transpose()?;
    let guess: usize = take(&mut args, "--guess")?.map_or(Ok(0), |v| v.parse())?;
    let sampling = temperature.filter(|t| *t != 0.0).map(|temperature| wire::Sampling {
        temperature, top_p: 0.95, top_k: 40, repeat_penalty: 1.0, seed: seed.unwrap_or_else(rand::random),
    });
    let [address, command, rest @ ..] = &args[..] else { bail!("{USAGE}") };
    let request = match (command.as_str(), rest) {
        ("raw", [json]) => serde_json::from_str(json)?,
        ("status", []) => Request::Ping,
        ("load", [model, start, end]) => {
            Request::Load { model: model.clone(), start: start.parse()?, end: end.parse()?, keep: Vec::new(), context: 0 }
        }
        ("unload", [model, start, end]) => Request::Unload { model: model.clone(), start: start.parse()?, end: end.parse()? },
        ("ask", [models, question, max_tokens]) => Request::Ask {
            models: models.split(',').filter(|m| *m != "auto").map(String::from).collect(),
            size_preference: select::SIZE_PREFERENCE,
            messages: vec![user(question)],
            max_tokens: max_tokens.parse()?,
            sampling,
            guess,
            tools: None,
            think: None,
        },
        ("generate", [model, question, max_tokens, hops @ ..]) => {
            let route = hops.iter().map(|h| {
                let (address, range) = h.rsplit_once('@').context("HOP = ADDR@START:END")?;
                let (start, end) = range.split_once(':').context("HOP = ADDR@START:END")?;
                Ok(Hop { address: address.into(), start: start.parse()?, end: end.parse()? })
            }).collect::<Result<Vec<_>>>()?;
            Request::Generate { context: 0, session: rand::random(), model: model.clone(), messages: vec![user(question)],
                                max_tokens: max_tokens.parse()?, route, sampling, guess, done: Vec::new(),
                                from: String::new(), tools: None, think: None }
        }
        _ => bail!("{USAGE}"),
    };
    let client = net::start(net::Options { secret, ..Default::default() })?;
    let reply = client.net.send(address, request).await.map_err(|e| anyhow!("cannot reach the node: {e}"))?;
    let print = |a: &wire::Answer| {
        println!("TEXT {:?}", a.text);
        println!("TOKENS {:?}", a.tokens);
        println!("PROMPT_TOKENS {}", a.prompt_tokens);
        if a.guessed > 0 {
            println!("GUESSED {} right {}", a.guessed, a.guessed_right);
        }
        println!("TIMING prompt_ms {:.1} per_token_ms {:.2}", a.prompt_ms, a.per_token_ms);
        for s in &a.spent {
            println!("SPENT {} layers {} compute_ms {:.1}", s.peer, s.layers, s.micros as f64 / 1000.0);
        }
    };
    match reply {
        Reply::Done(text) => println!("OK {text}"),
        Reply::Pong(p) => {
            println!("PEER {} memory {} MB", net::peer_of(address)?.1, p.memory_mb);
            println!("SPEED {}", p.speed.map_or("unknown".into(), |s| format!("{s:.2}")));
            for (name, i) in p.models {
                println!("FILE {name} {} layers {} MB calibrated {} sha256 {}", i.layers, i.megabytes, i.calibrated, i.sha256);
            }
            for h in p.held {
                println!("HELD {} {}:{} {} MB {} sessions {}", h.model, h.start, h.end, h.megabytes,
                         if h.ready { "ready" } else { "loading" }, u8::from(h.busy));
            }
        }
        Reply::Answer(answer) => print(&answer),
        Reply::Found(f) => {
            if let Some(s) = f.selection {
                println!("NEEDS {}", s.needs.iter().map(|(c, w)| format!("{c} {w:.2}")).collect::<Vec<_>>().join(", "));
                println!("OFFERED {}", s.offered);
                for (model, score, matched, coverage) in s.ranked {
                    println!("RANKED {model} score {score:.3} match {matched:.3} coverage {coverage:.3}");
                }
                println!("SELECT_SECONDS {:.3}", s.seconds);
            }
            println!("MODEL {}", f.model);
            for (peer, start, end) in f.route {
                println!("ROUTE {peer} {start}:{end}");
            }
            for (peer, start, end) in f.loaded_now {
                println!("LOADED {peer} {start}:{end}");
            }
            for failure in f.failed {
                println!("TRIED {failure}");
            }
            println!("SECONDS {:.3}", f.seconds);
            print(&f.answer);
        }
        Reply::Failed { peer, reason } => {
            println!("FAILED {peer} {reason}");
            std::process::exit(2);
        }
        Reply::Token { tokens, .. } => println!("TOKEN {:?}", tokens.first()),
        Reply::Offer(o) => println!("OFFER {} {} bytes, {} of {} pieces", o.file, o.size,
                                    o.have.iter().filter(|h| **h).count(), o.pieces.len()),
        Reply::Chunk(bytes) => println!("CHUNK {} bytes", bytes.len()),
    }
    Ok(())
}
