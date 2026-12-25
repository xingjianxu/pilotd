#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue21.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19061
HUB_PID=""
NS_PID=""
DEG_PID=""
SVC_PID=""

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
  if [[ -f "$ISO_DIR/agent-deg.log" ]] && [[ "${E2E_OK:-0}" != "1" ]]; then
    echo "=== agent-deg.log ==="; cat "$ISO_DIR/agent-deg.log" || true
    echo "=== agent-priv.log ==="; cat "$ISO_DIR/agent-priv.log" || true
    echo "=== hub.log ==="; tail -n 30 "$ISO_DIR/hub.log" || true
  fi
  touch "$ISO_DIR/stop-agent" 2>/dev/null || true
  stop_proc "$NS_PID"
  stop_proc "$DEG_PID"
  stop_proc "$SVC_PID"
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
  -days 2 -subj "/CN=pilotd-e2e21-ca" >/dev/null 2>&1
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
curl -ksf "https://127.0.0.1:$PORT/healthz" >/dev/null

# Start local TCP listener, forbidden TCP listener, and UDP DNS responder (via node.js).
cat >"$ISO_DIR/services.mjs" <<'EOF'
import net from "node:net";
import dgram from "node:dgram";
import fs from "node:fs";

const infoPath = process.argv[2];
const tcpOk = net.createServer((s) => s.end());
const tcpForbid = net.createServer((s) => {
  fs.appendFileSync(infoPath + ".forbid", "hit\n");
  s.end();
});
const dnsSock = dgram.createSocket("udp4");
let dnsCount = 0;
dnsSock.on("message", (msg, rinfo) => {
  dnsCount += 1;
  // Drop every 3rd DNS query to simulate controllable packet loss.
  if (dnsCount % 3 === 0) return;
  if (msg.length < 12) return;
  const ans = Buffer.from([0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04, 192, 0, 2, 1]);
  const resp = Buffer.concat([msg, ans]);
  resp[2] = 0x81;
  resp[3] = 0x80;
  resp[6] = 0x00;
  resp[7] = 0x01;
  dnsSock.send(resp, rinfo.port, rinfo.address);
});

await new Promise((r) => tcpOk.listen(0, "127.0.0.1", r));
await new Promise((r) => tcpForbid.listen(0, "127.0.0.1", r));
await new Promise((r) => dnsSock.bind(0, "127.0.0.1", r));

fs.writeFileSync(infoPath, JSON.stringify({
  tcp_ok: tcpOk.address().port,
  tcp_forbid: tcpForbid.address().port,
  dns_port: dnsSock.address().port,
}));
EOF

node "$ISO_DIR/services.mjs" "$ISO_DIR/svc.json" >"$ISO_DIR/svc.log" 2>&1 &
SVC_PID=$!
for _ in $(seq 1 30); do
  [[ -f "$ISO_DIR/svc.json" ]] && break
  sleep 0.1
done
TCP_OK_PORT=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/svc.json','utf8')).tcp_ok)")
TCP_FORBID_PORT=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/svc.json','utf8')).tcp_forbid)")
DNS_PORT=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/svc.json','utf8')).dns_port)")
echo "[e2e21] local tcp_ok=$TCP_OK_PORT tcp_forbid=$TCP_FORBID_PORT dns=$DNS_PORT"

COOKIE_JAR="$ISO_DIR/cookies.txt"
CSRF=$(curl -ksS -c "$COOKIE_JAR" -X POST "https://127.0.0.1:$PORT/api/v1/auth/login" \
  -H "Content-Type: application/json" -d '{"password":"1"}' | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); console.log(d.csrf_token);")

issue_tok() {
  local nid="$1"
  local out="$2"
  curl -ksS -b "$COOKIE_JAR" -X POST "https://127.0.0.1:$PORT/api/v1/tokens" \
    -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
    -d "{\"node_id\":\"$nid\",\"label\":\"e2e21\"}" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); require('fs').writeFileSync('$out', d.token);"
  chmod 0600 "$out"
}

issue_tok "node-probe-priv" "$RT_DIR/etc/priv.token"
issue_tok "node-probe-deg" "$RT_DIR/etc/deg.token"

cat >"$RT_DIR/etc/agent-priv.toml" <<EOF
[node]
node_id = "node-probe-priv"
state_dir = "$RT_DIR/data/agent-priv"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/priv.token"

