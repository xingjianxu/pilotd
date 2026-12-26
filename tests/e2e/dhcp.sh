#!/usr/bin/env bash
# The DHCP server and client share a private network namespace, never a host NIC.
set -euo pipefail
if [[ "${PILOTD_TEST_DHCP:-}" != 1 ]]; then
  echo "SKIP DHCP E2E (set PILOTD_TEST_DHCP=1 with dnsmasq and udhcpc installed)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/dhcp.XXXXXXXX")"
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
trap 'echo "DHCP test failed on line $LINENO" >&2' ERR

# Make a real lease, then let the namespace disappear before opening the Web UI.
unshare -Urn bash -eu -s -- "$root" "${PILOTD_UDHCPC:-udhcpc}" <<'NET'
ip link set lo up
ip link add lan0 type veth peer name client0
ip addr add 192.0.2.1/24 dev lan0
ip link set lan0 up
ip link set client0 address 02:00:00:00:00:98 up
dnsmasq -d --conf-file=/dev/null --port=0 --bind-interfaces --interface=lan0 \
  --dhcp-range=192.0.2.20,192.0.2.30,1h --dhcp-leasefile="$1/leases" --no-ping &
server=$!
trap 'kill "$server"; wait "$server" || true' EXIT
"$2" -i client0 -qnf -t 5 -T 1 -s "$(type -P true)" -x hostname:pilotd-test
NET
read -r expiry mac ip name client <"$root/leases"
test "$name" = pilotd-test
test "$mac" = 02:00:00:00:00:98
cp "$root/leases" "$root/original"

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
snapshot="$url/nodes/dev-local/dhcp"
# Hide the host's leases and use a private set of discovery paths.
mkdir -p "$root/var/lib/misc" "$root/var/lib/dnsmasq" "$root/empty-run"
start_agent() {
  unshare -Urm bash -eu -c '
    setpriv=$(readlink -f "$(type -P setpriv)")
    mount --bind "$1/var" /var
    mount --bind "$1/empty-run" /run
    exec "$setpriv" --bounding-set=-all --no-new-privs "$1/bin/pilotd-agent" --config "$1/etc/agent.toml"
  ' bash "$root" >>"$root/logs/agent.log" 2>&1 &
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
wait_for '.leases == [] and .collected_at_secs > 0'
primary="$root/var/lib/misc/dnsmasq.leases"
secondary="$root/var/lib/dnsmasq/dnsmasq.leases"
cp "$root/leases" "$secondary"
wait_for '.leases | length == 1'
touch "$primary"
wait_for '.leases == []'
if [[ $EUID != 0 ]]; then
  chmod 000 "$primary"
  wait_for '.leases | length == 1'
  chmod 000 "$secondary"
  wait_for '.error == "permission_denied"'
  chmod 600 "$primary" "$secondary"
fi
mv "$primary" "$root/empty"
wait_for '.leases | length == 1'
stop_agent
sed -i '/^\[policy\]/a allow_dhcp_query = false' "$root/etc/agent.toml"
start_agent
wait_for '.error == "denied"'
stop_agent
sed -i "/^allow_dhcp_query = false/c dhcp_lease_file = \"$root/leases\"" "$root/etc/agent.toml"
start_agent
wait_for '.leases | length == 1'
api "$snapshot" | jq -e --arg ip "$ip" --arg mac "$mac" --arg name "$name" \
  --arg client "$client" --argjson expiry "$expiry" '
  .truncated == false and .malformed_lines == 0 and .collected_at_secs > 0 and
  .leases == [{ip:$ip, mac:$mac, hostname:$name, client_id:$client, expires_at_secs:$expiry}]' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/dhcp-browser.cjs "https://127.0.0.1:$port" "$ip" "$mac" "$name" "$client"
fi
cmp "$root/original" "$root/leases"
if [[ $EUID != 0 ]]; then
  chmod 000 "$root/leases"
  wait_for '.error == "permission_denied"'
  chmod 600 "$root/leases"
fi
mv "$root/leases" "$root/previous"
wait_for '.error == "not_found"'
touch "$root/leases"
wait_for '.leases == []'
stop_agent
wait_for '.error == "offline"'
if grep -aFrql 'pilotd-test' "$root/data" "$root/logs"; then
  echo "unexpected DHCP data in storage or logs" >&2
  exit 1
else
  test "$?" -eq 1
fi
echo "DHCP E2E PASS"
