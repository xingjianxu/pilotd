#!/usr/bin/env bash
set -euo pipefail

WORK_DIR="${WORK_DIR:-/data/pilotd/dev/tmp/4}"
LOADER_BIN="${LOADER_BIN:-$WORK_DIR/build/loader/release/pilotd-ebpf-loader-p0}"
BPF_OBJ="${BPF_OBJ:-$WORK_DIR/build/ebpf/bpfel-unknown-none/release/pilotd-ebpf-p0}"
REPORT_DIR="$WORK_DIR/reports"
mkdir -p "$REPORT_DIR"

NS_LAN="pilotd-p0-ebpf-lan"
NS_RTR="pilotd-p0-ebpf-rtr"
NS_WAN="pilotd-p0-ebpf-wan"
LOADER_PID=""

cleanup() {
  if [[ -n "$LOADER_PID" ]]; then
    sudo kill "$LOADER_PID" 2>/dev/null || true
    wait "$LOADER_PID" 2>/dev/null || true
  fi
  sudo ip netns del "$NS_LAN" 2>/dev/null || true
  sudo ip netns del "$NS_RTR" 2>/dev/null || true
  sudo ip netns del "$NS_WAN" 2>/dev/null || true
}
trap cleanup EXIT

sudo ip netns add "$NS_LAN"
sudo ip netns add "$NS_RTR"
sudo ip netns add "$NS_WAN"

sudo ip link add veth-lan-h type veth peer name veth-lan
sudo ip link add veth-wan type veth peer name veth-wan-h
sudo ip link set veth-lan-h netns "$NS_LAN"
sudo ip link set veth-lan netns "$NS_RTR"
sudo ip link set veth-wan netns "$NS_RTR"
sudo ip link set veth-wan-h netns "$NS_WAN"

# IPv4 + IPv6 addressing
sudo ip netns exec "$NS_LAN" ip link set lo up
sudo ip netns exec "$NS_LAN" ip link set veth-lan-h up
sudo ip netns exec "$NS_LAN" ip addr add 10.202.1.2/24 dev veth-lan-h
sudo ip netns exec "$NS_LAN" ip -6 addr add fd00:202:1::2/64 dev veth-lan-h nodad
sudo ip netns exec "$NS_LAN" ip route add default via 10.202.1.1
sudo ip netns exec "$NS_LAN" ip -6 route add default via fd00:202:1::1

sudo ip netns exec "$NS_RTR" ip link set lo up
sudo ip netns exec "$NS_RTR" ip link set veth-lan up
sudo ip netns exec "$NS_RTR" ip link set veth-wan up
sudo ip netns exec "$NS_RTR" ip addr add 10.202.1.1/24 dev veth-lan
sudo ip netns exec "$NS_RTR" ip addr add 192.0.2.1/24 dev veth-wan
sudo ip netns exec "$NS_RTR" ip -6 addr add fd00:202:1::1/64 dev veth-lan nodad
sudo ip netns exec "$NS_RTR" ip -6 addr add fd00:202:2::1/64 dev veth-wan nodad
sudo ip netns exec "$NS_RTR" sysctl -qw net.ipv4.ip_forward=1
sudo ip netns exec "$NS_RTR" sysctl -qw net.ipv6.conf.all.forwarding=1

sudo ip netns exec "$NS_WAN" ip link set lo up
sudo ip netns exec "$NS_WAN" ip link set veth-wan-h up
sudo ip netns exec "$NS_WAN" ip addr add 192.0.2.2/24 dev veth-wan-h
sudo ip netns exec "$NS_WAN" ip -6 addr add fd00:202:2::2/64 dev veth-wan-h nodad
sudo ip netns exec "$NS_WAN" ip route add default via 192.0.2.1
sudo ip netns exec "$NS_WAN" ip -6 route add default via fd00:202:2::1

# Configure NAT masquerade + distinct fwmark (0x1234) and ctmark (0x5678)
sudo ip netns exec "$NS_RTR" nft -f - <<'EOF'
table inet p0nat {
  chain prerouting {
    type filter hook prerouting priority mangle; policy accept;
    iifname "veth-lan" ip daddr 192.0.2.2 meta mark set 0x1234 ct mark set 0x5678
    iifname "veth-lan" ip6 daddr fd00:202:2::2 meta mark set 0x1234 ct mark set 0x5678
  }
  chain forward {
    type filter hook forward priority 0; policy accept;
  }
  chain postrouting {
    type nat hook postrouting priority srcnat; policy accept;
    oifname "veth-wan" ip saddr 10.202.1.0/24 masquerade
  }
}
EOF

echo "[1/5] Baseline unprivileged load failure check..."
UNPRIV_ERR="$("$LOADER_BIN" --obj "$BPF_OBJ" --lan veth-lan --wan veth-wan --run-ms 100 2>&1 || true)"

echo "[2/5] Pre-install third-party TC filter on veth-lan (verify instance-scoped detach)..."
sudo ip netns exec "$NS_RTR" tc qdisc add dev veth-lan clsact
sudo ip netns exec "$NS_RTR" tc filter add dev veth-lan ingress pref 500 matchall action ok
TC_BEFORE="$(sudo ip netns exec "$NS_RTR" tc filter show dev veth-lan ingress)"