[policy]
probe_targets = [
  "icmp://127.0.0.1",
  "tcp://127.0.0.1:$TCP_OK_PORT",
  "dns://127.0.0.1:$DNS_PORT/probe.test"
]

[probe]
max_concurrency = 3
timeout_ms = 250
count_per_cycle = 3
max_targets = 8

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/priv-status.json"
pid_file = "$RT_DIR/run/priv.pid"
EOF

cat >"$RT_DIR/etc/agent-deg.toml" <<EOF
[node]
node_id = "node-probe-deg"
state_dir = "$RT_DIR/data/agent-deg"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/deg.token"

[policy]
probe_targets = [
  "icmp://127.0.0.1",
  "tcp://127.0.0.1:$TCP_OK_PORT"
]

[probe]
max_concurrency = 2
timeout_ms = 200
count_per_cycle = 2
max_targets = 4

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/deg-status.json"
pid_file = "$RT_DIR/run/deg.pid"
EOF

# Start privileged agent inside unshare -Urmn (real CAP_NET_RAW for raw ICMP),
# wait — TCP/DNS listeners are in host netns, so start a tiny ICMP+TCP+DNS responder inside the netns too!
cat >"$ISO_DIR/ns-agent.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
ip link set lo up
node "$ISO_DIR/services.mjs" "$ISO_DIR/ns-svc.json" >"$ISO_DIR/ns-svc.log" 2>&1 &
NS_SVC=\$!
for _ in \$(seq 1 30); do
  [[ -f "$ISO_DIR/ns-svc.json" ]] && break
  sleep 0.1
done
NS_TCP=\$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-svc.json','utf8')).tcp_ok)")
NS_FORBID=\$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-svc.json','utf8')).tcp_forbid)")
NS_DNS=\$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-svc.json','utf8')).dns_port)")
sed -i "s/$TCP_OK_PORT/\$NS_TCP/g; s/$DNS_PORT/\$NS_DNS/g" "$RT_DIR/etc/agent-priv.toml"
echo "{\"tcp_ok\":\$NS_TCP,\"tcp_forbid\":\$NS_FORBID,\"dns_port\":\$NS_DNS}" > "$ISO_DIR/ns-ports.json"
"$AGENT_BIN" --config "$RT_DIR/etc/agent-priv.toml" >"$ISO_DIR/agent-priv.log" 2>&1 &
APID=\$!
trap 'kill -TERM \$APID \$NS_SVC 2>/dev/null || true; wait \$APID 2>/dev/null || true' EXIT
while [[ ! -f "$ISO_DIR/stop-agent" ]]; do sleep 0.1; done
EOF
chmod +x "$ISO_DIR/ns-agent.sh"

unshare -Urmn bash "$ISO_DIR/ns-agent.sh" &
NS_PID=$!

# Start unprivileged agent (no CAP_NET_RAW) in host netns against host tcp_ok listener.
setpriv --no-new-privs --inh-caps -all --ambient-caps -all \
  "$AGENT_BIN" --config "$RT_DIR/etc/agent-deg.toml" >"$ISO_DIR/agent-deg.log" 2>&1 &
DEG_PID=$!

for _ in $(seq 1 60); do
  [[ -f "$ISO_DIR/ns-ports.json" ]] && [[ -f "$RT_DIR/run/priv-status.json" ]] && [[ -f "$RT_DIR/run/deg-status.json" ]] && break
  sleep 0.1
done
for _ in $(seq 1 60); do
  ONLINE_OK=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/overview" | node -e '
    const d = JSON.parse(require("fs").readFileSync(0,"utf8"));
    const on = new Set((d.nodes || []).filter(n => n.online).map(n => n.node_id));
    console.log(on.has("node-probe-priv") && on.has("node-probe-deg") ? "yes" : "no");
  ' 2>/dev/null || echo "no")
  [[ "$ONLINE_OK" == "yes" ]] && break
  sleep 0.1
done
NS_TCP=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-ports.json','utf8')).tcp_ok)")
NS_FORBID=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-ports.json','utf8')).tcp_forbid)")
NS_DNS=$(node -e "console.log(JSON.parse(require('fs').readFileSync('$ISO_DIR/ns-ports.json','utf8')).dns_port)")

