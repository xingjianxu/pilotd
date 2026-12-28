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
lan=lan0
wan=wan0
pppoe="${PILOTD_TEST_PPPOE:-0}"
if [[ $pppoe == 1 || $pppoe == ambiguous ]]; then
  # Also requires /dev/ppp and the Linux PPPoE module.
  lan=eno3
  wan=ppp0
fi
cat >>"$root/etc/agent.toml" <<CONF

# Exercise multiple regular windows before the isolated network shuts down.
[collector]
default_interval_ms = 5000

[ebpf]
obj_path = "$obj"
CONF
if [[ $wan == ppp0 ]]; then
  echo 'auto_detect = true' >>"$root/etc/agent.toml"
else
  cat >>"$root/etc/agent.toml" <<CONF
tc_lan_ifaces = ["lan0"]
tc_wan_ifaces = ["wan0", "wan1"]
CONF
fi

# Private client, router and upstream networks. Only the router Agent uses the Hub UDS.
sudo -n unshare -n -- bash -eu -s -- "$root" "$(id -u)" "$(id -g)" "$(command -v python3)" "$lan" "$wan" "$pppoe" <<'NET' &
root="$1" lan="$5" wan="$6"
unshare -n -- sleep 120 & client=$!
unshare -n -- sleep 120 & upstream=$!
trap 'kill "$client" "$upstream" ${dialer:+"$dialer"} ${isp:+"$isp"} ${agent:+"$agent"} ${server:+"$server"} ${local_server:+"$local_server"} 2>/dev/null || true; wait || true' EXIT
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
if [[ $wan == ppp0 ]]; then
  # Numbered modem port plus a Netkit proxy which sorts before the real LAN.
  ip link add wan1 address 02:00:00:00:00:01 type bridge
  ip link add port1 type veth peer name backup netns "$upstream"
  ip link set port1 master wan1
  ip link set port1 up
  in_server ip link set backup address 02:00:00:00:00:02
  ip link add dae0 type netkit mode l2 peer name proxy
  ip addr add 192.0.10.1/24 dev dae0
  ip link set proxy up
  ip link set dae0 up
  ip link add "$lan" type bridge
  ip link add port0 type veth peer name lan netns "$client"
  ip link set port0 master "$lan"
  ip link set port0 up
else
  ip link add lan0 type veth peer name lan netns "$client"
  ip link add wan0 type veth peer name wan netns "$upstream"
  ip link add wan1 type veth peer name backup netns "$upstream"
fi
ip addr add 203.0.113.1/24 dev wan1
ip link set wan1 up
in_server ip addr add 203.0.113.2/24 dev backup
in_server ip link set backup up
if [[ $wan == ppp0 ]]; then
  "$4" tests/e2e/pppoe.py wan1 020000000002 & dialer=$!
  in_server "$4" tests/e2e/pppoe.py backup 020000000001 & isp=$!
  for _ in {1..80}; do
    if ip link show ppp0 &>/dev/null && in_server ip link show ppp0 &>/dev/null; then break; fi
    sleep .05
  done
  remote=ppp0
else
  remote=wan
fi
ip addr add 192.0.2.1/24 dev "$lan"
ip addr add 198.51.100.1/24 dev "$wan"
ip -6 addr add 2001:db8::1/64 dev "$lan" nodad
ip link set "$lan" up
ip link set "$wan" up
# Keep automatic link-local control traffic out of the three test addresses.
in_client ip link set dev lan addrgenmode none
in_client sh -c 'echo 0 >/proc/sys/net/ipv6/conf/lan/router_solicitations'
in_client ip addr add 192.0.2.2/24 dev lan
in_client ip addr add 192.0.2.3/24 dev lan
in_client ip -6 addr add 2001:db8::2/64 dev lan nodad
in_client ip link set lan up
ip -6 neigh replace 2001:db8::2 lladdr "$(in_client ip -o link show lan | awk '{for(i=1;i<=NF;i++)if($i=="link/ether")print $(i+1)}')" nud permanent dev "$lan"
in_client ip -6 neigh replace 2001:db8::1 lladdr "$(ip -o link show "$lan" | awk '{for(i=1;i<=NF;i++)if($i=="link/ether")print $(i+1)}')" nud permanent dev lan
in_client ip route add default via 192.0.2.1
in_server ip addr add 198.51.100.2/24 dev "$remote"
in_server ip link set "$remote" up
if [[ $wan == ppp0 ]]; then
  ip route add default dev ppp0
  if [[ $7 == ambiguous ]]; then
    ip link add link "$lan" name guest0 type vlan id 10
    ip addr add 192.0.11.1/24 dev guest0
    ip link set guest0 up
  fi
