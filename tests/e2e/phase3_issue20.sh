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

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue20.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19060
HUB_PID=""
NS_PID=""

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
  touch "$ISO_DIR/stop-agent" 2>/dev/null || true
  stop_proc "$NS_PID"
  stop_proc "$HUB_PID"
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
"$REPO_ROOT/scripts/build-web.sh"
cd "$REPO_ROOT"
cargo build --locked --bins --example setup_wg_test
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"
WG_SETUP_BIN="$CARGO_TARGET_DIR/debug/examples/setup_wg_test"

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/ca.key" -out "$RT_DIR/etc/certs/ca.pem" \
  -days 2 -subj "/CN=pilotd-e2e20-ca" >/dev/null 2>&1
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
node_id = "node-net-e2e"
state_dir = "$RT_DIR/data/agent"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/agent.token"

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 640

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/agent-status.json"
pid_file = "$RT_DIR/run/agent.pid"
EOF

mkdir -p "$RT_DIR/data/agent-degraded"
chmod 0750 "$RT_DIR/data/agent-degraded"
cat >"$RT_DIR/etc/agent-degraded.toml" <<EOF
[node]
node_id = "node-net-degraded"
state_dir = "$RT_DIR/data/agent-degraded"

[hub]
transport = "uds"
uds_path = "$RT_DIR/run/hub.sock"
token_file = "$RT_DIR/etc/agent-degraded.token"

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 640

[collector]
default_interval_ms = 1000

[runtime]
status_file = "$RT_DIR/run/agent-degraded-status.json"
pid_file = "$RT_DIR/run/agent-degraded.pid"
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
  -d '{"node_id":"node-net-e2e","label":"e2e-20"}' \
  "https://127.0.0.1:$PORT/api/v1/tokens" | jq -r '.token')"
printf '%s\n' "$TOK" >"$RT_DIR/etc/agent.token"
chmod 0600 "$RT_DIR/etc/agent.token"

TOK_DEG="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"node-net-degraded","label":"e2e-20-degraded"}' \
  "https://127.0.0.1:$PORT/api/v1/tokens" | jq -r '.token')"
printf '%s\n' "$TOK_DEG" >"$RT_DIR/etc/agent-degraded.token"
chmod 0600 "$RT_DIR/etc/agent-degraded.token"

# Push topology_every_n=1 so rebuild and degradation checks reflect immediately.
for nid in node-net-e2e node-net-degraded; do
  curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
    -X PUT -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
    -d '{"modules":[{"module_id":"sys","enabled":true,"interval_ms":1000,"topology_every_n":1,"details_allowed":false},{"module_id":"net_if","enabled":true,"interval_ms":1000,"topology_every_n":1,"details_allowed":false}]}' \
    "https://127.0.0.1:$PORT/api/v1/nodes/$nid/config" >/dev/null
done

# Launch isolated netns with veth0/veth1, VLAN 100, WireGuard wg0, 400+ routes, and permanent neighbor.
unshare -Urmn bash -s -- "$ISO_DIR" "$RT_DIR" "$AGENT_BIN" "$WG_SETUP_BIN" <<'NETNS_EOF' &
set -euo pipefail
ISO_DIR="$1"
RT_DIR="$2"
AGENT_BIN="$3"
WG_SETUP_BIN="$4"

ip link set lo up
ip link add veth0 type veth peer name veth1
ip link set veth0 up
ip link set veth1 up
ip link add link veth0 name veth0.100 type vlan id 100
ip addr add 10.100.0.1/24 dev veth0.100
ip link set veth0.100 up
ip neigh replace 10.100.0.2 lladdr 02:11:22:33:44:55 dev veth0.100 nud permanent

# Add 410 routes to force multi-chunk topology transport (> 32 KiB).
ROUTES_BATCH="$ISO_DIR/routes.batch"
: >"$ROUTES_BATCH"
for i in $(seq 0 1); do
  for j in $(seq 0 204); do
    printf 'route add 10.200.%d.%d/32 via 10.100.0.2 dev veth0.100\n' "$i" "$j" >>"$ROUTES_BATCH"
  done
done
ip -batch "$ROUTES_BATCH"

# Create and configure WireGuard interface using test-only genetlink helper.
ip link add wg0 type wireguard
ip addr add 10.99.0.1/24 dev wg0
ip link set wg0 up
WG_PUB="$("$WG_SETUP_BIN" wg0 198.51.100.7:51820)"
printf '%s\n' "$WG_PUB" >"$ISO_DIR/wg_pub.txt"