# 1. Enable probe on privileged node with all 3 protocols.
ENABLE_RESP=$(curl -ksS -b "$COOKIE_JAR" -X PUT "https://127.0.0.1:$PORT/api/v1/nodes/node-probe-priv/config" \
  -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
  -d "{\"modules\":[{\"module_id\":\"probe\",\"enabled\":true,\"interval_ms\":1000,\"topology_every_n\":10,\"details_allowed\":false,\"probe_targets\":[\"icmp://127.0.0.1\",\"tcp://127.0.0.1:$NS_TCP\",\"dns://127.0.0.1:$NS_DNS/probe.test\"]}]}")
echo "$ENABLE_RESP" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); if(d.last_ack_status!=='applied'){console.error('priv enable failed',d);process.exit(1);}"

# 2. Push unauthorized forbidden target -> must be rejected_policy with zero hits!
REJ_RESP=$(curl -ksS -b "$COOKIE_JAR" -X PUT "https://127.0.0.1:$PORT/api/v1/nodes/node-probe-priv/config" \
  -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
  -d "{\"modules\":[{\"module_id\":\"probe\",\"enabled\":true,\"interval_ms\":1000,\"topology_every_n\":10,\"details_allowed\":false,\"probe_targets\":[\"tcp://127.0.0.1:$NS_FORBID\"]}]}")
echo "$REJ_RESP" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); if(d.last_ack_status!=='rejected_policy'){console.error('expected rejected_policy',d);process.exit(1);}"

# 3. Enable probe on unprivileged node (missing CAP_NET_RAW).
DEG_RESP=$(curl -ksS -b "$COOKIE_JAR" -X PUT "https://127.0.0.1:$PORT/api/v1/nodes/node-probe-deg/config" \
  -H "Content-Type: application/json" -H "X-CSRF-Token: $CSRF" \
  -d "{\"modules\":[{\"module_id\":\"probe\",\"enabled\":true,\"interval_ms\":1000,\"topology_every_n\":10,\"details_allowed\":false,\"probe_targets\":[\"icmp://127.0.0.1\",\"tcp://127.0.0.1:$TCP_OK_PORT\"]}]}")
echo "$DEG_RESP" | node -e "const d=JSON.parse(require('fs').readFileSync(0,'utf8')); if(d.last_ack_status!=='applied'){console.error('deg enable failed',d);process.exit(1);}"

# Wait for probes to execute and report.
sleep 3.5

PRIV_PROBES=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/nodes/node-probe-priv/probes")
echo "[e2e21] priv probes: $PRIV_PROBES"
echo "$PRIV_PROBES" | node -e '
const d = JSON.parse(require("fs").readFileSync(0, "utf8"));
const byProto = Object.fromEntries(d.targets.map(t => [t.protocol, t]));
for (const p of ["icmp", "tcp", "dns"]) {
  if (!byProto[p]) { console.error("missing proto", p, d); process.exit(1); }
  if (byProto[p].rtt_ms.quality !== "ok" || byProto[p].rtt_ms.value === null) {
    console.error("expected ok rtt for", p, byProto[p]); process.exit(1);
  }
}
if (byProto.dns.dns_duration_ms.quality !== "ok") {
  console.error("expected dns_duration_ms ok", byProto.dns); process.exit(1);
}
if (byProto.dns.loss_ppm.value === null || byProto.dns.loss_ppm.value <= 0) {
  console.error("expected nonzero dns loss from dropped 3rd query", byProto.dns); process.exit(1);
}
'

DEG_PROBES=$(curl -ksS -b "$COOKIE_JAR" "https://127.0.0.1:$PORT/api/v1/nodes/node-probe-deg/probes")
echo "[e2e21] deg probes: $DEG_PROBES"
echo "$DEG_PROBES" | node -e '
const d = JSON.parse(require("fs").readFileSync(0, "utf8"));
const byProto = Object.fromEntries(d.targets.map(t => [t.protocol, t]));
if (!byProto.tcp || byProto.tcp.rtt_ms.quality !== "ok") {
  console.error("expected degraded node tcp probe ok", d); process.exit(1);
}
if (!byProto.icmp || byProto.icmp.rtt_ms.quality !== "no_data") {
  console.error("expected degraded node icmp no_data", d); process.exit(1);
}
'

if [[ -f "$ISO_DIR/ns-svc.json.forbid" ]] || [[ -f "$ISO_DIR/svc.json.forbid" ]]; then
  echo "error: forbidden target received outbound probe!" >&2
  exit 1
fi

E2E_OK=1
echo "phase3_issue21 E2E PASS"
