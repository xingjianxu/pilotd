#!/usr/bin/env bash
# Only run against a fresh, network-isolated systemd container, never the host bus.
set -euo pipefail
trap 'echo "systemd test failed on line $LINENO" >&2' ERR
if [[ -z "${PILOTD_TEST_SYSTEMD_IMAGE:-}" ]]; then
  echo "SKIP systemd E2E (set PILOTD_TEST_SYSTEMD_IMAGE to a local Arch Linux Podman image)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
test -x "$bin/pilotd-hub"
test -x "$bin/pilotd-agent"
umask 077
root="$(mktemp -d "$TMPDIR/sd.XXXXXXXX")"
guest=""
cleanup() {
  if [[ -n "$guest" ]]; then
    podman exec "$guest" chown -R root:root /pilotd/agent 2>/dev/null || true
    podman rm -ft 5 "$guest" >/dev/null
  fi
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null
  rm -rf "$root"
}
trap cleanup EXIT
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
mkdir -p "$root/etc"
# Select Hub-only deployment. The Agent runs in the test container.
touch "$root/etc/agent-vms.ssh-config"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
extra=()
if [[ -d /nix/store ]]; then extra+=(-v /nix/store:/nix/store:ro); fi
guest="$(podman run --pull=never --network none --systemd always -d \
  -v "$root/run:/pilotd" -v "$root/bin/pilotd-agent:/usr/local/bin/pilotd-agent:ro" \
  "${extra[@]}" "$PILOTD_TEST_SYSTEMD_IMAGE" /sbin/init)"
# Some OCI base images ship without a machine ID.
podman exec -i "$guest" bash -eu <<'GUEST'
for i in {1..100}; do [[ -S /run/systemd/private ]] && break; sleep .1; done
if ! grep -Eq '^[0-9a-f]{32}$' /etc/machine-id; then
  tr -d '-' </proc/sys/kernel/random/uuid >/etc/machine-id
  systemctl restart systemd-journald
  systemctl reset-failed dbus-broker.service || true
  systemctl start dbus-broker.service
fi
cat >/etc/systemd/system/fixture.service <<'UNIT'
[Unit]
Description=Pilotd isolated journal test
[Service]
ExecStart=/bin/bash -c 'for n in {1..260}; do echo pilotd-journal-marker-$n; done; while sleep 1; do echo follow-$RANDOM; done'
UNIT
cat >/etc/systemd/system/broken.service <<'UNIT'
[Service]
Type=oneshot
ExecStart=/bin/false
UNIT
ln -s fixture.service /etc/systemd/system/alias.service
systemctl daemon-reload
GUEST
cat >"$root/run/agent.toml" <<'TOML'
[node]
node_id = "arch-e2e"
state_dir = "/pilotd/agent"
[hub]
transport = "uds"
uds_path = "/pilotd/hub.sock"
token_file = "/pilotd/token"
[systemd]
control_allowlist = ["fixture.service", "alias.service", "broken.service"]
log_allowlist = ["fixture.service", "alias.service"]
[runtime]
status_file = "/pilotd/agent/status.json"
pid_file = "/pilotd/agent/agent.pid"
TOML
url="https://127.0.0.1:$port/api/v1"
api() {
  curl -fsS --max-time 25 --noproxy '*' --cacert "$root/etc/certs/ca.pem" \
    -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"arch-e2e","label":"isolated"}' "$url/tokens" | jq -er .token >"$root/run/token"
# When Polkit is available exercise the actual example as an unprivileged user.
if podman exec "$guest" test -x /usr/lib/polkit-1/polkitd; then
  sed 's/"nginx.service"/"fixture.service", "broken.service"/' deploy/polkit/50-pilotd-agent.rules.example |
    podman exec -i "$guest" bash -ec 'cat >/etc/polkit-1/rules.d/50-pilotd-agent.rules'
  podman exec "$guest" bash -ec '
    id pilotd-agent >/dev/null 2>&1 || useradd -r pilotd-agent
    usermod -a -G systemd-journal pilotd-agent
    chgrp pilotd-agent /pilotd /pilotd/{hub.sock,token,agent.toml}
    chmod g+r /pilotd/{token,agent.toml}
    mkdir /pilotd/agent
    chown pilotd-agent /pilotd/agent
    echo "using unprivileged pilotd-agent with Polkit"'
  # Run as polkitd inside the networkless guest without requiring nested
  # user/mount namespaces or CAP_SYS_ADMIN from a rootless Podman host.
  podman exec -d --user polkitd "$guest" /usr/lib/polkit-1/polkitd --no-debug >/dev/null
  podman exec "$guest" timeout 5 bash -c 'until busctl --system status org.freedesktop.PolicyKit1 >/dev/null 2>&1; do sleep .1; done'
  agent=(runuser -u pilotd-agent --)
