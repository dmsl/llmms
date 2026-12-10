# LLMMS+ demo

100 peers on one server. They talk to each other with Kademlia over UDP; you open a
web page and act as any one of them.

| Address | What it is |
|---|---|
| `/llmms/` | Overview for someone who has **not joined**: seed peer, peers found, models |
| `/llmms/peer1/` … `/llmms/peer100/` | You act as that peer: routing table, search, ask a question |

A question goes: **Select → Lookup (discover, check, place, endpoint) → Ollama**.
There is no Search.

## Files
| File | What it does |
|---|---|
| `node.py` | the peer: Kademlia, Lookup, placement, the call to Ollama |
| `llmms_select/select_service.py` | LLMMS Select, a FastAPI router, loaded on first use (see the top of the file) |
| `llmms_select/scorer.pt`, `llmms_select/minilm/` | the trained selector (D2), unchanged |
| `llmms_select/modeldb.npz` | ModelDB lite, unchanged: 12,951 models x 19 capabilities |
| `web/` | the two pages; they only show what a peer returns |
| `run.sh` | starts the peers; Select is the one in the ChatUCY backend |
| `01-install.sh` | the peers' Python environment, only for a fresh setup |
| `02-apache.sh` | all the Apache setup, open to everyone |
| `05-service.sh` | writes the `llmms` systemd service (50 peers) and restarts it |
| `original/` | earlier versions |

## On this server
`web/` links to `llmms/desktop/frontend/p2p/`, and `llmms_select/` to `llmms/backend/llmms_select/`.
Select is part of the ChatUCY backend, so `llmms-api` must be running for questions.

    sudo bash 05-service.sh      # after changing the service
    sudo bash 02-apache.sh       # after changing the Apache setup

Then open `https://chatucy.cs.ucy.ac.cy/llmms/` and `.../llmms/peer1/`.

## Select inside your own backend
    from llmms_select.select_service import router
    app.include_router(router)
Then start the peers with `SELECT_URL=http://127.0.0.1:YOURPORT` (add the prefix if you use
one) so that `run.sh` does not start its own copy.

## What is real and what is not
| Part | |
|---|---|
| Kademlia messages, provider records, expiry | real |
| Select: scorer, ModelDB, ranking | real, but run once instead of on each peer |
| Discovery rounds, pings, endpoint, answer | real |
| Which peer holds which model | simulated (2 per peer, from Ollama's list) |
| Each peer's memory and speed | pretend values, fixed per peer number |
| Ready / Seeder / Busy | Ready: the shared Ollama has the model loaded (so for every holder); Busy: kept per peer |
| Layer placement | **planned only**; Ollama runs the whole model |
| Leecher, Search | not shown |

Do not present times from this demo as results.

## Models Select can pick
Only those listed in `MODELDB_NAMES` in `llmms_select/select_service.py`. `gemma4:12b`,
`tev1:4b`, `ministral-3:3b` and `granite4:3b` have no clear ModelDB entry, so they can be
found and are held by peers, but are never selected. For some kinds of question
(math, factual) only one installed model has enough evidence.

## Notes
- There is no password: anyone who can open the pages can use the GPU.
- As before, if one peer process exits, `run.sh` stops all of them and the service
  restarts the whole network.
- Do not commit `llmms_select/` model files to git: it holds about 100 MB of model files.
