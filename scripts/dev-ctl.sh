#!/usr/bin/env bash
set -euo pipefail

# Independent lifecycle control for pilotd-hub and pilotd-agent in dev or isolated runtimes.

RUNTIME_DIR="/data/pilotd/dev/runtime"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --runtime-dir)
      shift
      RUNTIME_DIR="${1:?--runtime-dir requires a path}"
      shift
      ;;
    *)
      break
      ;;
  esac
done

ACTION="${1:-}"
TARGET="${2:-all}"
RUNTIME_DIR="${RUNTIME_DIR%/}"

if [[ -z "$ACTION" ]]; then
  echo "usage: $0 [--runtime-dir <dir>] {start|stop|restart} [hub|agent|all] | status | version | health [hub|agent|all]" >&2
  exit 2
fi

BIN_DIR="$RUNTIME_DIR/bin"
ETC_DIR="$RUNTIME_DIR/etc"
RUN_DIR="$RUNTIME_DIR/run"
LOG_DIR="$RUNTIME_DIR/logs"

VM_AGENTS=0
if [[ -f "$ETC_DIR/agent-vms.ssh-config" ]]; then
  VM_AGENTS=1
  case "$ACTION:$TARGET" in
    start:agent|restart:agent|health:agent)
      echo "error: Agent services are managed on the development VMs" >&2
      exit 2
      ;;
    *:all) TARGET=hub ;;
  esac
fi

pid_file() {
  case "$1" in
    hub) echo "$RUN_DIR/hub.pid" ;;
    agent) echo "$RUN_DIR/agent.pid" ;;
  esac
}

status_file() {
  case "$1" in
    hub) echo "$RUN_DIR/hub-status.json" ;;
    agent) echo "$RUN_DIR/agent-status.json" ;;
  esac
}

is_running() {
  local svc="$1"
  local pf
  pf="$(pid_file "$svc")"
  [[ -f "$pf" ]] || return 1
  local pid
  pid="$(cat "$pf" 2>/dev/null || true)"
  [[ -n "$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local exe
  exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
  [[ "$exe" == "$BIN_DIR/pilotd-$svc"* ]]
}

wait_for_status() {
  local svc="$1"
  local sf
  sf="$(status_file "$svc")"
  local pf
  pf="$(pid_file "$svc")"
  local pid
  pid="$(cat "$pf" 2>/dev/null || true)"
  for _ in $(seq 1 100); do
    if [[ -z "$pid" ]] || ! kill -0 "$pid" 2>/dev/null; then
      echo "error: pilotd-$svc exited before becoming ready; see $LOG_DIR/$svc.log" >&2
      return 1
    fi
    if [[ -f "$sf" ]] && grep -q '"state":"ready"' "$sf" 2>/dev/null; then
      return 0
    fi
    sleep 0.05
  done
  echo "error: timed out waiting for pilotd-$svc readiness; see $LOG_DIR/$svc.log" >&2
  return 1
}

start_one() {
  local svc="$1"
  if is_running "$svc"; then
    echo "pilotd-$svc already running (pid $(cat "$(pid_file "$svc")"))"
    return 0
  fi
  local bin="$BIN_DIR/pilotd-$svc"
  local cfg="$ETC_DIR/$svc.toml"
  if [[ ! -x "$bin" ]]; then
    echo "error: binary missing or not executable: $bin" >&2
    return 1
  fi
  if [[ ! -f "$cfg" ]]; then
    echo "error: config missing: $cfg" >&2
    return 1
  fi
  mkdir -p "$RUN_DIR" "$LOG_DIR"
  rm -f "$(status_file "$svc")"
  nohup "$bin" --config "$cfg" </dev/null >>"$LOG_DIR/$svc.log" 2>&1 9>&- &
  local pid=$!
  echo "$pid" >"$(pid_file "$svc")"
  wait_for_status "$svc"
  echo "started pilotd-$svc (pid $pid)"
}

stop_one() {
  local svc="$1"
  local pf
  pf="$(pid_file "$svc")"
  if ! is_running "$svc"; then
    rm -f "$pf" "$(status_file "$svc")"
    echo "pilotd-$svc not running"
    return 0
  fi
  local pid
  pid="$(cat "$pf")"
  kill -TERM "$pid" 2>/dev/null || true
  for _ in $(seq 1 100); do
    if ! kill -0 "$pid" 2>/dev/null; then
      rm -f "$pf" "$(status_file "$svc")"
      echo "stopped pilotd-$svc (pid $pid)"
      return 0
    fi
    sleep 0.05
  done
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  rm -f "$pf" "$(status_file "$svc")"
  echo "force-stopped pilotd-$svc (pid $pid)"
}

for_each_target() {
  local fn="$1"
  case "$TARGET" in
    hub) "$fn" hub ;;
    agent) "$fn" agent ;;
    all)
      if [[ "$fn" == "stop_one" ]]; then
        "$fn" agent
        "$fn" hub
      else
        "$fn" hub
        "$fn" agent
      fi
      ;;
    *)
      echo "error: unknown target '$TARGET' (expected hub|agent|all)" >&2
      exit 2
      ;;
  esac
}