else
  podman exec "$guest" mkdir /pilotd/agent
  agent=()
fi
# Nix-built binaries use a nonstandard search path in an Arch guest.
if [[ -d /nix/store ]]; then agent+=(env LD_PRELOAD=/usr/lib/libsystemd.so.0); fi
podman exec -d "$guest" bash -c 'exec "$@" pilotd-agent --config /pilotd/agent.toml >/pilotd/agent.log 2>&1' bash "${agent[@]}" >/dev/null
base="$url/nodes/arch-e2e/systemd"
for i in {1..100}; do
  if api "$base/services" 2>/dev/null | jq -e '.services | any(.name=="fixture.service" and .can_control and .can_log)' >/dev/null; then break; fi
  sleep .2
done
api "$base/services" | jq -e '.services | any(.name=="fixture.service" and .active_state=="inactive") and any(.name=="broken.service" and .can_control and (.can_log|not))' >/dev/null
action() {
  api -H "X-CSRF-Token: $csrf" -d "{\"unit\":\"$1.service\",\"action\":\"$2\"}" "$base/actions" >/dev/null
}
expect_error() {
  local want="$1"
  shift
  api --no-fail "$@" | jq -e --arg want "$want" '.error==$want' >/dev/null
}
for unit in alias dbus; do
  expect_error denied -H "X-CSRF-Token: $csrf" -d "{\"unit\":\"$unit.service\",\"action\":\"start\"}" "$base/actions"
  expect_error denied "$base/logs?unit=$unit.service"
done
expect_error failed -H "X-CSRF-Token: $csrf" -d '{"unit":"broken.service","action":"start"}' "$base/actions"
action fixture start
podman exec "$guest" systemctl is-active --quiet fixture.service
podman exec "$guest" journalctl --sync
logs="$base/logs?unit=fixture.service"
for i in {1..30}; do
  page="$(api "$logs")"
  if jq -e 'any(.entries[]; .message=="pilotd-journal-marker-260")' <<<"$page" >/dev/null; then break; fi
  sleep .1
done
jq -e '.has_more and (.entries|length)==200 and any(.entries[]; .message=="pilotd-journal-marker-260")' <<<"$page" >/dev/null
cursor="$(jq -r '.entries[0].cursor|@uri' <<<"$page")"
podman exec "$guest" journalctl --rotate
older="$(api "$logs&cursor=$cursor")"
printf '%s\n' "$older" "$page" | jq -es 'map(.entries[]) | (map(.cursor) | length==(unique|length)) and (map(.message | select(startswith("pilotd-journal-marker-"))) | length==260)' >/dev/null
# Expire the old cursor only inside the disposable guest.
sleep 2
podman exec "$guest" journalctl --vacuum-time=1s --quiet
expect_error cursor_expired "$logs&cursor=$cursor"
action fixture stop
api "$base/services" | jq -e '.services | any(.name=="fixture.service" and .active_state=="inactive")' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/systemd-browser.cjs "https://127.0.0.1:$port"
fi
# Include the live SQLite database, WAL, Agent state and both application logs.
podman exec "$guest" bash -c 'if grep -aFrql pilotd-journal-marker- /pilotd/agent /pilotd/agent.log; then exit 1; else test "$?" -eq 1; fi'
if grep -aFrql 'pilotd-journal-marker-' "$root/data" "$root/logs"; then
  echo "unexpected journal persistence" >&2
  exit 1
else
  test "$?" -eq 1
fi
echo "systemd E2E PASS"