"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" >"$ISO_DIR/agent.log" 2>&1 &
AGENT_PID=$!
setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all -- \
  "$AGENT_BIN" --config "$RT_DIR/etc/agent-degraded.toml" >"$ISO_DIR/agent-degraded.log" 2>&1 &
DEGRADED_PID=$!
trap 'kill -TERM "$AGENT_PID" "$DEGRADED_PID" 2>/dev/null || true; wait "$AGENT_PID" "$DEGRADED_PID" 2>/dev/null || true' EXIT
touch "$ISO_DIR/netns-ready"

while [[ ! -f "$ISO_DIR/stop-agent" ]]; do
  if [[ -f "$ISO_DIR/rebuild-vlan" && ! -f "$ISO_DIR/rebuild-done" ]]; then
    ip link del veth0.100
    ip link add link veth0 name veth0.100 type vlan id 100
    ip addr add 10.100.0.1/24 dev veth0.100
    ip link set veth0.100 up
    ip neigh replace 10.100.0.2 lladdr 02:11:22:33:44:66 dev veth0.100 nud permanent
    ip -batch "$ROUTES_BATCH"
    touch "$ISO_DIR/rebuild-done"
  fi
  sleep 0.1
done
NETNS_EOF
NS_PID=$!

for _ in $(seq 1 100); do
  if [[ -f "$ISO_DIR/netns-ready" ]]; then break; fi
  if ! kill -0 "$NS_PID" 2>/dev/null; then
    echo "error: netns setup exited early" >&2
    exit 1
  fi
  sleep 0.1
done
test -f "$ISO_DIR/netns-ready"
WG_PUB="$(cat "$ISO_DIR/wg_pub.txt")"

echo "[1/4] REST contract check on /api/v1/nodes/node-net-e2e/topology"
TOPO_JSON=""
for _ in $(seq 1 40); do
  TOPO_JSON="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
    "https://127.0.0.1:$PORT/api/v1/nodes/node-net-e2e/topology")"
  if [[ "$(printf '%s' "$TOPO_JSON" | jq -r '.routes | length')" -ge 410 ]] \
    && [[ "$(printf '%s' "$TOPO_JSON" | jq -r '.wg_peers | length')" -ge 1 ]]; then
    break
  fi
  sleep 0.25
done

ROUTES_CNT="$(printf '%s' "$TOPO_JSON" | jq -r '.routes | length')"
VLAN_ID="$(printf '%s' "$TOPO_JSON" | jq -r '.interfaces[] | select(.name=="veth0.100") | .vlan_id')"
PARENT_IF="$(printf '%s' "$TOPO_JSON" | jq -r '.interfaces[] | select(.name=="veth0.100") | .parent_iface')"
IFINDEX_1="$(printf '%s' "$TOPO_JSON" | jq -r '.interfaces[] | select(.name=="veth0.100") | .ifindex')"
GOT_PUB="$(printf '%s' "$TOPO_JSON" | jq -r '.wg_peers[0].public_key_b64')"
NEIGH_MAC_1="$(printf '%s' "$TOPO_JSON" | jq -r '.neighbors[] | select(.ip=="10.100.0.2") | .mac')"
echo "  routes=$ROUTES_CNT vlan=$VLAN_ID parent=$PARENT_IF ifindex=$IFINDEX_1 neigh=$NEIGH_MAC_1"
test "$ROUTES_CNT" -ge 410
test "$VLAN_ID" = "100"
test "$PARENT_IF" = "veth0"
test "$GOT_PUB" = "$WG_PUB"
test "$NEIGH_MAC_1" = "02:11:22:33:44:55"
if printf '%s' "$TOPO_JSON" | grep -iqE 'private|preshared'; then
  echo "error: topology JSON exposed forbidden key field" >&2
  exit 1
fi

echo "[2/4] Unprivileged degraded agent REST check (node-net-degraded)"
DEG_JSON=""
for _ in $(seq 1 40); do
  DEG_JSON="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
    "https://127.0.0.1:$PORT/api/v1/nodes/node-net-degraded/topology")"
  if [[ "$(printf '%s' "$DEG_JSON" | jq -r '.routes | length')" -ge 410 ]] \
    && [[ "$(printf '%s' "$DEG_JSON" | jq -r '.coverage')" = "partial" ]]; then
    break
  fi
  sleep 0.25
