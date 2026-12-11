# LLM-MS+ node: working notes

Started 27 Nov 2026, last updated 28 Nov 2026. One place for what the node is, what has
been checked, and what is open.

## Rules that must hold (from the author)
- Every peer runs the same program: Select, Lookup, serving. Search (OUA/MAB) comes later.
- Use what is already held. **Never load a second copy**; load only the missing layers.
- One model at a time: retry, then the next model.
- No fixed chains: any holder of the right layers can take part; the route goes with the request.
- Waiting for a busy holder is better than copying it.
- One unified node in Rust; Python stays as reference. Skippy/llama.cpp is the engine.
- Large data under `/data`. Watch RAM and disk. Do not commit unless asked.
- Plain words in explanations; say honestly what was not tested.
- To use the network a device must itself be a node. A web page is only the UI of the node on
  that same device: no remote screens, no opening the API to other devices.

## How it works
```
question → Select (asking node) → Lookup (DHT + ping) → route → load missing layers → generate
```
| Piece | How | Source |
|---|---|---|
| Network | libp2p: Kademlia provider records, noise encryption, optional shared network key | `net.rs` |
| Select | D2's MiniLM in llama.cpp (C bridge, one vector per token); attention head and ModelDB lite ranking in Rust. Offered models = files with `<name>.model.json` | `select.rs`, `select/` |
| Lookup | every provider pinged; one file revision; dynamic programming over layers (cuts every 4): fewest copies, then fewest loaded layers, then idle holders, then compute time + ping delay; three tries per model, then next | `lookup.rs` |
| Serving | Skippy v0.80.0 as a library; a part serves one request at a time (others queue 60 s, idle session freed after 30 s); learned slowdown per peer; idle parts unloaded for room | `engine.rs`, `serve.rs` |
| Asking | `ctl` over libp2p, or local OpenAI-style HTTP (`--api`) with conversations; hang-up cancels | `api.rs`, `main.rs` |
| Word by word | the writing peer sends new words to the asking node (`Piece`); HTTP streams them (SSE) | `serve.rs`, `api.rs` |
| Sampling | the last part picks with temperature, top-p, top-k, repeat penalty, seed; default greedy | `engine.rs` |
| Death mid-answer | the asker keeps the words received; the new route reads them in one pass and continues. No memory is copied | `lookup.rs` |
| Guessing ahead (opt-in, `guess`) | guesses are the words that followed the same 2-3 words earlier; all parts check them in one trip and roll back wrong ones; greedy only | `serve.rs`, `engine.rs` |

**ModelDB lite**: 12,951 models x 19 capabilities (91,785 scores) + size + open-weight flag,
about 6 MB. The full catalogue has 15,208 models and 591,502 observations; the others have no
eligible evidence for any capability, so Select could never return them.

