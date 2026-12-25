#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"

CHROME_BIN="${CHROME_BIN:-$(command -v chromium || command -v google-chrome || ls -1 /nix/store/*-chromium-*/bin/chromium 2>/dev/null | head -n 1 || true)}"
if [[ -z "$CHROME_BIN" || ! -x "$CHROME_BIN" ]]; then
  echo "error: chromium binary not found; set CHROME_BIN" >&2
  exit 1
fi

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue9.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
SECRETS_JSON="$ISO_DIR/secrets.json"
HUB_LOG="$ISO_DIR/hub.log"
PORT=18943

cleanup() {
  if [[ -n "${HUB_PID:-}" ]] && kill -0 "$HUB_PID" 2>/dev/null; then
    kill -TERM "$HUB_PID" 2>/dev/null || true
    wait "$HUB_PID" 2>/dev/null || true
  fi
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

if [[ ! -x "$HUB_BIN" ]]; then
  cargo build --locked --bin pilotd-hub
fi

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/server.key" -out "$RT_DIR/etc/certs/server.pem" \
  -days 2 -subj "/CN=127.0.0.1" \
  -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" >/dev/null 2>&1
chmod 0600 "$RT_DIR/etc/certs/server.key"

SPKI="$(openssl x509 -in "$RT_DIR/etc/certs/server.pem" -pubkey -noout \
  | openssl pkey -pubin -outform der \
  | openssl dgst -sha256 -binary \
  | openssl base64 -A)"

cat >"$RT_DIR/etc/hub.toml" <<EOF
[server]
listen = "127.0.0.1:$PORT"
uds_path = "$RT_DIR/run/hub.sock"
uds_mode = "0660"
tls_cert = "$RT_DIR/etc/certs/server.pem"
tls_key = "$RT_DIR/etc/certs/server.key"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "$RT_DIR/data/hub"
db_path = "$RT_DIR/data/hub/pilotd.db"
sqlite_synchronous = "NORMAL"

[auth]
session_ttl_secs = 3600
login_rate_limit_per_min = 10
trusted_origins = []

[runtime]
status_file = "$RT_DIR/run/hub-status.json"
pid_file = "$RT_DIR/run/hub.pid"
EOF

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" >"$HUB_LOG" 2>&1 &
HUB_PID=$!

for _ in $(seq 1 100); do
  if [[ -f "$RT_DIR/run/hub-status.json" ]] && [[ -S "$RT_DIR/run/hub.sock" ]]; then
    break
  fi
  sleep 0.05
done
test -S "$RT_DIR/run/hub.sock"

echo "[1/3] Real Chromium HTTPS/HttpOnly/CSRF/WSS/logout verification"
node "$REPO_ROOT/tests/e2e/phase1_issue9_browser.mjs" \
  "$CHROME_BIN" "https://127.0.0.1:$PORT" "$SPKI" "$ISO_DIR/chrome-profile" "$SECRETS_JSON"

echo "[2/3] UDS 0660/0750 permission boundary check"
chmod 0755 "$ISO_DIR" "$RT_DIR"
test "$(stat -c '%a' "$RT_DIR/run/hub.sock")" = "660"
test "$(stat -c '%a' "$RT_DIR/run")" = "750"
NOBODY_ERR="$(sudo -n -u nobody python3 -c "
import socket, sys
try:
    s = socket.socket(socket.AF_UNIX)
    s.connect('$RT_DIR/run/hub.sock')
    s.close()
    print('ALLOWED')
except PermissionError:
    print('PERMISSION_DENIED')
" 2>&1)"
test "$NOBODY_ERR" = "PERMISSION_DENIED"
python3 -c "import socket; s=socket.socket(socket.AF_UNIX); s.connect('$RT_DIR/run/hub.sock'); s.close()"

echo "[3/3] Sanitized log audit"
CSRF_VAL="$(jq -r '.csrf' "$SECRETS_JSON")"
TOK_VAL="$(jq -r '.token' "$SECRETS_JSON")"
if grep -qF "$CSRF_VAL" "$HUB_LOG"; then
  echo "error: csrf_token leaked into hub log" >&2
  exit 1
fi
if grep -qF "$TOK_VAL" "$HUB_LOG"; then
  echo "error: issued node token leaked into hub log" >&2
  exit 1
fi
if grep -qE 'plt_|pilotd_session=|BEGIN (EC |RSA )?PRIVATE KEY|"password"' "$HUB_LOG"; then
  echo "error: sensitive credential pattern found in hub log" >&2
  exit 1
fi

echo "phase1_issue9 E2E PASS"
