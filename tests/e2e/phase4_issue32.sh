#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../../scripts/lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

CHROME_BIN="${CHROME_BIN:-$(command -v chromium || command -v google-chrome || ls -1 /nix/store/*-chromium-*/bin/chromium 2>/dev/null | head -n 1 || true)}"
if [[ -z "$CHROME_BIN" || ! -x "$CHROME_BIN" ]]; then
  echo "error: chromium binary not found; set CHROME_BIN" >&2
  exit 1
fi

ISO_DIR="$(mktemp -d "$TMPDIR/e2e-issue32.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19064
HUB_PID=""
AGENT_A_PID=""
AGENT_B_PID=""

stop_proc() {
  local pid="${1:-}"
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 40); do
      kill -0 "$pid" 2>/dev/null || return 0
      sleep 0.05
    done
    kill -KILL "$pid" 2>/dev/null || true
  fi
}

cleanup() {
  if [[ "${E2E_OK:-0}" != "1" ]]; then
    echo "=== hub.log ==="; tail -n 30 "$ISO_DIR/hub.log" 2>/dev/null || true
    echo "=== agent-a.log ==="; tail -n 20 "$ISO_DIR/agent-a.log" 2>/dev/null || true
    echo "=== agent-b.log ==="; tail -n 20 "$ISO_DIR/agent-b.log" 2>/dev/null || true
  fi
  stop_proc "$AGENT_A_PID"
  stop_proc "$AGENT_B_PID"
  stop_proc "$HUB_PID"
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

export PILOTD_WEB_DIST="$PILOTD_BUILD_DIR/web"
"$REPO_ROOT/scripts/build-web.sh"
cd "$REPO_ROOT"
cargo build --locked --bins
HUB_BIN="$CARGO_TARGET_DIR/debug/pilotd-hub"
AGENT_BIN="$CARGO_TARGET_DIR/debug/pilotd-agent"

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent-a" "$RT_DIR/data/agent-b" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent-a" "$RT_DIR/data/agent-b" "$RT_DIR/run"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -keyout "$RT_DIR/etc/certs/server.key" \
  -out "$RT_DIR/etc/certs/server.crt" \
  -days 2 \
  -subj "/CN=127.0.0.1" \
  -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" >/dev/null 2>&1
chmod 0600 "$RT_DIR/etc/certs/server.key"

SPKI="$(openssl x509 -in "$RT_DIR/etc/certs/server.crt" -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64)"

cat > "$RT_DIR/etc/hub.toml" <<EOF
[server]
listen = "127.0.0.1:${PORT}"
uds_path = "${RT_DIR}/run/hub.sock"
uds_mode = "0660"
tls_cert = "${RT_DIR}/etc/certs/server.crt"
tls_key = "${RT_DIR}/etc/certs/server.key"
http2_keepalive_secs = 20
http2_keepalive_timeout_secs = 45

[storage]
data_dir = "${RT_DIR}/data/hub"
db_path = "${RT_DIR}/data/hub/pilotd.db"
sqlite_synchronous = "NORMAL"

[auth]
session_ttl_secs = 3600
login_rate_limit_per_min = 30
trusted_origins = ["https://127.0.0.1:${PORT}"]

[runtime]
status_file = "${RT_DIR}/run/hub-status.json"
pid_file = "${RT_DIR}/run/hub.pid"
EOF

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" > "$ISO_DIR/hub.log" 2>&1 &
HUB_PID=$!

for _ in $(seq 1 80); do
  if curl -sk --max-time 2 "https://127.0.0.1:${PORT}/healthz" | grep -q '"status":"ok"'; then
    break
  fi
  sleep 0.1
done

COOKIE_JAR="$ISO_DIR/cookies.txt"
LOGIN_RESP="$(curl -sk -c "$COOKIE_JAR" -H 'Content-Type: application/json' \
  -d '{"password":"1"}' "https://127.0.0.1:${PORT}/api/v1/auth/login")"
CSRF="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["csrf_token"])' "$LOGIN_RESP")"

TOKEN_A="$(curl -sk -b "$COOKIE_JAR" -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"router-a","label":"e2e-32-a"}' "https://127.0.0.1:${PORT}/api/v1/tokens" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')"
TOKEN_B="$(curl -sk -b "$COOKIE_JAR" -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"router-b","label":"e2e-32-b"}' "https://127.0.0.1:${PORT}/api/v1/tokens" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')"

printf '%s' "$TOKEN_A" > "$RT_DIR/etc/token-a"
printf '%s' "$TOKEN_B" > "$RT_DIR/etc/token-b"
chmod 0600 "$RT_DIR/etc/token-a" "$RT_DIR/etc/token-b"

# Stop Hub briefly to seed isolated SQLite domain_hourly rows safely.
stop_proc "$HUB_PID"
HUB_PID=""

python3 - "$RT_DIR/data/hub/pilotd.db" <<'PY'
import sqlite3, sys, time
db_path = sys.argv[1]
now_ms = int(time.time() * 1000)
bucket = (now_ms // 3_600_000) * 3_600_000
conn = sqlite3.connect(db_path)
rows = [
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "alpha.example", "dns_answer", "partial", 600, 3, 30000, 0, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "alpha.example", "tls_sni", "partial", 400, 2, 20000, 0, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "other", "merged", "partial", 200, 1, 10000, 4, 1),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "encrypted_dns", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "ech", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "quic", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "proxy_reuse", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "shared_ip", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "unknown", "expired", "partial", 100, 1, 5000, 2, 0),
    ("router-a", bucket, "eth0", "wan_egress", "download", "ebpf_tc_domain", "beta.example", "tls_sni", "full", 500, 2, 20000, 0, 0),
    ("router-b", bucket, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", "gamma.nodeb.test", "dns_answer", "full", 800, 4, 40000, 0, 0),
]
conn.executemany(
    """INSERT INTO domain_hourly
       (node_id, bucket_start_ms, scope, observation_point, direction, source,
        domain, evidence, metering_coverage, bytes_delta, sample_count,
        covered_duration_ms, quality_flags, is_estimated)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
    rows,
)
conn.execute(
    "INSERT INTO domain_hourly_meta (node_id, bucket_start_ms, merged_rows, merged_bytes) VALUES (?, ?, ?, ?)",
    ("router-a", bucket, 1, 200),
)
conn.commit()
conn.close()
PY

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" > "$ISO_DIR/hub.log" 2>&1 &
HUB_PID=$!

for _ in $(seq 1 80); do
  if curl -sk --max-time 2 "https://127.0.0.1:${PORT}/healthz" | grep -q '"status":"ok"'; then
    break
  fi
  sleep 0.1
done

# Re-login after Hub restart (in-memory session store cleared on restart).
curl -sk -c "$COOKIE_JAR" -H 'Content-Type: application/json' \
  -d '{"password":"1"}' "https://127.0.0.1:${PORT}/api/v1/auth/login" > /dev/null

cat > "$RT_DIR/etc/agent-a.toml" <<EOF
[node]
node_id = "router-a"
state_dir = "${RT_DIR}/data/agent-a"

[hub]
transport = "uds"
uds_path = "${RT_DIR}/run/hub.sock"
token_file = "${RT_DIR}/etc/token-a"

[policy]
allow_ebpf_tc = false
allow_ebpf_cgroup = false
allow_conntrack_details = false
allow_domain_tracking = false
probe_targets = []

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 2000

[collector]
default_interval_ms = 2000

[runtime]
status_file = "${RT_DIR}/run/agent-a-status.json"
pid_file = "${RT_DIR}/run/agent-a.pid"
EOF

cat > "$RT_DIR/etc/agent-b.toml" <<EOF
[node]
node_id = "router-b"
state_dir = "${RT_DIR}/data/agent-b"

[hub]
transport = "uds"
uds_path = "${RT_DIR}/run/hub.sock"
token_file = "${RT_DIR}/etc/token-b"

[policy]
allow_ebpf_tc = false
allow_ebpf_cgroup = false
allow_conntrack_details = false
allow_domain_tracking = false
probe_targets = []

[limits]
min_interval_ms = 1000
max_boost_ttl_secs = 60
max_flow_entries = 2000

[collector]
default_interval_ms = 2000

[runtime]
status_file = "${RT_DIR}/run/agent-b-status.json"
pid_file = "${RT_DIR}/run/agent-b.pid"
EOF

"$AGENT_BIN" --config "$RT_DIR/etc/agent-a.toml" > "$ISO_DIR/agent-a.log" 2>&1 &
AGENT_A_PID=$!
"$AGENT_BIN" --config "$RT_DIR/etc/agent-b.toml" > "$ISO_DIR/agent-b.log" 2>&1 &
AGENT_B_PID=$!

ONLINE_OK=0
for _ in $(seq 1 60); do
  CNT="$(curl -sk -b "$COOKIE_JAR" "https://127.0.0.1:${PORT}/api/v1/overview" | python3 -c 'import json,sys; print(len([n for n in json.load(sys.stdin)["nodes"] if n["online"]]))' 2>/dev/null || echo 0)"
  if [[ "$CNT" == "2" ]]; then
    ONLINE_OK=1
    break
  fi
  sleep 0.2
done
[[ "$ONLINE_OK" == "1" ]] || { echo "expected 2 online agents, got $CNT" >&2; exit 1; }

# REST contract checks (unauth 401, zero-denom no fabricated 0, exact sums)
UNAUTH_CODE="$(curl -sk -o /dev/null -w '%{http_code}' "https://127.0.0.1:${PORT}/api/v1/nodes/router-a/domains")"
[[ "$UNAUTH_CODE" == "401" ]] || { echo "expected 401, got $UNAUTH_CODE" >&2; exit 1; }

HIST_JSON="$(curl -skfS -b "$COOKIE_JAR" "https://127.0.0.1:${PORT}/api/v1/nodes/router-a/domains/history")"
python3 - "$HIST_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["estimated"] is True, d
assert d["merged_rows"] == 1 and d["merged_bytes"] == 200, d
lan = [c for c in d["coverage_by_obs"] if c["observation_point"] == "lan_ingress"][0]
assert lan["observed_bytes"] == 1800 and lan["attributed_bytes"] == 1200 and lan["other_bytes"] == 200 and lan["unknown_bytes"] == 600, lan
assert abs(lan["attribution_coverage_ratio"] - (1200/1800)) < 1e-9, lan
assert lan["metering_coverage"] == "partial", lan
wan = [c for c in d["coverage_by_obs"] if c["observation_point"] == "wan_egress"][0]
assert wan["observed_bytes"] == 500 and wan["metering_coverage"] == "full", wan
print("REST history contract PASS")
PY

EMPTY_JSON="$(curl -skfS -b "$COOKIE_JAR" "https://127.0.0.1:${PORT}/api/v1/nodes/router-a/domains/history?direction=egress")"
python3 - "$EMPTY_JSON" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["domains"] == [] and d["coverage_by_obs"] == [], d
print("REST zero-denom direction filter PASS")
PY

node "$REPO_ROOT/tests/e2e/phase4_issue32_browser.mjs" \
  "$CHROME_BIN" \
  "https://127.0.0.1:${PORT}" \
  "$SPKI" \
  "$ISO_DIR/chrome-profile" \
  "router-a" \
  "router-b"

E2E_OK=1
echo "phase4_issue32 PASS"
