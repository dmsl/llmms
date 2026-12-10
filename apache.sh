#!/bin/sh
# Lets Apache forward two paths on port 443 to the node. Run with sudo (build-linux.sh --apache
# does).
#     sudo sh apache.sh [API_PORT] [P2P_PORT]
#   /llmms-node/v1/   the node's API for the web page, behind a password
#   /llmms-p2p        other devices of the network (WebSocket; the node encrypts it itself)
# It writes ONE file of its own, /etc/apache2/conf-enabled/llmms-node.conf. No existing
# configuration file is changed. Shows the file, asks, and removes it again if Apache refuses it.
set -e
API=${1:-18090}
P2P=${2:-4001}
for n in "$API" "$P2P"; do case "$n" in ""|*[!0-9]*) echo "bad port" >&2; exit 2 ;; esac; done
CONF=${CONF:-/etc/apache2/conf-enabled/llmms-node.conf}
USERS=${USERS:-/etc/apache2/llmms-node.htpasswd}
CTL=${CTL:-apache2ctl}
SECURE=${SECURE-"        Require expr \"%{HTTPS} == 'on'\""}
modules=$($CTL -M 2>&1)
missing=
for m in proxy proxy_http auth_basic authn_file; do
    case "$modules" in *${m}_module*) ;; *) missing="$missing $m" ;; esac
done
[ -z "$missing" ] || { echo "first enable these Apache modules: sudo a2enmod$missing && sudo systemctl restart apache2" >&2; exit 1; }
[ -d "$(dirname "$CONF")" ] || { echo "no folder $(dirname "$CONF")" >&2; exit 1; }
if [ ! -f "$USERS" ]; then
    echo "A password for the node's web address (user name: demo)."
    printf 'demo:%s\n' "$(openssl passwd -apr1)" > "$USERS"
    chown root:www-data "$USERS" 2> /dev/null || true
    chmod 640 "$USERS"
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat > "$work/conf" <<CONF
# LLM-MS node, written by apache.sh. Remove this file and reload Apache to undo.
ProxyPass        /llmms-node/v1/ http://127.0.0.1:$API/v1/ timeout=600 flushpackets=on
ProxyPassReverse /llmms-node/v1/ http://127.0.0.1:$API/v1/
<Location /llmms-node/>
    ProxyPreserveHost Off
    AuthType Basic
    AuthName "LLMMS+ node"
    AuthUserFile $USERS
    <RequireAll>
        Require valid-user
$SECURE
    </RequireAll>
</Location>

ProxyPass /llmms-p2p http://127.0.0.1:$P2P/llmms-p2p upgrade=websocket timeout=3600
<Location /llmms-p2p>
    Require all granted
</Location>
CONF
echo "New file $CONF:"; cat "$work/conf"
printf 'Write it and reload Apache? [y/N] '; read answer
case "$answer" in y|Y) ;; *) echo "nothing changed"; exit 0 ;; esac
had=; if [ -f "$CONF" ]; then cp "$CONF" "$work/old"; had=1; fi
cp "$work/conf" "$CONF"; chmod 644 "$CONF"
if ! $CTL configtest || ! ${RELOAD:-systemctl reload apache2}; then
    if [ -n "$had" ]; then cp "$work/old" "$CONF"; else rm -f "$CONF"; fi
    echo "Apache refused it: the file is as before" >&2
    exit 1
fi
echo "Done."
