import { useEffect, useMemo, useState } from "react";
import { Alert, Button, Tag } from "@bixlab/mtone";
import { daeErrorLabel, daePath, type DaeSelection, type DaeSelections } from "../../api/dae";
import { fetchNodeHistory, requestJson } from "../../api/client";
import { formatChartTime } from "../../components/charts/chartDisplay";
import type { HistoryPointDto, HistoryQueryResponseDto, MonitorWindowDto } from "../../generated";
import { MonitorChart, type MonitorSeries } from "../SystemMonitor";
import { column, PagedDetailTable as DaeTable } from "../../components/PagedDetailTable";

const LATENCY = "dae.node.latency_ms";
const AVAILABILITY = "dae.node.availability";
const UPLOAD_RATE = "dae.outbound.upload_bytes_rate";
const DOWNLOAD_RATE = "dae.outbound.download_bytes_rate";
const HOUR = 3_600_000;
const RANGES = [[1, "1 小时"], [24, "24 小时"], [168, "7 天"], [720, "30 天"]] as const;

type Result<T> = { data: T; error?: never } | { data?: never; error: string };
type OutboundLabels = { kind: string; outbound: string };
type HealthLabels = { node_id: string; protocol: string; purpose: string; ip_version: string };
type Choice<L> = { value: string; labels: L };

function choices<L>(catalog: MonitorWindowDto | undefined, metrics: string[], valid: (value: unknown) => value is L) {
  const items = new Map<string, Choice<L>>();
  for (const row of catalog?.series ?? []) {
    if (!metrics.includes(row.metric_id)) continue;
    try {
      const labels: unknown = JSON.parse(row.labels_json);
      if (valid(labels)) items.set(row.labels_json, { value: row.labels_json, labels });
    } catch {
      // Ignore rows with unrecognized labels.
    }
  }
  return Array.from(items.values());
}

function isHealthLabels(value: unknown): value is HealthLabels {
  if (!value || typeof value !== "object") return false;
  const labels = value as Partial<HealthLabels>;
  return typeof labels.node_id === "string" && typeof labels.protocol === "string"
    && typeof labels.purpose === "string" && typeof labels.ip_version === "string";
}

function isOutboundLabels(value: unknown): value is OutboundLabels {
  if (!value || typeof value !== "object") return false;
  const labels = value as Partial<OutboundLabels>;
  return typeof labels.outbound === "string" && typeof labels.kind === "string";
}

function valueOf(metric: string, point: HistoryPointDto): number | null {
  if (!point.sample_count) return null;
  // Quality flags are ORed across the bucket. Keep the valid observations and covered time.
  if (metric === LATENCY) return point.weighted_mean;
  if (metric === AVAILABILITY) return point.loss_ppm === null ? null : point.loss_ppm / 10_000;
  return point.covered_duration_ms > 0 ? point.effective_rate_per_sec : null;
}

function historyLine(data: HistoryQueryResponseDto | undefined, id: string): MonitorSeries | undefined {
  if (!data) return undefined;
  const points: MonitorSeries["points"] = [];
  for (const point of data.series.find((series) => series.metric_id === id)?.points ?? []) {
    const last = points.at(-1);
    if (last && point.bucket_start_ms - last.time > data.granularity_ms * 1.5) {
      points.push({ time: last.time + data.granularity_ms, value: null });
    }
    points.push({ time: point.bucket_start_ms, value: valueOf(id, point) });
  }
  return { metricId: id, labels: {}, points };
}

function noteFor(data: HistoryQueryResponseDto | undefined): string {
  if (!data) return "";
  return [
    `每 ${data.granularity_ms / 1000} 秒汇总`,
    data.pending_recompute && "部分样本待重算",
    data.gaps.length > 0 && `采样缺口 ${data.gaps.length} 段`,
    data.series.some((row) => row.metric_id.endsWith("_rate")
      && row.points.some((point) => point.coverage_ratio < 1 || point.quality_flags & (2 | 8 | 16 | 32)))
      && "部分时段覆盖不完整",
  ].filter(Boolean).join(" · ");
}

const selectionColumns = [
  column<DaeSelection>("observed_at_ms", "观察时间", 176, (row) => formatChartTime(row.observed_at_ms / 1000), "label"),
  column<DaeSelection>("group_name", "出站组", 180, (row) => row.group_name || row.group_id, "summary"),
  column<DaeSelection>("protocol", "协议", 78, (row) => row.protocol.toUpperCase(), "badge"),
  column<DaeSelection>("from_node_name", "先前节点", 180, (row) => row.from_node_name || row.from_node_id, "summary"),
  column<DaeSelection>("to_node_name", "当前节点", 180, (row) => row.to_node_name || row.to_node_id, "summary"),
];

