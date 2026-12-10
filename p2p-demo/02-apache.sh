#!/usr/bin/env bash
# All the Apache setup of the demo, under https://chatucy.cs.ucy.ac.cy/llmms/ .
#   sudo bash 02-apache.sh
# Open to everyone, like the rest of the site (plain http is redirected to https there).
# The pages are served by the peers from the same address, so no CORS rules are needed.
# Writes /etc/apache2/llmms-peers.conf and, if it is not there yet, adds one Include line to
# the HTTPS virtual host. Shows the changes and asks before applying; keeps a backup.
set -Eeuo pipefail
site=/etc/apache2/sites-enabled/chatucy.conf
conf=/etc/apache2/llmms-peers.conf
log(){ printf '[apache] %s\n' "$*"; }

[[ $EUID == 0 ]] || { log 'Run with sudo.'; exit 1; }
[[ -f $site ]] || { log "Missing virtual host file $site"; exit 1; }
vhost=$(readlink -f "$site")
[[ ! -L $conf ]] || { log "$conf is a symbolic link; aborting."; exit 1; }
modules=$(apache2ctl -M 2>&1)
for m in proxy_module proxy_http_module alias_module; do
  [[ $modules == *"$m"* ]] || { log "Apache module $m is not enabled: sudo a2enmod ${m%_module} && sudo systemctl restart apache2"; exit 1; }
done
apache2ctl configtest

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
{
  echo '# LLMMS+ demo, written by 02-apache.sh'
  echo 'RedirectMatch 302 "^/llmms$" "/llmms/"'
  echo 'RedirectMatch 302 "^/llmms/(peer([1-9]|[1-9][0-9]|100))$" "/llmms/$1/"'
  echo '<Location /llmms/>'
  echo '    Require all granted'
  echo '</Location>'
  cat <<'FIXED'
# Overview page, served by the seed peer. The empty group and $1 matter: without them
# Apache appends the request path to the target.
ProxyPassMatch "^/llmms/()$" "http://127.0.0.1:8081/network$1"
FIXED
  for ((i=1;i<=100;i++)); do
    port=$((8080+i))
    printf 'ProxyPass /llmms/peer%d/ http://127.0.0.1:%d/ timeout=300 flushpackets=on\nProxyPassReverse /llmms/peer%d/ http://127.0.0.1:%d/\n' "$i" "$port" "$i" "$port"
  done
} > "$work/peers.new"

# The virtual host gets the Include line only once.
cp -- "$vhost" "$work/vhost.new"
if ! grep -qF "Include $conf" "$vhost"; then
  awk -v inc="    Include $conf" '{print} /^[ \t]*<VirtualHost [^>]*:443>/ {print inc; n++} END {exit n!=1}' \
    "$vhost" > "$work/vhost.new" || { log 'Expected exactly one HTTPS virtual host; aborting.'; exit 1; }
fi

log "Changes to $vhost:"
diff -u "$vhost" "$work/vhost.new" || true
log "Changes to $conf (first 40 lines):"
old=$conf; [[ -f $conf ]] || old=/dev/null
diff -u "$old" "$work/peers.new" | head -40 || true
read -r -p 'Apply and gracefully reload Apache? [y/N] ' answer
[[ $answer == y || $answer == Y ]] || { log 'Cancelled; nothing changed.'; exit 0; }

backup=$(mktemp -d /root/llmms-apache-backup.XXXXXX)
cp -a -- "$vhost" "$backup/vhost"
had_conf=0
if [[ -f $conf ]]; then cp -a -- "$conf" "$backup/peers"; had_conf=1; fi
restore(){
  cat "$backup/vhost" > "$vhost"
  if ((had_conf)); then cp -a -- "$backup/peers" "$conf"; else rm -f -- "$conf"; fi
  log 'Original files restored.'
}
log "Backups: $backup"
install -m 0644 -- "$work/peers.new" "$conf"
cat "$work/vhost.new" > "$vhost"
if ! apache2ctl configtest || ! systemctl reload apache2; then
  restore
  apache2ctl configtest && systemctl reload apache2 || log 'Check Apache by hand.'
  exit 1
fi

url=https://chatucy.cs.ucy.ac.cy/llmms
for page in peer1/health ''; do
  code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 --resolve chatucy.cs.ucy.ac.cy:443:127.0.0.1 "$url/$page" || true)
  log "$url/$page -> HTTP ${code:-no answer}"
done
log 'Expected: 200 for both. 503 means the peers are not running.'
