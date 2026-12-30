#!/usr/bin/env bash
# Use private data, credentials, sockets and loopback listeners for all three components.
set -euo pipefail
if [[ "${PILOTD_TEST_DAE:-}" != 1 ]]; then
  echo "SKIP dae E2E (set PILOTD_TEST_DAE=1)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/dae.XXXXXXXX")"
agent=""
fixture=""
stop_agent() {
  if [[ -n "$agent" ]]; then
    kill "$agent" 2>/dev/null || true
    wait "$agent" || true
    agent=""
  fi
}
cleanup() {
  stop_agent
  if [[ -n "$fixture" ]]; then
    kill "$fixture" 2>/dev/null || true
    wait "$fixture" 2>/dev/null || true
  fi
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null || true
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "dae E2E failed on line $LINENO" >&2' ERR

mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
printf 'initial\n' >"$root/mode"
openssl rand -hex 24 >"$root/etc/dae.token"
python3 tests/e2e/dae-fixture.py "$root" >"$root/fixture.log" 2>&1 &
fixture=$!
for _ in {1..100}; do
  [[ -s "$root/dae.port" ]] && break
  sleep .05
done
dae_port="$(cat "$root/dae.port")"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "127.0.0.1:$port"
origin="http://127.0.0.1:$port"
url="$origin/api/v1"
node="$url/nodes/dev-local"
view="$node/dae"
api() {
  curl -fsS --max-time 5 --noproxy '*' -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
wait_for() {
  local endpoint="$1" predicate="$2" deadline=$((SECONDS + ${3:-35}))
  while (( SECONDS < deadline )); do
    if api --no-fail "$endpoint" >"$root/last-response" &&
      jq -e "$predicate" "$root/last-response" >/dev/null 2>&1; then
      return
    fi
    sleep .25
  done
  echo "Expected $endpoint to satisfy $predicate" >&2
  jq -c '{view,error,errors,truncated}' "$root/last-response" >&2 || true
  return 1
}
set_mode() {
  printf '%s\n' "$1" >"$root/mode.new"
  mv "$root/mode.new" "$root/mode"
}
contains_private() {
  grep -aFrq -e 'raw-private-dae-fixture' -f "$root/etc/dae.token" "$@"
}
assert_safe_response() {
  if contains_private "$root/last-response"; then
    echo "dae response disclosed an upstream-only field or the local token" >&2
    exit 1
  fi
}
start_agent() {
  "${1:-$root/bin/pilotd-agent}" --config "$root/etc/agent.toml" >>"$root/logs/agent.log" 2>&1 &
  agent=$!
}

csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"isolated dae e2e"}' "$url/tokens" |
  jq -er .token >"$root/etc/agent.token"
sed -i '/^\[policy\]/a allow_conntrack_details = false\nallow_domain_tracking = false\nallow_ebpf_tc = false\nallow_ebpf_cgroup = false' "$root/etc/agent.toml"
test "$(curl -sS --max-time 5 --noproxy '*' -o /dev/null -w '%{http_code}' "$view/overview")" = 401
if [[ -n "${PILOTD_TEST_DAE_OLD_AGENT:-}" ]]; then
  start_agent "$PILOTD_TEST_DAE_OLD_AGENT"
  wait_for "$view/overview" '.error == "unsupported"'
  stop_agent
  wait_for "$view/overview" '.error == "offline"'
fi
start_agent
wait_for "$view/overview" '.error == "disabled"'
test ! -s "$root/requests"
stop_agent
wait_for "$view/overview" '.error == "offline"'

cat >>"$root/etc/agent.toml" <<CONF

[collector]
systemd_units = []

[collector.modules.dae]
interval_ms = 10000

[dae]
enabled = true
address = "127.0.0.1:$dae_port"
token_file = "$root/etc/dae.token"
allow_details = false
CONF
sed 's/^address = "127\.0\.0\.1:/address = "192.0.2.20:/' "$root/etc/agent.toml" >"$root/etc/nonloopback.toml"
if "$root/bin/pilotd-agent" --check-config --syntax-only --config "$root/etc/nonloopback.toml" >"$root/invalid-config.log" 2>&1; then
  echo "dae accepted a non-loopback API address" >&2
  exit 1
fi
overview_valid='.view == "overview" and .collected_at_ms > 0 and (.errors | length) == 0
  and .overview.version == "v2.1.3" and .overview.runtime.state == "running"
  and .overview.runtime.observed_by == "userspace" and .overview.runtime.tcp == 1
  and any(.overview.outbounds[]; .name == "Test auto outbound" and .upload_bytes > 0)
  and any(.overview.groups[]; .tcp_member_id == "n_edcba9876543" and .udp_member_id == "n_abcdef123456")
  and any(.overview.nodes[]; .id == "n_edcba9876543" and any(.health[];
    .transport == "tcp" and .purpose == "data" and .ip_version == "4" and .latency_ms == 37.5))
  and any(.overview.nodes[]; .id == "n_abcdef123456" and any(.health[];
    .transport == "udp" and .purpose == "dns" and .ip_version == "6"
    and .state == "unavailable" and .latency_ms == null))'
start_agent
wait_for "$view/overview" "$overview_valid"
assert_safe_response
for section in connections dns diagnostics; do
  wait_for "$view/$section" '.error == "denied"'
done
if grep -Eq ' (connections|dns/|datapath|rules)' "$root/requests"; then
  echo "The dae service received a request for locally disabled details" >&2
  exit 1
fi
stop_agent
wait_for "$view/overview" '.error == "offline"'
sed -i 's/^allow_details = false/allow_details = true/' "$root/etc/agent.toml"
start_agent
wait_for "$view/overview" "$overview_valid"
test "$(api --no-fail -X POST -o /dev/null -w '%{http_code}' "$view/connections")" = 405
test "$(api --no-fail -o "$root/last-response" -w '%{http_code}' "$view/config")" = 400
jq -e '.error == "invalid_view" and .view == null' "$root/last-response" >/dev/null

connection_valid='.view == "connections" and .truncated
  and .connections.visibility == "partial" and .connections.total_tcp == 3
  and any(.connections.rows[]; .source_ip == "192.0.2.10"
    and .domain == "probe-private-dae.test" and .group_id == "g_123456abcdef"
    and .node_id == "n_edcba9876543" and .download_bytes == 257)
  and any(.connections.rows[]; .transport == "udp" and .source_ip == "2001:db8::10"
    and .node_id == null and .download_bytes == null)'
dns_valid='.view == "dns" and .dns.total_entries == 2 and .dns.capacity == 512
  and any(.dns.entries[]; (.answers | index("198.51.100.20")) != null)
  and any(.dns.records[]; .status == "NOERROR" and .elapsed_ms == 7 and .upstream == "fixture-dns")
  and any(.dns.rules[]; .direction == "request")'
diagnostics_valid='.view == "diagnostics" and .diagnostics.datapath.occupancy == 12
  and .diagnostics.datapath.capacity == 4096
  and any(.diagnostics.datapath.attachments[]; .interface == "eth-fixture")
  and .diagnostics.fallback == "direct"
  and any(.diagnostics.rules[]; .action == "Test auto outbound")'
wait_for "$view/connections" "$connection_valid"
assert_safe_response
api --no-fail -D "$root/headers" -o /dev/null "$view/connections"
grep -Eiq '^cache-control: no-store[[:space:]]*$' "$root/headers"
wait_for "$view/dns" "$dns_valid"
assert_safe_response
wait_for "$view/diagnostics" "$diagnostics_valid"
assert_safe_response

range="start_ms=$(date -d '2 minutes ago' +%s000)&end_ms=$(date -d '5 minutes' +%s000)"
encode_labels() {
  jq -rn --arg labels "$1" '$labels | @uri'
}
tcp_labels="$(encode_labels '{"ip_version":"4","node_id":"n_edcba9876543","protocol":"tcp","purpose":"data"}')"
udp_labels="$(encode_labels '{"ip_version":"6","node_id":"n_abcdef123456","protocol":"udp","purpose":"dns"}')"
outbound_labels="$(encode_labels '{"kind":"group","outbound":"Test auto outbound"}')"
history="$node/history?$range"
tcp_history="$history&metric_ids=dae.node.latency_ms&labels_json=$tcp_labels"
udp_history="$history&metric_ids=dae.node.availability&labels_json=$udp_labels"
outbound_history="$history&metric_ids=dae.outbound.upload_bytes_rate,dae.outbound.download_bytes_rate&labels_json=$outbound_labels"
selections="$view/selections?$range"
# Wait for committed results before altering the daemon's observable state.
wait_for "$tcp_history" 'any(.series[].points[]; .weighted_mean == 37.5)' 45
wait_for "$udp_history" 'any(.series[].points[]; .ratio_den > 0 and .ratio_num == 0)'
wait_for "$outbound_history" 'any(.series[]; .metric_id == "dae.outbound.upload_bytes_rate" and
  any(.points[]; .effective_rate_per_sec > 0 and .effective_rate_per_sec < 1200))'
