#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

CHROME_BIN="${CHROME_BIN:-$(command -v chromium || command -v google-chrome || ls -1 /nix/store/*-chromium-*/bin/chromium 2>/dev/null | head -n 1 || true)}"
if [[ -z "$CHROME_BIN" || ! -x "$CHROME_BIN" ]]; then
  echo "error: chromium binary not found; set CHROME_BIN" >&2
  exit 1
fi

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue16.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19056
HUB_PID=""
AGENT_PID=""

stop_proc() {
  local pid="${1:-}"
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 40); do
      kill -0 "$pid" 2>/dev/null || return 0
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

export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
"$REPO_ROOT/scripts/build-web.sh"
cd "$REPO_ROOT"
cargo build --locked --bins
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e16-ca" >/dev/null 2>&1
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
SPKI="$(openssl x509 -in "$RT_DIR/etc/certs/server.pem" -pubkey -noout \
  | openssl pkey -pubin -outform der \
  | openssl dgst -sha256 -binary \
  | openssl base64 -A)"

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
commit_interval_ms = 200

[runtime]
status_file = "$RT_DIR/run/hub-status.json"
pid_file = "$RT_DIR/run/hub.pid"
EOF

cat >"$RT_DIR/etc/agent.toml" <<EOF
[node]
node_id = "node-cfg-e2e"
state_dir = "$RT_DIR/data/agent"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/agent.token"

[limits]
min_interval_ms = 4000
max_boost_ttl_secs = 60
max_flow_entries = 2000

[collector]
default_interval_ms = 15000

[runtime]
status_file = "$RT_DIR/run/agent-status.json"
pid_file = "$RT_DIR/run/agent.pid"
EOF

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" >"$ISO_DIR/hub.log" 2>&1 &
HUB_PID=$!
for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/hub-status.json" && -S "$RT_DIR/run/hub.sock" ]]; then break; fi
  sleep 0.05
done

COOKIE_JAR="$ISO_DIR/cookies.txt"
CSRF="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -c "$COOKIE_JAR" \
  -H 'Content-Type: application/json' -d '{"password":"1"}' \
  "https://127.0.0.1:$PORT/api/v1/auth/login" | jq -r '.csrf_token')"
TOK="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"node-cfg-e2e","label":"e2e-16"}' \
  "https://127.0.0.1:$PORT/api/v1/tokens" | jq -r '.token')"
printf '%s\n' "$TOK" >"$RT_DIR/etc/agent.token"
chmod 0600 "$RT_DIR/etc/agent.token"

"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" >"$ISO_DIR/agent.log" 2>&1 &
AGENT_PID=$!
for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/agent-status.json" ]]; then break; fi
  sleep 0.05
done
sleep 0.5

echo "[1/2] Chromium E2E: config push clamping, policy rejection, and diagnostics panels"
node "$REPO_ROOT/tests/e2e/phase2_issue16_browser.mjs" \
  "$CHROME_BIN" "https://127.0.0.1:$PORT" "$SPKI" "$ISO_DIR/chrome-profile"

echo "[2/2] Verify offline restart re-clamps effective-config.json under tightened local limits"
SNAP_VER="$(jq -r '.version' "$RT_DIR/data/agent/effective-config.json")"
test "$SNAP_VER" = "1"
stop_proc "$AGENT_PID"
AGENT_PID=""
stop_proc "$HUB_PID"
HUB_PID=""

sed -i 's/min_interval_ms = 4000/min_interval_ms = 12000/' "$RT_DIR/etc/agent.toml"
"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" >"$ISO_DIR/agent2.log" 2>&1 &
AGENT_PID=$!
for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/agent-status.json" ]]; then break; fi
  sleep 0.05
done
RESTART_VER="$(jq -r '.config_version' "$RT_DIR/run/agent-status.json")"
SYS_INTERVAL="$(jq -r '.modules[] | select(.module_id=="sys") | .active_interval_ms' "$RT_DIR/run/agent-status.json")"
echo "  offline restart config_version=$RESTART_VER sys.active_interval_ms=$SYS_INTERVAL"
test "$RESTART_VER" = "1"
test "$SYS_INTERVAL" = "12000"

echo "phase2_issue16 E2E PASS"
