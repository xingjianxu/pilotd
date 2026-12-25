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

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue23.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19063
DNAT_FRONT_PORT=19501
DNAT_BACK_PORT=19502
HUB_PID=""
NS_PID=""
UNAUTH_PID=""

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
  if [[ "${E2E_OK:-0}" != "1" ]]; then
    echo "=== ns.log ==="; cat "$ISO_DIR/ns.log" 2>/dev/null || true
    echo "=== agent-priv.log ==="; cat "$ISO_DIR/agent-priv.log" 2>/dev/null || true
    echo "=== hub.log ==="; tail -n 25 "$ISO_DIR/hub.log" 2>/dev/null || true
  fi
  touch "$ISO_DIR/stop-agent" 2>/dev/null || true
  stop_proc "$NS_PID"
  stop_proc "$UNAUTH_PID"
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

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent-priv" "$RT_DIR/data/agent-unauth" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent-priv" "$RT_DIR/data/agent-unauth" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e23-ca" >/dev/null 2>&1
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

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" >"$ISO_DIR/hub.log" 2>&1 &
HUB_PID=$!
for _ in $(seq 1 50); do
  curl -ksf "https://127.0.0.1:$PORT/healthz" >/dev/null 2>&1 && break
  sleep 0.1
done

COOKIE_JAR="$ISO_DIR/cookies.txt"
CSRF=$(curl -ksS -c "$COOKIE_JAR" -X POST "https://127.0.0.1:$PORT/api/v1/auth/login" \
  -H "Content-Type: application/json" -d '{"password":"1"}' | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); console.log(d.csrf_token);")

issue_tok() {
  local nid="$1"
  local out="$2"
  curl -ksS -b "$COOKIE_JAR" -X POST "https://127.0.0.1:$PORT/api/v1/tokens" \
    -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
    -d "{\"node_id\":\"$nid\",\"label\":\"e2e23\"}" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); require('fs').writeFileSync('$out', d.token);"
  chmod 0600 "$out"
}

issue_tok "node-flow-priv" "$RT_DIR/etc/priv.token"
issue_tok "node-flow-unauth" "$RT_DIR/etc/unauth.token"

cat >"$RT_DIR/etc/agent-priv.toml" <<EOF
[node]
node_id = "node-flow-priv"
state_dir = "$RT_DIR/data/agent-priv"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/priv.token"

[policy]
allow_conntrack_details = true

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 2000

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/priv-status.json"
pid_file = "$RT_DIR/run/priv.pid"
EOF

cat >"$RT_DIR/etc/agent-unauth.toml" <<EOF
[node]
node_id = "node-flow-unauth"
state_dir = "$RT_DIR/data/agent-unauth"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/unauth.token"

[policy]
allow_conntrack_details = false

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/unauth-status.json"
pid_file = "$RT_DIR/run/unauth.pid"
EOF

# Keep a real DNAT TCP flow ESTABLISHED inside an isolated netns.
cat >"$ISO_DIR/tcp-hold.mjs" <<EOF
import net from "node:net";
const backPort = Number(process.argv[2]);
const frontPort = Number(process.argv[3]);
const sockets = [];
const srv = net.createServer((s) => {
  sockets.push(s);
  s.on("error", () => {});
});
await new Promise((r) => srv.listen(backPort, "127.0.0.1", r));
for (let i = 0; i < 3; i++) {
  const c = net.connect({ host: "127.0.0.2", port: frontPort });
  c.on("error", () => {});
  sockets.push(c);
}
setInterval(() => {}, 1000);
EOF

cat >"$ISO_DIR/ns-agent.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
ip link set lo up
ip addr add 127.0.0.2/8 dev lo
nft add table ip pilotd_e2e23
nft 'add chain ip pilotd_e2e23 output { type nat hook output priority -100; policy accept; }'
nft "add rule ip pilotd_e2e23 output ip daddr 127.0.0.2 tcp dport $DNAT_FRONT_PORT dnat to 127.0.0.1:$DNAT_BACK_PORT"
node "$ISO_DIR/tcp-hold.mjs" "$DNAT_BACK_PORT" "$DNAT_FRONT_PORT" >"$ISO_DIR/tcp-hold.log" 2>&1 &
HPID=\$!
sleep 0.3
echo "ct_count=$(cat /proc/sys/net/netfilter/nf_conntrack_count)"
"$AGENT_BIN" --config "$RT_DIR/etc/agent-priv.toml" >"$ISO_DIR/agent-priv.log" 2>&1 &
APID=\$!
trap 'kill -TERM \$APID \$HPID 2>/dev/null || true; wait \$APID 2>/dev/null || true' EXIT
while [[ ! -f "$ISO_DIR/stop-agent" ]]; do sleep 0.1; done
EOF
chmod +x "$ISO_DIR/ns-agent.sh"

unshare -Urmn bash "$ISO_DIR/ns-agent.sh" >"$ISO_DIR/ns.log" 2>&1 &
NS_PID=$!

"$AGENT_BIN" --config "$RT_DIR/etc/agent-unauth.toml" >"$ISO_DIR/agent-unauth.log" 2>&1 &
UNAUTH_PID=$!

for _ in $(seq 1 60); do
  ONLINE_OK=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/overview" | node -e '
    const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
    const on = new Set((d.nodes || []).filter(n => n.online).map(n => n.node_id));
    console.log(on.has("node-flow-priv") && on.has("node-flow-unauth") ? "yes" : "no");
  ' 2>/dev/null || echo "no")
  [[ "$ONLINE_OK" == "yes" ]] && break
  sleep 0.1
done

node "$REPO_ROOT/tests/e2e/phase3_issue23_browser.mjs" \
  "$CHROME_BIN" "https://127.0.0.1:$PORT" "$SPKI" "$ISO_DIR/chrome-profile" "$DNAT_BACK_PORT" "127.0.0.2"

# Verify zero flow data persisted to Hub SQLite DB or logs!
DB_HITS=$(sqlite3 "$RT_DIR/data/hub/pilotd.db" ".dump" 2>/dev/null | grep -c "$DNAT_FRONT_PORT\|$DNAT_BACK_PORT\|127.0.0.2" || true)
LOG_HITS=$(cat "$ISO_DIR/hub.log" "$ISO_DIR/agent-priv.log" 2>/dev/null | grep -c "$DNAT_FRONT_PORT\|$DNAT_BACK_PORT\|127.0.0.2" || true)
if [[ "${DB_HITS:-0}" != "0" ]] || [[ "${LOG_HITS:-0}" != "0" ]]; then
  echo "error: flow entry leaked to disk/logs! db_hits=$DB_HITS log_hits=$LOG_HITS" >&2
  exit 1
fi

E2E_OK=1
echo "phase3_issue23 E2E PASS (zero flow persistence verified: db_hits=0 log_hits=0)"
