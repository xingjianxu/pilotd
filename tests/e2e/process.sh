#!/usr/bin/env bash
# Read process data from a private PID namespace and query an isolated Hub.
set -euo pipefail
if [[ "${PILOTD_TEST_PROCESS:-}" != 1 ]]; then
  echo "SKIP process E2E (set PILOTD_TEST_PROCESS=1 with user namespaces available)"
  exit 0
fi
if [[ "${PILOTD_TEST_PROCESS_ACTIONS:-}" == 1 && "$EUID" == 0 ]]; then
  echo "Process operation E2E requires a non-root test user" >&2
  exit 1
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/proc.XXXXXXXX")"
instance=""
stop_agent() {
  if [[ -n "$instance" ]]; then
    # unshare --kill-child terminates the namespace after its launcher exits.
    kill -KILL "$instance" 2>/dev/null || true
    wait "$instance" 2>/dev/null || true
    instance=""
  fi
}
cleanup() {
  stop_agent
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Process E2E failed on line $LINENO" >&2' ERR

mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
origin="http://127.0.0.1:$port"
url="$origin/api/v1"
http() {
  curl -sS --max-time 12 --noproxy '*' \
    -H 'Content-Type: application/json' "$@"
}
api() {
  http --fail -b "$root/cookies" "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
endpoint="$url/nodes/dev-local/processes"
list='{"scope":"list"}'
process_request() {
  local payload="$1"
  shift
  http -b "$root/cookies" -H "X-CSRF-Token: $csrf" -d "$payload" "$@" "$endpoint"
}
snapshot() {
  process_request "$list" "$@"
}
wait_for_process_request() {
  local payload="$1"
  shift
  for _ in {1..80}; do
    if process_request "$payload" | jq -e "$@" >/dev/null; then return; fi
    sleep .2
  done
  return 1
}
wait_for() {
  wait_for_process_request "$list" "$@"
}
fixture_target() {
  local kind="$1" session
  session="$(snapshot | jq -er '.session | select(type == "string" and length > 0)')"
  jq -ce --arg session "$session" --arg kind "$kind" '
    {session: $session, pid: .[$kind], start_ticks: .[$kind + "_start"]}
  ' "$root/fixture.json"
}
target_scope() {
  jq -c --arg scope "$2" '. + {scope:$scope}' <<<"$1"
}
suffix="${root: -6}"
parent_name="pd-a-$suffix"
worker_name="pd-b-$suffix"
spare_name="pd-c-$suffix"
secret="pilotd-fixture-argument-$suffix"
start_agent() {
  rm -f "$root/fixture.json" "$root/worker.stop"
  unshare --user --map-current-user --pid --fork --kill-child --mount-proc \
    python3 tests/e2e/process-fixture.py "$root" "$1" "$root/etc/agent.toml" \
    "$parent_name" "$worker_name" "$secret" >>"$root/logs/agent.log" 2>&1 &
  instance=$!
  for _ in {1..80}; do
    [[ ! -s "$root/fixture.json" ]] || return 0
    kill -0 "$instance" 2>/dev/null || return 1
    sleep .2
  done
  return 1
}

# Authentication and CSRF are required even when the node is offline.
test "$(http -d "$list" -o /dev/null -w '%{http_code}' "$endpoint")" = 401
test "$(http -b "$root/cookies" -d "$list" -o /dev/null -w '%{http_code}' "$endpoint")" = 403
# The default 30-second system interval exceeds the diagnostics wait loop.
# A short interval gives the diagnostics query a timing sample on its own.
if [[ "${PILOTD_TEST_PROCESS_DIAGNOSTICS:-}" == 1 ]]; then
  printf '\n[collector]\ndefault_interval_ms = 1000\n' >>"$root/etc/agent.toml"
fi
cp "$root/etc/agent.toml" "$root/default-agent.toml"
printf '\n[process]\nallow_list = false\n' >>"$root/etc/agent.toml"
start_agent "$root/bin/pilotd-agent"
wait_for '.error == "denied" and (has("rows") | not)'
if [[ "${PILOTD_TEST_PROCESS_DIAGNOSTICS:-}" == 1 ]]; then
  source tests/e2e/process/diagnostics.sh
fi
stop_agent
wait_for '.error == "offline"'

cp "$root/default-agent.toml" "$root/etc/agent.toml"
cat >>"$root/etc/agent.toml" <<'TOML'

[process]
allow_io_table = false
TOML
if [[ "${PILOTD_TEST_PROCESS_DIAGNOSTICS:-}" == 1 ]]; then
  printf 'allow_agent_diagnostics = false\n' >>"$root/etc/agent.toml"
fi
start_agent "$root/bin/pilotd-agent"
wait_for --arg name "$worker_name" 'any(.rows[]?; .name == $name)'
if [[ "${PILOTD_TEST_PROCESS_DIAGNOSTICS:-}" == 1 ]]; then
  wait_for_process_request '{"scope":"agent"}' '.error == "denied" and (has("resource") | not)'
fi
snapshot -D "$root/headers" >"$root/sample.json"
grep -Eiq '^cache-control:.*no-store' "$root/headers"
jq -e --arg parent "$parent_name" --arg worker "$worker_name" --arg secret "$secret" \
  --slurpfile fixture "$root/fixture.json" '
  ($fixture[0]) as $p |
  (.session | type == "string" and length > 0) and .sampled_at_ms > 0 and .scanned >= 3 and
  .cpu_count > 0 and .mem_total_bytes > 0 and .min_interval_ms >= 1000 and
  .truncated == false and
  any(.rows[]; .pid == $p.parent and .ppid == 0 and .name == $parent and
      .uid == $p.uid and .start_ticks == $p.parent_start) and
  any(.rows[]; .pid == $p.worker and .ppid == $p.parent and .name == $worker and
      .uid == $p.uid and .start_ticks == $p.worker_start and .rss_bytes > 0) and
  any(.rows[]; .pid == $p.agent and .is_agent == true) and
  ((tostring | contains($secret)) | not)
' "$root/sample.json" >/dev/null
# Denied I/O counters leave the ordinary process rows available.
http -b "$root/cookies" -H "X-CSRF-Token: $csrf" -d '{"scope":"list","io":true}' "$endpoint" |
  jq -e --arg name "$worker_name" '
    .io_available == false and any(.rows[]; .name == $name) and
    all(.rows[]; .read_bps == null and .write_bps == null)
  ' >/dev/null

# Interleaved clients request process data together. A fresh frame is shared.
sleep "$(jq -r '.min_interval_ms / 1000 + 0.2' "$root/sample.json")"
requests=()
for n in {1..4}; do
  snapshot >"$root/sample-$n.json" &
  requests+=("$!")
done
for request in "${requests[@]}"; do wait "$request"; done
jq -es --arg name "$worker_name" --slurpfile before "$root/sample.json" '
  length == 4 and (map(.sampled_at_ms) | unique | length == 1) and
  (map(.session) | unique) == [$before[0].session] and
  .[0].sampled_at_ms > $before[0].sampled_at_ms and
  all(.[]; any(.rows[]?; .name == $name and (.cpu_pct | type == "number" and . > 0)))
' "$root"/sample-*.json >/dev/null

if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/process-browser.cjs "$origin" "$parent_name" "$worker_name" "$root"
else
  echo "SKIP process browser E2E (set PILOTD_PLAYWRIGHT_CORE and PILOTD_CHROMIUM)"
fi

touch "$root/worker.stop"
wait_for --arg name "$worker_name" '.sampled_at_ms > 0 and all(.rows[]; .name != $name)'
stop_agent
wait_for '.error == "offline"'
if [[ "${PILOTD_TEST_PROCESS_DETAILS:-}" == 1 || "${PILOTD_TEST_PROCESS_ACTIONS:-}" == 1 ]]; then
  if [[ "${PILOTD_TEST_PROCESS_DETAILS:-}" == 1 ]]; then
    sed -i '/^allow_io_table = false/d' "$root/etc/agent.toml"
  fi
  if [[ "${PILOTD_TEST_PROCESS_ACTIONS:-}" == 1 ]]; then
    printf 'allow_actions = true\nallowed_target_uids = [%s]\nallowed_signals = ["TERM","KILL","STOP","CONT"]\n' \
      "$EUID" >>"$root/etc/agent.toml"
  fi
  start_agent "$root/bin/pilotd-agent"
  wait_for --arg name "$worker_name" 'any(.rows[]?; .name == $name)'
  if [[ "${PILOTD_TEST_PROCESS_DETAILS:-}" == 1 ]]; then
    source tests/e2e/process/details.sh
  fi
  if [[ "${PILOTD_TEST_PROCESS_ACTIONS:-}" == 1 ]]; then
    source tests/e2e/process/actions.sh
  fi
  stop_agent
  wait_for '.error == "offline"'
fi
if [[ -n "${PILOTD_TEST_OLD_AGENT:-}" ]]; then
  cp "$root/default-agent.toml" "$root/etc/agent.toml"
  start_agent "$PILOTD_TEST_OLD_AGENT"
  wait_for '.error == "unsupported" and (has("rows") | not)'
  stop_agent
else
  echo "SKIP old Agent compatibility (set PILOTD_TEST_OLD_AGENT to the older binary)"
fi

# Check live SQLite files, Agent state files, logs and the metric series dictionary.
python3 - "$root" "$parent_name" "$worker_name" "$spare_name" "$secret" <<'PY'
from pathlib import Path
import json
import sqlite3
import sys

root = Path(sys.argv[1])
markers = [value.encode() for value in sys.argv[2:]]
for subdirectory in ("data", "logs", "run"):
    for file in (root / subdirectory).rglob("*"):
        if file.is_file():
            contents = file.read_bytes()
            if any(marker in contents for marker in markers):
                raise SystemExit(f"unexpected process metadata in {file.name}")

database = root / "data" / "hub" / "pilotd.db"
with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
    for metric, labels in db.execute("SELECT metric_id, labels_json FROM metric_series"):
        if metric.startswith(("process.", "process_", "proc.", "proc_")) or (
            {"pid", "ppid", "start_ticks"} & set(json.loads(labels))
        ):
            raise SystemExit("unexpected process metric in SQLite")
PY
echo "Process snapshot and local policy E2E PASS"
