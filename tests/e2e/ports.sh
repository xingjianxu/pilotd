#!/usr/bin/env bash
# Use private PID/network namespaces so test listeners never reach the host network.
set -euo pipefail
if [[ "${PILOTD_TEST_PORTS:-}" != 1 ]]; then
  echo "SKIP ports E2E (set PILOTD_TEST_PORTS=1 with user namespaces available)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/ports.XXXXXXXX")"
instance=""
stop_agent() {
  if [[ -n "$instance" ]]; then
    kill -KILL "$instance" 2>/dev/null || true
    wait "$instance" 2>/dev/null || true
    instance=""
  fi
}
cleanup() {
  stop_agent
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Ports E2E failed on line $LINENO" >&2' ERR
mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
origin="http://127.0.0.1:$port"
url="$origin/api/v1"
api() {
  curl -fsS --max-time 12 --noproxy '*' -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
snapshot="$url/nodes/dev-local/ports"
start_agent() {
  unshare --user --map-current-user --keep-caps --pid --fork --kill-child --mount-proc --net \
    bash -ec 'ip link set lo up; exec python3 tests/e2e/ports-fixture.py "$1" "$2"' _ "$root" "${1:-$root/bin/pilotd-agent}" >>"$root/logs/agent.log" 2>&1 &
  instance=$!
}
wait_for() {
  for _ in {1..60}; do
    if api --no-fail "$snapshot" | jq -e "$1" >/dev/null; then return; fi
    sleep .2
  done
  return 1
}
if [[ -n "${PILOTD_TEST_PRE_PORTS_AGENT:-}" ]]; then
  start_agent "$PILOTD_TEST_PRE_PORTS_AGENT"
  wait_for '.error=="unsupported"'
  stop_agent
  wait_for '.error=="offline"'
fi
start_agent
wait_for '.collected_at_secs > 0 and (.partial or .truncated | not) and
    (.endpoints | length) == 4 and
    any(.endpoints[]; .protocol=="tcp" and .port==38181 and .address=="127.91.82.73"
      and (.owners|length)==2 and all(.owners[]; .name=="pd-port-fixture" and (.start_ticks|type)=="string")) and
    any(.endpoints[]; .protocol=="udp" and .port==38181 and .address=="0.0.0.0") and
    any(.endpoints[]; .protocol=="tcp" and .address=="::1") and
    any(.endpoints[]; .protocol=="udp" and .address=="::")'
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  sleep 1.1
  node tests/e2e/ports-browser.cjs "$origin" "$root"
fi
# An interrupted query must not complete a later request with a stale snapshot.
touch "$root/pause"
for _ in {1..50}; do
  [[ ! -f "$root/paused" ]] || break
  sleep .1
done
test -f "$root/paused"
api --no-fail "$snapshot" | jq -e '.error=="timeout"' >/dev/null
rm "$root/pause"
wait_for '.collected_at_secs > 0'
# No raw endpoint or process identity in the database, offline state, status or logs.
if grep -aFrql -e '127.91.82.73' -e 'pd-port-fixture' "$root"/{data,run,logs}; then
  echo "Port detail leaked to persistent data" >&2
  exit 1
fi
stop_agent
wait_for '.error=="offline"'
printf '\n[process]\nallow_fd_summary = false\n' >>"$root/etc/agent.toml"
start_agent
wait_for '.owners_restricted and (.endpoints | length) > 0 and all(.endpoints[]; .owners == [])'
stop_agent
wait_for '.error=="offline"'
sed -i '/^\[policy\]/a allow_ports_query = false' "$root/etc/agent.toml"
start_agent
wait_for '.error=="denied" and (has("endpoints") | not)'
echo "Ports live inventory, privacy and policy E2E PASS"
