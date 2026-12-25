import type uPlot from "uplot";
import type {
  MetricDatumDto,
  NodeOverviewDto,
  NodeSeriesDto,
  OverviewSnapshotDto,
  SeriesPointDto,
  StorageSummaryDto,
} from "../generated";

const MAX_LIVE_POINTS = 300;

export type OverviewState = {
  serverTimeMs: number;
  receivedAtMs: number;
  nodes: NodeOverviewDto[];
  seriesByNode: Record<string, NodeSeriesDto>;
  storage: StorageSummaryDto | null;
  snapshotCount: number;
  deltaCount: number;
};

export function initialOverviewState(): OverviewState {
  return {
    serverTimeMs: Date.now(),
    receivedAtMs: Date.now(),
    nodes: [],
    seriesByNode: {},
    storage: null,
    snapshotCount: 0,
    deltaCount: 0,
  };
}

export function mergeSeriesDedup(
  existing: SeriesPointDto[],
  incoming: SeriesPointDto[],
): SeriesPointDto[] {
  const byTs = new Map<number, SeriesPointDto>();
  for (const p of existing) {
    byTs.set(p.ts_ms, p);
  }
  for (const p of incoming) {
    byTs.set(p.ts_ms, p);
  }
  const sorted = Array.from(byTs.values()).sort((a, b) => a.ts_ms - b.ts_ms);
  if (sorted.length > MAX_LIVE_POINTS) {
    return sorted.slice(sorted.length - MAX_LIVE_POINTS);
  }
  return sorted;
}

export function applySnapshot(prev: OverviewState, snapshot: OverviewSnapshotDto): OverviewState {
  const seriesByNode: Record<string, NodeSeriesDto> = {};
  for (const s of snapshot.series) {
    const old = prev.seriesByNode[s.node_id];
    seriesByNode[s.node_id] = old
      ? {
          node_id: s.node_id,
          primary_iface: s.primary_iface ?? old.primary_iface,
          cpu: mergeSeriesDedup(old.cpu, s.cpu),
          softirq: mergeSeriesDedup(old.softirq, s.softirq),
          net_rx: mergeSeriesDedup(old.net_rx, s.net_rx),
          net_tx: mergeSeriesDedup(old.net_tx, s.net_tx),
        }
      : {
          node_id: s.node_id,
          primary_iface: s.primary_iface,
          cpu: mergeSeriesDedup([], s.cpu),
          softirq: mergeSeriesDedup([], s.softirq),
          net_rx: mergeSeriesDedup([], s.net_rx),
          net_tx: mergeSeriesDedup([], s.net_tx),
        };
  }
  const nodes = [...snapshot.nodes].sort((a, b) => a.node_id.localeCompare(b.node_id));
  return {
    serverTimeMs: snapshot.server_time_ms,
    receivedAtMs: Date.now(),
    nodes,
    seriesByNode,
    storage: snapshot.storage,
    snapshotCount: prev.snapshotCount + 1,
    deltaCount: prev.deltaCount,
  };
}

export function applyDelta(
  prev: OverviewState,
  serverTimeMs: number,
  node: NodeOverviewDto,
  points: NodeSeriesDto,
  storage: StorageSummaryDto,
): OverviewState {
  const byId = new Map<string, NodeOverviewDto>();
  for (const n of prev.nodes) {
    byId.set(n.node_id, n);
  }
  byId.set(node.node_id, node);
  const nodes = Array.from(byId.values()).sort((a, b) => a.node_id.localeCompare(b.node_id));

  const oldSeries = prev.seriesByNode[points.node_id];
  const mergedSeries: NodeSeriesDto = oldSeries
    ? {
        node_id: points.node_id,
        primary_iface: points.primary_iface ?? oldSeries.primary_iface,
        cpu: mergeSeriesDedup(oldSeries.cpu, points.cpu),
        softirq: mergeSeriesDedup(oldSeries.softirq, points.softirq),
        net_rx: mergeSeriesDedup(oldSeries.net_rx, points.net_rx),
        net_tx: mergeSeriesDedup(oldSeries.net_tx, points.net_tx),
      }
    : {
        node_id: points.node_id,
        primary_iface: points.primary_iface,
        cpu: mergeSeriesDedup([], points.cpu),
        softirq: mergeSeriesDedup([], points.softirq),
        net_rx: mergeSeriesDedup([], points.net_rx),
        net_tx: mergeSeriesDedup([], points.net_tx),
      };

  return {
    serverTimeMs,
    receivedAtMs: Date.now(),
    nodes,
    seriesByNode: {
      ...prev.seriesByNode,
      [points.node_id]: mergedSeries,
    },
    storage,
    snapshotCount: prev.snapshotCount,
    deltaCount: prev.deltaCount + 1,
  };
}

