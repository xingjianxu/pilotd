import { useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, Card } from "@bixlab/mtone";
import { fetchNodeHistory } from "../api/client";
import type { MemorySeriesDto } from "../generated";
import { MemoryChart, type Range } from "../components/charts/MemoryChart";
import {
  available, historyMemory, liveMemory, memoryIds, swap, swapTotal, total, used, type MemoryData,
} from "../components/charts/memoryData";
import { formatBytes } from "../bytes";
import { formatChartTime } from "../components/charts/chartDisplay";
import "./monitor.css";

const periods = [
  ["过去 24 小时", 1], ["过去 7 天", 7], ["过去 30 天", 30], ["过去 365 天", 365],
] as const;

type Props = {
  nodeId: string;
  online: boolean;
  theme: "light" | "dark";
  hidden: boolean;
  live: boolean;
  onLiveChange: (live: boolean) => void;
  realtime?: MemorySeriesDto;
  failed: boolean;
};

type WindowState = {
  range: Range;
  original: Range;
  data?: MemoryData;
  error?: string;
};

function windows(end = Date.now()): WindowState[] {
  return periods.map(([, days]) => {
    const range = { start: end - days * 86_400_000, end };
    return { range, original: range };
  });
}

export function MemoryPanel({ nodeId, online, theme, hidden, live, onLiveChange, realtime, failed }: Props) {
  const [charts, setCharts] = useState(() => windows());
  const [disabled, setDisabled] = useState(() => new Set([available]));
  const liveData = useMemo(() => live && realtime ? liveMemory(realtime) : null, [live, realtime]);

  useEffect(() => {
    if (hidden || live) return;
    const timer = window.setInterval(() => {
      setCharts((prev) => prev.some((w) => w.range !== w.original || w.error) ? prev : windows());
    }, 300_000);
    return () => window.clearInterval(timer);
  }, [hidden, live]);

  // Preserve other windows (including in-flight queries) when zooming one.
  const pending = useRef(new Map<Range, AbortController>());
  useEffect(() => {
    const active = pending.current;
    return () => {
      for (const controller of active.values()) controller.abort();
      active.clear();
    };
  }, [nodeId, live, hidden]);

  useEffect(() => {
    if (hidden || live) return;
    const active = pending.current;
    for (const [range, controller] of active) {
      // Release a finished slot only once React has committed its result.
      // Otherwise another fast response can schedule the same range twice.
      if (!charts.some((c) => c.range === range && !c.data && !c.error)) {
        controller.abort();
        active.delete(range);
      }
    }
    for (const { range, data, error } of charts) {
      if (active.size >= 2) break;
      if (data || error || active.has(range)) continue;
      const controller = new AbortController();
      active.set(range, controller);
      const finish = (result: Pick<WindowState, "data" | "error">) => {
        if (controller.signal.aborted) return;
        setCharts((prev) => prev.map((c) => c.range === range ? { ...c, ...result } : c));
      };
      fetchNodeHistory(nodeId, {
        metricIds: memoryIds, startMs: range.start, endMs: range.end,
        maxPoints: 365, signal: controller.signal,
      }).then((response) => finish({ data: historyMemory(response) }))
        .catch((e) => finish({ error: e instanceof Error ? e.message : "查询失败" }));
    }
  }, [charts, hidden, live, nodeId]);

  function updateRange(index: number, range: Range | null) {
    setCharts((prev) => prev.map((c, i) => i === index
      ? { original: c.original, range: range ?? c.original }
      : c));
  }

  function toggle(id: string) {
    setDisabled((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  const latest = (live ? liveData : charts[0].data)?.rows.at(-1);
  const val = (id: string) => latest?.samples.get(id)?.value;
  const capacity = val(total);
  const inUse = val(used);
  const avail = val(available);
  const swapBytes = val(swap);
  const swapCapacity = val(swapTotal);
  const chartProps = { theme, disabled, toggle };
  return <section aria-label="节点内存" className="memory-panel monitor-stack">
    <div className="monitor-toolbar memory-toolbar">
      <div className="topbar-group monitor-switches" role="group" aria-label="内存显示模式">
        <Button size="small" aria-pressed={!live} onClick={() => {
          setCharts(windows());
          onLiveChange(false);
        }}>历史四图</Button>
        <Button size="small" aria-pressed={live} onClick={() => onLiveChange(true)}>实时内存</Button>
      </div>
      <div className="monitor-toolbar tabular">
        {latest && <span className="muted">
          {live ? "采样" : "日图末桶均值"} · {formatChartTime(latest.time / 1000)}
        </span>}
        {inUse != null && capacity != null && capacity > 0
          ? <strong>已用 {formatBytes(inUse)} / {formatBytes(capacity)} ({(100 * inUse / capacity).toFixed(1)}%)</strong>
          : capacity != null && <strong>物理内存 {formatBytes(capacity)}</strong>}
        {avail != null && <span className="muted">可用 {formatBytes(avail)}</span>}
        {swapCapacity === 0 ? <span className="muted">未启用 Swap</span>
          : swapCapacity != null && swapBytes != null &&
            <span className="muted">Swap {formatBytes(swapBytes)} / {formatBytes(swapCapacity)}</span>}
      </div>
    </div>
    {!online && <Alert tone="info" title="节点离线，显示已有采样" />}
    {live ? <>
      {failed && <Alert tone="error" title="实时内存刷新失败，正在重试" />}
      {!liveData ? !failed && <p className="muted" role="status">正在加载实时内存…</p> : liveData.rows.some((row) => row.samples.size)
        ? <Card><MemoryChart data={liveData} {...chartProps} /></Card>
        : <p className="muted">暂无实时内存采样</p>}
    </> : <div className="charts-grid">
      {charts.map(({ data, range, error, original }, i) => (
        <Card key={i}>
          <div className="section-header">
            <h4 className="section-title">{periods[i][0]}{range !== original && " · 已放大"}</h4>
            {range !== original && !data?.rows.some((row) => row.samples.size) &&
              <Button size="small" onClick={() => updateRange(i, null)}>恢复范围</Button>}
          </div>
          {error ? <div className="topbar-group">
            <span role="alert">{error}</span>
            <Button size="small" onClick={() => updateRange(i, range)}>重试</Button>
          </div> : !data ? <p className="muted" role="status">正在加载…</p>
            : !data.rows.some((row) => row.samples.size) ? <p className="muted">此范围暂无内存数据</p> :
            <MemoryChart data={data} zoomed={range !== original} onZoom={(r) => updateRange(i, r)} {...chartProps} />}
        </Card>
      ))}
    </div>}
    <details className="monitor-fold">
      <summary>了解内存分层与图表操作</summary>
      <p className="muted">虚线为物理内存总量，红色为额外使用的 Swap。应用及其他按剩余量估算。点击指标切换显隐，拖选图表放大。</p>
    </details>
  </section>;
}
