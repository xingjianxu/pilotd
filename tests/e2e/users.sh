#!/usr/bin/env bash
# Use a private Hub and Agent with the current host's read-only account inventory.
set -euo pipefail
if [[ "${PILOTD_TEST_USERS:-}" != 1 ]]; then
  echo "SKIP users E2E (set PILOTD_TEST_USERS=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/users.XXXXXXXX")"
agent=""
stop_agent() {
  if [[ -n "$agent" ]]; then
    kill -CONT "$agent" 2>/dev/null || true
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
trap 'echo "Users test failed on line $LINENO" >&2' ERR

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
snapshot="$url/nodes/dev-local/users/accounts"
start_agent() {
  "$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
  agent=$!
}
wait_for() {
  for _ in {1..80}; do
    if api --no-fail "$snapshot" | jq -e "$1" >/dev/null; then return; fi
    sleep .2
  done
  return 1
}
start_agent
wait_for '.error == "denied"'
stop_agent
sed -i '/^\[policy\]/a allow_users_query = true' "$root/etc/agent.toml"
start_agent
wait_for '.collected_at_secs > 0'
api "$snapshot" | jq -e '
  .view == "accounts" and any(.accounts[]; .uid==0 and .user=="root")
  and all(.accounts[]; has("password") == false)
' >/dev/null
for view in sessions history failures; do
  api --no-fail "$url/nodes/dev-local/users/$view" | jq -e --arg view "$view" '
    .view == $view or .error == "permission_denied" or .error == "not_found" or .error == "unsupported"
  ' >/dev/null
done
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/users-browser.cjs "https://127.0.0.1:$port"
fi
stop_agent
wait_for '.error == "offline"'
sed -i 's/^allow_users_query = true/allow_users_query = false/' "$root/etc/agent.toml"
start_agent
wait_for '.error == "denied"'
echo "Users snapshot and local policy E2E PASS"
