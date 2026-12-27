#!/usr/bin/env bash
# Opt in on Linux with sudo, iproute2, util-linux, BTF and the eBPF toolchain.
set -euo pipefail
if [[ ${PILOTD_TEST_LAN_PEERS:-} != 1 ]]; then
  echo "SKIP live lan-peers E2E (set PILOTD_TEST_LAN_PEERS=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
./scripts/build-ebpf.sh
if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
  ./scripts/build-web.sh
fi
obj="$PILOTD_BUILD_DIR/ebpf-target/bpfel-unknown-none/ebpf-release/pilotd-ebpf"
PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web" cargo build --locked --features pilotd-agent/ebpf
bin="$CARGO_TARGET_DIR/debug"
umask 077
root="$(mktemp -d "$TMPDIR/lan-peers.XXXXXXXX")"
worker=""
cleanup() {
  touch "$root/stop"
  if [[ -n "$worker" ]]; then wait "$worker" || true; fi
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "lan-peers E2E failed at line $LINENO" >&2; jq ".modules" "$root/run/agent-status.json" >&2 || true' ERR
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
cat >>"$root/etc/agent.toml" <<CONF

# Exercise multiple regular windows before the isolated network shuts down.
[collector]
default_interval_ms = 5000

[ebpf]
tc_lan_ifaces = ["lan0"]
tc_wan_ifaces = ["wan0", "wan1"]
obj_path = "$obj"
CONF

# Private client, router and upstream networks. Only the router Agent uses the Hub UDS.
sudo -n unshare -n -- bash -eu -s -- "$root" "$(id -u)" "$(id -g)" "$(command -v python3)" <<'NET' &
root="$1"
unshare -n -- sleep 120 & client=$!
unshare -n -- sleep 120 & upstream=$!
trap 'kill "$client" "$upstream" ${agent:+"$agent"} ${server:+"$server"} ${local_server:+"$local_server"} 2>/dev/null || true; wait || true' EXIT
# A background PID exists before unshare(2) has moved the process. Wait
# before creating veth peers so neither one lands in the router namespace.
for child in "$client" "$upstream"; do
  for _ in {1..100}; do
    if [[ -e /proc/$child/ns/net && ! /proc/$child/ns/net -ef /proc/self/ns/net ]]; then break; fi
    sleep .02
  done
  [[ -e /proc/$child/ns/net && ! /proc/$child/ns/net -ef /proc/self/ns/net ]]
done
in_client() { nsenter -t "$client" -n -- "$@"; }
in_server() { nsenter -t "$upstream" -n -- "$@"; }
ip link set lo up
ip link add lan0 type veth peer name lan netns "$client"
ip link add wan0 type veth peer name wan netns "$upstream"
ip link add wan1 type veth peer name backup netns "$upstream"
ip addr add 203.0.113.1/24 dev wan1
ip link set wan1 up
in_server ip addr add 203.0.113.2/24 dev backup
in_server ip link set backup up
ip addr add 192.0.2.1/24 dev lan0
ip addr add 198.51.100.1/24 dev wan0
ip -6 addr add 2001:db8::1/64 dev lan0 nodad
ip link set lan0 up
ip link set wan0 up
in_client ip addr add 192.0.2.2/24 dev lan
in_client ip addr add 192.0.2.3/24 dev lan
in_client ip -6 addr add 2001:db8::2/64 dev lan nodad
in_client ip link set lan up
ip -6 neigh replace 2001:db8::2 lladdr "$(in_client ip -o link show lan | awk '{for(i=1;i<=NF;i++)if($i=="link/ether")print $(i+1)}')" nud permanent dev lan0
in_client ip -6 neigh replace 2001:db8::1 lladdr "$(ip -o link show lan0 | awk '{for(i=1;i<=NF;i++)if($i=="link/ether")print $(i+1)}')" nud permanent dev lan
in_client ip route add default via 192.0.2.1
in_server ip addr add 198.51.100.2/24 dev wan
in_server ip link set wan up
echo 1 >/proc/sys/net/ipv4/ip_forward
nft 'add table ip test'
nft 'add chain ip test out { type nat hook postrouting priority srcnat; }'
nft 'add rule ip test out oifname "wan0" masquerade'
nft 'add rule ip test out oifname "wan1" masquerade'
caps="+net_admin,+net_raw,+bpf,+perfmon"
setpriv --reuid "$2" --regid "$3" --clear-groups --inh-caps "$caps" --ambient-caps "$caps" \
  --no-new-privs "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >"$root/logs/agent.log" 2>&1 &
agent=$!
for _ in {1..80}; do
  if [[ -s "$root/run/agent-status.json" ]] && grep -Eq '"module_id":"ebpf_net"[^}]*"samples_emitted":[1-9]' "$root/run/agent-status.json"; then break; fi
  sleep .2
done
in_server "$4" - <<'PY' &
import socket
s=socket.socket(type=socket.SOCK_DGRAM)
s.bind(("198.51.100.2", 18080))
s.settimeout(8)
backup=socket.socket(type=socket.SOCK_DGRAM)
backup.bind(("203.0.113.2",18080))
backup.settimeout(8)
for _ in range(12):
    data,addr=s.recvfrom(512)
    assert addr[0]=="198.51.100.1" and len(data)==100
    s.sendto(b"y"*220,addr)
data,addr=backup.recvfrom(512)
assert addr[0]=="203.0.113.1"
backup.sendto(data,addr)
PY
server=$!
"$4" - <<'PY' &
import socket
sockets=[]
for family,ip in [(socket.AF_INET,"192.0.2.1"),(socket.AF_INET6,"2001:db8::1")]:
    s=socket.socket(family,socket.SOCK_DGRAM)
    s.bind((ip,18080))
    s.settimeout(8)
    sockets.append(s)
for s in sockets:
    data,addr=s.recvfrom(512)
    s.sendto(data,addr)
PY
local_server=$!
sleep .4
in_client "$4" - <<'PY'
import socket
for ip,peer,count in [("192.0.2.2","198.51.100.2",10),("192.0.2.3","198.51.100.2",2),("192.0.2.2","203.0.113.2",1),("192.0.2.2","192.0.2.1",1),("2001:db8::2","2001:db8::1",1)]:
    print(ip,peer,count,flush=True)
    for _ in range(count):
        with socket.socket(socket.AF_INET6 if ":" in ip else socket.AF_INET,socket.SOCK_DGRAM) as s:
            s.settimeout(3)
            s.bind((ip,0))
            s.sendto(b"x"*100,(peer,18080))
            s.recv(512)
PY
wait "$server" "$local_server"
server=""
local_server=""
for _ in {1..450}; do [[ ! -f "$root/stop" ]] || break; sleep .2; done
NET
worker=$!
endpoint="$url/nodes/dev-local/lan_clients/peers"
for _ in {1..140}; do
  api "$endpoint" >"$root/result"
  if jq -e 'any(.rows[];.ip=="192.0.2.2" and .upload>=1704)' "$root/result" >/dev/null; then break; fi
  sleep .3
done
jq . "$root/result"
pid="$(jq -er .pid "$root/run/agent-status.json")"
awk '/^VmRSS:/ {print "Agent", $0}' "/proc/$pid/status"
awk '{print "Agent clock ticks (user, system)", $14, $15}' "/proc/$pid/stat"
du -b "$root"/data/hub/pilotd.db*
mac="$(jq -er '.rows[] | select(.ip=="192.0.2.2") | .mac' "$root/result")"
for mode in "" /history; do
  api "$endpoint$mode" | jq -e '
    any(.rows[];.ip=="192.0.2.2" and .upload==1704 and .download==2904) and
    any(.rows[];.ip=="192.0.2.3" and .upload==284 and .download==524) and
    any(.rows[];.ip=="2001:db8::2" and .upload==162 and .download==162)'
  query="$endpoint$mode?scope=lan0&ip=192.0.2.2&mac=$mac"
  api "$query" | jq -e '.total==3 and any(.rows[];.peer=="198.51.100.2" and .upload==1420 and .download==2620)
      and any(.rows[];.peer=="192.0.2.1" and .upload==142 and .download==142)'
  if [[ -z "$mode" ]]; then
    api "$query" | tee "$root/paths" | jq '.interfaces'
    jq -e '.device.upload==1704 and .device.download==2904 and
      any(.interfaces[];.via=="wan0" and .upload==1420 and .download==2620) and
      any(.interfaces[];.via=="wan1" and .upload==142 and .download==142) and
      any(.interfaces[];.via==":local" and .upload==142 and .download==142)' "$root/paths"
    api "$query&via=wan0" | jq -e '.total==1 and .rows[0].peer=="198.51.100.2"'
  fi
  api "$query&peer=198.51.100.2" | jq -e 'any(.points[];.up_bps>0 and .down_bps>.up_bps)'
done
if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
  node tests/e2e/lan-peers-browser.cjs "${url%/api/v1}"
fi
echo 'PASS LAN peer metering'
