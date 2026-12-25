import fs from "node:fs";
import path from "node:path";

const dataDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), "../../docs/verification/data");

const r1 = JSON.parse(fs.readFileSync(path.join(dataDir, "phase0-issue-1-results.json"), "utf8"));
const r2 = JSON.parse(fs.readFileSync(path.join(dataDir, "phase0-issue-2-results.json"), "utf8"));
const r3 = JSON.parse(fs.readFileSync(path.join(dataDir, "phase0-issue-3-results.json"), "utf8"));
const r4 = JSON.parse(fs.readFileSync(path.join(dataDir, "phase0-issue-4-results.json"), "utf8"));
const r5 = JSON.parse(fs.readFileSync(path.join(dataDir, "phase0-issue-5-results.json"), "utf8"));

const checks = [
  ["#1 agent listening_sockets == 0", r1.matrix.tls_lowfreq_15s_current_thread.listening_sockets === 0],
  ["#1 weak-host 15s RSS < 10 MiB", r1.matrix.tls_lowfreq_15s_current_thread.rss_kb_peak < 10240],
  ["#1 all 5 security rejections pass", Object.values(r1.rejections).every((v) => String(v).startsWith("PASS_REJECT:"))],
  ["#1 weak-net 512K@2Hz HOL confirmed (>1000ms p50)", r1.weak_net_1mbit_40ms.snapshot_512k_2hz.control_rtt_ms.p50 > 1000],
  ["#2 crash_before_commit rolled back", r2.crash_before_commit.state_after_crash.acked === 5 && r2.crash_before_commit.state_after_crash.gaps === 0],
  ["#2 crash_after_commit idempotent replay", r2.crash_after_commit_before_ack.after_replay.after_sum_count === 96 && r2.crash_after_commit_before_ack.after_replay.after_sum_delta === 9600],
  ["#2 early commit throughput > 1000/s (NORMAL)", r2.bench.replay.find((x) => x.mode === "backfill-early-75pct-1s" && x.synchronous === "NORMAL").batches_per_sec > 1000],
  ["#3 idle full_table_scans == 0 with acct=0", r3.idle_privileged.full_table_scans === 0 && r3.idle_privileged.nf_conntrack_acct === 0],
  ["#3 unprivileged EPERM distinguished", r3.unprivileged_scan.scan.status === "permission_denied" && r3.unprivileged_scan.scan.errno === 1],
  ["#3 2000-entry cap & incomplete flag distinct", r3.scale.entries_5000.scan.scan.display_kept === 2000 && r3.scale.entries_5000.scan.scan.display_truncated === true && r3.incomplete_scan_limit_1000.scan.scan_incomplete === true],
  ["#4 LAN pre-NAT IPv4 bytes == 10420", r4.offload_off.entries.some((e) => e.hook === "lan_ingress" && e.src === "10.202.1.2" && e.proto === 17 && e.bytes === 10420)],
  ["#4 WAN post-NAT IPv4 fwmark==0x1234", r4.offload_off.entries.some((e) => e.hook === "wan_egress" && e.src === "192.0.2.1" && e.proto === 17 && e.mark === "0x1234" && e.bytes === 10420)],
  ["#4 software flowtable bypasses mangle mark", r4.offload_on.entries.some((e) => e.hook === "wan_egress" && e.proto === 6 && e.mark === "0x0" && e.bytes > 1000000)],
  ["#4 third-party TC filter preserved", r4.tc_before_attach === r4.tc_after_detach],
  ["#5 DataTable virtual beats full-2000 >10x", r5.table_modes.full_2000.frame_ms_p50 / r5.table_modes.virtual_2000.frame_ms_p50 > 10],
  ["#5 pause/resume drops stale without queue", r5.pause_filter_resume.dropped_stale_count === 14 && r5.pause_filter_resume.after_resume_rendered_seq === 115],
  ["#5 linked cursor synced", r5.charts_and_theme.linked_cursor.synced === true],
  ["#5 ResizeObserver 680->340->680", r5.charts_and_theme.canvas_width_narrow === 340 && r5.charts_and_theme.canvas_width_wide === 680],
];

let failed = 0;
for (const [label, ok] of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${label}`);
  if (!ok) failed++;
}
if (failed > 0) {
  console.error(`\n${failed} check(s) failed`);
  process.exit(1);
}
console.log(`\nAll ${checks.length} Phase 0 baseline checks passed.`);
