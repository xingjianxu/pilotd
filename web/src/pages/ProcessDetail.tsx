import { useEffect, useRef, useState, type ReactNode } from "react";
import { Alert, Button } from "@bixlab/mtone";
import type uPlot from "uplot";
import { ApiError } from "../api/client";
import { processErrorLabel, processQuery, type ProcessRow } from "../api/process";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import { formatBytes } from "../stores/overviewStore";
import "./process-detail.css";

type Target = Pick<ProcessRow, "pid" | "start_ticks" | "name">;
type InspectionKind = "detail" | "threads" | "memory" | "fds";
type Panel = InspectionKind | "comparison";
type Context = { nodeId: string; session: string; csrfToken: string };
type Sample<T> = {
  pid: number;
  start_ticks: string;
  session: string;
  sampled_at_ms: number;
  min_interval_ms: number;
  unit: string | null;
  can_view_logs: boolean;
  data: T;
};
type ResourceSample = {
  cpu_user_pct: number | null;
  cpu_system_pct: number | null;
  cpu_pct: number | null;
  cpu_user_ms: number | null;
  cpu_system_ms: number | null;
  rss_bytes: number | null;
  peak_rss_bytes: number | null;
  anonymous_bytes: number | null;
  file_bytes: number | null;
  shared_memory_bytes: number | null;
  swap_bytes: number | null;
  minor_faults: string;
  major_faults: string;
  voluntary_context_switches: string | null;
  involuntary_context_switches: string | null;
  read_bytes: string | null;
  write_bytes: string | null;
  logical_read_bytes: string | null;
  logical_write_bytes: string | null;
  read_bps: number | null;
  write_bps: number | null;
  io_error: string | null;
};
type ThreadList = {
  threads: {
    tid: number;
    start_ticks: string;
    name: string;
    state: string;
    cpu_pct: number | null;
    cpu_ms: number | null;
    last_cpu: number | null;
    nice: number;
    priority: number;
    allowed_cpus: string | null;
  }[];
  truncated: boolean;
  unavailable: number;
};
type DeepMemory = {
  rss_bytes: number | null;
  pss_bytes: number | null;
  private_clean_bytes: number | null;
  private_dirty_bytes: number | null;
  shared_clean_bytes: number | null;
  shared_dirty_bytes: number | null;
  swap_bytes: number | null;
  swap_pss_bytes: number | null;
};
type FdSummary = {
  count: number;
  soft_limit: string | null;
  sockets: number;
  pipes: number;
  anonymous: number;
  files_or_devices: number;
  unknown: number;
  truncated: boolean;
};
type Batch = {
  time: number;
  values: (Sample<ResourceSample> | null)[];
};
type Props = Context & {
  row: ProcessRow;
  active: boolean;
  onService?: (unit: string, showLogs: boolean) => void;
  themeKey?: string;
  intervalMs?: number;
  manualRefresh?: number;
};

const RETENTION_MS = 5 * 60 * 1000;
const MAX_POINTS = 300;
const MAX_COMPARED = 3;
const COOLDOWN_MS = 30_000;
const PANELS: [Panel, string][] = [
  ["detail", "资源"],
  ["threads", "线程"],
  ["memory", "内存精查"],
  ["fds", "文件描述符"],
  ["comparison", "进程对比"],
];

function targetKey(target: Target): string {
  return `${target.pid}:${target.start_ticks}`;
}

function inspectionError(error: unknown): string {
  const code = typeof error === "string" ? error : error instanceof ApiError ? error.message : undefined;
  if (code === "stale_target") return "该 PID 已对应新的进程实例，请重新选择。";
  if (code === "cooldown") return "该节点刚执行过同类精查，请稍后重试。";
  return processErrorLabel(error);
}

