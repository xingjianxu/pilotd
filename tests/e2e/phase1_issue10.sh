#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue10.XXXXXX")"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"
AGENT_LOG="$ISO_DIR/agent.log"

cleanup() {
  if [[ -n "${AGENT_PID:-}" ]] && kill -0 "$AGENT_PID" 2>/dev/null; then
    kill -TERM "$AGENT_PID" 2>/dev/null || true
    wait "$AGENT_PID" 2>/dev/null || true
  fi
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

if [[ ! -x "$AGENT_BIN" ]]; then
  cargo build --locked --bin pilotd-agent
fi

mkdir -p "$ISO_DIR/state" "$ISO_DIR/run" "$ISO_DIR/empty-sys/class/hwmon"

# 1. Run isolated Agent with missing hwmon and missing D-Bus socket to verify independent degradation
#    and zero capabilities / zero listening sockets / zero child process spawning.
cat >"$ISO_DIR/agent-degraded.toml" <<EOF
[node]
node_id = "e2e-issue10-degraded"
state_dir = "$ISO_DIR/state"

[hub]
transport = "uds"
uds_path = "$ISO_DIR/run/hub.sock"

[collector]
default_interval_ms = 1000
systemd_units = ["pilotd-agent.service"]
dbus_socket = "$ISO_DIR/nonexistent-dbus.sock"
sys_root = "$ISO_DIR/empty-sys"
use_netlink = true

[runtime]
status_file = "$ISO_DIR/run/agent-status.json"
pid_file = "$ISO_DIR/run/agent.pid"
EOF

"$AGENT_BIN" --config "$ISO_DIR/agent-degraded.toml" >"$AGENT_LOG" 2>&1 &
AGENT_PID=$!

for _ in $(seq 1 100); do
  if [[ -f "$ISO_DIR/run/agent-status.json" ]] && jq -e '.modules | length >= 2' "$ISO_DIR/run/agent-status.json" >/dev/null 2>&1; then
    break
  fi
  sleep 0.05
done

# Let at least 2 collection cycles run so CPU/softirq/net_if deltas are computed
sleep 2.2

STATUS_JSON="$(cat "$ISO_DIR/run/agent-status.json")"
echo "[1/3] Degraded agent status: $STATUS_JSON"

test "$(jq -r '.profile' <<<"$STATUS_JSON")" = "basic"
test "$(jq -r '.cap_eff' <<<"$STATUS_JSON")" = "0000000000000000"
test "$(jq -r '.listening_sockets' <<<"$STATUS_JSON")" = "0"

SYS_STATE="$(jq -r '.modules[] | select(.module_id=="sys") | .state' <<<"$STATUS_JSON")"
SYS_SAMPLES="$(jq -r '.modules[] | select(.module_id=="sys") | .samples_emitted' <<<"$STATUS_JSON")"
NET_STATE="$(jq -r '.modules[] | select(.module_id=="net_if") | .state' <<<"$STATUS_JSON")"
NET_SAMPLES="$(jq -r '.modules[] | select(.module_id=="net_if") | .samples_emitted' <<<"$STATUS_JSON")"

test "$SYS_STATE" = "degraded"
test "$SYS_SAMPLES" -gt 0
test "$NET_STATE" = "ok"
test "$NET_SAMPLES" -gt 0

echo "[2/3] Checking zero external process spawning and low resource footprint"
# Verify zero child processes exist under any task of pilotd-agent
CHILDREN="$(cat /proc/"$AGENT_PID"/task/*/children 2>/dev/null | tr -d '[:space:]' || true)"
test -z "$CHILDREN"
RSS_KB="$(awk '/^VmRSS:/ {print $2}' "/proc/$AGENT_PID/status")"
echo "  VmRSS=${RSS_KB} KiB, cap_eff=0000000000000000, children=none"
# Debug binary RSS is well below 32 MiB; release binary is measured separately during verification.
test "$RSS_KB" -lt 65536

kill -TERM "$AGENT_PID"
wait "$AGENT_PID"
unset AGENT_PID

echo "[3/3] Checking clean shutdown removed status/pid files"
test ! -e "$ISO_DIR/run/agent-status.json"
test ! -e "$ISO_DIR/run/agent.pid"

echo "phase1_issue10 E2E PASS"
