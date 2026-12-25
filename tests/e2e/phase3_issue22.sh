#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue22.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19062
HUB_PID=""
NS_PID=""
DEG_PID=""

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
    echo "=== agent-priv.log ==="; cat "$ISO_DIR/agent-priv.log" 2>/dev/null || true
    echo "=== agent-deg.log ==="; cat "$ISO_DIR/agent-deg.log" 2>/dev/null || true
    echo "=== hub.log ==="; tail -n 25 "$ISO_DIR/hub.log" 2>/dev/null || true
  fi
  touch "$ISO_DIR/stop-agent" 2>/dev/null || true
  stop_proc "$NS_PID"
  stop_proc "$DEG_PID"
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

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent-priv" "$RT_DIR/data/agent-deg" "$RT_DIR/run"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent-priv" "$RT_DIR/data/agent-deg" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e22-ca" >/dev/null 2>&1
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
    -d "{\"node_id\":\"$nid\",\"label\":\"e2e22\"}" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); require('fs').writeFileSync('$out', d.token);"
  chmod 0600 "$out"
}

issue_tok "node-ct-priv" "$RT_DIR/etc/priv.token"
issue_tok "node-ct-deg" "$RT_DIR/etc/deg.token"

cat >"$RT_DIR/etc/agent-priv.toml" <<EOF
[node]
node_id = "node-ct-priv"
state_dir = "$RT_DIR/data/agent-priv"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/priv.token"

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/priv-status.json"
pid_file = "$RT_DIR/run/priv.pid"
EOF

cat >"$RT_DIR/etc/agent-deg.toml" <<EOF
[node]
node_id = "node-ct-deg"
state_dir = "$RT_DIR/data/agent-deg"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/deg.token"

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/deg-status.json"
pid_file = "$RT_DIR/run/deg.pid"
EOF

# Privileged namespace with nf_conntrack_acct=0 and real ctnetlink CPU stats.
cat >"$ISO_DIR/ns-agent.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
ip link set lo up
ACCT=\$(cat /proc/sys/net/netfilter/nf_conntrack_acct 2>/dev/null || echo "missing")
echo "\$ACCT" > "$ISO_DIR/acct.txt"
"$AGENT_BIN" --config "$RT_DIR/etc/agent-priv.toml" >"$ISO_DIR/agent-priv.log" 2>&1 &
APID=\$!
trap 'kill -TERM \$APID 2>/dev/null || true; wait \$APID 2>/dev/null || true' EXIT
while [[ ! -f "$ISO_DIR/stop-agent" ]]; do sleep 0.1; done
EOF
chmod +x "$ISO_DIR/ns-agent.sh"
unshare -Urmn bash "$ISO_DIR/ns-agent.sh" &
NS_PID=$!

# Unprivileged node on host without CAP_NET_ADMIN.
setpriv --no-new-privs --inh-caps -all --ambient-caps -all \
  "$AGENT_BIN" --config "$RT_DIR/etc/agent-deg.toml" >"$ISO_DIR/agent-deg.log" 2>&1 &
DEG_PID=$!

for _ in $(seq 1 60); do
  ONLINE_OK=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/overview" | node -e '
    const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
    const on = new Set((d.nodes || []).filter(n => n.online).map(n => n.node_id));
    console.log(on.has("node-ct-priv") && on.has("node-ct-deg") ? "yes" : "no");
  ' 2>/dev/null || echo "no")
  [[ "$ONLINE_OK" == "yes" ]] && break
  sleep 0.1
done

# Enable low-frequency conntrack (without details!) on both nodes; verify min_interval_ms=5000 clamps 1000ms.
for nid in node-ct-priv node-ct-deg; do
  RESP=$(curl -ksS -b "$COOKIE_JAR" -X PUT "https://127.0.0.1:$PORT/api/v1/nodes/$nid/config" \
    -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
    -d '{"modules":[{"module_id":"conntrack","enabled":true,"interval_ms":1000,"topology_every_n":10,"details_allowed":false}]}')
  echo "$RESP" | node -e '
    const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
    if (d.last_ack_status !== "clamped") { console.error("expected clamped", d); process.exit(1); }
    const ct = d.effective_modules.find(m => m.module_id === "conntrack");
    if (!ct || ct.interval_ms < 5000) { console.error("expected >=5000ms floor", ct); process.exit(1); }
  '
done

sleep 6.5

PRIV_CT=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/nodes/node-ct-priv/conntrack")
echo "[e2e22] acct=$(cat "$ISO_DIR/acct.txt" 2>/dev/null || echo unknown) priv=$PRIV_CT"
echo "$PRIV_CT" | node -e '
const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
if (!d.capacity_available) { console.error("expected priv capacity_available", d); process.exit(1); }
if (d.max.value === null || d.max.value <= 0) { console.error("expected positive nf_conntrack_max", d); process.exit(1); }
if (d.utilization_pct.quality !== "ok") { console.error("expected utilization_pct ok", d); process.exit(1); }
if (!d.stats_available) { console.error("expected priv ctnetlink stats_available", d); process.exit(1); }
for (const k of ["insert_failed", "drop", "early_drop"]) {
  if (d[k].quality !== "ok") { console.error("expected ok stats for", k, d); process.exit(1); }
}
'

DEG_CT=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/nodes/node-ct-deg/conntrack")
echo "[e2e22] deg=$DEG_CT"
echo "$DEG_CT" | node -e '
const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
if (d.module_state !== "degraded" && d.module_state !== "permission_denied") {
  console.error("expected degraded or permission_denied on unprivileged node", d); process.exit(1);
}
if (d.stats_available) {
  console.error("expected ctnetlink stats unavailable without CAP_NET_ADMIN", d); process.exit(1);
}
'

# Base monitoring must remain online and healthy on degraded node.
curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/overview" | node -e '
const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
const deg = d.nodes.find(n => n.node_id === "node-ct-deg");
if (!deg || !deg.online || deg.cpu_utilization.quality !== "ok") {
  console.error("expected base sys metrics ok on degraded node", deg); process.exit(1);
}
'

E2E_OK=1
echo "phase3_issue22 E2E PASS"
