#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/env.sh
source "$REPO_ROOT/scripts/lib/env.sh"
pilotd_require_protoc

OUT_JSON="${1:-$PILOTD_TMP_DIR/reports/phase4-issue-33-results.json}"
mkdir -p "$(dirname "$OUT_JSON")"

CHROME_BIN="${CHROME_BIN:-$(command -v chromium || command -v google-chrome || ls -1 /nix/store/*-chromium-*/bin/chromium 2>/dev/null | head -n 1 || true)}"
if [[ -z "$CHROME_BIN" || ! -x "$CHROME_BIN" ]]; then
  echo "error: chromium binary not found" >&2
  exit 1
fi

HUB_BIN="/data/pilotd/dev/runtime/bin/pilotd-hub"
AGENT_BIN="/data/pilotd/dev/runtime/bin/pilotd-agent"
if [[ ! -x "$HUB_BIN" || ! -x "$AGENT_BIN" ]]; then
  echo "error: release binaries missing under /data/pilotd/dev/runtime/bin/" >&2
  exit 1
fi

cd "$REPO_ROOT"
EVAL_JSON="$(cargo run --locked --release -p pilotd-agent --example phase4_domain_eval)"

ISO_DIR="$(mktemp -d "$TMPDIR/p4-i33.XXXXXX")"
RT_DIR="$ISO_DIR/runtime"
PORT=19073
HUB_PID=""
AGENT_PID=""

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
  stop_proc "$AGENT_PID"
  stop_proc "$HUB_PID"
  rm -rf "$ISO_DIR"
}
trap cleanup EXIT

mkdir -p "$RT_DIR/etc/certs" "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run" "$ISO_DIR/chrome-profile"
chmod 0750 "$RT_DIR/data/hub" "$RT_DIR/data/agent" "$RT_DIR/run"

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
  curl -sk --max-time 2 "https://127.0.0.1:${PORT}/healthz" | grep -q '"status":"ok"' && break
  sleep 0.1
done

COOKIE_JAR="$ISO_DIR/cookies.txt"
LOGIN_RESP="$(curl -sk -c "$COOKIE_JAR" -H 'Content-Type: application/json' -d '{"password":"1"}' "https://127.0.0.1:${PORT}/api/v1/auth/login")"
CSRF="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["csrf_token"])' "$LOGIN_RESP")"
TOKEN="$(curl -sk -b "$COOKIE_JAR" -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" \
  -d '{"node_id":"router-eval","label":"p4-i33"}' "https://127.0.0.1:${PORT}/api/v1/tokens" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')"
printf '%s' "$TOKEN" > "$RT_DIR/etc/agent.token"
chmod 0600 "$RT_DIR/etc/agent.token"

stop_proc "$HUB_PID"
HUB_PID=""

