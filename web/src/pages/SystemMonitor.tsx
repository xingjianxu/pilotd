import { formatSpeed } from "../bytes";
import { useEffect, useMemo, useRef, useState, type ComponentType } from "react";
import { Alert, Button, Card } from "@bixlab/mtone";
import type uPlot from "uplot";
import { fetchNodeHistory, requestJson } from "../api/client";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type { HistoryQueryResponseDto, MonitorWindowDto } from "../generated";

type Point = { time: number; value: number | null };
export type MonitorSeries = { metricId: string; labels: Record<string, string>; points: Point[] };
export type MonitorProps = { series: MonitorSeries[]; theme: "light" | "dark"; live: boolean; selectHistory?: (key: string) => void; historyKey?: string };
export type Monitor = {
  id: string;
  title: string;
  metrics: string[];
  Panel: ComponentType<MonitorProps>;
  historyKey?: (row: MonitorSeries) => string;
};

type Data = { series: MonitorSeries[]; note: string };
type Range = { startMs: number; endMs: number };

function withGaps(points: Point[], step: (i: number) => number) {
  const result: Point[] = [];
  points.forEach((p, i) => {
    if (i > 0 && p.time - points[i - 1].time > step(i - 1) * 1.5) {
      result.push({ time: points[i - 1].time + 1, value: null });
    }
    result.push(p);
  });
  return result;
}

function realtime(data: MonitorWindowDto): Data {
  const times = data.timestamps_ms;
  const last = times.at(-1);
  const stale = last != null && data.server_time_ms - last > Math.max(10_000, 2 * (data.intervals_ms.at(-1) ?? 0));
  const series = data.series.map((row) => {
    const points = withGaps(times.map((time, i) => ({ time, value: row.values[i] })),
      (i) => data.intervals_ms[i] || 1000);
    if (stale) points.push({ time: data.server_time_ms, value: null });
    return { metricId: row.metric_id, labels: JSON.parse(row.labels_json), points };
  });
  const note = [
    last && `采样 ${new Date(last).toLocaleString("zh-CN", { hour12: false })}`,
    stale && "数据已过期", data.truncated && "序列已截断", data.provisional && "包含待提交样本",
  ].filter(Boolean).join(" · ");
  return { series, note };
}

function historical(data: HistoryQueryResponseDto): Data {
  const series = data.series.filter((row) => row.points.length).map((row) => {
    const points = row.points.map((p) => ({
      time: p.bucket_start_ms,
      value: !p.sample_count ? null
        : row.metric_id === "sys.hwmon.alarm" ? p.max_val
        : !p.covered_duration_ms ? null
        : row.metric_id.endsWith("_rate") ? p.effective_rate_per_sec : p.weighted_mean,
    }));
    return {
      metricId: row.metric_id, labels: JSON.parse(row.labels_json),
      points: withGaps(points, () => data.granularity_ms),
    };
  });
  const note = [
    `历史 · 每 ${data.granularity_ms / 1000} 秒一桶`,
    data.pending_recompute && "待修正重算", data.gaps.length > 0 && `缺口 ${data.gaps.length}`,
    data.series.some((s) => s.metric_id !== "sys.hwmon.alarm" && s.points.some((p) => p.coverage_ratio < 1)) && "部分时段覆盖不完整",
  ].filter(Boolean).join(" · ");
  return { series, note };
}

type Props = {
  monitor: Monitor;
  nodeId: string;
  theme: MonitorProps["theme"];
  hidden: boolean;
  online: boolean;
  spanMs: number;
  range: Range | null;
  reason?: string;
};