echo "[3/5] Baseline ping RTT (before eBPF attach)..."
PING_BASE="$(sudo ip netns exec "$NS_LAN" ping -c 20 -i 0.02 -q 192.0.2.2 | tail -n 1 || true)"

echo "[4/5] Run IPv4 NAT + IPv6 + fwmark/ctmark known-byte test (flowtable OFF)..."
READY_1="$WORK_DIR/ready1"
rm -f "$READY_1"
sudo ip netns exec "$NS_RTR" "$LOADER_BIN" --obj "$BPF_OBJ" --lan veth-lan --wan veth-wan --run-ms 4000 --ready-file "$READY_1" > "$REPORT_DIR/tc-offload-off.json" 2> "$WORK_DIR/loader1.err" &
LOADER_PID=$!
for _ in $(seq 1 50); do [[ -f "$READY_1" ]] && break; sleep 0.1; done
# Send exact known UDP payloads: 10 x 1000B IPv4 + 10 x 1000B IPv6
sudo ip netns exec "$NS_LAN" python3 -c '
import socket
s4 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
for _ in range(10):
    s4.sendto(b"A" * 1000, ("192.0.2.2", 21000))
s4.close()
s6 = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
for _ in range(10):
    s6.sendto(b"B" * 1000, ("fd00:202:2::2", 21001))
s6.close()
'
PING_ATTACHED="$(sudo ip netns exec "$NS_LAN" ping -c 20 -i 0.02 -q 192.0.2.2 | tail -n 1 || true)"
wait "$LOADER_PID"
LOADER_PID=""

TC_AFTER_DETACH="$(sudo ip netns exec "$NS_RTR" tc filter show dev veth-lan ingress)"

echo "[5/5] Enable nftables software flowtable offload and measure TCP byte coverage..."
sudo ip netns exec "$NS_RTR" nft -f - <<'EOF'
table inet p0nat {
  flowtable ft {
    hook ingress priority 0;
    devices = { veth-lan, veth-wan };
  }
  chain forward {
    type filter hook forward priority 0; policy accept;
    meta l4proto tcp flow add @ft
  }
}
EOF

# Start simple TCP sink in WAN
sudo ip netns exec "$NS_WAN" python3 -c '
import socket
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("192.0.2.2", 22000))
srv.listen(1)
conn, _ = srv.accept()
total = 0
while True:
    d = conn.recv(65536)
    if not d: break
    total += len(d)
conn.close()
srv.close()
print(total, flush=True)
' > "$WORK_DIR/tcp-sink.out" &
SINK_PID=$!
sleep 0.2

READY_2="$WORK_DIR/ready2"
rm -f "$READY_2"
sudo ip netns exec "$NS_RTR" "$LOADER_BIN" --obj "$BPF_OBJ" --lan veth-lan --wan veth-wan --run-ms 4000 --ready-file "$READY_2" > "$REPORT_DIR/tc-offload-on.json" 2> "$WORK_DIR/loader2.err" &
LOADER_PID=$!
for _ in $(seq 1 50); do [[ -f "$READY_2" ]] && break; sleep 0.1; done

sudo ip netns exec "$NS_LAN" python3 -c '
import socket
c = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
c.connect(("192.0.2.2", 22000))
payload = b"C" * 1024
for _ in range(1000):
    c.sendall(payload)
c.close()
'
PING_FLOWTABLE="$(sudo ip netns exec "$NS_LAN" ping -c 20 -i 0.02 -q 192.0.2.2 | tail -n 1 || true)"
wait "$LOADER_PID"
LOADER_PID=""
wait "$SINK_PID"
TCP_SINK_BYTES="$(cat "$WORK_DIR/tcp-sink.out" | tr -d '[:space:]')"

node -e '
const fs = require("fs");
const r = process.argv[1];
const out = {
  bpf_obj_bytes: Number(process.argv[2]),
  loader_bin_bytes: Number(process.argv[3]),
  unprivileged_error: process.argv[4].trim(),
  tc_before_attach: process.argv[5].trim(),
  tc_after_detach: process.argv[6].trim(),
  rtt_baseline: process.argv[7].trim(),
  rtt_attached: process.argv[8].trim(),
  rtt_flowtable_on: process.argv[9].trim(),
  tcp_sink_payload_bytes: Number(process.argv[10]),
  offload_off: JSON.parse(fs.readFileSync(`${r}/tc-offload-off.json`, "utf8")),
  offload_on: JSON.parse(fs.readFileSync(`${r}/tc-offload-on.json`, "utf8")),
};
fs.writeFileSync(`${r}/issue-4-results.json`, JSON.stringify(out, null, 2));
console.log(JSON.stringify(out, null, 2));
' "$REPORT_DIR" \
  "$(stat -c%s "$BPF_OBJ")" \
  "$(stat -c%s "$LOADER_BIN")" \
  "$UNPRIV_ERR" \
  "$TC_BEFORE" \
  "$TC_AFTER_DETACH" \
  "$PING_BASE" \
  "$PING_ATTACHED" \
  "$PING_FLOWTABLE" \
  "$TCP_SINK_BYTES"