async function inspect<T>(
  context: Context,
  target: Target,
  scope: InspectionKind,
  signal: AbortSignal,
): Promise<Sample<T>> {
  const { pid, start_ticks } = target;
  const result = await processQuery<Sample<T>>(
    context.nodeId,
    { scope, pid, start_ticks, session: context.session },
    context.csrfToken,
    signal,
  );
  if (result.session !== context.session || result.pid !== pid || result.start_ticks !== start_ticks) {
    throw new ApiError(409, "stale_target");
  }
  return result;
}

function intervalAfter(defaultMs: number, sample?: Sample<unknown>): number {
  return Math.max(defaultMs, 1000, sample?.min_interval_ms ?? 0);
}

function bytes(value: number | string | null): string {
  return value == null ? "—" : formatBytes(Number(value));
}

function percent(value: number | null): string {
  return value == null ? "—" : `${value.toFixed(1)}%`;
}

function rate(value: number | null): string {
  return value == null ? "—" : `${formatBytes(value)}/s`;
}

function cpuTime(value: number | null): string {
  return value == null ? "—" : `${(value / 1000).toFixed(2)} s`;
}

function displayTime(time: number): string {
  return new Date(time).toLocaleTimeString();
}

function Metrics({ values }: { values: [string, ReactNode][] }) {
  return (
    <dl className="process-inspector-metrics tabular">
      {values.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value ?? "—"}</dd>
        </div>
      ))}
    </dl>
  );
}

function historyWithBatch(history: Batch[], next: Batch, interval: number): Batch[] {
  const recent = history.filter((point) => next.time - point.time <= RETENTION_MS);
  const last = recent.at(-1);
  if (last && next.time === last.time) return history;
  if (last && next.time < last.time) return [next];
  // Leave a visible gap after a pause, errors, or interrupted delivery.
  if (last && next.time - last.time > interval * 2) {
    recent.push({ time: last.time + interval, values: next.values.map(() => null) });
  }
  return [...recent, next].slice(-MAX_POINTS);
}

function Trends({
  batch, names, themeKey,
}: {
  batch: Batch[];
  names: string[];
  themeKey: string;
}) {
  const cpuRef = useRef<ChartHandle>(null);
  const rssRef = useRef<ChartHandle>(null);
  const ioRef = useRef<ChartHandle>(null);
  const labels: [string, string, string?] = [names[0], names[1] ?? "", names[2]];
  const largestBatch = Math.max(2, names.length);
  useEffect(() => {
    const times = batch.map((frame) => frame.time / 1000);
    const series = (value: (sample: ResourceSample) => number | null): uPlot.AlignedData => [
      times,
      ...Array.from({ length: largestBatch }, (_unused, index) =>
        batch.map((frame) => {
          const sample = frame.values[index];
          return sample ? value(sample.data) : null;
        }),
      ),
    ];
    const rateSeries = (key: "read_bps" | "write_bps") => batch.map((frame) => {
      const value = frame.values[0]?.data[key];
      return value == null ? null : value / 1024;
    });
    ioRef.current?.setData([times, rateSeries("read_bps"), rateSeries("write_bps")]);
    cpuRef.current?.setData(series((sample) => sample.cpu_pct));
    rssRef.current?.setData(series((sample) =>
      sample.rss_bytes == null ? null : sample.rss_bytes / 1024 ** 2,
    ));
  }, [batch, largestBatch, themeKey]);
  const empty: uPlot.AlignedData = largestBatch === 3 ? [[], [], [], []] : [[], [], []];
  if (batch.length === 0) return null;
  return (
    <div className="process-inspector-plots" aria-label="进程短时资源曲线">
      <UPlotBridge
        ref={cpuRef} title="CPU · 单核口径" labels={labels} unit="%" height={130}
        themeKey={themeKey} syncKey="process-inspector" initialData={empty}
      />
      <UPlotBridge
        ref={rssRef} title="常驻内存" labels={labels} unit=" MiB" height={130}
        themeKey={themeKey} syncKey="process-inspector" initialData={empty}
      />
      {names.length === 1 && <UPlotBridge
        ref={ioRef} title="存储 I/O" labels={["读取", "写入"]} unit=" KiB/s" height={130}
        themeKey={themeKey} syncKey="process-inspector" initialData={empty}
      />}
    </div>
  );
}

