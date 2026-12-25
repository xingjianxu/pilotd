#!/usr/bin/env bash
set -euo pipefail

WORK_DIR="${WORK_DIR:-/data/pilotd/dev/tmp/3}"
BIN="${BIN:-$WORK_DIR/build/target/release/pilotd-conntrack-probe}"
REPORT_DIR="$WORK_DIR/reports"
mkdir -p "$REPORT_DIR"

NS_A="pilotd-p0-ct-a"
NS_B="pilotd-p0-ct-b"
GEN_PID=""

cleanup() {
  if [[ -n "$GEN_PID" ]]; then
    sudo kill "$GEN_PID" 2>/dev/null || true
    wait "$GEN_PID" 2>/dev/null || true
  fi
  sudo ip netns del "$NS_A" 2>/dev/null || true
  sudo ip netns del "$NS_B" 2>/dev/null || true
}
trap cleanup EXIT

sudo ip netns add "$NS_A"
sudo ip netns add "$NS_B"
sudo ip link add veth-ct-a type veth peer name veth-ct-b
sudo ip link set veth-ct-a netns "$NS_A"
sudo ip link set veth-ct-b netns "$NS_B"
sudo ip netns exec "$NS_A" ip addr add 10.201.0.1/24 dev veth-ct-a
sudo ip netns exec "$NS_B" ip addr add 10.201.0.2/24 dev veth-ct-b
sudo ip netns exec "$NS_A" ip link set lo up
sudo ip netns exec "$NS_A" ip link set veth-ct-a up
sudo ip netns exec "$NS_B" ip link set lo up
sudo ip netns exec "$NS_B" ip link set veth-ct-b up
# Enable conntrack inside isolated netns by adding a benign accept rule, keep acct=0
sudo ip netns exec "$NS_A" sysctl -qw net.netfilter.nf_conntrack_acct=0
sudo ip netns exec "$NS_A" nft add table inet p0ct
sudo ip netns exec "$NS_A" nft 'add chain inet p0ct input { type filter hook input priority 0; policy accept; }'
sudo ip netns exec "$NS_A" nft 'add chain inet p0ct output { type filter hook output priority 0; policy accept; }'
sudo ip netns exec "$NS_A" nft 'add rule inet p0ct input ct state established,new accept'

echo "[1/4] Idle mode (no subscription, nf_conntrack_acct=0, zero full-table scans)..."
RES_IDLE="$(sudo ip netns exec "$NS_A" "$BIN" idle 10)"

echo "[2/4] Permission denied check (unprivileged user without CAP_NET_ADMIN)..."
RES_UNPRIV_IDLE="$("$BIN" idle 1)"
RES_UNPRIV_SCAN="$("$BIN" scan 2000 524288 50000 2000)"

echo "[3/4] Scaling real conntrack entries inside isolated netns (500, 2000, 5000)..."
PING_BASE="$(sudo ip netns exec "$NS_B" ping -c 20 -i 0.02 -q 10.201.0.1 | tail -n 1 || true)"
run_with_udp_entries() {
  local target="$1"
  local label="$2"
  sudo ip netns exec "$NS_B" python3 -c '
import socket, sys
n = int(sys.argv[1])
for i in range(n):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.sendto(b"x", ("10.201.0.1", 19000 + (i % 1000)))
    s.close()
' "$target"
  local scan_res
  scan_res="$(sudo ip netns exec "$NS_A" "$BIN" scan 2000 524288 50000 2000)"
  local ping_res
  ping_res="$(sudo ip netns exec "$NS_B" ping -c 20 -i 0.02 -q 10.201.0.1 | tail -n 1 || true)"
  echo "$scan_res" > "$REPORT_DIR/scan-$label.json"
  echo "$ping_res" > "$REPORT_DIR/ping-$label.txt"
}

run_with_udp_entries 500 "500"
run_with_udp_entries 1500 "2000"
run_with_udp_entries 3000 "5000"

echo "[4/4] Bounded scan-limit interruption test (cap scan at 1000 entries and 16 KiB)..."
RES_SCAN_LIMIT="$(sudo ip netns exec "$NS_A" "$BIN" scan 2000 524288 1000 2000)"
RES_BYTE_LIMIT="$(sudo ip netns exec "$NS_A" "$BIN" scan 2000 16384 50000 2000)"

node -e '
const fs = require("fs");
const r = process.argv[1];
const out = {
  idle_privileged: JSON.parse(process.argv[2]),
  unprivileged_idle: JSON.parse(process.argv[3]),
  unprivileged_scan: JSON.parse(process.argv[4]),
  baseline_rtt: process.argv[7],
  scale: {
    entries_500: { scan: JSON.parse(fs.readFileSync(`${r}/scan-500.json`, "utf8")), rtt: fs.readFileSync(`${r}/ping-500.txt`, "utf8").trim() },
    entries_2000: { scan: JSON.parse(fs.readFileSync(`${r}/scan-2000.json`, "utf8")), rtt: fs.readFileSync(`${r}/ping-2000.txt`, "utf8").trim() },
    entries_5000: { scan: JSON.parse(fs.readFileSync(`${r}/scan-5000.json`, "utf8")), rtt: fs.readFileSync(`${r}/ping-5000.txt`, "utf8").trim() },
  },
  incomplete_scan_limit_1000: JSON.parse(process.argv[5]),
  byte_limit_16kib: JSON.parse(process.argv[6]),
};
fs.writeFileSync(`${r}/issue-3-results.json`, JSON.stringify(out, null, 2));
console.log(JSON.stringify(out, null, 2));
' "$REPORT_DIR" "$RES_IDLE" "$RES_UNPRIV_IDLE" "$RES_UNPRIV_SCAN" "$RES_SCAN_LIMIT" "$RES_BYTE_LIMIT" "$PING_BASE"