hub_health() {
  local sf="$RUN_DIR/hub-status.json"
  local ca="$ETC_DIR/certs/ca.pem"
  [[ -f "$sf" ]] || { echo "error: hub status file missing: $sf" >&2; return 1; }
  local listen
  listen="$(jq -r '.listen' "$sf")"
  local host_listen="${listen/0.0.0.0/127.0.0.1}"
  host_listen="${host_listen/\[::\]/[::1]}"
  local url="https://${host_listen}/healthz"
  if [[ -f "$ETC_DIR/hub-health-name" ]]; then
    local name
    read -r name < "$ETC_DIR/hub-health-name"
    if [[ ! "$name" =~ ^[A-Za-z0-9][A-Za-z0-9.-]*$ ]]; then
      echo "error: invalid Hub TLS name in $ETC_DIR/hub-health-name" >&2
      return 1
    fi
    curl -fsS --max-time 5 --noproxy '*' \
      --resolve "$name:${host_listen##*:}:${host_listen%:*}" "https://$name:${host_listen##*:}/healthz"
  elif [[ -f "$ca" ]]; then
    curl -fsS --max-time 5 --cacert "$ca" "$url"
  else
    curl -fsS --max-time 5 "$url"
  fi
  echo
}

case "$ACTION" in
  start)
    for_each_target start_one
    ;;
  stop)
    for_each_target stop_one
    ;;
  restart)
    for_each_target stop_one
    for_each_target start_one
    ;;
  status)
    for svc in hub agent; do
      if [[ "$svc" == agent && "$VM_AGENTS" -eq 1 ]]; then
        echo "agent: managed on the development VMs"
        continue
      fi
      if is_running "$svc"; then
        sjson="{}"
        if [[ -f "$(status_file "$svc")" ]]; then
          sjson="$(cat "$(status_file "$svc")")"
        fi
        echo "$svc: running pid=$(cat "$(pid_file "$svc")") status=$sjson"
      else
        echo "$svc: stopped"
      fi
    done
    ;;
  version)
    echo "=== deployed manifest ==="
    if [[ -f "$RUN_DIR/deployed-version.json" ]]; then
      cat "$RUN_DIR/deployed-version.json"
      echo
    else
      echo "(none)"
    fi
    for svc in hub agent; do
      echo "=== binary pilotd-$svc ==="
      if [[ -x "$BIN_DIR/pilotd-$svc" ]]; then
        "$BIN_DIR/pilotd-$svc" --version-json
      else
        echo "(missing)"
      fi
      if is_running "$svc" && [[ -f "$(status_file "$svc")" ]]; then
        echo "=== running pilotd-$svc ==="
        cat "$(status_file "$svc")"
        echo
      fi
    done
    ;;
  health)
    case "$TARGET" in
      hub|agent|all) ;;
      *) echo "error: unknown target '$TARGET' (expected hub|agent|all)" >&2; exit 2 ;;
    esac
    if [[ "$TARGET" != agent ]]; then
      if ! is_running hub; then
        echo "error: pilotd-hub is not running" >&2
        exit 1
      fi
      hub_health
    fi
    if [[ "$TARGET" != hub ]]; then
      if ! is_running agent; then
        echo "error: pilotd-agent is not running" >&2
        exit 1
      fi
      agent_ls="$(jq -r '.listening_sockets' "$(status_file agent)")"
      if [[ "$agent_ls" != 0 ]]; then
        echo "error: pilotd-agent listening_sockets=$agent_ls (expected 0)" >&2
        exit 1
      fi
      cat "$(status_file agent)"
      echo
    fi
    ;;
  *)
    echo "error: unknown action '$ACTION'" >&2
    exit 2
    ;;
esac