export function DaeHistory({ nodeId, theme, hidden, names }: {
  nodeId: string;
  theme: "light" | "dark";
  hidden: boolean;
  names: ReadonlyMap<string, string>;
}) {
  const [hours, setHours] = useState<number>(24);
  const [endMs, setEndMs] = useState(() => Date.now());
  const startMs = endMs - hours * HOUR;
  const [catalog, setCatalog] = useState<Result<MonitorWindowDto>>();
  const [selections, setSelections] = useState<Result<DaeSelections>>();
  const [nodeKey, setNodeKey] = useState("");
  const [outboundKey, setOutboundKey] = useState("");
  const [health, setHealth] = useState<Result<HistoryQueryResponseDto>>();
  const [traffic, setTraffic] = useState<Result<HistoryQueryResponseDto>>();

  useEffect(() => {
    setCatalog(undefined);
    setSelections(undefined);
    if (hidden) return;
    const controller = new AbortController();
    const signal = controller.signal;
    const init = { signal, cache: "no-store" as const };
    const query = `start_ms=${startMs}&end_ms=${endMs}`;
    const path = `/api/v1/nodes/${encodeURIComponent(nodeId)}/monitors/dae/catalog`;
    void requestJson<MonitorWindowDto>(`${path}?${query}`, init).then(
      (data) => { if (!signal.aborted) setCatalog({ data }); },
      (error) => { if (!signal.aborted) setCatalog({ error: daeErrorLabel(error) }); },
    );
    void requestJson<DaeSelections>(`${daePath(nodeId, "selections")}?${query}`, init).then(
      (data) => { if (!signal.aborted) setSelections({ data }); },
      (error) => { if (!signal.aborted) setSelections({ error: daeErrorLabel(error) }); },
    );
    return () => controller.abort();
  }, [nodeId, startMs, endMs, hidden]);

  const healthOptions = useMemo(() => choices(catalog?.data, [LATENCY, AVAILABILITY], isHealthLabels), [catalog]);
  const outboundOptions = useMemo(() => choices(catalog?.data, [UPLOAD_RATE, DOWNLOAD_RATE], isOutboundLabels), [catalog]);
  const selectedHealth = healthOptions.some(({ value }) => value === nodeKey) ? nodeKey : healthOptions[0]?.value ?? "";
  const selectedOutbound = outboundOptions.some(({ value }) => value === outboundKey)
    ? outboundKey : outboundOptions[0]?.value ?? "";

  useEffect(() => {
    setHealth(undefined);
    if (hidden || !selectedHealth) return;
    const controller = new AbortController();
    const signal = controller.signal;
    void fetchNodeHistory(nodeId, {
      metricIds: [LATENCY, AVAILABILITY], labelsJson: selectedHealth, startMs, endMs, signal,
    }).then(
      (data) => { if (!signal.aborted) setHealth({ data }); },
      (error) => { if (!signal.aborted) setHealth({ error: daeErrorLabel(error) }); },
    );
    return () => controller.abort();
  }, [nodeId, selectedHealth, startMs, endMs, hidden]);

  useEffect(() => {
    setTraffic(undefined);
    if (hidden || !selectedOutbound) return;
    const controller = new AbortController();
    const signal = controller.signal;
    void fetchNodeHistory(nodeId, {
      metricIds: [UPLOAD_RATE, DOWNLOAD_RATE], labelsJson: selectedOutbound, startMs, endMs, signal,
    }).then(
      (data) => { if (!signal.aborted) setTraffic({ data }); },
      (error) => { if (!signal.aborted) setTraffic({ error: daeErrorLabel(error) }); },
    );
    return () => controller.abort();
  }, [nodeId, selectedOutbound, startMs, endMs, hidden]);

  function changeRange(nextHours: number, nextEndMs: number) {
    if (nextHours === hours && nextEndMs === endMs) return;
    setCatalog(undefined);
    setSelections(undefined);
    setHealth(undefined);
    setTraffic(undefined);
    setHours(nextHours);
    setEndMs(nextEndMs);
  }

  if (hidden) return null;
  return <section className="page-stack" aria-label="dae 历史">
    <div className="topbar-group">
      <label>时间范围{" "}
        <select className="detail-select" value={hours} onChange={(event) => changeRange(Number(event.target.value), endMs)}>
          {RANGES.map(([value, name]) => <option key={value} value={value}>{name}</option>)}
        </select>
      </label>
      <Button size="small" onClick={() => changeRange(hours, Date.now())}>刷新历史</Button>
      <span className="muted tabular">截至 {formatChartTime(endMs / 1000)}</span>
    </div>
    {catalog?.error && <Alert tone="error" title={`无法读取历史序列 · ${catalog.error}`} />}
    {!catalog && <p className="muted" role="status">正在读取历史序列…</p>}
    {catalog?.data?.truncated && <Alert tone="warning" title="此主机的 dae 历史序列已达上限，新增序列可能没有记录。" />}

    <section className="page-stack" aria-label="代理节点历史">
      <div className="topbar-group">
        <h2 className="section-title">代理节点历史</h2>
        {healthOptions.length > 0 && <select className="detail-select" aria-label="选择历史代理节点与探测类型"
          value={selectedHealth} onChange={(e) => { setHealth(undefined); setNodeKey(e.target.value); }}>
          {healthOptions.map(({ value, labels }) => <option value={value} key={value}>
            {names.get(labels.node_id) ?? labels.node_id} · {labels.protocol.toUpperCase()}
            {labels.purpose === "dns" ? " DNS" : " 数据"} · IPv{labels.ip_version}
          </option>)}
        </select>}
      </div>
      {catalog?.data && !healthOptions.length && <p className="muted">所选区间暂无代理节点采样。</p>}
      {selectedHealth && !health && <p className="muted" role="status">正在读取节点历史…</p>}
      {health?.error && <Alert tone="error" title={health.error} />}
      {health?.data && <>
        <span className="muted">{noteFor(health.data)}。可用率按全局节点的有效探测次数计算。</span>
        <div className="charts-grid">
          <MonitorChart title="探测延迟" unit="ms" theme={theme} syncKey="dae-health" live={false}
            lines={[{ name: "平均延迟", series: historyLine(health.data, LATENCY) }]} />
          <MonitorChart title="探测可用率" unit="%" theme={theme} syncKey="dae-health" live={false}
            lines={[{ name: "可用率", series: historyLine(health.data, AVAILABILITY) }]} />
        </div>
      </>}
    </section>

    <section className="page-stack" aria-label="出站流量历史">
      <div className="topbar-group">
        <h2 className="section-title">出站流量历史</h2>
        {outboundOptions.length > 0 && <select className="detail-select" aria-label="选择历史出站"
          value={selectedOutbound} onChange={(e) => { setTraffic(undefined); setOutboundKey(e.target.value); }}>
          {outboundOptions.map(({ value, labels }) => <option key={value} value={value}>
            {labels.outbound} · {labels.kind}
          </option>)}
        </select>}
      </div>
      {catalog?.data && !outboundOptions.length && <p className="muted">所选区间暂无出站采样。</p>}
      {selectedOutbound && !traffic && <p className="muted" role="status">正在读取出站历史…</p>}
      {traffic?.error && <Alert tone="error" title={traffic.error} />}
      {traffic?.data && <>
        <span className="muted">{noteFor(traffic.data)}。出站计数以 dae 报告为准。</span>
        <MonitorChart title="出站收发速率" unit="B/s" theme={theme} syncKey="dae-traffic" live={false}
          lines={[
            { name: "↑ 发送", series: historyLine(traffic.data, UPLOAD_RATE) },
            { name: "↓ 接收", series: historyLine(traffic.data, DOWNLOAD_RATE) },
          ]} />
      </>}
    </section>

    <section className="page-stack" aria-label="选路切换记录">
      <div className="topbar-group">
        <h2 className="section-title">选路切换记录</h2>
        {selections?.data?.truncated && <Tag tone="warning">记录已截断</Tag>}
      </div>
      <p className="muted dae-note">仅显示 pilotd 在相邻有效采样间观察到的选路变化。</p>
      {!selections && <p className="muted" role="status">正在读取切换记录…</p>}
      {selections?.error && <Alert tone="error" title={selections.error} />}
      {selections?.data && <DaeTable columns={selectionColumns} rows={selections.data.events}
        rowKey={(row) => JSON.stringify([row.observed_at_ms, row.group_id, row.protocol, row.to_node_id])}
        empty="所选区间未观察到出站组切换。" />}
    </section>
  </section>;
}