## Which peers may load layers (2 Dec 2026)
- 12 candidates: the 6 quickest (4-layer compute time plus 64 trips of the asker's ping), then the 6
  with the most room (`to_load` in `lookup.rs`). Before: the 8 fastest, which in a test with few
  large peers often found no plan although one existed.
- Compared on made-up networks with the real planner (`/data/ade3-cache/lookup-check/pick/`,
  `pick.txt`); planning about 10 ms instead of 1 ms. Not measured on real devices.
- The thesis says at most eight, half fastest and half most memory: the node differs on purpose.
- Checked: unit tests 4, `test_lookup.py` 23, `sim.py` 240/240. The rest of `all_tests.sh` not rerun.
- Not committed. Before: `backups/lookup-before-12-candidates-2026-12-02/`.

## Two askers at the same moment (2 Dec 2026)
- Found: two askers wanting the same unloaded model planned differently (timing noise in their own
  pings) and loaded layers twice in 8 of 8 rounds. The older build did the same.
- Fix: delays are counted in steps of 5 ms (`DELAY_STEP`, `lookup.rs`), so equal inputs give equal
  plans and the holder answers "already loading". After: no extra copy in 20 of 20 rounds.
- Still possible when askers really see different delays; "never a second copy" is not guaranteed.
- Test: `/data/ade3-cache/lookup-check/together.py`. Unit 5, `test_lookup` 23, `test_delay` 15,
  `sim` 240/240. Before: `backups/lookup-before-same-plan-2026-12-02/`.

## Windows first run and Models window (2 Dec 2026)
- Author built on Windows (after the script learned to add the Windows SDK) and joined chatucy.
- Windows bug fixed: `hub.rs` resized a file opened append-only ("Access is denied").
- ChatUCY app has a Models window (`frontend/js/p2p-models.js`, `src-tauri/src/models.rs`), per-model
  sharing for files and for Ollama/vLLM models (`--private NAME`, `engine_private`); the page looks
  again after joining and never keeps an old network model list.
- Checked: unit 6, `test_models` 29, `chatucy-build/test_models_ui.py` 7, Windows compile check.

## LIVE on chatucy (2 Dec 2026)
- Installed by the author; joined from this machine through Apache on 443 (secure WebSocket),
  relayed address obtained, 9 Ollama models listed, `llama3.2:1b` answered by name (11 s, first
  load), `auto` chose `stablelm2:1.6b` and answered (3 s). Needed `--trust-names` on the asker.
- Bootstrap line: `/dns4/chatucy.cs.ucy.ac.cy/tcp/443/x-parity-wss/%2Fllmms-p2p/p2p/12D3KooWPXVKkqrwJuJpBpC7qGu3TgwymVHNvaBq1cTUXHq8otje`
- Not yet: web page files on the server, Windows build, a split model across real machines.

## chatucy's processor (2 Dec 2026)
- chatucy is a KVM guest with "QEMU Virtual CPU": no AVX at all; Skippy's ready engine crashed with
  SIGILL in libggml-cpu. The author will not change the VM.
- `build-linux.sh` then builds llama.cpp (pin) + all 113 Skippy patches (top level, then the
  model_support and generated series) with AVX/AVX2/FMA/BMI2/F16C/SSE4.2 off.
- Checked here with PLAIN_ENGINE=1: no AVX-family instructions, same Select top choices (0.035 s vs
  0.009 s), split = whole. Not yet run on chatucy.

## Through a web server (2 Dec 2026)
- The author can never open ports on chatucy. WebSocket (+ DNS) transport added; the node listens on
  127.0.0.1 and advertises `/dns4/chatucy.cs.ucy.ac.cy/tcp/443/x-parity-wss/%2Fllmms-p2p`. Open-network
  nodes whose seed is a web address ask it to relay (`hidden`). Apache cannot tell them their public
  address, so home devices talk through chatucy (author informed).
- `windows/apache.sh` writes only `/etc/apache2/conf-enabled/llmms-node.conf`.
- Checked: `lookup-check/web.py` 6 (real unpacked Apache, plain ws), `test_public` 12, `quic.py`,
  Windows compile check. NOT checked: wss against the real server. App not rebuilt.
- Next: after the author installs on chatucy, join from this machine with the line they give.

## Peer speeds without calibration (2 Dec 2026)
- The reference time is one yardstick from the file size (`SECONDS_PER_MIB`), the same everywhere;
  a peer's slowdown is measured time / yardstick. `rust-costs.json` files are ignored (`calibrate`
  still writes them, to no effect). Differs from the thesis (reference computer).
- Check: `lookup-check/speed.py` 3, unit 6. Full suite NOT rerun (author wants light tests).
  `test_lookup` may expect the old behaviour. ChatUCY app and Windows archive not rebuilt.

## Source copy in the project (2 Dec 2026)
- `llmms/node/` (beside `llmms/desktop/`) is a COPY of what the node needs; develop here on /data,
  then `sh windows/sync-to-project.sh`. The app's Cargo path is `../../node/rust/node`.
  `windows/make-bundle.sh` syncs and packs `llmms/` as the Windows archive.

## Canonical names and Windows (2 Dec 2026)
- Nodes also provide each model under its ModelDB name; Select asks Lookup by that name; routes
  name a file version as `rev:<revision>`, so differently named copies work together.
