#!/usr/bin/env bash
set -euo pipefail

if (( EUID != 0 )); then
    exec sudo bash "$0" "$@"
fi

SERVICE_USER=${SUDO_USER:-root}
USER_HOME=$(getent passwd "$SERVICE_USER" | cut -d: -f6)
[[ -n "$USER_HOME" ]] || { echo 'Service user not found'; exit 1; }
PROJECT="$USER_HOME/llmms-p2p"
[[ -f "$PROJECT/run.sh" && -f "$PROJECT/node.py" && -x "$PROJECT/venv/bin/python" ]] || { echo "Missing backend files in $PROJECT"; exit 1; }

cat > /etc/systemd/system/llmms.service <<UNIT
[Unit]
Description=LLM-MS 50-node network
Wants=network-online.target
After=network-online.target ollama.service

[Service]
Type=simple
User=$SERVICE_USER
WorkingDirectory=$PROJECT
ExecStart=/bin/bash $PROJECT/run.sh 50
Restart=always
RestartSec=5
KillMode=control-group
TimeoutStopSec=60

[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl enable llmms.service
systemctl restart llmms.service
systemctl status llmms.service --no-pager
