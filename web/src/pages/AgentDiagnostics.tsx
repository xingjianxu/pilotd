import { useEffect, useRef, useState, type ReactNode } from "react";
import { Alert, Button, Card, DataTable, type DataTableColumn } from "@bixlab/mtone";
import { processErrorLabel, processQuery } from "../api/process";
import type uPlot from "uplot";
import { ChartPanel } from "../components/charts/ChartPanel";
import { formatChartTime } from "../components/charts/chartDisplay";
import "./monitor.css";
import { formatBytes, formatDurationSecs, formatModuleStateLabel } from "../stores/overviewStore";

type MaybeNumber = number | null;

type Resources = {
  cpu_pct: MaybeNumber;
  user_pct: MaybeNumber;
  system_pct: MaybeNumber;
  cpu_seconds: number;
  rss_bytes: MaybeNumber;
  peak_rss_bytes: MaybeNumber;
  anon_bytes: MaybeNumber;
  file_bytes: MaybeNumber;
  shmem_bytes: MaybeNumber;
  swap_bytes: MaybeNumber;
  virt_bytes: MaybeNumber;
  threads: MaybeNumber;
  minor_faults: number;
  major_faults: number;
  voluntary_switches: number;
  involuntary_switches: number;
  minor_faults_per_sec: MaybeNumber;
  major_faults_per_sec: MaybeNumber;
  voluntary_switches_per_sec: MaybeNumber;
  involuntary_switches_per_sec: MaybeNumber;
  io_totals: { read_bytes: MaybeNumber; write_bytes: MaybeNumber; rchar: MaybeNumber; wchar: MaybeNumber };
  read_bps: MaybeNumber;
  write_bps: MaybeNumber;
};

type Cgroup = {
  memory_bytes: MaybeNumber;
  memory_max_bytes: MaybeNumber;
  memory_unlimited: boolean;
  memory_high_events: MaybeNumber;
  memory_oom_events: MaybeNumber;
  memory_oom_kills: MaybeNumber;
  cpu_quota_cores: MaybeNumber;
  cpu_unlimited: boolean;
  cpu_throttled_count: MaybeNumber;
  cpu_throttled_us: MaybeNumber;
};

type Transport = {
  connected: boolean;
  connected_age_ms: MaybeNumber;
  reconnects: number;
  acked_seq: string;
  ack_age_ms: MaybeNumber;
  ack_latency_ms: MaybeNumber;
  backfill_ack_latency_ms: MaybeNumber;
  cap_batches: number;
  cap_bytes: number;
  buffered_batches: number;
  buffered_bytes: number;
  in_flight_batches: number;
  queued_batches: number;
  oldest_batch_age_ms: MaybeNumber;
  evicted_batches: number;
  dropped_oversize_samples: number;
  hub_regression_events: number;
  sent_bps: MaybeNumber;
  backfill_bps: MaybeNumber;
  active_leases: MaybeNumber;
};

type ModuleDiag = {
  module_id: string;
  state: number;
  interval_ms: number;
  base_interval_ms: MaybeNumber;
  active_leases: number;
  samples_emitted: number;
  errors: number;
  dropped_samples: number;
  kernel_ring_drops: number;
  timing: null | {
    latest_ms: MaybeNumber;
    p95_ms: MaybeNumber;
    maximum_ms: MaybeNumber;
    timing_count: number;
    last_success_age_ms: MaybeNumber;
    timeouts: number;
    missed_periods: number;
    latest_output: null | { samples: number; encoded_bytes: number };
  };
};

type ThreadRow = { tid: number; name: string; state: string; cpu_pct: MaybeNumber; cpu_seconds: number };

