#!/bin/sh
# Installs a public node of the global network as a service that starts with the machine.
# It is the same program every device runs: the others join the network through it.
#     sudo ./meeting-point.sh PUBLIC_IP [--port N] [--memory-mb N] [--api-port N]
#   without --memory-mb   it holds no model: it only helps devices find and reach each other
#   with --memory-mb N    it also serves the models in /var/lib/llmms/models (N MB of them)
#                         and can choose between them (Select)
#   with --engine URL     it also offers the models of Ollama or vLLM on this machine (whole only,
#                         nothing to download), e.g. http://127.0.0.1:11434; engine-names.json
#                         says which ModelDB model each name is
#   with --api-port N     the OpenAI-compatible API on 127.0.0.1:N, for programs and web pages
#                         ON THIS MACHINE. It has no password and no limits.
# Run it from the unpacked package. ROOT=/some/folder only writes the files there (to look at
# them or to test), without creating a user or starting anything.
set -e
usage() { echo "usage: sudo $0 PUBLIC_IP [--port N] [--memory-mb N] [--api-port N] [--engine URL]" >&2; exit 2; }
number() { case "$1" in *[!0-9]*|"") usage ;; esac; }
IP=$1
case "$IP" in *[!0-9.]*|"") usage ;; esac
shift
PORT=4001 MEMORY=0 API= ENGINE=
while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || usage
    if [ "$1" = --engine ]; then
        case "$2" in http://*) ;; *) usage ;; esac
        case "$2" in *[!A-Za-z0-9:/._-]*) usage ;; esac
        ENGINE=$2
        shift 2
        continue
    fi
    number "$2"
    case "$1" in
        --port) PORT=$2 ;;
        --memory-mb) MEMORY=$2 ;;
        --api-port) API=$2 ;;
        *) usage ;;
    esac
    shift 2
done
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
[ -x "$HERE/bin/llmms-node" ] || { echo "run this from the unpacked package" >&2; exit 2; }

mkdir -p "$ROOT/opt/llmms" "$ROOT/etc/systemd/system" "$ROOT/var/lib/llmms/models"
cp -R "$HERE/bin" "$HERE/lib" "$HERE/select" "$HERE/licenses" "$ROOT/opt/llmms/"
rm -f "$ROOT/opt/llmms/bin/llmms-app"
# Kept if the owner has edited it.
[ -f "$ROOT/opt/llmms/engine-names.json" ] || cp "$HERE/engine-names.json" "$ROOT/opt/llmms/"

OPTIONS="--public --relay-server --identity /var/lib/llmms/meet.id --listen /ip4/0.0.0.0/tcp/$PORT --advertise /ip4/$IP/tcp/$PORT --memory-mb $MEMORY"
[ "$MEMORY" -eq 0 ] || OPTIONS="$OPTIONS --models /var/lib/llmms/models --upload-kbps 4096"
[ "$MEMORY" -eq 0 ] && [ -z "$ENGINE" ] || OPTIONS="$OPTIONS --select /opt/llmms/select"
[ -z "$ENGINE" ] || OPTIONS="$OPTIONS --engine $ENGINE --engine-names /opt/llmms/engine-names.json"
[ -z "$API" ] || OPTIONS="$OPTIONS --api 127.0.0.1:$API"

cat > "$ROOT/etc/systemd/system/llmms-meet.service" <<UNIT
[Unit]
Description=LLM-MS public node
After=network-online.target
Wants=network-online.target

[Service]
User=llmms
StateDirectory=llmms
Environment=LLMMS_ENGINE=/opt/llmms/lib LD_LIBRARY_PATH=/opt/llmms/lib
ExecStart=/opt/llmms/bin/llmms-node serve $OPTIONS
Restart=always
RestartSec=5
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
UNIT
if [ -n "$ROOT" ]; then
    echo "files written under $ROOT"
    exit 0
fi
id llmms >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin llmms
mkdir -p /var/lib/llmms/models
chown -R llmms: /var/lib/llmms
systemctl daemon-reload
systemctl enable llmms-meet
systemctl restart llmms-meet
sleep 3
echo
echo "Open port $PORT in the firewall, both TCP and UDP (UDP is for QUIC)."
[ "$MEMORY" -eq 0 ] || echo "Put model files in /var/lib/llmms/models (owned by llmms), then: systemctl restart llmms-meet"
ADDRESS=$(journalctl -u llmms-meet --no-pager | sed -n 's/.*LISTENING //p' | tail -1)
[ -n "$ADDRESS" ] || { echo "no address yet: journalctl -u llmms-meet" >&2; exit 1; }
echo "Put these two lines in bootstrap.txt next to the app on every device:"
echo "$ADDRESS"
echo "/ip4/$IP/udp/$PORT/quic-v1/p2p/${ADDRESS##*/}"
