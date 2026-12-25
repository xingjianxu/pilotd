#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK_DIR="${WORK_DIR:-/data/pilotd/dev/tmp/1}"
BIN_DIR="${BIN_DIR:-$WORK_DIR/build/target/release}"
TEST_DIR="$WORK_DIR/test"
REPORT_DIR="$WORK_DIR/reports"
HUB="$BIN_DIR/pilotd-hub-proto"
AGENT="$BIN_DIR/pilotd-agent-proto"

mkdir -p "$TEST_DIR/certs" "$TEST_DIR/run" "$REPORT_DIR"
OUT_JSON="$REPORT_DIR/issue-1-results.json"

HUB_PID=""
cleanup() {
  if [[ -n "$HUB_PID" ]] && kill -0 "$HUB_PID" 2>/dev/null; then
    kill "$HUB_PID" 2>/dev/null || true
    wait "$HUB_PID" 2>/dev/null || true
  fi
  sudo ip netns del pilotd-p0-ag 2>/dev/null || true
  sudo ip netns del pilotd-p0-hb 2>/dev/null || true
}
trap cleanup EXIT

"$HUB" --gen-certs "$TEST_DIR/certs"

PORT=18443
UDS="$TEST_DIR/run/hub.sock"
TOK1="p0-secret-token-node-1"
TOK2="p0-secret-token-node-2"

"$HUB" \
  --listen "127.0.0.1:$PORT" \
  --uds "$UDS" \
  --cert "$TEST_DIR/certs/server.pem" \
  --key "$TEST_DIR/certs/server.key" \
  --token "node-1=$TOK1" \
  --token "node-2=$TOK2" \
  --keepalive-secs 2 \
  --keepalive-timeout-secs 4 \
  > "$TEST_DIR/hub.out" 2> "$TEST_DIR/hub.err" &
HUB_PID=$!

for _ in $(seq 1 50); do
  if grep -q "^READY " "$TEST_DIR/hub.err" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
grep -q "^READY " "$TEST_DIR/hub.err"

echo "[1/5] Runtime & transport matrix (UDS vs TLS 1.3, current-thread vs multi-thread)..."
RES_UDS_ST="$(taskset -c 0 "$AGENT" --runtime current-thread --transport uds --uds "$UDS" --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 500)"
RES_UDS_MT="$(taskset -c 0 "$AGENT" --runtime multi-thread --transport uds --uds "$UDS" --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 500)"
RES_TLS_ST="$(taskset -c 0 "$AGENT" --runtime current-thread --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 500)"
RES_TLS_MT="$(taskset -c 0 "$AGENT" --runtime multi-thread --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 500)"
RES_LOWFREQ_ST="$(taskset -c 0 "$AGENT" --runtime current-thread --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --warmup-secs 2 --duration-secs 15 --telemetry-interval-ms 15000 --ping-interval-ms 5000)"

echo "[2/5] Single-port mux (HTTP/1.1, HTTP/2, WebSocket Upgrade, gRPC concurrent)..."
HTTP1_RES="$(curl -sS --http1.1 --cacert "$TEST_DIR/certs/ca.pem" --resolve "hub.pilotd.test:$PORT:127.0.0.1" "https://hub.pilotd.test:$PORT/healthz")"
HTTP2_RES="$(curl -sS --http2 --cacert "$TEST_DIR/certs/ca.pem" --resolve "hub.pilotd.test:$PORT:127.0.0.1" "https://hub.pilotd.test:$PORT/healthz")"

