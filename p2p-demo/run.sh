#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
count=${1:-100}
log(){ printf '[%(%F %T)T] [launcher] %s\n' -1 "$*"; }
[[ $count =~ ^([1-9][0-9]?|100)$ ]] || { log 'Usage: ./run.sh [1-100]'; exit 1; }
[[ -x venv/bin/python && -f node.py && -d web ]] || { log 'Run 01-install.sh first; node.py and web/ must be here.'; exit 1; }
command -v curl >/dev/null || { log 'curl is required'; exit 1; }
mkdir -p logs
pids=(); readers=(); fifo_dir=$(mktemp -d)
cleanup(){
  trap - EXIT INT TERM
  log 'Stopping peers...'
  if ((${#pids[@]})); then kill "${pids[@]}" 2>/dev/null || true; for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done; fi
  for pid in "${readers[@]}"; do wait "$pid" 2>/dev/null || true; done
  rm -rf -- "$fifo_dir"
  log 'Shutdown complete.'
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
log "Starting $count peers in $PWD"
log "Python: $(venv/bin/python --version)"
if curl -fsS --max-time 3 http://127.0.0.1:11434/api/tags >/dev/null; then log 'Ollama reachable'; else log 'WARNING: Ollama not reachable'; fi
# Select: set SELECT_URL if your own backend includes it; otherwise it is started here.
# Either way it loads its model only when the first question arrives.
# On this server the ChatUCY backend (llmms-api) includes Select.
SELECT_URL=${SELECT_URL:-http://127.0.0.1:62828}
if [[ -n ${SELECT_URL:-} ]]; then
  log "Using Select at $SELECT_URL"
else
  SELECT_URL=http://127.0.0.1:8070
  [[ -f llmms_select/select_service.py ]] || { log 'llmms_select/ is missing'; exit 1; }
  venv/bin/python -u llmms_select/select_service.py --port 8070 > logs/select.log 2>&1 &
  pids+=("$!")
  for ((j=1;j<=60;j++)); do
    curl -fsS --max-time 1 "$SELECT_URL/health" >/dev/null 2>&1 && break
    kill -0 "${pids[0]}" 2>/dev/null || break
    sleep 1
  done
  curl -fsS --max-time 2 "$SELECT_URL/health" >/dev/null 2>&1 || { log 'Select failed to start; see logs/select.log'; exit 1; }
  log 'Select ready'
fi
for ((i=1;i<=count;i++)); do
  http=$((8080+i)); dht=$((8468+i))
  args=(--peer "$i" --bind 127.0.0.1 --ollama http://127.0.0.1:11434 --select "$SELECT_URL")
  if ((i>1)); then args+=(--bootstrap 127.0.0.1:8469); log "Peer $i: configured bootstrap 127.0.0.1:8469"; else log 'Peer 1: bootstrap node'; fi
  log "Peer $i/$count: HTTP=$http UDP=$dht"
  printf '[launcher] Command: '; printf '%q ' venv/bin/python -u node.py "${args[@]}"; printf '\n'
  fifo="$fifo_dir/$i"; mkfifo "$fifo"
  (awk -v peer="$i" '{print strftime("[%Y-%m-%d %H:%M:%S]"), "[peer " peer "]", $0; fflush()}' < "$fifo" | tee "logs/peer-$i.log") &
  readers+=("$!")
  venv/bin/python -u node.py "${args[@]}" > "$fifo" 2>&1 &
  pids+=("$!")
  log "Peer $i PID=${pids[-1]}"
  if ((i==1)); then
    ready=0
    for ((j=1;j<=60;j++)); do
      log "Bootstrap health check $j/60"
      if curl -fsS --max-time 1 http://127.0.0.1:8081/health >/dev/null 2>&1; then ready=1; break; fi
      kill -0 "${pids[-1]}" 2>/dev/null || break
      sleep 1
    done
    ((ready)) || { log 'Bootstrap failed; see logs/peer-1.log'; exit 1; }
    log 'Bootstrap HTTP health check passed'
  fi
  sleep 0.15
done
log "Launched $count processes; checking HTTP readiness"
for ((i=1;i<=count;i++)); do
  if curl -fsS --max-time 2 "http://127.0.0.1:$((8080+i))/health" >/dev/null 2>&1; then log "Peer $i: HTTP healthy"; else log "Peer $i: HTTP not ready or unhealthy"; fi
done
log "Logs: $PWD/logs. Press Ctrl+C to stop."
rc=0
wait -n "${pids[@]}" || rc=$?
log "A peer exited (status $rc); stopping remaining peers."
exit "$rc"

