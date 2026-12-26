#!/usr/bin/env bash
set -euo pipefail
if [[ "${PILOTD_TEST_SHELL:-}" != 1 ]]; then
  echo "SKIP Shell E2E (set PILOTD_TEST_SHELL=1 with Zellij, user systemd, Chromium and Playwright)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/sh.XXXXXXXX")"
unit="pilotd-shell-test-${root##*.}"
agent=""
cleanup() {
  if [[ -n "$agent" ]]; then kill "$agent" 2>/dev/null || true; wait "$agent" || true; fi
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null || true
  systemctl --user stop "$unit.socket" "$unit.service" 2>/dev/null || true
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Shell E2E failed on line $LINENO" >&2' ERR
mkdir -p "$root"/{etc,home/work,r,cache}
touch "$root/etc/agent-vms.ssh-config"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
url="https://127.0.0.1:$port"
api() {
  curl -sS --max-time 12 --noproxy '*' --cacert "$root/etc/certs/ca.pem" \
    -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
login() {
  csrf="$(api -f -c "$root/cookies" -d '{"password":"1"}' "$url/api/v1/auth/login" | jq -er .csrf_token)"
}
login
api -f -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated"}' "$url/api/v1/tokens" >"$root/token.json"
jq -er .token "$root/token.json" >"$root/etc/agent.token"
endpoint="$url/api/v1/nodes/dev-local/shell"
# An explicit empty list denies all nodes. Removing it restores the default.
sed -i '/^\[auth\]/a shell_nodes = []' "$root/etc/hub.toml"
./scripts/dev-ctl.sh --runtime-dir "$root" restart hub
login
test "$(api -o /dev/null -w '%{http_code}' "$endpoint")" = 403
sed -i '/^shell_nodes = /d' "$root/etc/hub.toml"
./scripts/dev-ctl.sh --runtime-dir "$root" restart hub
login
sed -i "/^\[policy\]/a shell_socket = \"$root/sock\"" "$root/etc/agent.toml"
printf '\n[collector]\ndefault_interval_ms = 1000\n' >>"$root/etc/agent.toml"
start_agent() {
  "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
  agent=$!
  for _ in {1..100}; do
    if jq -e --argjson pid "$agent" '.pid==$pid and .connected and .acked_seq>0' "$root/run/agent-status.json" >/dev/null 2>&1; then return; fi
    sleep .2
  done
  return 1
}
stop_agent() {
  kill "$agent"
  wait "$agent" || true
  agent=""
}
activate() {
  systemd-run --user -u "$unit" --collect --socket-property="ListenStream=$root/sock" \
    -p StandardInput=socket -p StandardOutput=null -p NoNewPrivileges=yes \
    --setenv="PATH=$1" --setenv="HOME=$root/home" --setenv="RUNTIME_DIRECTORY=$root/r" \
    --setenv="CACHE_DIRECTORY=$root/cache" "$bin/pilotd-shell" "$PWD/deploy/config/shell.kdl"
}
# No local socket, then an explicit opt-out even with an active socket.
start_agent
test "$(api -o /dev/null -w '%{http_code}' "$endpoint")" = 503
stop_agent
activate "$root/empty"
sed -i '/^\[policy\]/a allow_shell = false' "$root/etc/agent.toml"
start_agent
test "$(api -o /dev/null -w '%{http_code}' "$endpoint")" = 503
stop_agent
sed -i '/^allow_shell = /d' "$root/etc/agent.toml"
start_agent
api -f "$endpoint" | jq -e '.session=="pilotd"' >/dev/null
test "$(api -o /dev/null -w '%{http_code}' --http1.1 -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    -H 'Origin: https://invalid.example' "$endpoint/ws")" = 403
node tests/e2e/shell-browser.cjs "$url" "$root" missing
systemctl --user stop "$unit.socket" "$unit.service"
activate "$PATH"
node tests/e2e/shell-browser.cjs "$url" "$root" attach
stop_agent
./scripts/dev-ctl.sh --runtime-dir "$root" restart hub
start_agent
node tests/e2e/shell-browser.cjs "$url" "$root" recover
# Recreate the volatile service state with only the saved Zellij cache.
for _ in {1..40}; do
  if find "$root/cache" -name session-layout.kdl -size +0c | grep -q .; then break; fi
  sleep .1
done
systemctl --user stop "$unit.socket" "$unit.service"
mv "$root/r" "$root/previous-runtime"
mkdir "$root/r"
activate "$PATH"
node tests/e2e/shell-browser.cjs "$url" "$root" layout
if grep -aFrql 'pilotd-shell-private-marker' "$root/data" "$root/logs"; then
  echo 'Shell content leaked into pilotd logs or storage' >&2
  exit 1
else
  test "$?" -eq 1
fi
echo "Shell E2E PASS"