wait_for "$node/monitors/dae/catalog?$range" '(.series | map(.metric_id) | unique) ==
  ["dae.node.availability", "dae.node.latency_ms", "dae.outbound.download_bytes_rate", "dae.outbound.upload_bytes_rate"]'
wait_for "$selections" '(.events | length) == 0'
set_mode switch
switch_event='(.events | length) == 1 and any(.events[]; .protocol == "tcp"
  and .group_id == "g_123456abcdef" and .group_name == "Test auto outbound"
  and .from_node_id == "n_edcba9876543" and .to_node_id == "n_abcdef123456")'
wait_for "$selections" "$switch_event"
# The active TCP connection still belongs to its original dialer.
wait_for "$view/connections" "$connection_valid"
set_mode rollback
wait_for "$tcp_history" 'any(.series[].points[]; .max_val == 71)'
wait_for "$selections" "$switch_event"
set_mode restart
wait_for "$tcp_history" 'any(.series[].points[]; .max_val == 79)'
wait_for "$selections" "$switch_event"
wait_for "$outbound_history" 'all(.series[].points[]; .delta_sum < 200000)'
set_mode empty
wait_for "$view/overview" '.view == "overview" and .errors == [] and
  .overview.nodes == [] and .overview.groups == [] and .overview.outbounds == []'

