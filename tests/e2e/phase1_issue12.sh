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

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue12.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
HUB_LOG="$ISO_DIR/hub.log"
PORT=19043

cleanup() {
  if [[ -n "${HUB_PID:-}" ]] && kill -0 "$HUB_PID" 2>/dev/null; then
    kill -TERM "$HUB_PID" 2>/dev/null || true
    wait "$HUB_PID" 2>/dev/null || true
  fi
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

echo "[1/5] Build isolated Vite bundle (uPlot chunk + .br/.gz) and embed into pilotd-hub"
export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
"$REPO_ROOT/scripts/build-web.sh"
test ! -e "$REPO_ROOT/web/dist"

cd "$REPO_ROOT"
cargo build --locked --bins
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent-uds" "$RT_DIR/data/agent-tls" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent-uds" "$RT_DIR/data/agent-tls" "$RT_DIR/run"

# Generate CA + server cert (SAN=localhost, 127.0.0.1) so TLS Agent verifies full chain & server_name
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e12-ca" >/dev/null 2>&1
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
chmod 0600 "$RT_DIR/etc/certs/server.key" "$RT_DIR/etc/certs/ca.key"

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
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "$RT_DIR/data/hub"
db_path = "$RT_DIR/data/hub/pilotd.db"
sqlite_synchronous = "NORMAL"
commit_interval_ms = 200

[auth]
session_ttl_secs = 3600
login_rate_limit_per_min = 20
trusted_origins = []

[runtime]
status_file = "$RT_DIR/run/hub-status.json"
pid_file = "$RT_DIR/run/hub.pid"
EOF

cat >"$RT_DIR/etc/agent-uds.toml" <<EOF
[node]
node_id = "node-uds-local"
state_dir = "$RT_DIR/data/agent-uds"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/uds.token"

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/agent-uds-status.json"
pid_file = "$RT_DIR/run/agent-uds.pid"
EOF

cat >"$RT_DIR/etc/agent-tls.toml" <<EOF
[node]
node_id = "node-tls-remote"
state_dir = "$RT_DIR/data/agent-tls"

[hub]
transport = "tls"
url = "https://127.0.0.1:$PORT"
ca_cert = "$RT_DIR/etc/certs/ca.pem"
server_name = "localhost"
token_file = "$RT_DIR/etc/tls.token"

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/agent-tls-status.json"
pid_file = "$RT_DIR/run/agent-tls.pid"
EOF

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" >"$HUB_LOG" 2>&1 &
HUB_PID=$!

for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/hub-status.json" ]] && [[ -S "$RT_DIR/run/hub.sock" ]]; then
    break
  fi
  sleep 0.05
done
test -S "$RT_DIR/run/hub.sock"

echo "[2/5] Verify standalone Hub serves rust-embed Brotli & Gzip assets (no Node.js server)"
UPLOT_ASSET="$(basename "$(ls "$PILOTD_WEB_DIST"/assets/uplot-*.js | head -n 1)")"
BR_HDRS="$(curl -fsS -D - -o /dev/null --cacert "$RT_DIR/etc/certs/ca.pem" -H 'Accept-Encoding: br, gzip' "https://127.0.0.1:$PORT/assets/$UPLOT_ASSET")"
echo "$BR_HDRS" | grep -qi '^content-encoding: br'
echo "$BR_HDRS" | grep -qi '^vary:.*accept-encoding'

GZ_HDRS="$(curl -fsS -D - -o /dev/null --cacert "$RT_DIR/etc/certs/ca.pem" -H 'Accept-Encoding: gzip' "https://127.0.0.1:$PORT/")"
echo "$GZ_HDRS" | grep -qi '^content-encoding: gzip'

echo "[3/5] Real Chromium E2E: UI login, Token issuance, UDS+TLS Agents live overview, offline, WS reconnect, revocation"
node "$REPO_ROOT/tests/e2e/phase1_issue12_browser.mjs" \
  "$CHROME_BIN" \
  "https://127.0.0.1:$PORT" \
  "$SPKI" \
  "$ISO_DIR/chrome-profile" \
  "$ISO_DIR" \
  "$AGENT_BIN" \
  "$RT_DIR/etc/agent-uds.toml" \
  "$RT_DIR/etc/agent-tls.toml" \
  "$RT_DIR/etc/uds.token" \
  "$RT_DIR/etc/tls.token"

echo "[4/5] Verify SQLite metrics_10s matches both UDS and TLS agents"
UDS_ROWS="$(sqlite3 -readonly "$RT_DIR/data/hub/pilotd.db" "SELECT COUNT(*) FROM metrics_10s WHERE node_id='node-uds-local' AND metric_id='sys.cpu.utilization';")"
TLS_ROWS="$(sqlite3 -readonly "$RT_DIR/data/hub/pilotd.db" "SELECT COUNT(*) FROM metrics_10s WHERE node_id='node-tls-remote' AND metric_id='sys.cpu.utilization';")"
echo "  SQLite metrics_10s rows: node-uds-local=$UDS_ROWS, node-tls-remote=$TLS_ROWS"
test "$UDS_ROWS" -ge 1
test "$TLS_ROWS" -ge 1

echo "[5/5] Verify ts-rs DTO drift check passes on clean repo and fails on simulated drift"
"$REPO_ROOT/scripts/check-web-types.sh"
DRIFT_DIR="$ISO_DIR/drifted-generated"
cp -r "$REPO_ROOT/web/src/generated" "$DRIFT_DIR"
echo "// simulated drift" >>"$DRIFT_DIR/OverviewSnapshotDto.ts"
if "$REPO_ROOT/scripts/check-web-types.sh" "$DRIFT_DIR" >/dev/null 2>&1; then
  echo "error: check-web-types.sh failed to detect simulated TypeScript DTO drift!" >&2
  exit 1
fi

echo "phase1_issue12 E2E PASS"