export function buildAlignedPair(
  s1: SeriesPointDto[],
  s2: SeriesPointDto[],
  scale = 1,
): uPlot.AlignedData {
  const tsSet = new Set<number>();
  const m1 = new Map<number, number | null>();
  const m2 = new Map<number, number | null>();

  for (const p of s1) {
    const sec = Math.floor(p.ts_ms / 1000);
    tsSet.add(sec);
    m1.set(sec, p.quality === "ok" && p.value !== null ? p.value * scale : null);
  }
  for (const p of s2) {
    const sec = Math.floor(p.ts_ms / 1000);
    tsSet.add(sec);
    m2.set(sec, p.quality === "ok" && p.value !== null ? p.value * scale : null);
  }

  const xs = Array.from(tsSet).sort((a, b) => a - b);
  if (xs.length === 0) {
    return [[], [], []];
  }
  const y1 = xs.map((t) => (m1.has(t) ? m1.get(t)! : null));
  const y2 = xs.map((t) => (m2.has(t) ? m2.get(t)! : null));
  return [xs, y1, y2];
}

export function formatQualityLabel(quality: string): string {
  switch (quality) {
    case "counter_reset":
      return "计数重置";
    case "gap":
      return "数据缺口";
    case "clock_anomaly":
      return "时钟异常";
    default:
      return "无数据";
  }
}

export function formatPercentDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  return `${datum.value.toFixed(1)}%`;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes.toFixed(0)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatRateDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  const v = datum.value;
  if (v === 0) return "0 B/s";
  if (v < 1024) return `${v.toFixed(0)} B/s`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KiB/s`;
  return `${(v / (1024 * 1024)).toFixed(2)} MiB/s`;
}

export function formatDataAge(lastSampleAtMs: number | null, estimatedServerNowMs: number): string {
  if (lastSampleAtMs === null) return "无样本";
  const ageSec = Math.max(0, Math.floor((estimatedServerNowMs - lastSampleAtMs) / 1000));
  if (ageSec < 60) return `${ageSec}s 前`;
  const min = Math.floor(ageSec / 60);
  const rem = ageSec % 60;
  return `${min}m ${rem}s 前`;
}

export function formatMsDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  return `${datum.value.toFixed(datum.value >= 100 ? 0 : 1)} ms`;
}

export function formatLossPpmDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  return `${(datum.value / 10_000).toFixed(2)}%`;
}

export function formatCountDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  return datum.value.toFixed(0);
}

export function formatPpsDatum(datum: MetricDatumDto): string {
  if (datum.quality !== "ok" || datum.value === null) {
    return formatQualityLabel(datum.quality);
  }
  return `${datum.value.toFixed(datum.value >= 100 ? 0 : 1)} pkt/s`;
}

export function formatDurationSecs(secs: number | null | undefined): string {
  if (secs === null || secs === undefined) return "—";
  const d = Math.floor(secs / 86_400);
  const h = Math.floor((secs % 86_400) / 3_600);
  const m = Math.floor((secs % 3_600) / 60);
  const s = Math.floor(secs % 60);
  if (d > 0) return `${d}d ${h}h ${m}m`;
  if (h > 0) return `${h}h ${m}m ${s}s`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

export function formatModuleStateLabel(state: string): string {
  switch (state) {
    case "ok":
      return "正常";
    case "disabled":
      return "已禁用";
    case "unauthorized":
      return "未授权";
    case "unsupported":
      return "不支持";
    case "permission_denied":
      return "权限不足";
    case "degraded":
      return "降级";
    case "error":
      return "采集失败";
    default:
      return "无数据";
  }
}

export function formatCoverageLabel(coverage: string): string {
  switch (coverage) {
    case "full":
      return "完整";
    case "partial":
      return "部分覆盖";
    case "unknown":
      return "覆盖未知";
    case "unavailable":
      return "不可用";
    default:
      return "未上报";
  }
}

export function formatAttributionRatio(ratio: number | null | undefined): string {
  if (ratio === null || ratio === undefined || Number.isNaN(ratio)) {
    return "无数据";
  }
  return `${(ratio * 100).toFixed(1)}%`;
}

export function formatDomainEvidenceLabel(evidence: string): string {
  switch (evidence) {
    case "dns_answer":
      return "DNS 应答";
    case "tls_sni":
      return "TLS SNI";
    case "merged":
      return "维度归并（估算）";
    case "shared_ip":
      return "共享 IP";
    case "expired":
      return "映射过期";
    case "encrypted_dns":
      return "加密 DNS";
    case "ech":
      return "TLS ECH";
    case "quic":
      return "QUIC";
    case "proxy_reuse":
      return "代理复用";
    case "no_evidence":
      return "无证据";
    case "none":
      return "无";
    default:
      return evidence || "无证据";
  }
}

export function formatDirectionLabel(direction: string): string {
  switch (direction) {
    case "upload":
      return "上行 (upload)";
    case "download":
      return "下行 (download)";
    case "ingress":
      return "入站 (ingress)";
    case "egress":
      return "出站 (egress)";
    default:
      return direction || "全部";
  }
}