fi
ip -6 addr add 2001:db8:1::1/64 dev "$wan" nodad
in_server ip -6 addr add 2001:db8:1::2/64 dev "$remote" nodad
in_server ip -6 route add 2001:db8::/64 via 2001:db8:1::1 dev "$remote"
in_client ip -6 route add default via 2001:db8::1
echo 1 >/proc/sys/net/ipv6/conf/all/forwarding
echo 1 >/proc/sys/net/ipv4/ip_forward
nft 'add table ip test'
nft 'add chain ip test out { type nat hook postrouting priority srcnat; }'
nft "add rule ip test out oifname \"$wan\" masquerade"
nft 'add rule ip test out oifname "wan1" masquerade'
caps="+net_admin,+net_raw,+bpf,+perfmon"
setpriv --reuid "$2" --regid "$3" --clear-groups --inh-caps "$caps" --ambient-caps "$caps" \
  --no-new-privs "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >"$root/logs/agent.log" 2>&1 &
agent=$!
for _ in {1..80}; do
  if [[ -s "$root/run/agent-status.json" ]] && grep -Eq '"module_id":"ebpf_net"[^}]*"samples_emitted":[1-9]' "$root/run/agent-status.json"; then break; fi
  sleep .2
done
if [[ $7 == ambiguous ]]; then
  for _ in {1..200}; do [[ ! -f "$root/stop" ]] || exit 0; sleep .2; done
  exit 1
fi
in_server "$4" - <<'PY' &
import socket
s=socket.socket(type=socket.SOCK_DGRAM)
s.bind(("198.51.100.2", 18080))
s.settimeout(8)
backup=socket.socket(type=socket.SOCK_DGRAM)
backup.bind(("203.0.113.2",18080))
backup.settimeout(8)
v6=socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
v6.bind(("2001:db8:1::2",18080))
v6.settimeout(8)
for _ in range(12):
    data,addr=s.recvfrom(512)
    assert addr[0]=="198.51.100.1" and len(data)==100
    s.sendto(b"y"*220,addr)
data,addr=backup.recvfrom(512)
assert addr[0]=="203.0.113.1"
backup.sendto(data,addr)
data,addr=v6.recvfrom(512)
assert addr[0]=="2001:db8::2"
v6.sendto(data,addr)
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
for ip,peer,count in [
    ("192.0.2.2","198.51.100.2",10), ("192.0.2.3","198.51.100.2",2),
    ("192.0.2.2","203.0.113.2",1), ("192.0.2.2","192.0.2.1",1),
    ("2001:db8::2","2001:db8::1",1), ("2001:db8::2","2001:db8:1::2",1),
]:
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
if [[ $pppoe == ambiguous ]]; then
  for _ in {1..120}; do
    if grep -q 'tc_interfaces_unresolved' "$root/run/agent-status.json" 2>/dev/null; then break; fi
    sleep .2
  done
  grep -q 'tc_interfaces_unresolved' "$root/run/agent-status.json"
  api "$endpoint" | jq -e '.total==0 and .offline==false'
  if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
    node tests/e2e/lan-peers-browser.cjs "${url%/api/v1}"
  fi
  echo 'PASS ambiguous LAN detection'
  exit 0
fi
for _ in {1..140}; do
  api "$endpoint" >"$root/result"
  if jq -e 'any(.rows[];(.ips | index("192.0.2.2")) and .download>=3752)' "$root/result" >/dev/null; then break; fi
  sleep .3