type AgentSample = {
  session: string;
  pid: number;
  start_ticks: string;
  sampled_at_ms: number;
  started_at_ms: MaybeNumber;
  interval_ms: MaybeNumber;
  min_interval_ms: number;
  uptime_ms: MaybeNumber;
  sampling_ms: number;
  version: string;
  git_sha: string;
  config_version: MaybeNumber;
  resource: Resources;
  slow: null | { fd_count: MaybeNumber; fd_count_partial: boolean; fd_soft_limit: MaybeNumber; cgroup: Cgroup | null };
  threads: null | { rows: ThreadRow[]; partial: boolean };
  transport: Transport;
  modules: ModuleDiag[];
  list_scan?: {
    scan_ms: number;
    scanned: number;
    truncated: boolean;
    incomplete: boolean;
    sampled_at_ms: number;
  };
  can_inspect_memory: boolean;
  can_inspect_fds: boolean;
};

type Inspection = {
  session: string;
  sampled_at_ms: number;
  sampling_ms: number;
  memory_error: string | null;
  fd_error: string | null;
  memory: null | {
    pss_bytes: MaybeNumber;
    private_clean_bytes: MaybeNumber;
    private_dirty_bytes: MaybeNumber;
    shared_clean_bytes: MaybeNumber;
    shared_dirty_bytes: MaybeNumber;
    swap_pss_bytes: MaybeNumber;
  };
  fd_summary: null | {
    files: number;
    sockets: number;
    pipes: number;
    anon_inodes: number;
    other: number;
    unavailable: number;
    partial: boolean;
  };
};

type Point = {
  at: number;
  user: MaybeNumber;
  system: MaybeNumber;
  rss: MaybeNumber;
  anon: MaybeNumber;
  swap: MaybeNumber;
  queued: MaybeNumber;
  ack: MaybeNumber;
  backfillAck: MaybeNumber;
};

type View = { node: string; sample: AgentSample; points: Point[] };
type Props = { nodeId: string; active: boolean; csrfToken: string; theme?: "light" | "dark" };

const REFRESH_MS = 1_000;
const RETAIN_MS = 5 * 60_000;
const MAX_POINTS = 300;
const MODULE_STATES = ["", "ok", "disabled", "unauthorized", "unsupported", "permission_denied", "degraded", "error"];

const bytes = (value: MaybeNumber | undefined) => value == null ? "—" : formatBytes(value);
const rate = (value: MaybeNumber) => value == null ? "—" : `${formatBytes(value)}/s`;
const pct = (value: MaybeNumber) => value == null ? "—" : `${value.toFixed(1)}%`;
const ms = (value: MaybeNumber | undefined) => value == null ? "—" : `${value.toFixed(1)} ms`;
const count = (value: MaybeNumber | undefined) => value == null ? "—" : value.toLocaleString("zh-CN");
const perSec = (value: MaybeNumber) => value == null ? "—" : `${value.toFixed(1)}/s`;
const duration = (value: MaybeNumber | undefined) => value == null ? "—" : formatDurationSecs(value / 1000);
const dateTime = (value: MaybeNumber) => value == null ? "—" : formatChartTime(value / 1000);

function addSample(previous: View | null, sample: AgentSample, node: string): View {
  let points = previous?.node === node && previous.sample.session === sample.session
    && previous.sample.pid === sample.pid && previous.sample.start_ticks === sample.start_ticks
    ? previous.points : [];
  const at = sample.sampled_at_ms;
  const last = points.at(-1)?.at;
  if (last !== undefined && at < last) points = [];
  if (last !== undefined && at === last) return { node, sample, points };
  if (last !== undefined && at - last > Math.max(5000, sample.min_interval_ms * 2)) {
    points = [...points, { at: last + 1, user: null, system: null, rss: null, anon: null, swap: null, queued: null, ack: null, backfillAck: null }];
  }
  const p: Point = {
    at,
    user: sample.resource.user_pct,
    system: sample.resource.system_pct,
    rss: sample.resource.rss_bytes,
    anon: sample.resource.anon_bytes,
    swap: sample.resource.swap_bytes,
    queued: sample.transport.buffered_bytes,
    ack: sample.transport.ack_latency_ms,
    backfillAck: sample.transport.backfill_ack_latency_ms,
  };
  return {
    node,
    sample,
    points: [...points, p].filter((point) => point.at >= at - RETAIN_MS).slice(-MAX_POINTS),
  };
}

