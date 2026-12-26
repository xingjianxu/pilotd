#!/usr/bin/env bash
# Use a private Hub and Agent with the current host's read-only memory counters.
set -euo pipefail
if [[ "${PILOTD_TEST_MEMORY:-}" != 1 ]]; then
  echo "SKIP memory E2E (set PILOTD_TEST_MEMORY=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/memory.XXXXXXXX")"
agent=""
stop_agent() {
  if [[ -n "$agent" ]]; then
    kill "$agent" 2>/dev/null || true
    wait "$agent" || true
    agent=""
  fi
}
cleanup() {
  stop_agent
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Memory test failed on line $LINENO" >&2' ERR

mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
url="https://127.0.0.1:$port/api/v1"
api() {
  curl -fsS --max-time 12 --noproxy '*' --cacert "$root/etc/certs/ca.pem" \
    -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
echo -e '\n[collector]\ndefault_interval_ms = 1000\nsystemd_units = []' >>"$root/etc/agent.toml"
"$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
agent=$!
series="$url/nodes/dev-local/series"
api "$series" | jq -e 'has("memory") | not' >/dev/null
valid=0
for _ in {1..70}; do
  if api "$series?memory=true" | jq -e '.memory |
    (.timestamps_ms | length) >= 3 and
    (.values | . as $s |
      [.apps,.page_tables,.per_cpu,.swap_cache,.slab,.shmem,.cached,.buffers,.free] |
      (map(.[-2]) | add) == $s["sys.mem.total_bytes"][-2] and
      $s["sys.mem.committed_bytes"][-2] != null and
      $s["sys.swap.used_bytes"][-2] <= $s["sys.swap.total_bytes"][-2])' >/dev/null; then
    valid=1
    break
  fi
  sleep .25
done
test "$valid" = 1
# Wait for an actual history commit before opening the four charts.
history="$url/nodes/dev-local/history?metric_ids=sys.mem.breakdown_bytes&start_ms=$(date -d '1 day ago' +%s000)"
for _ in {1..60}; do
  if api "$history&end_ms=$(date +%s000)" | jq -e 'any(.series[]; .points[-1].weighted_mean > 0)' >/dev/null; then
    break
  fi
  sleep .25
done
api "$history&end_ms=$(date +%s000)" | jq -e '.series | length == 9' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/memory-browser.cjs "https://127.0.0.1:$port"
fi
echo "Memory API and browser checks passed"