done
DEG_COV="$(printf '%s' "$DEG_JSON" | jq -r '.coverage')"
DEG_REASON="$(printf '%s' "$DEG_JSON" | jq -r '.degraded_reason')"
DEG_WG_CNT="$(printf '%s' "$DEG_JSON" | jq -r '.wg_peers | length')"
DEG_VLAN="$(printf '%s' "$DEG_JSON" | jq -r '.interfaces[] | select(.name=="veth0.100") | .vlan_id')"
DEG_ROUTES="$(printf '%s' "$DEG_JSON" | jq -r '.routes | length')"
echo "  degraded coverage=$DEG_COV reason='$DEG_REASON' wg_peers=$DEG_WG_CNT vlan=$DEG_VLAN routes=$DEG_ROUTES"
test "$DEG_COV" = "partial"
printf '%s' "$DEG_REASON" | grep -iq 'wireguard'
test "$DEG_WG_CNT" = "0"
test "$DEG_VLAN" = "100"
test "$DEG_ROUTES" -ge 410
if printf '%s' "$DEG_JSON" | grep -iqE 'private|preshared'; then
  echo "error: degraded topology JSON exposed forbidden key field" >&2
  exit 1
fi
OV_JSON="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
  "https://127.0.0.1:$PORT/api/v1/overview")"
DEG_ONLINE="$(printf '%s' "$OV_JSON" | jq -r '.nodes[] | select(.node_id=="node-net-degraded") | .online')"
DEG_MOD_STATE="$(printf '%s' "$OV_JSON" | jq -r '.nodes[] | select(.node_id=="node-net-degraded") | .modules[] | select(.module_id=="net_if") | .state')"
DEG_PRIMARY_IF="$(printf '%s' "$OV_JSON" | jq -r '.nodes[] | select(.node_id=="node-net-degraded") | .primary_net_if.iface // ""')"
echo "  overview online=$DEG_ONLINE net_if_state=$DEG_MOD_STATE primary_if=$DEG_PRIMARY_IF"
test "$DEG_ONLINE" = "true"
test "$DEG_MOD_STATE" = "degraded"
test -n "$DEG_PRIMARY_IF"

echo "[3/4] Chromium E2E: 网络与拓扑 sub-tab renders VLAN, WireGuard, searchable routes, neighbor, and degraded alert"
node "$REPO_ROOT/tests/e2e/phase3_issue20_browser.mjs" \
  "$CHROME_BIN" "https://127.0.0.1:$PORT" "$SPKI" "$ISO_DIR/chrome-profile" "$WG_PUB" "02:11:22:33:44:55"

echo "[4/4] Rebuild veth0.100 + update neighbor MAC and confirm live topology refresh"
touch "$ISO_DIR/rebuild-vlan"
for _ in $(seq 1 40); do
  if [[ -f "$ISO_DIR/rebuild-done" ]]; then break; fi
  sleep 0.1
done
test -f "$ISO_DIR/rebuild-done"

IFINDEX_2="$IFINDEX_1"
NEIGH_MAC_2="$NEIGH_MAC_1"
for _ in $(seq 1 40); do
  TOPO_JSON_2="$(curl -fsS --cacert "$RT_DIR/etc/certs/ca.pem" -b "$COOKIE_JAR" \
    "https://127.0.0.1:$PORT/api/v1/nodes/node-net-e2e/topology")"
  IFINDEX_2="$(printf '%s' "$TOPO_JSON_2" | jq -r '.interfaces[] | select(.name=="veth0.100") | .ifindex')"
  NEIGH_MAC_2="$(printf '%s' "$TOPO_JSON_2" | jq -r '.neighbors[] | select(.ip=="10.100.0.2") | .mac')"
  if [[ "$IFINDEX_2" != "$IFINDEX_1" && "$NEIGH_MAC_2" = "02:11:22:33:44:66" ]]; then
    break
  fi
  sleep 0.25
done
echo "  after rebuild: ifindex=$IFINDEX_2 (was $IFINDEX_1) neigh=$NEIGH_MAC_2"
test "$IFINDEX_2" != "$IFINDEX_1"
test "$NEIGH_MAC_2" = "02:11:22:33:44:66"

echo "phase3_issue20 E2E PASS"
