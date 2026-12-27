#!/usr/bin/env bash
# Exercise sys telemetry through an isolated Agent, Hub and Web UI.
set -euo pipefail
if [[ "${PILOTD_TEST_MONITORS:-}" != 1 ]]; then
  echo "SKIP monitors E2E (set PILOTD_TEST_MONITORS=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/monitors.XXXXXXXX")"
agent=""
second=""
cleanup() {
  for pid in "$agent" "$second"; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" || true
    fi
  done
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Monitors test failed on line $LINENO" >&2' ERR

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
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/empty-overview-browser.cjs "http://127.0.0.1:$port"
fi
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
disk="$root/sys/block/vda"
mkdir -p "$disk"
echo 100000 >"$disk/size"
echo 8:0 >"$disk/dev"
echo 1 >"$disk/diskseq"
echo "0 0 0 0 0 0 0 0 0 0 0" >"$disk/stat"
cp -r "$disk" "$root/sys/block/vdb"
echo 8:16 >"$root/sys/block/vdb/dev"
mkdir -p "$root/proc/pressure"
for name in stat softirqs meminfo loadavg self net; do
  ln -s "/proc/$name" "$root/proc/$name"
done
for resource in cpu memory io; do
  echo 'some avg10=1.25 avg60=0.50 avg300=0.00 total=240' >"$root/proc/pressure/$resource"
  echo 'full avg10=0.12 avg60=0.15 avg300=0.01 total=20' >>"$root/proc/pressure/$resource"
done
chip="$root/sys/class/hwmon/hwmon0"
mkdir -p "$chip"
echo board >"$chip/name"
echo 42500 >"$chip/temp1_input"
echo 85000 >"$chip/temp1_max"
echo 95000 >"$chip/temp1_crit"
echo 105000 >"$chip/temp1_emergency"
echo 1 >"$chip/temp1_alarm"
echo 0 >"$chip/fan1_input"
cat >>"$root/etc/agent.toml" <<CONF

[collector]
default_interval_ms = 1000
systemd_units = []
sys_root = "$root/sys"
proc_root = "$root/proc"
CONF
"$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
agent=$!
node="$url/nodes/dev-local"
test "$(curl --noproxy '*' -s -o /dev/null -w '%{http_code}' "$node/monitors/disk-io")" = 401
wait_for_result() {
  local endpoint="$1" predicate="$2"
  for _ in {1..80}; do
    if api "$node/$endpoint" | jq -e "$predicate" >/dev/null; then
      return 0
    fi
    sleep .25
  done
  echo "No matching result for $endpoint" >&2
  return 1
}
wait_for_result monitors/disk-io 'any(.series[]; .metric_id == "sys.disk_io.read_ops_rate" and .values[-1] == 0)'
echo "2 0 2048 10 0 0 0 0 0 10 10" >"$disk/stat.new"
mv "$disk/stat.new" "$disk/stat"
wait_for_result monitors/disk-io 'any(.series[]; .metric_id == "sys.disk_io.read_await_ms" and (.values | index(5)) != null)'
history="history?start_ms=$(date -d '1 hour ago' +%s000)&end_ms=$(date -d '1 minute' +%s000)&metric_ids="
wait_for_result "${history}sys.disk_io.read_bytes_rate" '([.series[].points[].delta_sum] | add) == 1048576'
wait_for_result monitors/psi '(.series | length) == 15 and any(.series[]; .values[-1] == 1.25)'
wait_for_result "${history}sys.psi.avg10_pct" 'any(.series[].points[]; .weighted_mean == 1.25)'
wait_for_result monitors/hardware 'any(.series[]; .metric_id == "sys.hwmon.fan_rpm" and .values[-1] == 0)
  and any(.series[]; .metric_id == "sys.temp.millicelsius" and .values[-1] == 42500)'
wait_for_result "${history}sys.hwmon.alarm" 'any(.series[].points[]; .max_val == 1 and .covered_duration_ms == 0)'
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/monitors-browser.cjs "http://127.0.0.1:$port"
  node tests/e2e/flows-browser.cjs "http://127.0.0.1:$port"
  # Exercise node switching with independent credentials and local state.
  second_id="second.router+with-a-long-node-id-for-layout-checks"
  api -H "X-CSRF-Token: $csrf" -d "$(jq -nc --arg id "$second_id" '{node_id:$id,label:"isolated"}')" "$url/tokens" |
    jq -er .token >"$root/etc/second.token"
  sed -e '/^default_interval_ms = /d' -e "s/dev-local/$second_id/" -e 's|/data/agent"|/data/second"|' \
      -e 's|/agent\.token|/second.token|' -e 's|/agent-status|/second-status|' \
      -e 's|/agent\.pid|/second.pid|' "$root/etc/agent.toml" >"$root/etc/second.toml"
  "$root/bin/pilotd-agent" --config "$root/etc/second.toml" >>"$root/logs/second.log" 2>&1 &
  second=$!
  node tests/e2e/layout-browser.cjs "http://127.0.0.1:$port" "$second_id"
  node tests/e2e/admin-browser.cjs "http://127.0.0.1:$port" "$second_id"
fi
echo "System monitors E2E passed"