- System differences live in `src/system.rs`; Windows engine = Skippy's published v0.80.0 runtime.
  `windows/build-windows.ps1`, `windows/make-bundle.sh` -> `dist/llmms-windows.tar.gz`.
  Node and app pass `cargo check --target x86_64-pc-windows-gnu` (tools in
  `/data/ade3-cache/win-check`). Never built with MSVC or run on Windows.
- Open Folder (agent) is hidden while Peer2Peer is on. No voice typing in the Linux app.
- After the fix: trust 9, lookup 23, api 27, e2e 4, public 12, models 29, share 16, node 23, sim 240/240.

## ChatUCY app with the node inside (2 Dec 2026)
- `llmms/desktop/src-tauri` (author's folder; originals in `lookup-check/chatucy-original/src-tauri`):
  keeps the agent commands, adds `p2p.rs`. The node starts at the first Peer2Peer press after a
  native choice: join, or only this device. API on a random local port, allowed for the app's page
  only. Settings window `frontend/js/p2p-desktop.js` (engine, trust, memory, public nodes).
- Build: `sh /data/ade3-cache/chatucy-build/build.sh`; test: `vendor/appsys/run python3 -B
  /data/ade3-cache/chatucy-build/test_app.py` (6 ok). Package `chatucy-build/dist/chatucy-linux.tar.gz`.
- VNC (`run/start.sh`) shows this app now; `run/start-llmms-app.sh` is the old window.
- Server needs the new `js/p2p-desktop.js` too, since `chat.html` loads it.

## chatucy test and frontend (2 Dec 2026)
- Steps for a three-device test: `CHATUCY_TEST.md`. Test logging: `LLMMS_TEST_TRANSPORT=1` prints
  `CONNECTED tcp|quic|relayed` and `PUNCH direct|failed`.
- Author's frontend is in the thesis folder under `llmms/desktop/` (never commit it; its `p2p/`
  pages belong to the demo, do not touch). Its Tauri app may be rewritten freely.
- Peer2Peer APPLIED (author OK, 2 Dec) to `chat.html`, `llm-provider-adapters.js`, `chat-app.js`;
  originals in `lookup-check/chatucy-original/` (they equalled the live files). Author's rule: off = page as before
  (no Auto, no network models); on = Auto (first, selected) plus network models only, never a
  fallback to the server's models. Answers are labelled with the real model.
- Author wants Windows too: WSL2 for now (untried); a native build needs code changes (unix file
  calls in `hub.rs`, `share.rs`, `net.rs`; `.so` names) and a Windows machine.
- Next: Tauri app around the ChatUCY frontend with the node inside (their app may be rewritten);
  then engine/trust switches, "use only this device", canonical name as DHT key.

## Chain links and trusted names (2 Dec 2026)
- Before loading, each device of a planned chain is asked whether it reaches the next one (and the
  first the last). A cut link is forbidden in the planner (`route_avoiding`), the peers stay.
- `--trust-names`: believe others' ModelDB names for their engines' models (off by default: a false
  label would attract questions to that peer).
- Checked: unit 6, `lookup-check/links.py` 3 (6 runs), `trust_names.py` 2.

## Other engines and web pages (2 Dec 2026)
- `--engine URL [--engine-names FILE]`: models of Ollama or vLLM (OpenAI API) on the same machine
  are offered whole (`whole` in the ping), never in a chain with others (`other.rs`). A stranger's
  claim about such a model cannot be checked, so Select in the open network uses only one's own.
  An answer that breaks off cannot be continued. Tried with a stand-in only, not real Ollama/vLLM.
  The app has no switch for it yet.
- API: text sent as parts is accepted, images refused; "auto" listed when the node has Select;
  `--allow-origin URL` lets that one page call it from the same machine's browser.
- Checked: `lookup-check/engine.py` 13, `test_api` 27, `test_lookup` 23, `sim` (see below).
- Open: direct-connections-only helpers need a decision (it would stop the data relay that hidden
  pairs depend on, before hole punching has ever been tried); chain neighbour check; canonical
  name as DHT key; "use only this device"; admin part of the API; app around the ChatUCY frontend.