function useProcessSample<T>(
  context: Context,
  target: Target,
  scope: "detail" | "threads",
  active: boolean,
  intervalMs: number,
  manualRefresh: number,
  onSample?: (sample: Sample<T>, interval: number) => void,
) {
  const { nodeId, session, csrfToken } = context;
  const { pid, start_ticks, name } = target;
  const [reading, setReading] = useState<Sample<T>>();
  const [error, setError] = useState<string>();
  const sampleCallback = useRef(onSample);
  sampleCallback.current = onSample;
  useEffect(() => {
    if (!active) return;
    const request = new AbortController();
    let timer: number | undefined;
    let delay = Math.max(intervalMs, 1_000);
    async function poll() {
      try {
        const sample = await inspect<T>(
          { nodeId, session, csrfToken }, { pid, start_ticks, name }, scope, request.signal,
        );
        if (request.signal.aborted) return;
        delay = intervalAfter(intervalMs, sample);
        setReading(sample);
        setError(undefined);
        sampleCallback.current?.(sample, delay);
      } catch (failure) {
        if (request.signal.aborted) return;
        setReading(undefined);
        setError(inspectionError(failure));
        if (terminalFailure(failure)) return;
      }
      if (!request.signal.aborted && intervalMs !== 0) timer = window.setTimeout(poll, delay);
    }
    void poll();
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [nodeId, session, csrfToken, pid, start_ticks, name, scope, active, intervalMs, manualRefresh]);
  return { reading, error };
}

function terminalFailure(error: unknown): boolean {
  return error instanceof ApiError
    && ["denied", "permission_denied", "not_found", "stale_target", "unsupported"].includes(error.message);
}

function ResourcePanel({
  context, target, active, intervalMs, manualRefresh, themeKey, onService,
}: {
  context: Context;
  target: Target;
  active: boolean;
  intervalMs: number;
  manualRefresh: number;
  themeKey: string;
  onService: Props["onService"];
}) {
  const [history, setHistory] = useState<Batch[]>([]);
  const { reading, error } = useProcessSample<ResourceSample>(
    context, target, "detail", active, intervalMs, manualRefresh, (sample, delay) => {
      setHistory((previous) => historyWithBatch(previous, {
        time: sample.sampled_at_ms,
        values: [sample],
      }, delay));
    },
  );
  if (error) return <Alert tone="warning" title={error} />;
  if (!reading) return <p className="muted">{active ? "正在采样…" : "刷新已暂停"}</p>;
  const data = reading.data;
  return (
    <>
      <div className="process-inspector-service">
        <span className="muted">采样 {displayTime(reading.sampled_at_ms)}</span>
        {reading.unit && onService && (
          <>
            <code>{reading.unit}</code>
            <Button size="small" disabled={!active} onClick={() => onService(reading.unit!, false)}>
              查看服务
            </Button>
            {reading.can_view_logs && (
              <Button size="small" disabled={!active} onClick={() => onService(reading.unit!, true)}>
                查看服务日志
              </Button>
            )}
          </>
        )}
      </div>
      <Trends batch={history} names={[target.name]} themeKey={themeKey} />
      <Metrics values={[
        ["用户态 / 内核态", `${percent(data.cpu_user_pct)} / ${percent(data.cpu_system_pct)}`],
        ["累计用户态 / 内核态", `${cpuTime(data.cpu_user_ms)} / ${cpuTime(data.cpu_system_ms)}`],
        ["RSS / 峰值", `${bytes(data.rss_bytes)} / ${bytes(data.peak_rss_bytes)}`],
        ["匿名 / 文件页", `${bytes(data.anonymous_bytes)} / ${bytes(data.file_bytes)}`],
        ["共享内存 / Swap", `${bytes(data.shared_memory_bytes)} / ${bytes(data.swap_bytes)}`],
        ["次缺页 / 主缺页", `${data.minor_faults} / ${data.major_faults}`],
        ["主线程主动 / 被动切换", `${data.voluntary_context_switches ?? "—"} / ${data.involuntary_context_switches ?? "—"}`],
        ["存储读 / 写", `${rate(data.read_bps)} / ${rate(data.write_bps)}`],
        ["累计存储读 / 写", `${bytes(data.read_bytes)} / ${bytes(data.write_bytes)}`],
        ["累计逻辑读 / 写", `${bytes(data.logical_read_bytes)} / ${bytes(data.logical_write_bytes)}`],
      ]} />
      {data.io_error && <p className="muted">进程 I/O · {inspectionError(data.io_error)}</p>}
    </>
  );
}

function ThreadsPanel({
  context, target, active, intervalMs, manualRefresh,
}: { context: Context; target: Target; active: boolean; intervalMs: number; manualRefresh: number }) {
  const { reading, error } = useProcessSample<ThreadList>(context, target, "threads", active, intervalMs, manualRefresh);
  if (error) return <Alert tone="warning" title={error} />;
  if (!reading) return <p className="muted">{active ? "正在读取线程…" : "刷新已暂停"}</p>;
  const { threads, truncated, unavailable } = reading.data;
  const sorted = [...threads].sort((a, b) => (b.cpu_pct ?? -1) - (a.cpu_pct ?? -1) || a.tid - b.tid);
  return (
    <>
      <p className="muted">
        已返回 {threads.length} 个线程 · {displayTime(reading.sampled_at_ms)}
        {truncated && " · 已达到扫描上限"}
        {unavailable > 0 && ` · ${unavailable} 个线程退出或不可读`}
      </p>
      <div className="process-inspector-scroll tabular">
        <table aria-label="进程线程">
          <thead>
            <tr>
              <th scope="col">TID</th><th scope="col">名称</th><th scope="col">状态</th>
              <th scope="col">CPU %</th><th scope="col">CPU 时间</th><th scope="col">最近 CPU</th>
              <th scope="col">Nice / PR</th><th scope="col">允许使用的 CPU</th>
            </tr>
          </thead>
          <tbody>
            {sorted.map((thread) => (
              <tr key={`${thread.tid}:${thread.start_ticks}`}>
                <td>{thread.tid}</td><td>{thread.name}</td><td>{thread.state}</td>
                <td>{percent(thread.cpu_pct)}</td><td>{cpuTime(thread.cpu_ms)}</td>
                <td>{thread.last_cpu ?? "—"}</td><td>{thread.nice} / {thread.priority}</td>
                <td>{thread.allowed_cpus ?? "—"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

function HeavyPanel({
  scope, context, target, active, readyAt, delayNext,
}: {
  scope: "memory" | "fds";
  context: Context;
  target: Target;
  active: boolean;
  readyAt: number;
  delayNext: (at: number) => void;
}) {
  const [sample, setSample] = useState<Sample<DeepMemory | FdSummary>>();
  const [error, setError] = useState<string>();
  const [loading, setLoading] = useState(false);
  const [waiting, setWaiting] = useState(Date.now() < readyAt);
  const request = useRef<AbortController | null>(null);
  useEffect(() => {
    if (!active) {
      request.current?.abort();
      request.current = null;
      setLoading(false);
    }
    return () => request.current?.abort();
  }, [active]);
  useEffect(() => {
    const delay = readyAt - Date.now();
    setWaiting(delay > 0);
    if (delay <= 0) return;
    const timer = window.setTimeout(() => setWaiting(false), delay);
    return () => window.clearTimeout(timer);
  }, [readyAt]);
  async function load() {
    if (request.current || !active || Date.now() < readyAt) return;
    const controller = new AbortController();
    request.current = controller;
    setLoading(true);
    setError(undefined);
    setSample(undefined);
    try {
      const result = await inspect<DeepMemory | FdSummary>(context, target, scope, controller.signal);
      if (controller.signal.aborted) return;
      setSample(result);
      delayNext(Date.now() + COOLDOWN_MS);
    } catch (failure) {
      if (controller.signal.aborted) return;
      setError(inspectionError(failure));
      if (failure instanceof ApiError && failure.message === "cooldown") {
        delayNext(Date.now() + COOLDOWN_MS);
      }
    } finally {
      if (request.current === controller) request.current = null;
      if (!controller.signal.aborted) setLoading(false);
    }
  }
  const data = sample?.data;
  return (
    <>
      <div className="process-inspector-service">
        <Button size="small" disabled={!active || loading || waiting} onClick={() => void load()}>
          {scope === "memory" ? "读取 PSS 与内存页" : "统计文件描述符"}
        </Button>
        <span className="muted">
          {loading ? "读取中…" : waiting ? "同类精查最短间隔 30 秒" : "仅在点击后读取"}
        </span>
      </div>
      {error && <Alert tone="warning" title={error} />}
      {sample && <p className="muted">采样 {displayTime(sample.sampled_at_ms)}</p>}
      {data && "pss_bytes" in data && (
        <Metrics values={[
          ["RSS", bytes(data.rss_bytes)],
          ["PSS", bytes(data.pss_bytes)],
          ["私有干净 / 脏页", `${bytes(data.private_clean_bytes)} / ${bytes(data.private_dirty_bytes)}`],
          ["共享干净 / 脏页", `${bytes(data.shared_clean_bytes)} / ${bytes(data.shared_dirty_bytes)}`],
          ["Swap / 按比例分摊", `${bytes(data.swap_bytes)} / ${bytes(data.swap_pss_bytes)}`],
        ]} />
      )}
      {data && "soft_limit" in data && (
        <>
          <Metrics values={[
            [data.truncated ? "已扫描数" : "描述符数", data.count],
            ["软限制", data.soft_limit === "unlimited" ? "无限制" : data.soft_limit],
            ["文件或设备", data.files_or_devices],
            ["套接字", data.sockets],
            ["管道", data.pipes],
            ["匿名内核对象", data.anonymous],
            ["未知或已关闭", data.unknown],
          ]} />
          {data.truncated && <p className="muted">已达到扫描上限，仅统计返回范围。</p>}
        </>
      )}
    </>
  );
}

function ComparisonPanel({
  context, targets, active, intervalMs, manualRefresh, themeKey, remove,
}: {
  context: Context;
  targets: Target[];
  active: boolean;
  intervalMs: number;
  manualRefresh: number;
  themeKey: string;
  remove: (target: Target) => void;
}) {
  const { nodeId, session, csrfToken } = context;
  const [history, setHistory] = useState<Batch[]>([]);
  const [errors, setErrors] = useState<(string | undefined)[]>([]);
  useEffect(() => {
    if (!active || targets.length < 1) return;
    const request = new AbortController();
    let timer: number | undefined;
    let delay = Math.max(intervalMs, 1_000);
    const stopped = new Map<number, string>();
    async function poll() {
      const results: (Sample<ResourceSample> | null)[] = [];
      const failures: (string | undefined)[] = [];
      // The node accepts one inspection at a time.
      for (const [index, target] of targets.entries()) {
        if (stopped.has(index)) {
          results.push(null);
          failures.push(stopped.get(index));
          continue;
        }
        try {
          results.push(await inspect<ResourceSample>(
            { nodeId, session, csrfToken }, target, "detail", request.signal,
          ));
          failures.push(undefined);
        } catch (error) {
          results.push(null);
          const message = inspectionError(error);
          failures.push(message);
          if (terminalFailure(error)) stopped.set(index, message);
        }
        if (request.signal.aborted) return;
      }
      delay = Math.max(intervalMs, ...results.map((result) => intervalAfter(intervalMs, result ?? undefined)));
      // A comparison point represents the group of reads from one browser refresh.
      const next = { time: Date.now(), values: results };
      setErrors(failures);
      setHistory((previous) => historyWithBatch(previous, next, delay));
      if (stopped.size < targets.length && intervalMs !== 0) timer = window.setTimeout(poll, delay);
    }
    void poll();
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [nodeId, session, csrfToken, targets, active, intervalMs, manualRefresh]);
  if (targets.length === 0) return <p className="muted">从列表选择进程并加入对比，可观察最多三个进程。</p>;
  const latest = history.at(-1);
  return (
    <>
      <div className="process-inspector-compare">
        {targets.map((target, index) => {
          const sample = latest?.values[index];
          return (
            <div key={targetKey(target)} className={`process-inspector-target series-${index + 1}`}>
              <div className="process-inspector-service">
                <strong>{target.name} · {target.pid}</strong>
                <Button size="small" onClick={() => remove(target)}>移除</Button>
              </div>
              <p className="muted">
                {errors[index] ?? (sample
                  ? `CPU ${percent(sample.data.cpu_pct)} · RSS ${bytes(sample.data.rss_bytes)} · ${displayTime(sample.sampled_at_ms)}`
                  : active ? "正在采样…" : "刷新已暂停")}
              </p>
            </div>
          );
        })}
      </div>
      <Trends batch={history} names={targets.map((target) => target.name)} themeKey={themeKey} />
      <p className="muted">显示最近 5 分钟的页面内存采样，缺失数据留空。</p>
    </>
  );
}

export function ProcessDetail(props: Props) {
  return <Inspector key={JSON.stringify([props.nodeId, props.session])} {...props} />;
}

function Inspector({
  row, nodeId, session, csrfToken, active, onService, themeKey = "default",
  intervalMs = 1000, manualRefresh = 0,
}: Props) {
  const [panel, setPanel] = useState<Panel>("detail");
  const [compared, setCompared] = useState<Target[]>([]);
  const [readyAt, setReadyAt] = useState({ memory: 0, fds: 0 });
  const context = { nodeId, session, csrfToken };
  const id = targetKey(row);
  const added = compared.some((target) => targetKey(target) === id);
  return (
    <section className="process-inspector" aria-label="深入查看进程">
      <div className="process-inspector-service">
        <div className="process-inspector-tabs" role="group" aria-label="进程详情分区">
          {PANELS.map(([value, title]) => (
            <Button key={value} size="small" aria-pressed={panel === value} onClick={() => setPanel(value)}>
              {title}
            </Button>
          ))}
        </div>
        <Button
          size="small"
          disabled={!active || added || compared.length >= MAX_COMPARED}
          onClick={() => setCompared((previous) => [...previous, {
            pid: row.pid, start_ticks: row.start_ticks, name: row.name,
          }])}
        >
          {added ? "已加入对比" : `加入对比 ${compared.length}/${MAX_COMPARED}`}
        </Button>
      </div>
      {panel === "detail" && (
        <ResourcePanel key={id} context={context} target={row} active={active}
          intervalMs={intervalMs} manualRefresh={manualRefresh} themeKey={themeKey} onService={onService} />
      )}
      {panel === "threads" && (
        <ThreadsPanel key={id} context={context} target={row} active={active} intervalMs={intervalMs} manualRefresh={manualRefresh} />
      )}
      {(panel === "memory" || panel === "fds") && (
        <HeavyPanel key={`${id}:${panel}`} scope={panel} context={context} target={row} active={active}
          readyAt={readyAt[panel]} delayNext={(at) => setReadyAt((previous) => ({ ...previous, [panel]: at }))} />
      )}
      {panel === "comparison" && (
        <ComparisonPanel key={compared.map(targetKey).join(",")} context={context} targets={compared}
          active={active} intervalMs={intervalMs} manualRefresh={manualRefresh} themeKey={themeKey}
          remove={(target) => setCompared((previous) => previous.filter((item) => targetKey(item) !== targetKey(target)))} />
      )}
    </section>
  );
}