done
jq . "$root/result"
pid="$(jq -er .pid "$root/run/agent-status.json")"
awk '/^VmRSS:/ {print "Agent", $0}' "/proc/$pid/status"
awk '{print "Agent clock ticks (user, system)", $14, $15}' "/proc/$pid/stat"
du -b "$root"/data/hub/pilotd.db*
mac="$(jq -er '.rows[] | select(.ips | index("192.0.2.2")) | .mac' "$root/result")"
for mode in "" /history /history?days=7 /history?days=30; do
  api "$endpoint$mode" | jq -e --arg lan "$lan" --arg mac "$mac" '
    all(.rows[];.scopes==[$lan] and (.ips | all(.!="198.51.100.1" and .!="203.0.113.1" and .!="2001:db8:1::1"))) and
    $mac!="unknown" and ([.rows[] | select(.mac==$mac)] | length==1 and
      .[0].ips==["192.0.2.2","192.0.2.3","2001:db8::2"] and .[0].upload==2312 and .[0].download==3752)'
  sep="?"
  if [[ $mode == *"?"* ]]; then sep="&"; fi
  combined="$endpoint$mode${sep}mac=$mac"
  api "$combined" | jq -e '.total==5 and .device.upload==2312 and .device.download==3752 and
    any(.rows[];.peer=="198.51.100.2" and .upload==1704 and .download==3144) and
    any(.rows[];.peer=="2001:db8:1::2" and .upload==162 and .download==162)'
  api "$combined&peer=198.51.100.2" | jq -e 'any(.points[];.up_bps>0 and .down_bps>.up_bps)'
  if [[ -z "$mode" ]]; then
    api "$combined&via=$wan" | jq -e --arg wan "$wan" '.total==2 and
      any(.interfaces[];.via==$wan and .upload==1866 and .download==3306) and
      any(.interfaces[];.via==":local" and .upload==304 and .download==304)'
  fi
  # Legacy address-specific drill-down still selects just one IP.
  query="$endpoint$mode${sep}scope=$lan&ip=192.0.2.2&mac=$mac"
  api "$query" | jq -e '.total==3 and any(.rows[];.peer=="198.51.100.2" and .upload==1420 and .download==2620)
      and any(.rows[];.peer=="192.0.2.1" and .upload==142 and .download==142)'
  if [[ -z "$mode" ]]; then
    api "$query" | tee "$root/paths" | jq '.interfaces'
    jq -e --arg wan "$wan" '.device.upload==1704 and .device.download==2904 and
      any(.interfaces[];.via==$wan and .upload==1420 and .download==2620) and
      ($wan=="ppp0" or any(.interfaces[];.via=="wan1" and .upload==142 and .download==142)) and
      any(.interfaces[];.via==":local" and .upload==142 and .download==142)' "$root/paths"
    api "$endpoint?scope=$lan&ip=2001:db8::2&mac=$mac&via=$wan" |
      jq -e '.total==1 and .rows[0].peer=="2001:db8:1::2" and .rows[0].upload==162 and .rows[0].download==162'
    api "$query&via=$wan" | jq -e '.total==1 and .rows[0].peer=="198.51.100.2"'
  fi
  api "$query&peer=198.51.100.2" | jq -e 'any(.points[];.up_bps>0 and .down_bps>.up_bps)'
done
for invalid in "mac=unknown" "mac=invalid" "mac=$mac&scope=$lan" "via=$wan" "peer=198.51.100.2"; do
  [[ "$(curl -sS --noproxy '*' -b "$root/cookies" -o /dev/null -w '%{http_code}' "$endpoint?$invalid")" == 400 ]]
done
if [[ $wan == ppp0 ]]; then
  # The ingress path card comes from the LAN hook. Verify the PPP hooks
  # independently: only IP + UDP + payload, no Ethernet header or PPPoE bytes.
  python3 - "$root/data/hub/pilotd.db" <<'PY'
import json, sqlite3, sys
db = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
counts = {}
for labels, total in db.execute("""
    SELECT labels_json, sum(delta_sum) FROM metric_series JOIN metrics_10s USING(series_id)
    WHERE metric_id='ebpf.tc.traffic_bytes' GROUP BY series_id
"""):
    row = json.loads(labels)
    if row["iface"] == "ppp0":
        counts[row["obs"], row["ip_version"]] = total
print("PPP IP bytes", counts)
assert counts == {
    ("wan_egress", "4"): 12 * 128, ("wan_ingress", "4"): 12 * 248,
    ("wan_egress", "6"): 148, ("wan_ingress", "6"): 148,
}
PY
fi
if [[ -n ${PILOTD_PLAYWRIGHT_CORE:-} && -n ${PILOTD_CHROMIUM:-} ]]; then
  node tests/e2e/lan-peers-browser.cjs "${url%/api/v1}"
fi
echo 'PASS LAN peer metering'
