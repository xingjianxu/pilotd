#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue15.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
HUB_LOG="$ISO_DIR/hub.log"
AGENT_LOG="$ISO_DIR/agent.log"
PORT=19055
HUB_PID=""
AGENT_PID=""

stop_proc() {
  local pid="${1:-}"
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 40); do
      if ! kill -0 "$pid" 2>/dev/null; then
        return 0
      fi
      sleep 0.05
    done
    kill -KILL "$pid" 2>/dev/null || true
  fi
}

cleanup() {
  stop_proc "$AGENT_PID"
  stop_proc "$HUB_PID"
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

cd "$REPO_ROOT"
cargo build --locked --bins
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e15-ca" >/dev/null 2>&1
cat >"$RT_DIR/etc/certs/ext.cnf" <<EOF
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EOF
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/server.key" -out "$RT_DIR/etc/certs/server.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1
openssl x509 -req -in "$RT_DIR/etc/certs/server.csr" -CA "$RT_DIR/etc/certs/ca.pem" \
  -CAkey "$RT_DIR/etc/certs/ca.key" -CAcreateserial \
  -out "$RT_DIR/etc/certs/server.pem" -days 2 -extfile "$RT_DIR/etc/certs/ext.cnf" >/dev/null 2>&1

cat >"$RT_DIR/etc/hub.toml" <<EOF
[server]
listen = "127.0.0.1:$PORT"
uds_path = "$RT_DIR/run/hub.sock"
uds_mode = "0660"
tls_cert = "$RT_DIR/etc/certs/server.pem"
tls_key = "$RT_DIR/etc/certs/server.key"

[storage]
data_dir = "$RT_DIR/data/hub"
db_path = "$RT_DIR/data/hub/pilotd.db"
sqlite_synchronous = "NORMAL"
commit_interval_ms = 500

[auth]
session_ttl_secs = 3600
login_rate_limit_per_min = 20
trusted_origins = []

[runtime]
status_file = "$RT_DIR/run/hub-status.json"
pid_file = "$RT_DIR/run/hub.pid"
EOF

cat >"$RT_DIR/etc/agent.toml" <<EOF
[node]
node_id = "node-buf-15"
state_dir = "$RT_DIR/data/agent"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/agent.token"

[collector]
default_interval_ms = 1000

[transport]
flush_window_ms = 100
max_samples_per_batch = 1
max_batch_bytes = 32768
ring_buffer_bytes = 65536
max_buffered_batches = 4
max_in_flight_batches = 4
max_in_flight_bytes = 65536
backfill_max_batches_per_sec = 20
reconnect_backoff_min_ms = 200
reconnect_backoff_max_ms = 1000

[runtime]
status_file = "$RT_DIR/run/agent-status.json"
pid_file = "$RT_DIR/run/agent.pid"
EOF

start_hub() {
  "$HUB_BIN" --config "$RT_DIR/etc/hub.toml" >>"$HUB_LOG" 2>&1 &
  HUB_PID=$!
  for _ in $(seq 1 100); do
    if [[ -f "$RT_DIR/run/hub-status.json" && -S "$RT_DIR/run/hub.sock" ]]; then
      return 0
    fi
    sleep 0.05
  done
  echo "error: hub failed to start" >&2
  cat "$HUB_LOG" >&2
  exit 1
}

echo "[1/4] Start Hub and issue token for node-buf-15"
start_hub
COOKIE_JAR="$ISO_DIR/cookies.txt"
CSRF="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -c "$COOKIE_JAR" \
  -H 'Content-Type: application/json' -d '{"password":"1"}' \
  "https://127.0.0.1:$PORT/api/v1/auth/login" | jq -r '.csrf_token')"
TOK="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"node-buf-15","label":"e2e-15"}' \
  "https://127.0.0.1:$PORT/api/v1/tokens" | jq -r '.token')"
printf '%s\n' "$TOK" >"$RT_DIR/etc/agent.token"
chmod 0600 "$RT_DIR/etc/agent.token"

echo "[2/4] Start Agent, confirm initial ingest, then stop Hub to force ring-buffer eviction"
"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" >>"$AGENT_LOG" 2>&1 &
AGENT_PID=$!
for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/agent-status.json" ]] && [[ "$(jq -r '.acked_seq' "$RT_DIR/run/agent-status.json")" -ge 1 ]]; then
    break
  fi
  sleep 0.1
done
SESS1="$(jq -r '.session_id_prefix' "$RT_DIR/run/agent-status.json")"
ACK1="$(jq -r '.acked_seq' "$RT_DIR/run/agent-status.json")"
echo "  initial session=$SESS1 acked_seq=$ACK1"
test "$ACK1" -ge 1

stop_proc "$HUB_PID"
HUB_PID=""

# With 1s collection interval, 2 modules (sys + net_if) and max_samples_per_batch=1,
# max_buffered_batches=4 overflows quickly during a 5s outage.
sleep 5
EVICTED="$(jq -r '.evicted_batches' "$RT_DIR/run/agent-status.json")"
BUFFERED="$(jq -r '.buffered_batches' "$RT_DIR/run/agent-status.json")"
RSS_KB="$(awk '/VmRSS:/ {print $2}' "/proc/$AGENT_PID/status")"
echo "  during outage: evicted=$EVICTED buffered=$BUFFERED rss_kb=$RSS_KB"
test "$EVICTED" -ge 1
test "$BUFFERED" -le 4

echo "[3/4] Restart Hub; verify same session resumes, records sequence gap, and advances acked_seq"
start_hub
for _ in $(seq 1 100); do
  ACK2="$(jq -r '.acked_seq' "$RT_DIR/run/agent-status.json")"
  CONN="$(jq -r '.connected' "$RT_DIR/run/agent-status.json")"
  if [[ "$CONN" == "true" && "$ACK2" -gt "$ACK1" ]]; then
    break
  fi
  sleep 0.1
done
SESS2="$(jq -r '.session_id_prefix' "$RT_DIR/run/agent-status.json")"
ACK2="$(jq -r '.acked_seq' "$RT_DIR/run/agent-status.json")"
echo "  recovered session=$SESS2 acked_seq=$ACK2"
test "$SESS1" == "$SESS2"
test "$ACK2" -gt "$ACK1"

GAP_COUNT="$(sqlite3 -readonly "$RT_DIR/data/hub/pilotd.db" "SELECT COUNT(*) FROM sequence_gaps WHERE node_id='node-buf-15';")"
echo "  SQLite sequence_gaps count=$GAP_COUNT"
test "$GAP_COUNT" -ge 1

echo "[4/4] Restart Agent; verify new session_id boundary is created and recorded in Hub"
stop_proc "$AGENT_PID"
AGENT_PID=""
"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" >>"$AGENT_LOG" 2>&1 &
AGENT_PID=$!
for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/agent-status.json" ]] && [[ "$(jq -r '.connected' "$RT_DIR/run/agent-status.json")" == "true" ]]; then
    break
  fi
  sleep 0.1
done
SESS3="$(jq -r '.session_id_prefix' "$RT_DIR/run/agent-status.json")"
echo "  restarted session=$SESS3"
test "$SESS3" != "$SESS1"

SESS_ROWS="$(sqlite3 -readonly "$RT_DIR/data/hub/pilotd.db" "SELECT COUNT(*) FROM ingest_sessions WHERE node_id='node-buf-15';")"
echo "  SQLite distinct ingest_sessions=$SESS_ROWS"
test "$SESS_ROWS" -ge 2

echo "phase2_issue15 E2E PASS"