## Public node and QUIC (2 Dec 2026)
- `meeting-point.sh PUBLIC_IP [--port N] [--memory-mb N] [--api-port N]`: the same program as a
  service; with memory it serves `/var/lib/llmms/models` and runs Select. It prints the TCP and the
  QUIC address; both go in `bootstrap.txt` in the package folder, which the app reads.
- QUIC beside TCP on the same port number (UDP), only without a network key. The address handed out
  stays TCP; after a TCP join about 22% of connections used QUIC on one machine. Program +2.8 MB.
- Checked: `lookup-check/server.py` 5, `quic.py` 7, `test_public` 12, `test_node` 23,
  `test_lookup` 23, `sim` 240/240. Not tried: real service install, public server, routers.

## Author's direction (2 Dec 2026)
- Own DHT only. No Search, scheduler, GPU, tensor parallelism, llama.cpp server: chat only.
- `chatucy` hosts an ordinary node; remote visitors may use it through its web page.
- Task order: public node, QUIC (done); other engines whole-model only (Ollama, vLLM; the ping says
  per model whether it can run layers); direct connections only; chain neighbours can connect;
  real network test; canonical name as DHT key; "use only this device"; API for other UIs.
- Then: a deployment and test document for `chatucy`; later the Tauri app around the ChatUCY
  frontend (needs the author's frontend folder).

## Global network (author, 28 Nov 2026: one network everyone joins; no "create a network")
- Open mode (`--public`, the app's default): no network key, same Kademlia names for everyone.
- Finding each other: meeting points (`SEEDS` in `rust/app/src/main.rs`, **empty: none is hosted
  yet**), mDNS on the local network, and addresses of peers met earlier (`peers.txt`).
- Behind routers: AutoNAT decides, then a relayed address through a meeting point
  (`--relay-server`); hole punching (DCUtR) is switched on but **was never tested**.
- Strangers may only ask a node to hold and run layers: no unload, no asking on its behalf, cancel
  only their own, words only back to the asker, per-peer limits, token numbers checked.
- A private network with an invite code remains, under Settings.
- Open problems: **the first peer of a route sees the question in plain text**; peers can return
  wrong results unnoticed; many fake peers (Sybil) are not handled; a stranger can still make a
  node churn through loads within its memory limit; no model files travel between peers, so every
  holder must already have the files; routing asks at most 48 providers, picked at random.

## Models: search, download, share (author, 28 Nov 2026)
- App: "Models" window with three tabs (on this device, find and download, on the network).
- `hub.rs`: Hugging Face search and file list; download in 8 MB pieces, resumable, SHA-256 must
  equal the published one; only single-file GGUF with plain names; gated models refused; one
  download at a time. Only the owner starts downloads: no network request leads there.
  CLI: `search`, `files`, `download`. `LLMMS_HUB` points tests at `fake_hub.py`.
- `library.rs`: add (tried and calibrated if it fits `memory_mb`; removed if the engine cannot
  run it), share on/off, delete, list what others hold. The model list changes while running.
- ModelDB name: taken from what the uploader says the files were made from, only if the
  repository also carries that name (finetunes are not given the original's evidence).
- Not shared (`"shared": false` in `<name>.model.json`): hidden from others, their load and
  generate refused; the owner's routes may still use it with other peers. (`Run` stays allowed for
  that, so a peer that knows a part is loaded could still send it work.)
- Peers cooperate on a model only with the **identical file** (revision = start of its SHA-256).
- Not built: downloading only some layers; split GGUF; accounts.
- Checksums are kept in `<name>.hashes.json` (redone when size or time changes).

### Files between devices (`share.rs`, torrent-like, 28 Nov 2026)
- A file is known by its SHA-256, in 4 MB pieces; holders found in the DHT; up to 8 pieces at once,
  2 per holder; each piece checked, the whole file checked at the end; a holder that sends wrong
  bytes is dropped; a stopped download keeps its good pieces (`<file>.pieces`); a downloader
  already serves the pieces it has. Only shared models are served.
- App safety rule: taken without asking only if Hugging Face lists exactly this checksum in the
  repository the holder names; otherwise the person must confirm (a bad GGUF could attack the
  program reading it). The CLI `serve --fetch` does not ask.
- Upload limit (`--upload-kbps`; app default 4 MB/s, 0 = none); pieces go out one after another.
  A holder at its limit answers "busy" and is not counted as failing (that path is not tested).
- Not done: preferring direct over relayed holders (a relay would carry the
  traffic); piece lists are agreed by the holders (a majority of liars only makes it fail).

### Select, ModelDB and Lookup: findings with real models (28 Nov 2026)
- `real_check.py`: six real GGUFs (SmolLM2-360M, Qwen2.5-0.5B/1.5B, Llama-3.2-1B, gemma-3-1b,
  Phi-3-mini): all matched, all split in three = whole.
- Automatic refused 4 of 8 everyday questions with only the five small ones: none has
  `open_factual_recall` evidence. With Phi-3-mini added: 8 of 8. It follows the thesis (coverage
  0.8); which models are present decides. The scorer sometimes puts nearly all weight on one
  capability (translation -> factual recall; "why does ice float" -> truthfulness).
- Matching audit (`audit_matching.py`, 140 popular repositories): 49 matched. Most others are newer
  than the ModelDB snapshot or modified models; some have evidence under another spelling
  (`ext/...`, owner-less names) that exact matching does not join.
- Fixed: modified models ("abliterated", ...) no longer get the original's evidence; a
  publisher's own repository matches without a stated origin; several files of one ModelDB model
  are all candidates; of several versions under one name the most widely held servable one is used.
- Open network (28 Nov 2026): a stranger's ModelDB name is used only if Hugging Face lists that
  checksum in the repository they name, and the name is the one derived from Hugging Face; Lookup
  then takes only those files. Own models and private networks are taken as labelled. Needs
  internet; huggingface.co learns which files are checked. At most 24 new checks per question.
  **It does not stop modified software** from reporting a true checksum and computing otherwise.
- A source-only git repository was started here on 28 Nov 2026 (`d6b4b83`, no remote).

## What others can see (28 Nov 2026)
Found: every device of a route was sent the word numbers, so each could read question and answer.
- Connections: noise encryption always (also inside relayed circuits); private networks add a
  shared key; Hugging Face over TLS; Select runs locally.
- First device of a route: question and answer (it tokenizes and drives).
- Last device: the answer (it picks the words) and the activations.
- Between: blanks instead of words going forward, and picked words coming back are hidden with a
  per-answer key sent directly from first to last (`Secret`; SHA-256 stream). They get activations,
  from which a determined attacker may reconstruct text in part.
- Exceptions that send words on: guessing ahead, and sampling with a repeat penalty other than 1
  (default now 1.0 in app, API and CLI).
- App: each answer says how many other devices could read it; chats and settings are mode 0600.
- Not done (needs the author's decision): keeping the first and last layers on the asking device,
  so no other device ever gets words. It loads layers others already hold, against "never load a
  second copy". Chats are not encrypted on disk.
- `test_privacy.py`: 13 checks.

## UI round (28 Nov 2026)
`rust/app/tour.sh` walks the real app against the real Hugging Face (screens `zoo-test/app/tour-*`;
it and `test_app.sh` clear that folder). Fixed: misleading and raw error texts (now plain words,
a button, and Details), "Get a model" when there is none, usual file size named first, download
percentage in the side bar, "still working" note, lists and code boxes, scrollbars painting over
windows, privacy warning on phone width. Real Hugging Face search, download, verified copy between
two windows, offline message and "Restart now" (about 32 s here) checked.

## The app (`rust/app/`, Tauri 2; the app is itself a node)
- First start: one notice (strangers read your questions) and "Join the network". Afterwards it
  joins by itself.
- Full chat: saved conversations (`chats.json`), rename, delete, Markdown with code boxes, copy,
  regenerate, stop, try again, model picker; Models, Network and Settings windows; light/dark; phone layout.
- `sh rust/app/test_app.sh`: real app windows on an invisible screen, loopback only: 94 checks
  passed (28 Nov 2026); screenshots in `zoo-test/app/`.
- This computer is a headless server without root for packages: window libraries and compiler are
  unpacked in `vendor/appsys/` and seen through `vendor/appsys/run` (bubblewrap).
- `LLMMS_LOCAL=1` keeps the app on loopback with mDNS off (used on this shared server and in tests).
- Not tried: a real screen, a real phone, two machines, mDNS, hole punching, a real router, the
  Restart button, any Linux other than Ubuntu 26.04, Windows, Mac, Android, iPhone.

### Running it on the server
`sh run/start.sh` starts the packaged app on an invisible screen with a VNC viewer that listens on
127.0.0.1:5950 only (password in `run/vnc.txt`); `sh run/stop.sh` stops it. From a laptop:
`ssh -L 5950:localhost:5950 <server>` then open a VNC viewer on `localhost:5950`. This is only a
way to try it on a server without a screen, not part of the app. The first start took about half a
minute here (it waits for a desktop service). Installed system-wide for this: `libwebkit2gtk-4.1-0`,
`xvfb`, `x11vnc`.

## Use
```
cd /data/ade3-cache/llmms-node/rust/node
python3 select/export.py      # Select's data (after retraining D2 or changing ModelDB)
sh build.sh                   # build
sh package.sh                 # dist/llmms-node.tar.gz, with its own README.txt
sh all_tests.sh               # every test (about 25 minutes)
```

## Validation (one machine)
| Test | What it covers |
|---|---|
| `test_node.py` | parts loaded by hand, split = whole, network key, bad ranges, dead peer |
| `test_lookup.py` | sharing rules, failures, recovery, fallback, learned speeds, Select |
| `test_modeldb.py` | packed table = fresh export of the catalogue; ranking = benchmark ranker (3,000 cases) |
| `test_select_parity.py` | 611 questions: Rust = Python on same vectors; vs PyTorch D2: best model 610, top five 595 |
| `test_zoo.py` | nine models, five families: same text as Skippy's server; three ways of splitting = whole; memory |
| `test_e2e.py` | question → Select → Lookup → inference, nine models on four peers; Select = Python 24/24 |
| `test_abuse.py` | bad input and files, hostile messages, deaths mid-answer, 400 at once, start order |
| `test_api.py` | HTTP API, conversation = Skippy's server, errors, hang-up |
| `test_features.py` | word by word, deaths mid-answer, sampling, guessing on nine models |
| `test_delay.py` | peers 20 and 100 ms away; nearer holders chosen |
| `test_models.py` | download failures, resume, checksum, hostile names; share switch between nodes |
| `test_share.py` | files between devices: several, lying and leaving holders, resume, unshared |
| `test_trust.py` | which claimed names are believed; upload limit |
| `test_privacy.py` | what each device of a route receives |
| `test_churn.py` | four minutes of peers dying and joining while questions keep coming |
| `sim.py` | 50 nodes, real engine, tiny random models, 25 killed, 10 join |

Latest full run: see "Last full run" at the end.

## Bugs found by testing, all fixed
1. DHT lookup stopped at the first answer: askers saw only some holders and loaded copies.
2. A node tried only its first seed.
3. One unreadable model file stopped the node from starting.
4. A message with thousands of tokens aborted the whole process (engine assertion).
5. An absurd word count overflowed past the length check.
6. A part whose memory was lost mid-answer silently started afresh: wrong words.
7. A dead peer on a route kept "free your memory" from reaching the parts behind it (40 s stall).
8. Idle sessions were freed after 120 s while waiting requests gave up at 60 s.
9. The planner counted idle parts as free room although the same route used them.
   **The Python node still has this one.**
10. Hundreds of requests at once hit libp2p's stream limits; a holder looked absent and was copied.
11. Several sessions interleaved in one context changed later words (cause in engine unknown).
12. A node advertised 127.0.0.1 to other machines; the package loaded a library from the build folder.

## Measured facts worth remembering
- Splitting costs one network trip per extra part **per word**. 20 ms apart: 2 parts 33 ms/word,
  4 parts 79 ms/word, one holder 10 ms/word (SmolLM2-135M). Fewer, larger parts matter.
- Encryption cost is below measurement noise.
- Memory estimate is 1-15% below real process growth; Select adds about 100 MB on the asker.
- Reading many words in one pass rounds differently from one at a time, so later picks can differ.
  Shown by test: continuing with words read one at a time matched at every point; in one pass it
  matched only for a while. So after a death the answer keeps its words but may continue otherwise
  (longest pause about 1 s in the tests).
- The engine stops answering a guessed window at the first wrong guess; its last answer is the next word.
- Guessing, peers 40 ms away (artificial delay), SmolLM2-135M: repeating text 138 -> 39 ms/word,
  code 137 -> 100, a story 137 -> 139. Not a paper result.
- Guessing changed some words on DeepSeek-Coder and Granite. With the same roll-back but words
  computed one at a time they matched, so it is the one-pass computing. The engine's own roll-back
  shortcut was not tested separately on those two (seven other models matched with it in use).

## Open: known limits
- **Never run on two real machines.** Relay tried on one machine only; hole punching never.
- App for Linux only; files pass between peers; no hosted meeting point.
- Graphics chips: not built (this computer is a virtual machine without one; author: not needed now).
- Guessing only without sampling; a small draft model would guess better than repeated words.
- One request per part at a time: no parallel batching, so heavy load queues.
- Peers are trusted: anyone with the network key can load/unload and read what they serve; a
  peer's claimed speed, memory and holdings are believed.
- Two askers that see different peers at the same moment could still load the same layers.
- The delay used in routing is asker-to-peer, a stand-in for peer-to-peer delay.
- A `ctl` client that leaves is not noticed (the HTTP API is).
- A crash inside llama.cpp takes the node down (not all inputs can be checked beforehand).
- DeepSeek-Coder's GGUF from TheBloke has a wrong chat template (same output from Skippy's server).
- Search (OUA/MAB) is not in the node.

## Open: not code
- Thesis still describes the PyTorch Lookup prototype, not this node.
- Catalogue: 9 models also appear as `*name` with separate, smaller evidence.
- Offered small models decide which questions get an answer (e.g. factual recall needs a model
  with that evidence; Qwen1.5-0.5B-Chat covers it, Llama-3.2-1B does not).
- Model licences (Llama, Gemma and others) apply to whoever runs them.

## Where things are (under /data/ade3-cache/llmms-node/)
| Path | What |
|---|---|
| `rust/node/` | the node: source, tests, `build.sh`, `package.sh`, `all_tests.sh` |
| `rust/app/` | the app: `src/main.rs`, `ui/`, `build.sh`, `test_app.sh` |
| `vendor/appsys/` | window libraries and compiler, unpacked, not installed |
| `rust/stage-test/` | first feasibility test |
| `node/` | Python node (reference; own git repo) |
| `select/` | Select's data |
| `models*/`, `zoo/` | GGUF models (about 9 GB) |
| `dist/llmms-node.tar.gz` | package for another machine |
| `zoo-test/` | test logs |

Source and notes are committed locally (no remote): still only on this disk.

## Last full run (28 Nov 2026, with the privacy changes, `sh all_tests.sh`)
396 node checks, none failed (with `test_trust.py` 9, `test_privacy.py` 13): serving 23, Lookup 23, ModelDB lite 6, break-it 50, HTTP API 27,
features 39, open network 12, models 29, files between devices 16, delay 15, nine models 126, end
to end 4, churn 4 (729 questions, all equal to the whole model); sim 240/240, no wrong route, no
different words, no extra copy; Select 611/611 same top five as Python. App:
`rust/app/test_app.sh`, 97 passed. `real_check.py` (real downloads, `real-models/`, 5.5 GB): all
passed; `unit.sh`: 2 passed. App screens for Hugging Face were tested against the stand-in only.
**Next test wanted:** separate network namespaces with NAT (needs admin rights here).

`meeting-point.sh PUBLIC_IP` (in the package) installs the meeting point as a systemd service.
Files written with ROOT= and the command run on loopback; never run on a real server.

## Full chat through engine models (10 Dec 2026)
Whole models of Ollama or vLLM only. Split models stay text only with a context of 1024.
- Request: OpenAI format with `tools`, `tool` role, `tool_calls`, pictures as `data:image/` URLs (up
  to 48 MB a request; web addresses are refused). Thinking: `think: true|false`, or
  `reasoning_effort` (`"none"` is off).
- Reply: `delta.content`, `delta.reasoning`, `delta.tool_calls` (whole, before the last event),
  `finish_reason: "tool_calls"`, `usage`. With `auto`, the first event is
  `{"llmms": {"selection": ...}}` with an empty delta, so later failures arrive as an `error` event.
- `/v1/models`: every offered model; `capabilities` (`tools`, `vision`, `thinking`) and
  `context_length` only when the engine reports them (Ollama: the context of a model it has loaded,
  or its `num_ctx`). vLLM models count as text only.
- No `max_tokens` means no limit (old peers get 256; split models fill their context).
- Auto picks only models that can take the pictures or tools. If benchmarks judge none of those,
  it takes one anyway.
- Tool calls are taken only from this node, a private network, or `--join` peers; `--peer-tools`
  takes them from anyone. Pictures, documents and tool results go to the peer that answers.
- Older nodes are only sent plain conversations (they report no abilities).
- Not done: tools and pictures on split models (Skippy has `apply_chat_template_json`,
  `parse_chat_response_json` and `media.rs`; `hub.rs` still skips `mmproj` files).
- Checked: `test_chat.py` (stand-in for Ollama, two nodes), `test_api.py`, unit 7. Not tried with a
  real Ollama, from the web page, or across two machines.

## Tools, pictures and context in the node's own engine (10 Dec 2026)

Whole and split models. The first part of a route makes the prompt and reads the answer.

- **Context**: each model's own (`.context_length` in the GGUF), no fixed cap. The asker picks
  the largest the devices' memory can hold, passes it in `Load` and `Generate`, and reuses
  loaded parts while they leave room (twice the conversation, at least 2048). `CTX` = 1024 is
  now only the smallest level and what older nodes have.
- **Tools, thinking**: Skippy's `apply_chat_template_json` and `parse_chat_response_json`.
  Abilities come from the model's chat template.
- **Pictures**: `<model>.mmproj` next to the model file (the downloader fetches it). Only the
  first part needs it. `prefill_media_frame` there, `prefill_chunk_frame_with_positions` on
  later parts; the last piece also carries the next position (`then`), without which Qwen-VL
  gave different words split than whole. No word guessing in answers about pictures. Older
  nodes are kept out of picture routes. Projectors are not passed between peers.
- **Trust**: tool calls are taken from any peer by default (user's choice, 10 Dec 2026).
  `--no-peer-tools` limits them to our own node, a private network, `--join` peers and
  `--tool-peer ID`. The meeting point's address is not secret (bootstrap.txt, open Apache
  path); only a network key would close the network.
- Test: `rust/node/test_own.py` (needs the models named at its top).
- Not done: two real machines, the web page itself, GPU.

## Downloading from Hugging Face and devices at once (10 Dec 2026)
- Models window, "Find and download": tick "Also fetch from devices of the network that have
  the same file" (on by default). Command line: `--fetch-both OWNER/REPO/FILE`.
- Hugging Face gives the file's checksum and size and is one more source (3 pieces at once).
  Piece checksums come from devices; one piece is compared with Hugging Face first, and the
  whole file is checked at the end. If this fails, or nobody else has it, Hugging Face alone.
- A vision model copied from devices now brings its `.mmproj`; for a model verified on
  Hugging Face only a picture reader listed there is taken.
