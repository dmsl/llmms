#!/usr/bin/env bash
set -euo pipefail
cd "${1:-$HOME/llmms-p2p}"
if [[ ! -f node.py ]]; then
  echo 'Error: node.py not found in project directory.' >&2
  exit 1
fi
sudo apt-get update
sudo apt-get install -y python3 python3-venv python3-pip curl
python3 -m venv venv
venv/bin/python -m pip install --upgrade pip
if [[ -f requirements.txt ]]; then
  venv/bin/python -m pip install -r requirements.txt
fi
venv/bin/python -m pip install httpx fastapi uvicorn kademlia
# Select runs in the ChatUCY backend (llmms-api), which has PyTorch.
venv/bin/python -c 'import httpx, fastapi, uvicorn, kademlia; print("Python dependencies OK")'
if command -v nvidia-smi >/dev/null && nvidia-smi; then
  echo 'NVIDIA check OK'
else
  echo 'WARNING: NVIDIA check failed' >&2
fi
if curl -fsS --max-time 10 http://127.0.0.1:11434/api/tags; then
  echo; echo 'Ollama check OK'
else
  echo 'WARNING: Ollama API unavailable' >&2
fi
printf '\nInstallation complete. Run:\n  cd %q\n  source venv/bin/activate\n  python node.py --help\n' "$PWD"