type ChartProps = {
  title: string;
  unit: string;
  labels: [string, string, string?];
  values: uPlot.AlignedData;
  theme: "light" | "dark";
};

function DiagnosticChart({ title, labels, unit, values, theme }: ChartProps) {
  return <ChartPanel title={title} labels={labels} unit={unit} data={values} theme={theme}
    height={152} syncKey="agent-diagnostics" waitingLabel="等待后续采样"
    emptyLabel={values[0].length === 1 ? "等待后续采样" : "暂无读数"} />;
}

function Metrics({ items }: { items: Array<[string, ReactNode]> }) {
  return (
    <div className="summary-kv-grid tabular">
      {items.map(([label, reading]) => (
        <div className="summary-kv" key={label}><span className="muted">{label}</span><span>{reading}</span></div>
      ))}
    </div>
  );
}

const moduleColumns: DataTableColumn<ModuleDiag>[] = [
  { title: "模块", dataIndex: "module_id", render: (name: string) => <code>{name}</code> },
  { title: "状态", render: (_, row) => formatModuleStateLabel(MODULE_STATES[row.state] ?? "") },
  { title: "周期 · 常规监控 / 当前", render: (_, row) => `${duration(row.base_interval_ms)} / ${duration(row.interval_ms || null)}` },
  { title: "有效租约", render: (_, row) => count(row.active_leases) },
  { title: "上次成功", render: (_, row) => duration(row.timing?.last_success_age_ms) },
  { title: "最近 / p95 / 最大", render: (_, row) => `${ms(row.timing?.latest_ms)} / ${ms(row.timing?.p95_ms)} / ${ms(row.timing?.maximum_ms)}` },
  { title: "耗时样本", render: (_, row) => count(row.timing?.timing_count) },
  { title: "最近样本 / 编码量", render: (_, row) => `${count(row.timing?.latest_output?.samples)} / ${bytes(row.timing?.latest_output?.encoded_bytes)}` },
  { title: "诊断期超时 / 跳过", render: (_, row) => `${count(row.timing?.timeouts)} / ${count(row.timing?.missed_periods)}` },
  { title: "累计样本 / 错误 / 丢弃", render: (_, row) => `${count(row.samples_emitted)} / ${count(row.errors)} / ${count(row.dropped_samples)}` },
];

const threadColumns: DataTableColumn<ThreadRow>[] = [
  { title: "TID", dataIndex: "tid" },
  { title: "名称", dataIndex: "name", render: (name: string) => <code>{name}</code> },
  { title: "状态", dataIndex: "state" },
  { title: "CPU", render: (_, row) => pct(row.cpu_pct) },
  { title: "累计 CPU 时间", render: (_, row) => `${row.cpu_seconds.toFixed(2)} s` },
];

function DeepInspection({ result }: { result: Inspection }) {
  const { memory, fd_summary: fd } = result;
  return (
    <>
      <p className="muted">精查于 {dateTime(result.sampled_at_ms)} · {ms(result.sampling_ms)}</p>
      {result.memory_error && <Alert tone="warning" title={`内存精查 · ${processErrorLabel(result.memory_error)}`} />}
      {memory && <Metrics items={[
        ["PSS", bytes(memory.pss_bytes)],
        ["私有干净 / 脏页", `${bytes(memory.private_clean_bytes)} / ${bytes(memory.private_dirty_bytes)}`],
        ["共享干净 / 脏页", `${bytes(memory.shared_clean_bytes)} / ${bytes(memory.shared_dirty_bytes)}`],
        ["SwapPss", bytes(memory.swap_pss_bytes)],
      ]} />}
      {result.fd_error && <Alert tone="warning" title={`FD 分类 · ${processErrorLabel(result.fd_error)}`} />}
      {fd && <Metrics items={[
        ["文件、设备或目录", count(fd.files)],
        ["套接字 / 管道", `${count(fd.sockets)} / ${count(fd.pipes)}`],
        ["匿名 inode / 其他", `${count(fd.anon_inodes)} / ${count(fd.other)}`],
        ["不可读 / 覆盖范围", `${count(fd.unavailable)} / ${fd.partial ? "部分" : "完整"}`],
      ]} />}
    </>
  );
}

