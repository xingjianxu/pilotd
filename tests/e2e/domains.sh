#!/usr/bin/env bash
# Opt in on Linux with sudo, iproute2, util-linux, BTF and the eBPF toolchain.
set -euo pipefail
if [[ ${PILOTD_TEST_DOMAINS:-} != 1 ]]; then
  echo "SKIP live domains E2E (set PILOTD_TEST_DOMAINS=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
./scripts/build-ebpf.sh
obj="$PILOTD_BUILD_DIR/ebpf-target/bpfel-unknown-none/ebpf-release/pilotd-ebpf"
if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
  ./scripts/build-web.sh
  export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
fi
cargo build --locked --features pilotd-agent/ebpf
bin="$CARGO_TARGET_DIR/debug"
umask 077
root="$(mktemp -d "$TMPDIR/domains.XXXXXXXX")"
worker=""
cleanup() {
  touch "$root/stop"
  if [[ -n "$worker" ]]; then wait "$worker" || true; fi
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "domains E2E failed at line $LINENO" >&2; jq ".modules" "$root/run/agent-status.json" >&2 || true' ERR
mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
url="http://127.0.0.1:$port/api/v1"
api() {
  curl -fsS --max-time 12 --noproxy '*' \
    -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
sed -i 's|probe_targets = \[\]|probe_targets = ["icmp://127.0.0.1"]|' "$root/etc/agent.toml"
cat >>"$root/etc/agent.toml" <<CONF

# Exercise multiple regular windows before the isolated network shuts down.
[collector]
default_interval_ms = 5000

[ebpf]
auto_detect = true
obj_path = "$obj"
cgroup_paths = ["/sys/fs/cgroup/$(basename "$root")"]
CONF

# No external network. The Agent connects to the private Hub over its Unix socket.
sudo -n unshare -n -- bash -eu -s -- "$root" "$(id -u)" "$(id -g)" "$(command -v python3)" <<'NET' &
root="$1"
cg="/sys/fs/cgroup/${root##*/}"
mkdir -m 755 "$cg"
unshare -n -- sleep 100 &
peer=$!
agent=""
trap 'kill "$peer" ${agent:+"$agent"} 2>/dev/null || true; wait || true; rmdir "$cg"' EXIT
ip link set lo up
ip link add eth0 type veth peer name server
ip link set server netns "$peer"
ip addr add 192.0.2.1/24 dev eth0
ip link set eth0 up
ip route add default via 192.0.2.2
in_peer() { nsenter -t "$peer" -n -- "$@"; }
in_peer ip addr add 192.0.2.2/24 dev server
in_peer ip addr add 192.0.2.3/24 dev server
in_peer ip link set server up
caps="+net_admin,+net_raw,+bpf,+perfmon"
setpriv --reuid "$2" --regid "$3" --clear-groups --inh-caps "$caps" --ambient-caps "$caps" \
  --no-new-privs "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >"$root/logs/agent.log" 2>&1 &
agent=$!
for _ in {1..50}; do
  if [[ -s "$root/run/agent-status.json" ]] && grep -Eq '"module_id":"ebpf_net","state":"ok".*"samples_emitted":[1-9]' "$root/run/agent-status.json"; then break; fi
  sleep .2
done
in_peer "$4" - <<'PY' &
import socket
udp = socket.socket(type=socket.SOCK_DGRAM)
udp.bind(("192.0.2.2", 53))
udp.settimeout(8)
tcp = socket.socket()
tcp.bind(("192.0.2.3", 443))
tcp.listen()
tcp.settimeout(8)
query, client = udp.recvfrom(512)
udp.sendto(query[:2]+bytes.fromhex("81800001000100000000")+query[12:]+bytes.fromhex("c00c00010001000000780004c0000202"), client)
conn, _ = tcp.accept()
conn.recv(4096)
conn.close()
PY
server=$!
sleep .3
"$4" - <<'PY'
import socket, ssl
s = socket.socket(type=socket.SOCK_DGRAM)
s.settimeout(5)
s.sendto(bytes.fromhex("123401000001000000000000")+b"\x03dns\x04test\0\0\1\0\1", ("192.0.2.2", 53))
s.recv(512)
s.sendto(b"data", ("192.0.2.2", 8080))
s.sendto(b"unknown", ("192.0.2.2", 443))
try:
    ctx = ssl.create_default_context()
    ctx.maximum_version = ssl.TLSVersion.TLSv1_2
    ctx.wrap_socket(socket.create_connection(("192.0.2.3",443),5),server_hostname="tls.test")
except (ssl.SSLError, ConnectionResetError):
    pass  # Only the ClientHello is needed.
PY
wait "$server"
for _ in {1..150}; do [[ ! -f "$root/stop" ]] || break; sleep .2; done
NET
worker=$!
for mode in "" /history; do
  for _ in {1..90}; do
    api "$url/nodes/dev-local/domains$mode" >"$root/result" || true
    if grep -q 'tls.test' "$root/result" && grep -q 'dns.test' "$root/result"; then break; fi
    sleep .3
  done
  jq -c '{module_state,reason,coverage_by_obs,domains}' "$root/result"
  jq -e '
    any(.domains[]; .domain=="tls.test" and .evidence=="tls_sni" and .bytes>0) and
    any(.domains[]; .domain=="dns.test" and .evidence=="dns_answer" and .bytes>0) and
    any(.domains[]; .domain=="unknown" and .evidence=="quic" and .bytes>0) and
    any(.coverage_by_obs[]; .observed_bytes > .attributed_bytes and .attributed_bytes > 0)
  ' "$root/result"
done
# The status file is refreshed independently of the Hub and LAN worker.
# Allow two 5 s ticks for the worker to drain TC and publish its counters.
reported_samples() {
  jq -e '[.modules[] | select(.module_id=="ebpf_net" or .module_id=="lan_clients" or .module_id=="probe") | .samples_emitted>0] | length==3 and all' "$root/run/agent-status.json"
}
for _ in {1..55}; do
  if reported_samples >/dev/null; then break; fi
  sleep .2
done
reported_samples
if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
  node tests/e2e/domains-browser.cjs "${url%/api/v1}"
fi
touch "$root/stop"
wait "$worker"
worker=""
echo 'PASS live domains'