WS_RES="$(node -e '
const tls = require("tls");
const crypto = require("crypto");
const fs = require("fs");
const ca = fs.readFileSync(process.argv[1]);
const port = Number(process.argv[2]);
const key = crypto.randomBytes(16).toString("base64");
const sock = tls.connect({ host: "127.0.0.1", port, servername: "hub.pilotd.test", ca, ALPNProtocols: ["http/1.1"] }, () => {
  sock.write(`GET /ws HTTP/1.1\r\nHost: hub.pilotd.test:${port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`);
});
let buf = Buffer.alloc(0);
let upgraded = false;
let sentPing = false;
sock.on("data", (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  if (!upgraded) {
    const idx = buf.indexOf("\r\n\r\n");
    if (idx !== -1) {
      const head = buf.slice(0, idx).toString();
      if (!head.startsWith("HTTP/1.1 101")) {
        console.log(JSON.stringify({ ok: false, head }));
        sock.end();
        process.exit(1);
      }
      upgraded = true;
      buf = buf.slice(idx + 4);
      const msg = Buffer.from("ping:42");
      const mask = crypto.randomBytes(4);
      const frame = Buffer.alloc(2 + 4 + msg.length);
      frame[0] = 0x81;
      frame[1] = 0x80 | msg.length;
      mask.copy(frame, 2);
      for (let i = 0; i < msg.length; i++) frame[6 + i] = msg[i] ^ mask[i % 4];
      sock.write(frame);
      sentPing = true;
    }
  }
  if (upgraded && sentPing && buf.length >= 2) {
    const len = buf[1] & 0x7f;
    if (buf.length >= 2 + len) {
      const text = buf.slice(2, 2 + len).toString();
      console.log(JSON.stringify({ ok: text === "pong:42", reply: text }));
      sock.end();
      process.exit(text === "pong:42" ? 0 : 1);
    }
  }
});
sock.on("error", (e) => { console.log(JSON.stringify({ ok: false, err: e.message })); process.exit(1); });
setTimeout(() => { console.log(JSON.stringify({ ok: false, err: "timeout" })); process.exit(1); }, 5000);
' "$TEST_DIR/certs/ca.pem" "$PORT")"

echo "[3/5] Security rejection checks..."
check_reject() {
  local name="$1"; shift
  if "$@" >/dev/null 2>"$TEST_DIR/rej-$name.err"; then
    echo "FAIL: $name unexpectedly succeeded"
    return 1
  fi
  echo "PASS_REJECT:$name"
}