SEED_JSON="$(python3 - "$RT_DIR/data/hub/pilotd.db" <<'PY'
import json, sqlite3, sys, time
db_path = sys.argv[1]
now_ms = int(time.time() * 1000)
cur_hour = (now_ms // 3_600_000) * 3_600_000
conn = sqlite3.connect(db_path)

# Seed 720 hourly buckets (30 days) + 24 expired buckets (day 31)
domains = [
    ("alpha.example", "dns_answer", "full", 1000, 0),
    ("beta.example", "tls_sni", "partial", 600, 0),
    ("other", "merged", "partial", 250, 1),
    ("unknown", "encrypted_dns", "partial", 150, 0),
    ("unknown", "ech", "partial", 100, 0),
    ("unknown", "quic", "partial", 80, 0),
    ("unknown", "proxy_reuse", "partial", 70, 0),
    ("unknown", "shared_ip", "partial", 50, 0),
    ("unknown", "expired", "partial", 50, 0),
]

rows = []
meta_rows = []
in_window_observed = 0
in_window_attributed = 0
in_window_other = 0
in_window_unknown = 0
in_window_merged_rows = 0
in_window_merged_bytes = 0

for h in range(744):
    bms = cur_hour - h * 3_600_000
    in_30d = h < 720
    for dom, ev, cov, b, est in domains:
        qf = (4 if est else 0) | (2 if dom == "unknown" or cov != "full" else 0)
        rows.append(("router-eval", bms, "br-lan", "lan_ingress", "upload", "ebpf_tc_domain", dom, ev, cov, b, 2, 3_600_000, qf, est))
        if in_30d:
            in_window_observed += b
            if dom == "unknown":
                in_window_unknown += b
            else:
                in_window_attributed += b
                if dom == "other":
                    in_window_other += b
    if h % 30 == 0:
        meta_rows.append(("router-eval", bms, 3, 250))
        if in_30d:
            in_window_merged_rows += 3
            in_window_merged_bytes += 250

conn.executemany(
    """INSERT INTO domain_hourly
       (node_id, bucket_start_ms, scope, observation_point, direction, source,
        domain, evidence, metering_coverage, bytes_delta, sample_count,
        covered_duration_ms, quality_flags, is_estimated)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
    rows,
)
conn.executemany(
    "INSERT INTO domain_hourly_meta (node_id, bucket_start_ms, merged_rows, merged_bytes) VALUES (?, ?, ?, ?)",
    meta_rows,
)
conn.commit()
db_bytes = __import__("os").path.getsize(db_path)
conn.close()

print(json.dumps({
    "seeded_hours_in_30d": 720,
    "seeded_hours_expired": 24,
    "seeded_rows": len(rows),
    "seeded_meta_rows": len(meta_rows),
    "db_bytes_after_seed": db_bytes,
    "expected_observed_bytes": in_window_observed,
    "expected_attributed_bytes": in_window_attributed,
    "expected_other_bytes": in_window_other,
    "expected_unknown_bytes": in_window_unknown,
    "expected_merged_rows": in_window_merged_rows,
    "expected_merged_bytes": in_window_merged_bytes,
    "expected_coverage_ratio": in_window_attributed / in_window_observed,
    "cur_hour_ms": cur_hour,
}))
PY
)"

"$HUB_BIN" --config "$RT_DIR/etc/hub.toml" > "$ISO_DIR/hub.log" 2>&1 &
HUB_PID=$!
for _ in $(seq 1 80); do
  curl -sk --max-time 2 "https://127.0.0.1:${PORT}/healthz" | grep -q '"status":"ok"' && break
  sleep 0.1
done

curl -sk -c "$COOKIE_JAR" -H 'Content-Type: application/json' -d '{"password":"1"}' "https://127.0.0.1:${PORT}/api/v1/auth/login" > /dev/null

cat > "$RT_DIR/etc/agent.toml" <<EOF
[node]
node_id = "router-eval"
state_dir = "${RT_DIR}/data/agent"

[hub]
transport = "uds"
uds_path = "${RT_DIR}/run/hub.sock"
token_file = "${RT_DIR}/etc/agent.token"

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
status_file = "${RT_DIR}/run/agent-status.json"
pid_file = "${RT_DIR}/run/agent.pid"
EOF

"$AGENT_BIN" --config "$RT_DIR/etc/agent.toml" > "$ISO_DIR/agent.log" 2>&1 &
AGENT_PID=$!
for _ in $(seq 1 60); do
  CNT="$(curl -sk -b "$COOKIE_JAR" "https://127.0.0.1:${PORT}/api/v1/overview" | python3 -c 'import json,sys; print(len([n for n in json.load(sys.stdin)["nodes"] if n["online"]]))' 2>/dev/null || echo 0)"
  [[ "$CNT" == "1" ]] && break
  sleep 0.2
done

# Measure live baseline agent process metrics
AGENT_PROC_JSON="$(python3 - "$AGENT_PID" "$RT_DIR/run/agent-status.json" <<'PY'
import json, os, sys, time
pid = int(sys.argv[1])
st_path = sys.argv[2]
rss_kib = 0
with open(f"/proc/{pid}/status") as f:
    for line in f:
        if line.startswith("VmRSS:"):
            rss_kib = int(line.split()[1])
with open(f"/proc/{pid}/cgroup") as f:
    cg = f.read().strip()
with open(st_path) as f:
    st = json.load(f)
mod = {m["module_id"]: m["state"] for m in st.get("modules", [])}
print(json.dumps({
    "vm_rss_kib": rss_kib,
    "cap_eff": st.get("cap_eff"),
    "listening_sockets": st.get("listening_sockets"),
    "cgroup": cg,
    "domain_attr_state": mod.get("domain_attr"),
    "ebpf_net_state": mod.get("ebpf_net"),
    "lan_clients_state": mod.get("lan_clients"),
}))
PY
)"

# Query 30-day REST endpoint 20x for latency & exact match against seeded SQLite ground truth
REPLAY_CHECK_JSON="$(python3 - "$PORT" "$COOKIE_JAR" "$SEED_JSON" <<'PY'
import json, ssl, statistics, sys, time, urllib.request, http.cookiejar
port = sys.argv[1]
seed = json.loads(sys.argv[3])
ctx = ssl._create_unverified_context()
cj = http.cookiejar.MozillaCookieJar(sys.argv[2])
cj.load(ignore_discard=True, ignore_expires=True)
opener = urllib.request.build_opener(urllib.request.HTTPSHandler(context=ctx), urllib.request.HTTPCookieProcessor(cj))

cur_hour = seed["cur_hour_ms"]
end_ms = cur_hour + 3_600_000
start_ms = end_ms - 30 * 24 * 3_600_000
url = f"https://127.0.0.1:{port}/api/v1/nodes/router-eval/domains/history?start_ms={start_ms}&end_ms={end_ms}&limit=200"

lats = []
data = None
for _ in range(20):
    t0 = time.perf_counter()
    with opener.open(url, timeout=10) as resp:
        data = json.loads(resp.read().decode())
    lats.append((time.perf_counter() - t0) * 1000.0)

lats.sort()
cov = data["coverage_by_obs"][0]
exact_match = (
    cov["observed_bytes"] == seed["expected_observed_bytes"]
    and cov["attributed_bytes"] == seed["expected_attributed_bytes"]
    and cov["other_bytes"] == seed["expected_other_bytes"]
    and cov["unknown_bytes"] == seed["expected_unknown_bytes"]
    and data["merged_rows"] == seed["expected_merged_rows"]
    and data["merged_bytes"] == seed["expected_merged_bytes"]
    and len(data["hourly"]) == 720
    and data["estimated"] is True
    and cov["metering_coverage"] == "partial"
)
if not exact_match:
    raise SystemExit(f"30d mismatch: cov={cov} merged={data['merged_rows']}/{data['merged_bytes']} hours={len(data['hourly'])} seed={seed}")

print(json.dumps({
    "rest_exact_match": exact_match,
    "returned_hours": len(data["hourly"]),
    "observed_bytes": cov["observed_bytes"],
    "attributed_bytes": cov["attributed_bytes"],
    "other_bytes": cov["other_bytes"],
    "unknown_bytes": cov["unknown_bytes"],
    "attribution_coverage_ratio": cov["attribution_coverage_ratio"],
    "metering_coverage": cov["metering_coverage"],
    "merged_rows": data["merged_rows"],
    "merged_bytes": data["merged_bytes"],
    "query_latency_ms_p50": lats[int(0.50 * (len(lats)-1))],
    "query_latency_ms_p95": lats[int(0.95 * (len(lats)-1))],
    "query_latency_ms_max": lats[-1],
}))
PY
)"

# Verify 30-day replay in headless Chromium CDP
BROWSER_JSON="$(node - "$CHROME_BIN" "https://127.0.0.1:${PORT}" "$SPKI" "$ISO_DIR/chrome-profile" <<'MJS'
import { spawn } from "node:child_process";
import fs from "node:fs";
const [chromeBin, baseUrl, spki, profileDir] = process.argv.slice(2);
fs.mkdirSync(profileDir, { recursive: true });
const proc = spawn(chromeBin, [
  "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
  "--window-size=1440,900", "--remote-debugging-port=19233",
  `--user-data-dir=${profileDir}`, `--ignore-certificate-errors-spki-list=${spki}`, "about:blank"
], { stdio: ["ignore", "ignore", "pipe"] });
const errors = [];
let cdp;
for (let i = 0; i < 60; i++) {
  try {
    const res = await fetch("http://127.0.0.1:19233/json/list");
    if (res.ok) {
      const targets = await res.json();
      const page = targets.find((t) => t.type === "page") ?? targets[0];
      if (page?.webSocketDebuggerUrl) {
        const ws = new WebSocket(page.webSocketDebuggerUrl);
        await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
        let id = 1;
        const pend = new Map();
        ws.onmessage = (ev) => {
          const m = JSON.parse(String(ev.data));
          if (m.method === "Runtime.consoleAPICalled" && m.params?.type === "error") errors.push(m.params.args.map((a) => a.value ?? a.description).join(" "));
          if (m.id && pend.has(m.id)) { const { res, rej } = pend.get(m.id); pend.delete(m.id); m.error ? rej(new Error(m.error.message)) : res(m.result); }
        };
        cdp = { ws, send: (method, params = {}) => new Promise((res, rej) => { const cur = id++; pend.set(cur, { res, rej }); ws.send(JSON.stringify({ id: cur, method, params })); }) };
        await cdp.send("Runtime.enable");
        await cdp.send("Page.enable");
        break;
      }
    }
  } catch {}
  await new Promise((r) => setTimeout(r, 150));
}
const evalJs = async (expression) => {
  const r = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
  return r.result?.value;
};
const waitFor = async (expr) => {
  const end = Date.now() + 15000;
  while (Date.now() < end) { const v = await evalJs(expr); if (v) return v; await new Promise((r) => setTimeout(r, 150)); }
  throw new Error("timeout waiting for: " + expr);
};
try {
  await cdp.send("Page.navigate", { url: `${baseUrl}/` });
  await waitFor(`Boolean(document.querySelector('input[type="password"]'))`);
  await evalJs(`(() => { const i = document.querySelector('input[type="password"]'); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(i, "1"); i.dispatchEvent(new Event("input", { bubbles: true })); document.querySelector('button[type="submit"]').click(); })()`);
  await waitFor(`document.body.innerText.includes("router-eval")`);
  await evalJs(`Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("详情")).click()`);
  await waitFor(`document.body.innerText.includes("域名分析")`);
  await evalJs(`Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "域名分析").click()`);
  await waitFor(`document.body.innerText.includes("未授权")`);
  await evalJs(`Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "30 天历史排行").click()`);
  await waitFor(`document.body.innerText.includes("alpha.example") && /小时桶 (719|720)/.test(document.body.innerText)`);
  const txt = await evalJs(`document.body.innerText`);
  const bucketMatch = txt.match(/小时桶 (\d+)/);
  const checks = {
    rendered_hour_buckets: bucketMatch ? Number(bucketMatch[1]) : 0,
    has_719_or_720_hours: Boolean(bucketMatch && (Number(bucketMatch[1]) === 719 || Number(bucketMatch[1]) === 720)),
    has_estimation_banner: txt.includes("长期排行为估算值"),
    has_coverage_78_7: txt.includes("78.7%"),
    has_partial_metering: txt.includes("部分覆盖"),
    has_other_row: txt.includes("other（长尾/溢出归并 · 估算）"),
    has_unknown_row: txt.includes("unknown（未归属）"),
    zero_console_errors: errors.length === 0,
  };
  const sub = await evalJs(`window.__PILOTD_APP__?.getSubscription()`);
  checks.zero_domain_attr_lease = Boolean(sub && !sub.requests.some((r) => r.module_id === "domain_attr"));
  const boolOk = Object.entries(checks).filter(([k]) => k !== "rendered_hour_buckets").every(([, v]) => Boolean(v));
  if (!boolOk) {
    throw new Error("browser check failed: " + JSON.stringify(checks));
  }
  console.log(JSON.stringify(checks));
} finally {
  try { cdp.ws.close(); } catch {}
  proc.kill("SIGKILL");
}
MJS
)"

python3 - "$OUT_JSON" "$EVAL_JSON" "$SEED_JSON" "$REPLAY_CHECK_JSON" "$AGENT_PROC_JSON" "$BROWSER_JSON" "$HUB_BIN" "$AGENT_BIN" <<'PY'
import hashlib, json, os, platform, subprocess, sys, time
out_path, eval_s, seed_s, replay_s, proc_s, browser_s, hub_bin, agent_bin = sys.argv[1:]
def sha256(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
report = {
    "issue": 33,
    "candidate_commit": commit,
    "recorded_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "host": {
        "kernel": subprocess.check_output(["uname", "-srmo"], text=True).strip(),
        "logical_cpus": os.cpu_count(),
        "btf_present": os.path.exists("/sys/kernel/btf/vmlinux"),
        "iperf3_available": subprocess.call(["sh", "-c", "command -v iperf3 >/dev/null 2>&1"]) == 0,
        "bpf_linker_available": subprocess.call(["sh", "-c", "command -v bpf-linker >/dev/null 2>&1"]) == 0,
    },
    "release_binaries": {
        "pilotd_hub": {"bytes": os.path.getsize(hub_bin), "sha256": sha256(hub_bin)},
        "pilotd_agent": {"bytes": os.path.getsize(agent_bin), "sha256": sha256(agent_bin)},
    },
    "collector_eval": json.loads(eval_s),
    "replay_30d": {
        "seed": json.loads(seed_s),
        "rest_check": json.loads(replay_s),
        "browser_check": json.loads(browser_s),
    },
    "agent_baseline_process": json.loads(proc_s),
    "uncovered_platforms": [
        "Physical router hardware flow offload NIC bypass test",
        "Line-rate kernel TC iperf3 forwarding throughput/tail-latency comparison (iperf3 missing on host)",
        "Re-compiling CO-RE eBPF bytecode on host (bpf-linker missing on host)",
        "Real WAN encrypted DoH/DoT/ECH/QUIC capture across physical multi-client LAN",
    ],
}
with open(out_path, "w") as f:
    json.dump(report, f, indent=2, ensure_ascii=False)
print(f"WROTE {out_path}")
PY