set_mode slow_outbounds
wait_for "$view/overview" 'any(.errors[]; .code == "timeout")
  and .overview.outbounds == [] and (.overview.groups | length) > 0 and (.overview.nodes | length) > 0'
set_mode partial
wait_for "$view/overview" 'any(.errors[]; .code == "unsupported")
  and .overview.nodes == [] and (.overview.groups | length) > 0'
wait_for "$view/dns" 'any(.errors[]; .code == "unsupported") and (.dns.entries | length) > 0'
wait_for "$view/diagnostics" 'any(.errors[]; .code == "unsupported") and .diagnostics.datapath.occupancy == 12'
diagnostics_ready_at=$((SECONDS + 16))
for spec in denied:denied missing:unsupported future:unsupported unavailable:unavailable \
            redirect:invalid_response invalid:invalid_response oversize:too_large slow:timeout; do
  set_mode "${spec%:*}"
  wait_for "$view/overview" ".error == \"${spec#*:}\""
  assert_safe_response
done
set_mode initial
wait_for "$view/overview" "$overview_valid"
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" && -n "${PILOTD_CHROMIUM:-}" ]]; then
  # Browser diagnostics use a read-on-open policy and have a 15 s floor.
  if (( SECONDS < diagnostics_ready_at )); then
    sleep "$((diagnostics_ready_at - SECONDS))"
  fi
  node tests/e2e/dae-browser.cjs "$origin"
fi

stop_agent
wait_for "$view/overview" '.error == "offline"'
wait_for "$selections" "$switch_event"
if grep -Eq '^(missing_auth|unexpected_)' "$root/requests"; then
  echo "The dae service received an unauthorized or unexpected request" >&2
  exit 1
fi
if contains_private "$root/data" "$root/run" "$root/logs" ||
  grep -aFrq -e 'probe-private-dae.test' -e '192.0.2.10:4242' "$root"/{data,run,logs}; then
  echo "dae credentials or connection details leaked into persistent data" >&2
  exit 1
fi
echo "dae read-only snapshots, permissions, history, faults and recovery E2E PASS"
