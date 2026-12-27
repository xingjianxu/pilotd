import { useEffect, useMemo, useState, type ComponentType } from "react";
import { Alert, Button } from "@bixlab/mtone";
import type uPlot from "uplot";
import { formatChartTime, formatChartValue } from "../components/charts/chartDisplay";
import { fetchNodeHistory, requestJson } from "../api/client";
import { ChartPanel } from "../components/charts/ChartPanel";
import type { HistoryQueryResponseDto, MonitorWindowDto } from "../generated";
import "./monitor.css";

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
    last != null && `采样 ${formatChartTime(last / 1000)}`,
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
  const [loadingSelection, setLoadingSelection] = useState(false);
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
      // Keep catalog entries even when an individual history query has no
      // usable points. The selection remains available and faithfully empty.
      const seriesKey = (s: MonitorSeries) => JSON.stringify([s.metricId, s.labels]);
      const rows = new Map(entries.map((entry) => [seriesKey(entry), entry]));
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
        for (const series of result.series) {
          rows.set(seriesKey(series), series);
        }
      }
      if (notes.size) note = [...notes].join(" · ");
      if (!signal.aborted) setHistoryKey(key ?? "");
      return { series: [...rows.values()], note: catalog.truncated ? note + " · 序列已截断" : note };
    }
    async function load() {
      const endMs = Date.now();
      try {
        const result = live
          ? realtime(await requestJson<MonitorWindowDto>(path, { signal }))
          : await history(range ?? { startMs: endMs - spanMs, endMs });
        if (signal.aborted) return;
        setData(result);
        setLoadingSelection(false);
        setError(undefined);
      } catch (err) {
        if (!signal.aborted) {
          setError(err instanceof Error ? err.message : "请求失败");
          setLoadingSelection(false);
        }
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

  return <section className="monitor-stack" aria-label={monitor.title}>
    {(data?.note || (live && reason)) && <div className="monitor-meta muted tabular">
      {data?.note && <span>{data.note}</span>}
      {live && reason && <span>sys · {reason}</span>}
    </div>}
    {!online && <Alert tone="info" title={data ? "节点离线，显示已有采样" : "节点离线"} />}
    {error && <div className="topbar-group">
      <Alert tone="error" title={data ? `刷新失败，保留已有采样 · ${error}` : `查询失败 · ${error}`} />
      <Button size="small" onClick={() => setRetry((r) => r + 1)}>重试</Button>
    </div>}
    {loadingSelection && <p className="muted" role="status">正在查询所选对象，暂时保留原先的图表。</p>}
    {!data ? !error && <p className="muted" role="status">正在加载采样…</p> : <>
      {!data.series.some((s) => s.points.some((p) => p.value != null)) && monitor.id !== "hardware" &&
        <Alert tone="info" title="暂无数据，请检查时间范围、Agent 版本与 sys 采集状态" />}
      <monitor.Panel series={data.series} theme={theme} live={live}
        historyKey={historyKey} selectHistory={live ? undefined : (key) => {
          setLoadingSelection(true);
          if (key === selection) setRetry((r) => r + 1);
          else selectHistory(key);
        }} />
    </>}
  </section>;
}

type Line = { name: string; series?: MonitorSeries; scale?: number; reference?: boolean };
type ChartProps = {
  title: string;
  unit: string;
  theme: MonitorProps["theme"];
  lines: Line[];
  syncKey?: string;
  waitForTrend?: boolean;
  live?: boolean;
  height?: number;
};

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

export function MonitorChart({
  title, unit, theme, lines, syncKey = "system-monitor", waitForTrend = false, live = true, height,
}: ChartProps) {
  const data = useMemo(() => align(lines), [lines]);
  return <ChartPanel title={title} unit={unit} theme={theme} syncKey={syncKey} data={data}
    labels={[lines[0]?.name ?? "", lines[1]?.name ?? "", lines[2]?.name]}
    seriesStyles={lines.map((line, i) => ({ dash: line.reference ? (i === 1 ? [4, 3] : [7, 4]) : undefined }))}
    timeMode={live ? "latest" : "range"} height={height} waitForTrend={waitForTrend}
    waitingLabel="等待后续采样"
    formatValue={(value, unit) => unit === "%" && value != null ? `${value.toFixed(2)}%` : formatChartValue(value, unit)} />;
}
