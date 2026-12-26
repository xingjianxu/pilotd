#!/usr/bin/env bash
set -euo pipefail
if [[ "${PILOTD_TEST_TERMINAL:-}" != 1 ]]; then
  echo "SKIP terminal E2E (set PILOTD_TEST_TERMINAL=1 with asyncssh, Playwright and Chromium)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
export RUST_LOG=info,tungstenite::protocol=trace,russh::client=trace
root="$(mktemp -d "$TMPDIR/terminal.XXXXXXXX")"
agent=""
fixture=""
cleanup() {
  for pid in "$agent" "$fixture"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  done
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null || true
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "Terminal test failed on line $LINENO" >&2' ERR
mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config" "$root/events"
"${PILOTD_TEST_PYTHON:-python3}" tests/e2e/terminal-fixture.py "$root" &
fixture=$!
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
terminal="$url/api/v1/nodes/dev-local/terminal"
test "$(api -o /dev/null -w '%{http_code}' "$terminal")" = 403
# A cold Python/AsyncSSH import may take longer than the local Hub startup.
for _ in {1..100}; do
  if jq -e .port "$root/fixture.json" >/dev/null 2>&1; then break; fi
  kill -0 "$fixture"
  sleep .1
done
ssh_port="$(jq -er .port "$root/fixture.json")"
cp "$root/etc/agent.toml" "$root/etc/old.toml"
sed -i "/^\[policy\]/a terminal_ssh_port = $ssh_port" "$root/etc/agent.toml"
for key in other slow pin; do
  pin="$key"
  if [[ "$key" = slow ]]; then pin=pin; fi
  sed -i '/^\[auth.terminals.dev-local\]/,$d' "$root/etc/hub.toml"
  cat >>"$root/etc/hub.toml" <<CONFIG
[auth.terminals.dev-local]
user = "operator"
host_key_sha256 = "$(jq -er ".$pin" "$root/fixture.json")"
CONFIG
  ./scripts/dev-ctl.sh --runtime-dir "$root" restart hub
  ./scripts/dev-ctl.sh --runtime-dir "$root" health hub >/dev/null
  login
  test "$(api -o /dev/null -w '%{http_code}' "$terminal")" = 503
  if [[ "$key" = pin ]]; then
    # Exercise remote TLS as well as the UDS used by the rejection scenarios.
    sed -i 's/transport = "uds"/transport = "tls"/' "$root/etc/agent.toml"
    sed -i "/^\[hub\]/a url = \"$url\"\nserver_name = \"localhost\"\nca_cert = \"$root/etc/certs/ca.pem\"" "$root/etc/agent.toml"
  fi
  if [[ "$key" = other && -n "${PILOTD_TEST_OLD_AGENT:-}" ]]; then
    "$PILOTD_TEST_OLD_AGENT" --config "$root/etc/old.toml" >>"$root/logs/agent.log" 2>&1 &
    agent=$!
    for _ in {1..180}; do
      if jq -e '.connected and .acked_seq > 0' "$root/run/agent-status.json" >/dev/null 2>&1; then break; fi
      sleep .2
    done
    jq -e '.connected and .acked_seq > 0' "$root/run/agent-status.json" >/dev/null
    test "$(api -o /dev/null -w '%{http_code}' "$terminal")" = 503
    kill "$agent"
    wait "$agent" || true
    agent=""
  fi
  "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
  agent=$!
  for _ in {1..80}; do
    if api "$terminal" | jq -e '.user=="operator"' >/dev/null; then break; fi
    sleep .2
  done
  api -f "$terminal" | jq -e '.user=="operator"' >/dev/null
  test "$(api -o /dev/null -w '%{http_code}' --http1.1 -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    -H 'Origin: https://invalid.example' "$terminal/ws")" = 403
  node tests/e2e/terminal-browser.cjs "$url" "$root" "$key"
  kill "$agent"
  wait "$agent" || true
  agent=""
  if [[ "$key" = other ]]; then test ! -s "$root/events"; fi
done
grep -q '^resize$' "$root/events"
test "$(grep -c '^open$' "$root/events")" -ge 3
test "$(grep -c '^closed$' "$root/events")" = "$(grep -c '^open$' "$root/events")"
jq -er .password "$root/fixture.json" >"$root/private"
echo 'fixture-ready' >>"$root/private"
echo 'terminal-test-input' >>"$root/private"
if grep -aFrql -f "$root/private" "$root/data" "$root/logs"; then
  echo "terminal content leaked into logs or storage" >&2
  exit 1
else
  test "$?" -eq 1
fi
echo "Terminal E2E PASS"
