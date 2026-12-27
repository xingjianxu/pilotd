#!/usr/bin/env bash
# Exercise a real TLS terminator, including certificate validation and gRPC streaming.
set -euo pipefail
if [[ "${PILOTD_TEST_PROXY:-}" != 1 ]]; then
  echo "SKIP HTTPS proxy E2E (set PILOTD_TEST_PROXY=1 with Caddy, Python 3 and curl)"
  exit 0
fi
source "$(dirname "$0")/../../scripts/lib/env.sh"
cd "$PILOTD_REPO_ROOT"
bin="${PILOTD_TEST_BIN_DIR:-$CARGO_TARGET_DIR/debug}"
umask 077
root="$(mktemp -d "$TMPDIR/proxy.XXXXXXXX")"
agent=""
proxy=""
cleanup() {
  for pid in "$agent" "$proxy"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  done
  ./scripts/dev-ctl.sh --runtime-dir "$root" stop hub >/dev/null || true
  rm -rf "$root"
}
trap cleanup EXIT
trap 'echo "HTTPS proxy E2E failed on line $LINENO" >&2' ERR
mkdir -p "$root/etc"
touch "$root/etc/agent-vms.ssh-config"
free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'
}
hub="127.0.0.1:$(free_port)"
./scripts/deploy-dev.sh --runtime-dir "$root" --prebuilt-bin-dir "$bin" --hub-listen "$hub"
test ! -e "$root/etc/certs"
sed -i '/^\[auth\]/a public_https = true' "$root/etc/hub.toml"
./scripts/dev-ctl.sh --runtime-dir "$root" restart hub
port="$(free_port)"
url="https://127.0.0.1:$port"
cat >"$root/Caddyfile" <<CONFIG
{
  admin off
  auto_https disable_redirects
  skip_install_trust
}
$url {
  bind 127.0.0.1
  tls internal
  reverse_proxy /pilotd.v1.PilotdService/* h2c://$hub
  reverse_proxy $hub
}
CONFIG
XDG_DATA_HOME="$root" XDG_CONFIG_HOME="$root" caddy run --config "$root/Caddyfile" >"$root/caddy.log" 2>&1 &
proxy=$!
ca="$root/caddy/pki/authorities/local/root.crt"
api() {
  curl -fsS --max-time 10 --noproxy '*' --cacert "$ca" -b "$root/cookies" -H 'Content-Type: application/json' "$@"
}
for _ in {1..100}; do
  if api "$url/healthz" >/dev/null 2>&1; then break; fi
  kill -0 "$proxy"
  sleep .1
done
csrf="$(api -c "$root/cookies" -d '{"password":"1"}' "$url/api/v1/auth/login" | jq -er .csrf_token)"
api -H "X-CSRF-Token: $csrf" -d '{"node_id":"dev-local","label":"proxy"}' "$url/api/v1/tokens" |
  jq -er .token >"$root/etc/agent.token"
python3 - "$port" "$ca" "$root/cookies" <<'PY'
import base64, http.cookiejar, os, socket, ssl, sys
port, ca, path = sys.argv[1:]
jar = http.cookiejar.MozillaCookieJar(path)
jar.load()
session = next(c for c in jar if c.name == 'pilotd_session')
assert session.secure
host = '127.0.0.1'
ctx = ssl.create_default_context(cafile=ca)
for scheme, status in [('http', 403), ('https', 101)]:
    with socket.create_connection((host, int(port)), timeout=5) as tcp, ctx.wrap_socket(tcp, server_hostname=host) as ws:
        key = base64.b64encode(os.urandom(16)).decode()
        ws.sendall((f'GET /api/v1/ws HTTP/1.1\r\nHost: {host}:{port}\r\n'
                    f'Origin: {scheme}://{host}:{port}\r\nCookie: {session.name}={session.value}\r\n'
                    'Upgrade: websocket\r\nConnection: Upgrade\r\n'
                    f'Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n').encode())
        assert int(ws.makefile('rb').readline().split()[1]) == status
PY
sed -i "/^transport = /c transport = \"tls\"\nurl = \"$url\"\nca_cert = \"$ca\"" "$root/etc/agent.toml"
# An untrusted proxy or mismatched server name must fail before any telemetry is accepted.
for invalid in trust name; do
  if [[ "$invalid" == trust ]]; then
    sed '/^ca_cert = /d' "$root/etc/agent.toml" >"$root/etc/invalid.toml"
  else
    sed '/^ca_cert = /a server_name = "wrong.invalid"' "$root/etc/agent.toml" >"$root/etc/invalid.toml"
  fi
  "$root/bin/pilotd-agent" --config "$root/etc/invalid.toml" >"$root/logs/agent.log" 2>&1 &
  agent=$!
  for _ in {1..60}; do
    if jq -e --argjson pid "$agent" '.pid == $pid and .last_error != null' "$root/run/agent-status.json" >/dev/null 2>&1; then break; fi
    kill -0 "$agent"
    sleep .2
  done
  jq -e --argjson pid "$agent" '.pid == $pid and .last_error != null and (.connected | not) and .acked_seq == 0' "$root/run/agent-status.json" >/dev/null
  kill "$agent"
  wait "$agent" || true
  agent=""
done
"$root/bin/pilotd-agent" --config "$root/etc/agent.toml" >"$root/logs/agent.log" 2>&1 &
agent=$!
for _ in {1..120}; do
  if jq -e '.connected and .acked_seq > 0' "$root/run/agent-status.json" >/dev/null 2>&1; then
    echo "HTTPS, WSS and gRPC proxy E2E PASS"
    exit 0
  fi
  kill -0 "$agent"
  sleep .2
done
echo "No acknowledged Agent data through the proxy" >&2
exit 1
