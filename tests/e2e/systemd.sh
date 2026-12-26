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
ExecStart=/bin/bash -c 'echo pilotd-ordinary-info; for n in {1..260}; do echo "<4>pilotd-journal-marker-$n"; done; while sleep 1; do echo "<4>follow-$RANDOM"; done'
UNIT
cat >/etc/systemd/system/broken.service <<'UNIT'
[Service]
Type=oneshot
ExecStart=/bin/false
UNIT
cat >/etc/systemd/system/hidden-one.service <<'UNIT'
[Service]
ExecStart=/bin/bash -c 'echo "<3>pilotd-private-marker"; exec sleep infinity'
UNIT
cp /etc/systemd/system/hidden-one.service /etc/systemd/system/secret.service
ln -s fixture.service /etc/systemd/system/alias.service
systemctl daemon-reload
systemctl start hidden-one.service secret.service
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
exclude = ["hidden-*.service", "secret.service"]
[collector]
default_interval_ms = 1000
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
# When Polkit is available exercise the packaged rule as an unprivileged user.
if podman exec "$guest" test -x /usr/lib/polkit-1/polkitd; then
  podman exec -i "$guest" bash -ec 'cat >/usr/share/polkit-1/rules.d/60-pilotd-agent.rules' \
    <deploy/polkit/60-pilotd-agent.rules
  podman exec "$guest" bash -ec '
    id pilotd-agent >/dev/null 2>&1 || useradd -r pilotd-agent
    usermod -a -G systemd-journal pilotd-agent
    chgrp pilotd-agent /pilotd /pilotd/{hub.sock,token,agent.toml}
    chmod g+r /pilotd/{token,agent.toml}
    mkdir /pilotd/agent
    chown pilotd-agent /pilotd/agent
    echo "using unprivileged pilotd-agent with Polkit"'
  podman exec -i "$guest" bash -ec 'cat >/usr/share/dbus-1/system.d/pilotd-agent.conf' \
    <deploy/dbus-1/pilotd-agent.conf
  podman exec "$guest" systemctl reload dbus.service
  # An unrelated, harmless method must be blocked by the account's bus policy.
  podman exec "$guest" bash -ec '
    if runuser -u pilotd-agent -- busctl call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager ListUnits >/dev/null 2>&1; then exit 1; fi'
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
api "$base/services" | jq -e '.services | any(.name=="fixture.service" and .active_state=="inactive") and any(.name=="broken.service" and .can_control and .can_log)
  and any(.name=="alias.service" and (.can_log|not) and (.can_control|not))
  and all(.name!="hidden-one.service" and .name!="secret.service")' >/dev/null
action() {
  api -H "X-CSRF-Token: $csrf" -d "{\"unit\":\"$1.service\",\"action\":\"$2\"}" "$base/actions" >/dev/null
}
expect_error() {
  local want="$1"
  shift
  api --no-fail "$@" | jq -e --arg want "$want" '.error==$want' >/dev/null
}
for unit in alias hidden-one secret; do
  expect_error denied -H "X-CSRF-Token: $csrf" -d "{\"unit\":\"$unit.service\",\"action\":\"start\"}" "$base/actions"
  expect_error denied -H "X-CSRF-Token: $csrf" -d "{\"unit\":\"$unit.service\",\"action\":\"stop\"}" "$base/actions"
  expect_error denied "$base/logs?unit=$unit.service"
done
podman exec "$guest" systemctl is-active --quiet hidden-one.service
podman exec "$guest" systemctl is-active --quiet secret.service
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
system_logs="$base/system-logs"
expect_error invalid "$system_logs?category=unknown"
expect_error invalid "$system_logs?max_priority=8"
system_page="$(api "$system_logs")"
jq -e '.has_more and (.entries|length)==200 and any(.entries[]; .message=="pilotd-journal-marker-260" and .priority==4 and .category=="alert" and .source=="fixture.service")' <<<"$system_page" >/dev/null
system_cursor="$(jq -er '.scan_cursor|@uri' <<<"$system_page")"
api "$system_logs?category=service" | jq -e 'any(.entries[]; .source=="fixture.service" and .priority>4) and all(.entries[]; .category=="service" and .source!="hidden-one.service" and .source!="secret.service")' >/dev/null
api "$system_logs?max_priority=3" | jq -e 'all(.entries[]; .priority<=3 and .message!="pilotd-private-marker")' >/dev/null
podman exec "$guest" journalctl --rotate
system_older="$(api "$system_logs?cursor=$system_cursor")"
printf '%s\n' "$system_older" "$system_page" | jq -es 'map(.entries[]) | (map(.cursor) | length==(unique|length)) and (map(.message | select(startswith("pilotd-journal-marker-"))) | length==260) and all(.message!="pilotd-ordinary-info" and .message!="pilotd-private-marker")' >/dev/null
echo "System journal filtering, policy and rotation PASS"
older="$(api "$logs&cursor=$cursor")"
printf '%s\n' "$older" "$page" | jq -es 'map(.entries[]) | (map(.cursor) | length==(unique|length)) and (map(.message | select(startswith("pilotd-journal-marker-"))) | length==260)' >/dev/null
# Expire the old cursor only inside the disposable guest.
sleep 2
podman exec "$guest" journalctl --vacuum-time=1s --quiet
expect_error cursor_expired "$logs&cursor=$cursor"
expect_error cursor_expired "$system_logs?cursor=$system_cursor"
action fixture stop
api "$base/services" | jq -e '.services | any(.name=="fixture.service" and .active_state=="inactive")' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/systemd-browser.cjs "https://127.0.0.1:$port"
fi
# A unit installed after Agent initialization must join periodic monitoring.
podman exec "$guest" bash -ec 'cp /etc/systemd/system/hidden-one.service /etc/systemd/system/new-unit.service; systemctl daemon-reload'
samples() {
  api -G --data-urlencode "labels_json={\"unit\":\"$1.service\"}" \
    "$url/nodes/arch-e2e/metrics?metric_id=sys.systemd.unit_state" | jq -er '.buckets | length'
}
for i in {1..60}; do
  if [[ "$(samples new-unit)" -gt 0 ]]; then break; fi
  sleep .5
done
test "$(samples new-unit)" -gt 0
test "$(samples fixture)" -gt 0
test "$(samples hidden-one)" -eq 0
test "$(samples secret)" -eq 0
echo "Systemd periodic discovery and exclusions PASS"
# A page of filtered candidates must be traversable even without a visible row.
podman exec "$guest" bash -ec 'for n in {1..4150}; do echo "pilotd-sparse-$n"; done | systemd-cat -p warning; journalctl --sync'
sparse="$(api "$system_logs?category=service")"
jq -e '.has_more and .entries==[] and (.scan_cursor|length)>0' <<<"$sparse" >/dev/null
boundary="$(jq -er '.scan_cursor|@uri' <<<"$sparse")"
api "$system_logs?category=service&cursor=$boundary" | jq -e 'any(.entries[]; .source=="fixture.service")' >/dev/null
echo "System journal sparse pagination PASS"
# Include the live SQLite database, WAL, Agent state and both application logs.
podman exec "$guest" bash -c 'if grep -aFrql pilotd-journal-marker- /pilotd/agent /pilotd/agent.log; then exit 1; else test "$?" -eq 1; fi'
if grep -aFrql 'pilotd-journal-marker-' "$root/data" "$root/logs"; then
  echo "unexpected journal persistence" >&2
  exit 1
else
  test "$?" -eq 1
fi
echo "systemd E2E PASS"