export function AgentDiagnostics({ nodeId, active, csrfToken, theme = "light" }: Props) {
  const [view, setView] = useState<View | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [threads, setThreads] = useState(false);
  const [hidden, setHidden] = useState(() => document.hidden);
  const [inspection, setInspection] = useState<{ identity: string; result: Inspection } | null>(null);
  const [inspectionError, setInspectionError] = useState<string | null>(null);
  const [inspecting, setInspecting] = useState(false);
  const inspectionRequest = useRef<AbortController | null>(null);

  useEffect(() => {
    function syncVisibility() { setHidden(document.hidden); }
    document.addEventListener("visibilitychange", syncVisibility);
    return () => document.removeEventListener("visibilitychange", syncVisibility);
  }, []);

  useEffect(() => {
    if (!active || hidden) {
      setView(null);
      setError(null);
      return;
    }
    const request = new AbortController();
    let timer: number | undefined;
    async function refresh() {
      const started = performance.now();
      let interval = REFRESH_MS;
      try {
        const response = await processQuery<AgentSample>(
          nodeId, { scope: "agent", threads }, csrfToken, request.signal,
        );
        if (!request.signal.aborted) {
          setView((previous) => addSample(previous, response, nodeId));
          setError(null);
          interval = Math.max(interval, response.min_interval_ms);
        }
      } catch (failure) {
        if (!request.signal.aborted) {
          setView(null);
          setError(processErrorLabel(failure));
          interval = 5000;
        }
      } finally {
        if (!request.signal.aborted) {
          timer = window.setTimeout(refresh, Math.max(100, interval - (performance.now() - started)));
        }
      }
    }
    void refresh();
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [nodeId, active, hidden, csrfToken, threads]);

  const sample = active && !hidden && view?.node === nodeId ? view.sample : null;
  const identity = sample ? `${nodeId}/${sample.session}/${sample.pid}/${sample.start_ticks}` : null;
  useEffect(() => {
    setInspection(null);
    setInspectionError(null);
    setInspecting(false);
    return () => {
      inspectionRequest.current?.abort();
      inspectionRequest.current = null;
    };
  }, [identity]);

  async function inspect() {
    if (!identity || !sample || inspectionRequest.current) return;
    const request = new AbortController();
    inspectionRequest.current = request;
    setInspecting(true);
    setInspectionError(null);
    try {
      const result = await processQuery<Inspection>(nodeId, { scope: "agent", inspect: true }, csrfToken, request.signal);
      if (!request.signal.aborted) {
        if (result.session === sample.session) {
          setInspection({ identity, result });
        } else {
          setInspectionError("Agent 已重新连接，请重新读取精查信息。");
        }
      }
    } catch (failure) {
      if (!request.signal.aborted) setInspectionError(processErrorLabel(failure));
    } finally {
      if (inspectionRequest.current === request) inspectionRequest.current = null;
      if (!request.signal.aborted) setInspecting(false);
    }
  }

  const visible = active && !hidden;
  const resources = sample?.resource;
  const slow = sample?.slow;
  const cgroup = slow?.cgroup;
  const transport = sample?.transport;
  const points = sample && view ? view.points : [];
  const x = points.map((p) => p.at / 1000);

  return (
    <section className="monitor-stack" aria-label="Agent 诊断">
      {!visible && <Alert tone="info" title={hidden ? "页面不可见，已暂停读取诊断。" : "连接不可用，恢复连接后继续诊断。"} />}
      {visible && error && <Alert tone="warning" title={error} />}
      {visible && !sample && !error && <p className="muted" role="status">正在读取 Agent 诊断…</p>}
      {sample && resources && transport && (
        <>
          <div className="monitor-meta muted">
            <span>采样 {dateTime(sample.sampled_at_ms)}</span>
            <span>每 {duration(sample.interval_ms)} · 本次查看期间最多保留近 5 分钟</span>
          </div>
          <Card title="Agent 资源">
            <Metrics items={[
              ["PID / 版本", `${sample.pid} / ${sample.version} (${sample.git_sha.slice(0, 8)})`],
              ["运行时长", duration(sample.uptime_ms)],
              ["CPU · 单核口径", pct(resources.cpu_pct)],
              ["RSS / 峰值 RSS", `${bytes(resources.rss_bytes)} / ${bytes(resources.peak_rss_bytes)}`],
            ]} />
          </Card>
          <div className="charts-grid">
            <DiagnosticChart title="CPU · 单核口径" labels={["用户态", "内核态"]} unit="%" theme={theme} values={[x, points.map((p) => p.user), points.map((p) => p.system)]} />
            <DiagnosticChart title="内存" labels={["RSS", "匿名页", "Swap"]} unit="B" theme={theme} values={[x, points.map((p) => p.rss), points.map((p) => p.anon), points.map((p) => p.swap)]} />
          </div>
          <details className="monitor-fold">
            <summary>进程资源与 cgroup 配额</summary>
            <div className="monitor-stack">
              <Metrics items={[
                ["启动时间", dateTime(sample.started_at_ms)],
                ["配置版本 / 实时监控订阅", `${count(sample.config_version)} / ${count(transport.active_leases)}`],
                ["本次诊断耗时", ms(sample.sampling_ms)],
                ["线程 / FD 使用量", `${count(resources.threads)} / ${slow?.fd_count_partial ? "≥" : ""}${count(slow?.fd_count)}（上限 ${count(slow?.fd_soft_limit)}）`],
                ["累计 CPU 时间", `${resources.cpu_seconds.toFixed(2)} s`],
                ["虚拟内存 / 匿名页", `${bytes(resources.virt_bytes)} / ${bytes(resources.anon_bytes)}`],
                ["文件页 / 共享页 / Swap", `${bytes(resources.file_bytes)} / ${bytes(resources.shmem_bytes)} / ${bytes(resources.swap_bytes)}`],
                ["主 / 次缺页速率", `${perSec(resources.major_faults_per_sec)} / ${perSec(resources.minor_faults_per_sec)}`],
                ["累计主 / 次缺页", `${count(resources.major_faults)} / ${count(resources.minor_faults)}`],
                ["主动 / 被动上下文切换速率", `${perSec(resources.voluntary_switches_per_sec)} / ${perSec(resources.involuntary_switches_per_sec)}`],
                ["累计主动 / 被动上下文切换", `${count(resources.voluntary_switches)} / ${count(resources.involuntary_switches)}`],
                ["存储读 / 写速率", `${rate(resources.read_bps)} / ${rate(resources.write_bps)}`],
                ["存储累计读 / 写", `${bytes(resources.io_totals.read_bytes)} / ${bytes(resources.io_totals.write_bytes)}`],
                ["逻辑累计读 / 写", `${bytes(resources.io_totals.rchar)} / ${bytes(resources.io_totals.wchar)}`],
              ]} />
              <h4 className="section-title">Agent 所在 cgroup</h4>
              {cgroup ? <Metrics items={[
                ["内存使用 / 上限", `${bytes(cgroup.memory_bytes)} / ${cgroup.memory_unlimited ? "无限制" : bytes(cgroup.memory_max_bytes)}`],
                ["内存高水位 / OOM / OOM 终止事件", `${count(cgroup.memory_high_events)} / ${count(cgroup.memory_oom_events)} / ${count(cgroup.memory_oom_kills)}`],
                ["CPU 配额", cgroup.cpu_unlimited ? "无限制" : cgroup.cpu_quota_cores == null ? "—" : `${cgroup.cpu_quota_cores.toFixed(2)} 核`],
                ["CPU 累计限流次数 / 时长", `${count(cgroup.cpu_throttled_count)} / ${ms(cgroup.cpu_throttled_us == null ? null : cgroup.cpu_throttled_us / 1000)}`],
              ]} /> : <p className="muted">无法读取或确认 Agent 所在的 cgroup v2。</p>}
            </div>
          </details>
          <details className="monitor-fold">
            <summary>传输与缓冲</summary>
            <div className="monitor-stack">
              <Metrics items={[
                ["当前连接 / 重连次数", `${transport.connected ? duration(transport.connected_age_ms) : "已断开"} / ${count(transport.reconnects)}`],
                ["缓冲用量 / 容量", `${bytes(transport.buffered_bytes)} / ${bytes(transport.cap_bytes)}`],
                ["缓冲批次 / 上限", `${count(transport.buffered_batches)} / ${count(transport.cap_batches)}`],
                ["待发送 / 在途", `${count(transport.queued_batches)} / ${count(transport.in_flight_batches)}`],
                ["最老批次年龄", duration(transport.oldest_batch_age_ms)],
                ["确认序号 / 上次确认距今", `${transport.acked_seq} / ${duration(transport.ack_age_ms)}`],
                ["ACK 确认延迟 / 补传确认延迟", `${ms(transport.ack_latency_ms)} / ${ms(transport.backfill_ack_latency_ms)}`],
                ["总发送 / 补传速率", `${rate(transport.sent_bps)} / ${rate(transport.backfill_bps)}`],
                ["淘汰批次 / 超限样本", `${count(transport.evicted_batches)} / ${count(transport.dropped_oversize_samples)}`],
                ["Hub 确认回退次数", count(transport.hub_regression_events)],
              ]} />
              <div className="charts-grid">
                <DiagnosticChart title="缓冲用量" labels={["缓冲", ""]} unit="B" theme={theme} values={[x, points.map((p) => p.queued), points.map(() => null)]} />
                <DiagnosticChart title="批次 ACK 确认延迟" labels={["普通", "补传"]} unit="ms" theme={theme} values={[x, points.map((p) => p.ack), points.map((p) => p.backfillAck)]} />
              </div>
            </div>
          </details>
          <details className="monitor-fold">
            <summary>采集器 · {sample.modules.length} 个模块</summary>
            {sample.list_scan && (
              <Metrics items={[
                ["上次进程扫描", dateTime(sample.list_scan.sampled_at_ms)],
                ["扫描耗时 / 数量", `${ms(sample.list_scan.scan_ms)} / ${count(sample.list_scan.scanned)}`],
                ["扫描覆盖", sample.list_scan.incomplete ? "扫描不完整" : sample.list_scan.truncated ? "返回截断" : "完整"],
              ]} />
            )}
            <p className="muted">耗时包含调度及读取等待。p95 使用近 60 秒的样本，少于 20 次时留空。</p>
            <DataTable<ModuleDiag> rowKey="module_id" size="small" columns={moduleColumns} dataSource={sample.modules} pagination={false} scroll={{ x: 1160 }} />
          </details>
          <Card title="Agent 线程">
            <Button size="small" aria-pressed={threads} onClick={() => setThreads((current) => !current)}>
              {threads ? "关闭线程" : "查看线程"}
            </Button>
            {threads && <div aria-label="Agent 线程" role="region">
              {sample.threads?.partial && <Alert tone="info" title="线程样本不完整，排序仅覆盖已读条目。" />}
              {sample.threads ? (
                <DataTable<ThreadRow> rowKey="tid" size="small" columns={threadColumns} dataSource={sample.threads.rows} pagination={{ pageSize: 20 }} scroll={{ x: 560 }} />
              ) : <p className="muted">等待读取线程，或线程信息不可用。</p>}
            </div>}
          </Card>
          {(sample.can_inspect_memory || sample.can_inspect_fds) && (
            <Card title="精查">
              <Button size="small" loading={inspecting} onClick={() => void inspect()}>
                {sample.can_inspect_memory && sample.can_inspect_fds
                  ? "读取内存及 FD 分类" : sample.can_inspect_memory ? "读取内存分项" : "读取 FD 分类"}
              </Button>
              {inspectionError && <Alert tone="warning" title={inspectionError} />}
              {inspection && inspection.identity === identity && <DeepInspection result={inspection.result} />}
            </Card>
          )}
        </>
      )}
    </section>
  );
}