REJ_WRONG_CA=$(check_reject wrong_ca "$AGENT" --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/wrong-ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 1)
REJ_WRONG_SNI=$(check_reject wrong_sni "$AGENT" --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name wrong.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 1)
REJ_BAD_TOK=$(check_reject bad_token "$AGENT" --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "bad-token" --duration-secs 1)
REJ_CROSS_NODE=$(check_reject cross_node "$AGENT" --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-2 --token "$TOK1" --duration-secs 1)
REJ_EMPTY_TOK=$(check_reject empty_token "$AGENT" --transport tls --url "https://127.0.0.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "" --duration-secs 1)

echo "[4/5] Weak-network large snapshot contention & disconnect test (ip netns + tc tbf/netem)..."
sudo ip netns add pilotd-p0-hb
sudo ip netns add pilotd-p0-ag
sudo ip link add veth-hb type veth peer name veth-ag
sudo ip link set veth-hb netns pilotd-p0-hb
sudo ip link set veth-ag netns pilotd-p0-ag
sudo ip netns exec pilotd-p0-hb ip addr add 10.200.1.1/24 dev veth-hb
sudo ip netns exec pilotd-p0-ag ip addr add 10.200.1.2/24 dev veth-ag
sudo ip netns exec pilotd-p0-hb ip link set lo up
sudo ip netns exec pilotd-p0-hb ip link set veth-hb up
sudo ip netns exec pilotd-p0-ag ip link set lo up
sudo ip netns exec pilotd-p0-ag ip link set veth-ag up
# 1 Mbit/s bottleneck + 40ms RTT (20ms each way)
sudo ip netns exec pilotd-p0-ag tc qdisc add dev veth-ag root handle 1: netem delay 20ms
sudo ip netns exec pilotd-p0-ag tc qdisc add dev veth-ag parent 1:1 handle 10: tbf rate 1mbit burst 32kbit latency 200ms
sudo ip netns exec pilotd-p0-hb tc qdisc add dev veth-hb root handle 1: netem delay 20ms

sudo ip netns exec pilotd-p0-hb "$HUB" \
  --listen "10.200.1.1:$PORT" \
  --cert "$TEST_DIR/certs/server.pem" \
  --key "$TEST_DIR/certs/server.key" \
  --token "node-1=$TOK1" \
  --keepalive-secs 2 \
  --keepalive-timeout-secs 4 \
  > "$TEST_DIR/ns-hub.out" 2> "$TEST_DIR/ns-hub.err" &
NS_HUB_PID=$!

for _ in $(seq 1 50); do
  if grep -q "^READY " "$TEST_DIR/ns-hub.err" 2>/dev/null; then
    break
  fi
  sleep 0.1
done

RES_WEAK_BASE="$(sudo ip netns exec pilotd-p0-ag "$AGENT" --runtime current-thread --transport tls --url "https://10.200.1.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 200 --keepalive-secs 2 --keepalive-timeout-secs 4)"
RES_WEAK_SNAP_512K="$(sudo ip netns exec pilotd-p0-ag "$AGENT" --runtime current-thread --transport tls --url "https://10.200.1.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 200 --snapshot-bytes 524288 --snapshot-hz 2 --keepalive-secs 2 --keepalive-timeout-secs 4)"
RES_WEAK_SNAP_128K="$(sudo ip netns exec pilotd-p0-ag "$AGENT" --runtime current-thread --transport tls --url "https://10.200.1.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 8 --telemetry-interval-ms 1000 --ping-interval-ms 200 --snapshot-bytes 131072 --snapshot-hz 1 --keepalive-secs 2 --keepalive-timeout-secs 4)"

echo "[5/5] Disconnect & reconnect timing..."
sudo ip netns exec pilotd-p0-ag ip link set veth-ag down
sleep 0.2
(sleep 1.2; sudo ip netns exec pilotd-p0-ag ip link set veth-ag up) &
LINK_PID=$!
REC_START_NS=$(date +%s%N)
RES_RECONNECT="$(timeout 15 sudo ip netns exec pilotd-p0-ag "$AGENT" --runtime current-thread --transport tls --url "https://10.200.1.1:$PORT" --ca "$TEST_DIR/certs/ca.pem" --server-name hub.pilotd.test --node-id node-1 --token "$TOK1" --duration-secs 2 --telemetry-interval-ms 1000 --ping-interval-ms 500 --reconnect-max 20)"
REC_END_NS=$(date +%s%N)
RECONNECT_TOTAL_MS=$(( (REC_END_NS - REC_START_NS) / 1000000 ))
wait "$LINK_PID"

sudo kill "$NS_HUB_PID" 2>/dev/null || true
wait "$NS_HUB_PID" 2>/dev/null || true
sudo ip netns del pilotd-p0-ag 2>/dev/null || true
sudo ip netns del pilotd-p0-hb 2>/dev/null || true

kill "$HUB_PID" 2>/dev/null || true
wait "$HUB_PID" 2>/dev/null || true
HUB_PID=""

node -e '
const fs = require("fs");
const out = {
  matrix: {
    uds_current_thread: JSON.parse(process.argv[1]),
    uds_multi_thread: JSON.parse(process.argv[2]),
    tls_current_thread: JSON.parse(process.argv[3]),
    tls_multi_thread: JSON.parse(process.argv[4]),
    tls_lowfreq_15s_current_thread: JSON.parse(process.argv[5]),
  },
  mux: {
    http1_healthz: JSON.parse(process.argv[6]),
    http2_healthz: JSON.parse(process.argv[7]),
    websocket_upgrade: JSON.parse(process.argv[8]),
  },
  rejections: {
    wrong_ca: process.argv[9],
    wrong_sni: process.argv[10],
    bad_token: process.argv[11],
    cross_node: process.argv[12],
    empty_token: process.argv[13],
  },
  weak_net_1mbit_40ms: {
    baseline_no_snapshot: JSON.parse(process.argv[14]),
    snapshot_512k_2hz: JSON.parse(process.argv[15]),
    snapshot_128k_1hz: JSON.parse(process.argv[16]),
  },
  reconnect: {
    total_wall_ms_including_1200ms_outage_and_2s_run: Number(process.argv[17]),
    agent: JSON.parse(process.argv[18]),
  },
};
fs.writeFileSync(process.argv[19], JSON.stringify(out, null, 2));
console.log(JSON.stringify(out, null, 2));
' \
  "$RES_UDS_ST" "$RES_UDS_MT" "$RES_TLS_ST" "$RES_TLS_MT" "$RES_LOWFREQ_ST" \
  "$HTTP1_RES" "$HTTP2_RES" "$WS_RES" \
  "$REJ_WRONG_CA" "$REJ_WRONG_SNI" "$REJ_BAD_TOK" "$REJ_CROSS_NODE" "$REJ_EMPTY_TOK" \
  "$RES_WEAK_BASE" "$RES_WEAK_SNAP_512K" "$RES_WEAK_SNAP_128K" \
  "$RECONNECT_TOTAL_MS" "$RES_RECONNECT" "$OUT_JSON"