export function SystemMonitor({ monitor, nodeId, theme, hidden, online, spanMs, range, reason }: Props) {
  const [data, setData] = useState<Data>();
  const [error, setError] = useState<string>();
  const [retry, setRetry] = useState(0);
  const [selection, selectHistory] = useState("");
  const [historyKey, setHistoryKey] = useState("");
  const live = !spanMs && !range;
  useEffect(() => {
    if (hidden) return;
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number | undefined;
    const path = `/api/v1/nodes/${encodeURIComponent(nodeId)}/monitors/${monitor.id}`;
    async function history(period: Range) {
      const query = (metricIds: string[], labelsJson?: string) => fetchNodeHistory(nodeId, {
        metricIds, ...period, labelsJson, maxPoints: 300, signal,
      });
      if (!monitor.historyKey) return historical(await query(monitor.metrics));
      const catalog = await requestJson<MonitorWindowDto>(
        `${path}/catalog?start_ms=${period.startMs}&end_ms=${period.endMs}`, { signal });
      const entries = realtime(catalog).series;
      const keys = entries.map(monitor.historyKey);
      const key = keys.includes(selection) ? selection : keys[0];
      const rows = entries.filter((_, i) => keys[i] !== key);
      const requests = new Map<string, string[]>();
      catalog.series.forEach((s, i) => {
        if (keys[i] !== key) return;
        // Disk metrics share a label set. Each hwmon attribute can have a distinct limit.
        if (monitor.id === "disk-io") requests.set(s.labels_json, monitor.metrics);
        else requests.set(s.labels_json, [...(requests.get(s.labels_json) ?? []), s.metric_id]);
      });
      let note = "历史 · 暂无数据";
      const notes = new Set<string>();
      for (const [labels, ids] of requests) {
        const result = historical(await query(ids, labels));
        for (const item of result.note.split(" · ")) notes.add(item);
        rows.push(...result.series);
      }
      if (notes.size) note = [...notes].join(" · ");
      if (!signal.aborted) setHistoryKey(key ?? "");
      return { series: rows, note: catalog.truncated ? note + " · 序列已截断" : note };
    }
    async function load() {
      const endMs = Date.now();
      try {
        const result = live
          ? realtime(await requestJson<MonitorWindowDto>(path, { signal }))
          : await history(range ?? { startMs: endMs - spanMs, endMs });
        if (signal.aborted) return;
        setData(result);
        setError(undefined);
      } catch (err) {
        if (!signal.aborted) setError(err instanceof Error ? err.message : "请求失败");
      } finally {
        if (live && online && !signal.aborted) timer = window.setTimeout(load, 1000);
      }
    }
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [nodeId, hidden, live, online, monitor, spanMs, range, retry, selection]);

  return <section aria-label={monitor.title}>
    <div className="section-header">
      <h3 className="section-title">{monitor.title}</h3>
      <span className="muted tabular">{data?.note}</span>
    </div>
    {!online && <Alert tone="info" title="节点离线，显示已有采样" />}
    {live && reason && <p className="muted">sys · {reason}</p>}
    {error && <div className="topbar-group">
      <Alert tone="error" title={`查询失败 · ${error}`} />
      <Button size="small" onClick={() => setRetry((r) => r + 1)}>重试</Button>
    </div>}
    {!data ? !error && "正在加载…" : <>
      {!data.series.some((s) => s.points.some((p) => p.value != null)) &&
        <Alert tone="info" title="暂无数据，请检查时间范围、Agent 版本与 sys 采集状态" />}
      <monitor.Panel series={data.series} theme={theme} live={live}
        historyKey={historyKey} selectHistory={live ? undefined : selectHistory} />
    </>}
  </section>;
}

type Line = { name: string; series?: MonitorSeries; scale?: number };
type ChartProps = { title: string; unit: string; theme: MonitorProps["theme"]; lines: Line[] };

function align(lines: Line[]): uPlot.AlignedData {
  const times = new Set<number>();
  const maps = lines.map(({ series, scale = 1 }) => {
    const values = new Map<number, number | null>();
    for (const { time, value } of series?.points ?? []) {
      times.add(time);
      values.set(time, value == null ? null : value * scale);
    }
    return values;
  });
  const xs = [...times].sort((a, b) => a - b);
  // UPlotBridge has two required traces and one optional trace.
  if (maps.length === 1) maps.push(new Map());
  return [xs.map((t) => t / 1000), ...maps.map((m) => xs.map((t) => m.get(t) ?? null))];
}

const colors = ["var(--mt-accent-blue)", "var(--mt-accent-teal)", "var(--mt-accent-orange)"];

export function MonitorChart({ lines, ...props }: ChartProps) {
  // Some drivers expose more limits than the bridge's three traces.
  return <>{Array.from({ length: Math.ceil(lines.length / 3) }, (_, i) =>
    <TraceGroup key={i} {...props} lines={lines.slice(i * 3, i * 3 + 3)} />)}</>;
}

function TraceGroup({ title, unit, theme, lines }: ChartProps) {
  const ref = useRef<ChartHandle>(null);
  const [cursor, setCursor] = useState<number | null>(null);
  const aligned = useMemo(() => align(lines), [lines]);
  useEffect(() => ref.current?.setData(aligned), [aligned]);
  return <div style={{ minWidth: 0 }}>
    <Card>
      <div className="cursor-bar tabular">
        <strong>{title} {unit && unit !== "B/s" && `(${unit})`}</strong>
        {cursor != null && <span>{new Date(cursor).toLocaleString("zh-CN", { hour12: false })}</span>}
        {lines.map(({ name, series, scale = 1 }, i) => {
          const p = cursor == null ? series?.points.at(-1) : series?.points.find((v) => v.time === cursor);
          return <span key={name}><span style={{ color: colors[i] }}>━ </span>{name} {p?.value == null ? "—"
            : unit === "B/s" ? formatSpeed(p.value * scale) : (p.value * scale).toLocaleString("zh-CN", { maximumFractionDigits: 3 })}</span>;
        })}
      </div>
      <UPlotBridge ref={ref} title="" unit={unit === "B/s" ? unit : ""} themeKey={theme} syncKey="system-monitor"
        labels={[lines[0]?.name ?? "", lines[1]?.name ?? "", lines[2]?.name]}
        initialData={aligned} onCursorReadout={(ts) => setCursor(ts == null ? null : Math.round(ts * 1000))} />
    </Card>
  </div>;
}
