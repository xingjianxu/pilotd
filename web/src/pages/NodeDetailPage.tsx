import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type uPlot from "uplot";
import { Alert, Button, Card, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { fetchNodeHistory } from "../api/client";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type {
  ActiveLeaseDto,
  FlowEntryDto,
  FlowSnapshotDto,
  HistoryPointDto,
  HistoryQueryResponseDto,
  InterfaceInfoDto,
  NeighborEntryDto,
  NodeTopologyDto,
  RouteEntryDto,
  WireGuardPeerDto,
} from "../generated";
import {
  buildAlignedPair,
  formatBytes,
  formatDataAge,
  formatPercentDatum,
  type OverviewState,
} from "../stores/overviewStore";

const SYNC_KEY = "pilotd-detail-sync";
const MAX_RENDER_FLOWS = 500;

type DetailSubTab = "metrics" | "flows" | "topology";
type RangePreset = "live" | "1h" | "24h" | "7d" | "30d" | "1y";

function formatNeighborState(state: number): string {
  if (state & 0x80) return "PERMANENT";
  if (state & 0x02) return "REACHABLE";
  if (state & 0x04) return "STALE";
  if (state & 0x08) return "DELAY";
  if (state & 0x10) return "PROBE";
  if (state & 0x01) return "INCOMPLETE";
  if (state & 0x20) return "FAILED";
  if (state & 0x40) return "NOARP";
  return String(state);
}

const RANGE_OPTIONS: { key: RangePreset; label: string; spanMs: number }[] = [
  { key: "live", label: "实时", spanMs: 0 },
  { key: "1h", label: "1小时", spanMs: 3_600_000 },
  { key: "24h", label: "24小时", spanMs: 24 * 3_600_000 },
  { key: "7d", label: "7天", spanMs: 7 * 24 * 3_600_000 },
  { key: "30d", label: "30天", spanMs: 30 * 24 * 3_600_000 },
  { key: "1y", label: "1年", spanMs: 365 * 24 * 3_600_000 },
];

type Props = {
  nodeId: string;
  overview: OverviewState;
  liveFlow: FlowSnapshotDto | null;
  topology: NodeTopologyDto | null;
  leases: ActiveLeaseDto[];
  theme: "light" | "dark";
  historyMode: boolean;
  flowPaused: boolean;
  subTab: DetailSubTab;
  onBack: () => void;
  onHistoryModeChange: (history: boolean) => void;
  onSubTabChange: (tab: DetailSubTab) => void;
  onFlowPausedChange: (paused: boolean) => void;
};

function buildHistoryPair(
  p1: HistoryPointDto[],
  p2: HistoryPointDto[],
  field: "weighted_mean" | "effective_rate_per_sec",
  scale: number,
  granularityMs: number,
): uPlot.AlignedData {
  const m1 = new Map<number, number | null>();
  const m2 = new Map<number, number | null>();
  const tsSet = new Set<number>();

  for (const p of p1) {
    const sec = Math.floor(p.bucket_start_ms / 1000);
    tsSet.add(sec);
    const v = p[field];
    m1.set(sec, v !== null && p.sample_count > 0 ? v * scale : null);
  }
  for (const p of p2) {
    const sec = Math.floor(p.bucket_start_ms / 1000);
    tsSet.add(sec);
    const v = p[field];
    m2.set(sec, v !== null && p.sample_count > 0 ? v * scale : null);
  }
  if (tsSet.size === 0) return [[], [], []];
  const sorted = Array.from(tsSet).sort((a, b) => a - b);
  const stepSec = Math.max(1, Math.floor(granularityMs / 1000));
  const xs: number[] = [];
  const y1: (number | null)[] = [];
  const y2: (number | null)[] = [];
  for (let i = 0; i < sorted.length; i++) {
    const t = sorted[i];
    if (i > 0 && t - sorted[i - 1] > stepSec * 1.5) {
      xs.push(sorted[i - 1] + stepSec);
      y1.push(null);
      y2.push(null);
    }
    xs.push(t);
    y1.push(m1.has(t) ? m1.get(t)! : null);
    y2.push(m2.has(t) ? m2.get(t)! : null);
  }
  return [xs, y1, y2];
}

export function NodeDetailPage({
  nodeId,
  overview,
  liveFlow,
  topology,
  leases,
  theme,
  historyMode,
  flowPaused,
  subTab,
  onBack,
  onHistoryModeChange,
  onSubTabChange,
  onFlowPausedChange,
}: Props) {
  const [clockTick, setClockTick] = useState(() => Date.now());
  const [cpuReadout, setCpuReadout] = useState("游标：—");
  const [netReadout, setNetReadout] = useState("游标：—");
  const [flowFilter, setFlowFilter] = useState("");
  const [routeFilter, setRouteFilter] = useState("");
  const [frozenFlow, setFrozenFlow] = useState<FlowSnapshotDto | null>(null);
  const [rangePreset, setRangePreset] = useState<RangePreset>("live");
  const [customRange, setCustomRange] = useState<{ startMs: number; endMs: number } | null>(null);
  const [historyData, setHistoryData] = useState<HistoryQueryResponseDto | null>(null);
  const [historyError, setHistoryError] = useState<string | null>(null);

  const cpuChartRef = useRef<ChartHandle | null>(null);
  const netChartRef = useRef<ChartHandle | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => setClockTick(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (!historyMode && rangePreset !== "live") {
      setRangePreset("live");
      setCustomRange(null);
    } else if (historyMode && rangePreset === "live") {
      setRangePreset("1h");
    }
  }, [historyMode, rangePreset]);

  const loadHistory = useCallback(
    async (startMs: number, endMs: number) => {
      setHistoryError(null);
      try {
        const res = await fetchNodeHistory(nodeId, {
          metricIds: [
            "sys.cpu.utilization",
            "sys.cpu.softirq_pct",
            "net_if.rx_bytes_rate",
            "net_if.tx_bytes_rate",
          ],
          startMs,
          endMs,
          maxPoints: 300,
        });
        setHistoryData(res);
      } catch (err) {
        setHistoryError(err instanceof Error ? err.message : "历史查询失败");
      }
    },
    [nodeId],
  );

  useEffect(() => {
    if (!historyMode) return;
    if (customRange) {
      void loadHistory(customRange.startMs, customRange.endMs);
      return;
    }
    const opt = RANGE_OPTIONS.find((r) => r.key === rangePreset && r.spanMs > 0);
    const span = opt?.spanMs ?? 3_600_000;
    const endMs = Date.now() + 10_000;
    void loadHistory(endMs - span, endMs);
  }, [historyMode, rangePreset, customRange, loadHistory]);

  const node = useMemo(
    () => overview.nodes.find((n) => n.node_id === nodeId) ?? null,
    [overview.nodes, nodeId],
  );
  const selectedSeries = overview.seriesByNode[nodeId];
  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);

  const cpuChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const s1 =
        historyData.series.find((s) => s.metric_id === "sys.cpu.utilization")?.points ?? [];
      const s2 =
        historyData.series.find((s) => s.metric_id === "sys.cpu.softirq_pct")?.points ?? [];
      return buildHistoryPair(s1, s2, "weighted_mean", 1, historyData.granularity_ms);
    }
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.cpu, selectedSeries.softirq, 1);
  }, [historyMode, historyData, selectedSeries]);

  const netChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const rxList = historyData.series.filter((s) => s.metric_id === "net_if.rx_bytes_rate");
      const txList = historyData.series.filter((s) => s.metric_id === "net_if.tx_bytes_rate");
      const iface = selectedSeries?.primary_iface;
      const rx =
        (iface
          ? rxList.find((s) => s.labels_json.includes(`"${iface}"`))
          : rxList.find((s) => !s.labels_json.includes('"lo"'))) ?? rxList[0];
      const tx =
        (iface
          ? txList.find((s) => s.labels_json.includes(`"${iface}"`))
          : txList.find((s) => !s.labels_json.includes('"lo"'))) ?? txList[0];
      return buildHistoryPair(
        rx?.points ?? [],
        tx?.points ?? [],
        "effective_rate_per_sec",
        1 / 1024,
        historyData.granularity_ms,
      );
    }
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.net_rx, selectedSeries.net_tx, 1 / 1024);
  }, [historyMode, historyData, selectedSeries]);

  useEffect(() => {
    cpuChartRef.current?.setData(cpuChartData);
  }, [cpuChartData]);

  useEffect(() => {
    netChartRef.current?.setData(netChartData);
  }, [netChartData]);

  const handleSelectRange = (preset: RangePreset) => {
    setCustomRange(null);
    setRangePreset(preset);
    onHistoryModeChange(preset !== "live");
  };

  const handleZoomRange = useCallback(
    (startMs: number, endMs: number) => {
      if (endMs - startMs < 10_000) return;
      onHistoryModeChange(true);
      setCustomRange({ startMs, endMs });
    },
    [onHistoryModeChange],
  );

  const onCpuCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setCpuReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setCpuReadout(
      `${label} · CPU ${v1 !== null ? `${v1.toFixed(1)}%` : "无数据"} · SoftIRQ ${v2 !== null ? `${v2.toFixed(1)}%` : "无数据"}`,
    );
  }, []);

  const onNetCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setNetReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setNetReadout(
      `${label} · RX ${v1 !== null ? `${v1.toFixed(1)} KiB/s` : "无数据"} · TX ${v2 !== null ? `${v2.toFixed(1)} KiB/s` : "无数据"}`,
    );
  }, []);

  const displayedFlow = flowPaused ? frozenFlow : liveFlow;

  const handleTogglePause = () => {
    if (!flowPaused) {
      setFrozenFlow(liveFlow);
      onFlowPausedChange(true);
    } else {
      setFrozenFlow(null);
      onFlowPausedChange(false);
    }
  };

  const filteredEntries = useMemo(() => {
    const entries = displayedFlow?.entries ?? [];
    const q = flowFilter.trim().toLowerCase();
    const matched = q
      ? entries.filter((e) => {
          const isSnat = Boolean(e.nat_src_ip);
          const isDnat = Boolean(e.nat_dst_ip);
          const natTag = `${isSnat ? "snat nat" : ""} ${isDnat ? "dnat nat" : ""}`;
          const natSrc = e.nat_src_ip ? `${e.nat_src_ip}:${e.nat_src_port}` : "";
          const natDst = e.nat_dst_ip ? `${e.nat_dst_ip}:${e.nat_dst_port}` : "";
          const text =
            `${e.src_ip}:${e.src_port} ${e.dst_ip}:${e.dst_port} ${natSrc} ${natDst} ${natTag} ${e.tcp_state} ${e.proto}`.toLowerCase();
          return text.includes(q);
        })
      : entries;
    return matched.slice(0, MAX_RENDER_FLOWS);
  }, [displayedFlow, flowFilter]);

  const flowColumns: DataTableColumn<FlowEntryDto>[] = useMemo(
    () => [
      {
        key: "src",
        title: "源地址",
        dataIndex: "src_ip",
        width: 170,
        render: (_v, row) => <span className="tabular">{`${row.src_ip}:${row.src_port}`}</span>,
      },
      {
        key: "dst",
        title: "目的地址",
        dataIndex: "dst_ip",
        width: 170,
        render: (_v, row) => <span className="tabular">{`${row.dst_ip}:${row.dst_port}`}</span>,
      },
      {
        key: "nat",
        title: "NAT 映射",
        dataIndex: "nat_src_ip",
        width: 220,
        render: (_v, row) => {
          const parts: string[] = [];
          if (row.nat_src_ip) parts.push(`SNAT ${row.nat_src_ip}:${row.nat_src_port}`);
          if (row.nat_dst_ip) parts.push(`DNAT ${row.nat_dst_ip}:${row.nat_dst_port}`);
          return parts.length > 0 ? (
            <span className="tabular">{parts.join(" · ")}</span>
          ) : (
            <span className="muted">-</span>
          );
        },
      },
      {
        key: "proto",
        title: "协议/状态",
        dataIndex: "tcp_state",
        width: 140,
        render: (_v, row) => (
          <Tag>{`${row.proto === 6 ? "TCP" : row.proto === 17 ? "UDP" : row.proto} · ${row.tcp_state || "-"}`}</Tag>
        ),
      },
      {
        key: "pkts",
        title: "报文 (去/回)",
        dataIndex: "packets_orig",
        width: 130,
        render: (_v, row) => (
          <span className="tabular">
            {row.acct_available ? `${row.packets_orig} / ${row.packets_reply}` : "无计数"}
          </span>
        ),
      },
      {
        key: "bytes",
        title: "字节 (去/回)",
        dataIndex: "bytes_orig",
        width: 165,
        render: (_v, row) => (
          <span className="tabular">
            {row.acct_available
              ? `${formatBytes(row.bytes_orig)} / ${formatBytes(row.bytes_reply)}`
              : "无计数"}
          </span>
        ),
      },
    ],
    [],
  );

  const filteredRoutes = useMemo(() => {
    const routes = topology?.routes ?? [];
    const q = routeFilter.trim().toLowerCase();
    return q
      ? routes.filter((r) =>
          `${r.dst_ip}/${r.prefix_len} ${r.gateway_ip} ${r.out_iface} ${r.table_id}`
            .toLowerCase()
            .includes(q),
        )
      : routes;
  }, [topology, routeFilter]);

  const ifaceColumns: DataTableColumn<InterfaceInfoDto>[] = useMemo(
    () => [
      { key: "name", title: "接口", dataIndex: "name", width: 130 },
      { key: "ifindex", title: "ifindex", dataIndex: "ifindex", width: 70 },
      {
        key: "kind",
        title: "类型",
        dataIndex: "kind",
        width: 100,
        render: (_v, r) => r.kind || "-",
      },
      {
        key: "parent",
        title: "父接口",
        dataIndex: "parent_iface",
        width: 110,
        render: (_v, r) => r.parent_iface || "-",
      },
      {
        key: "vlan",
        title: "VLAN",
        dataIndex: "vlan_id",
        width: 75,
        render: (_v, r) => (r.vlan_id > 0 ? String(r.vlan_id) : "-"),
      },
      {
        key: "mtu",
        title: "MTU",
        dataIndex: "mtu",
        width: 70,
        render: (_v, r) => (r.mtu > 0 ? String(r.mtu) : "-"),
      },
      {
        key: "state",
        title: "状态",
        dataIndex: "operstate",
        width: 90,
        render: (_v, r) => <Tag>{r.operstate || "unknown"}</Tag>,
      },
      {
        key: "pppoe",
        title: "PPPoE 在线",
        dataIndex: "pppoe_uptime_secs",
        width: 100,
        render: (_v, r) => (r.pppoe_uptime_secs !== null ? `${r.pppoe_uptime_secs}s` : "-"),
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 150,
        render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
      },
    ],
    [],
  );

  const wgColumns: DataTableColumn<WireGuardPeerDto>[] = useMemo(
    () => [
      { key: "iface", title: "接口", dataIndex: "iface", width: 90 },
      {
        key: "pubkey",
        title: "公钥",
        dataIndex: "public_key_b64",
        width: 340,
        render: (_v, r) => (
          <span className="tabular" style={{ wordBreak: "break-all" }}>
            {r.public_key_b64}
          </span>
        ),
      },
      {
        key: "endpoint",
        title: "端点",
        dataIndex: "endpoint_ip",
        width: 170,
        render: (_v, r) => (
          <span className="tabular">
            {r.endpoint_ip ? `${r.endpoint_ip}:${r.endpoint_port}` : "-"}
          </span>
        ),
      },
      {
        key: "handshake",
        title: "最近握手",
        dataIndex: "latest_handshake_sec",
        width: 155,
        render: (_v, r) =>
          r.latest_handshake_sec > 0
            ? new Date(r.latest_handshake_sec * 1000).toLocaleString()
            : "从未",
      },
      {
        key: "bytes",
        title: "RX / TX",
        dataIndex: "rx_bytes",
        width: 155,
        render: (_v, r) => (
          <span className="tabular">{`${formatBytes(r.rx_bytes)} / ${formatBytes(r.tx_bytes)}`}</span>
        ),
      },
    ],
    [],
  );

  const routeColumns: DataTableColumn<RouteEntryDto>[] = useMemo(
    () => [
      {
        key: "dst",
        title: "目的网段",
        dataIndex: "dst_ip",
        width: 175,
        render: (_v, r) => <span className="tabular">{`${r.dst_ip}/${r.prefix_len}`}</span>,
      },
      {
        key: "gw",
        title: "网关",
        dataIndex: "gateway_ip",
        width: 145,
        render: (_v, r) => <span className="tabular">{r.gateway_ip || "-"}</span>,
      },
      {
        key: "iface",
        title: "出口",
        dataIndex: "out_iface",
        width: 110,
        render: (_v, r) => r.out_iface || "-",
      },
      { key: "metric", title: "Metric", dataIndex: "metric", width: 85 },
      { key: "table", title: "表ID", dataIndex: "table_id", width: 75 },
    ],
    [],
  );

  const neighborColumns: DataTableColumn<NeighborEntryDto>[] = useMemo(
    () => [
      {
        key: "ip",
        title: "IP",
        dataIndex: "ip",
        width: 160,
        render: (_v, r) => <span className="tabular">{r.ip}</span>,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 160,
        render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
      },
      { key: "iface", title: "接口", dataIndex: "iface", width: 110 },
      {
        key: "state",
        title: "状态",
        dataIndex: "state",
        width: 120,
        render: (_v, r) => <Tag>{formatNeighborState(r.state)}</Tag>,
      },
    ],
    [],
  );

  const effectiveLeases = leases.length > 0 ? leases : (node?.active_leases ?? []);
  const memStats = overview.storage;

  return (
    <div style={{ display: "grid", gap: 12 }}>
      <Card>
        <div className="section-header">
          <div className="topbar-group">
            <Button size="small" onClick={onBack}>
              返回总览
            </Button>
            <h2 className="section-title">{`节点详情 · ${nodeId}`}</h2>
            <Tag>{node?.online ? "在线" : "离线"}</Tag>
            {node && (
              <span className="muted tabular">
                {`${node.hostname || "-"} · ${node.arch || "-"} · 数据年龄 ${formatDataAge(node.last_sample_at_ms, estimatedServerNowMs)} · CPU ${formatPercentDatum(node.cpu_utilization)}`}
              </span>
            )}
          </div>
          <div className="topbar-group">
            <Button
              size="small"
              aria-pressed={!historyMode}
              onClick={() => handleSelectRange("live")}
            >
              实时图表
            </Button>
            <Button
              size="small"
              aria-pressed={historyMode}
              onClick={() => handleSelectRange(rangePreset === "live" ? "1h" : rangePreset)}
            >
              历史查询（不提频）
            </Button>
          </div>
        </div>

        <div className="module-badges tabular">
          {RANGE_OPTIONS.map((opt) => (
            <Button
              key={opt.key}
              size="small"
              aria-pressed={!customRange && rangePreset === opt.key}
              onClick={() => handleSelectRange(opt.key)}
            >
              {opt.label}
            </Button>
          ))}
          {customRange && (
            <Button size="small" onClick={() => setCustomRange(null)}>
              重置缩放
            </Button>
          )}
          {effectiveLeases.length === 0 ? (
            <span className="muted">当前无活跃提频租约</span>
          ) : (
            effectiveLeases.map((l) => (
              <Tag key={l.lease_id}>
                {l.accepted
                  ? `提频 ${l.module_id} ${l.effective_interval_ms}ms (x${l.subscriber_count}${l.effective_include_details ? " · 明细" : ""})`
                  : `拒绝 ${l.module_id}: ${l.reason || "受限"}`}
              </Tag>
            ))
          )}
          {historyMode && historyData && (
            <>
              <Tag>{`数据源 ${historyData.source_tier}`}</Tag>
              <Tag>{`粒度 ${Math.round(historyData.granularity_ms / 1000)}s`}</Tag>
              {historyData.pending_recompute && <Tag>待修正重算</Tag>}
              {historyData.gaps.length > 0 && <Tag>{`缺口 ${historyData.gaps.length}`}</Tag>}
            </>
          )}
          {memStats && (
            <Tag>
              {`Hub 内存 ${formatBytes(memStats.realtime_memory_bytes)} / 峰值 ${formatBytes(memStats.realtime_peak_memory_bytes)}`}
            </Tag>
          )}
          {memStats && memStats.slow_client_disconnects > 0 && (
            <Tag>{`慢客户端断开 ${memStats.slow_client_disconnects}`}</Tag>
          )}
        </div>
        {historyError && <Alert tone="error" title={historyError} style={{ marginTop: 8 }} />}
      </Card>

      <div className="charts-grid">
        <Card>
          <div className="cursor-bar tabular">
            <span>
              {historyMode && historyData
                ? `历史趋势（${historyData.source_tier} · ${Math.round(historyData.granularity_ms / 1000)}s · 未申请租约）`
                : "实时提频模式"}
            </span>
            <span>{cpuReadout}</span>
          </div>
          <UPlotBridge
            ref={cpuChartRef}
            title="CPU 与 SoftIRQ 时间占比 (%)"
            labels={["CPU", "SoftIRQ"]}
            unit="%"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={cpuChartData}
            onCursorReadout={onCpuCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>

        <Card>
          <div className="cursor-bar tabular">
            <span>{`主网卡: ${selectedSeries?.primary_iface ?? "无"}`}</span>
            <span>{netReadout}</span>
          </div>
          <UPlotBridge
            ref={netChartRef}
            title="主网卡吞吐 (KiB/s)"
            labels={["RX", "TX"]}
            unit=" KiB/s"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={netChartData}
            onCursorReadout={onNetCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>
      </div>

      <Card>
        <div className="section-header">
          <div className="topbar-group">
            <Button
              size="small"
              aria-pressed={subTab === "metrics"}
              onClick={() => onSubTabChange("metrics")}
            >
              模块状态
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "flows"}
              onClick={() => onSubTabChange("flows")}
            >
              实时连接明细
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "topology"}
              onClick={() => onSubTabChange("topology")}
            >
              网络与拓扑
            </Button>
          </div>
          {subTab === "flows" && (
            <div className="topbar-group">
              <Button size="small" onClick={handleTogglePause}>
                {flowPaused ? "恢复明细" : "暂停明细"}
              </Button>
              <Input
                aria-label="筛选连接明细"
                placeholder="筛选 IP / 端口 / 状态"
                value={flowFilter}
                onChange={(e) => setFlowFilter(e.target.value)}
                style={{ width: 220 }}
              />
            </div>
          )}
          {subTab === "topology" && (
            <Input
              aria-label="筛选路由"
              placeholder="筛选目的 / 网关 / 接口 / 表ID"
              value={routeFilter}
              onChange={(e) => setRouteFilter(e.target.value)}
              style={{ width: 240 }}
            />
          )}
        </div>

        {subTab === "metrics" ? (
          <div className="module-badges tabular">
            {(node?.modules ?? []).length === 0 ? (
              <span className="muted">暂无模块上报</span>
            ) : (
              (node?.modules ?? []).map((m) => (
                <Tag key={m.module_id}>
                  {`${m.module_id}:${m.state} · ${m.active_interval_ms}ms · ${m.samples_emitted} 样本`}
                </Tag>
              ))
            )}
          </div>
        ) : subTab === "flows" ? (
          <div style={{ display: "grid", gap: 10 }}>
            {flowPaused && (
              <Alert tone="info" title="已冻结快照：已释放明细订阅，本地筛选基于冻结数据，图表继续按策略提频。" />
            )}
            <div className="module-badges tabular">
              {displayedFlow ? (
                <>
                  <Tag>{`快照 #${displayedFlow.snapshot_id}`}</Tag>
                  <Tag>{`覆盖 ${displayedFlow.aggregation_coverage}`}</Tag>
                  <Tag>{`扫描 ${displayedFlow.total_scanned} · 显示 ${filteredEntries.length}`}</Tag>
                  {displayedFlow.display_truncated && <Tag>已截断显示</Tag>}
                  {displayedFlow.scan_incomplete && <Tag>扫描未完整</Tag>}
                  {displayedFlow.filter_scope && <Tag>{displayedFlow.filter_scope}</Tag>}
                  {displayedFlow.tcp_state_counts.map((s) => (
                    <Tag key={s.state}>{`${s.state}:${s.count}`}</Tag>
                  ))}
                  {displayedFlow.client_active_flows.slice(0, 8).map((c) => (
                    <Tag key={`cli-${c.client_ip}`}>
                      {`终端 ${c.client_ip}:${c.active_flows}${c.truncated ? "+" : ""}`}
                    </Tag>
                  ))}
                </>
              ) : (
                <span className="muted">
                  {historyMode ? "历史查询模式下不拉取实时连接明细" : "等待连接明细快照（需节点允许 allow_conntrack_details）"}
                </span>
              )}
            </div>
            <DataTable<FlowEntryDto>
              rowKey={(row, idx) =>
                `${row.src_ip}:${row.src_port}-${row.dst_ip}:${row.dst_port}-${row.nat_src_ip ?? ""}:${row.nat_src_port}-${row.nat_dst_ip ?? ""}:${row.nat_dst_port}-${row.proto}-${idx ?? 0}`
              }
              size="small"
              pagination={false}
              columns={flowColumns}
              dataSource={filteredEntries}
              scroll={{ x: 1020 }}
            />
          </div>
        ) : (
          <div style={{ display: "grid", gap: 12 }}>
            {topology && (topology.coverage !== "full" || topology.degraded_reason) && (
              <Alert
                tone="info"
                title={`拓扑采集降级（${topology.coverage}）：${topology.degraded_reason || "部分数据不可用"}`}
              />
            )}
            <div className="module-badges tabular">
              {topology ? (
                <>
                  <Tag>{`快照 #${topology.snapshot_seq}`}</Tag>
                  <Tag>{`覆盖 ${topology.coverage}`}</Tag>
                  <Tag>{`接口 ${topology.interfaces.length}`}</Tag>
                  <Tag>{`WireGuard ${topology.wg_peers.length}`}</Tag>
                  <Tag>{`路由 ${filteredRoutes.length} / ${topology.routes.length}`}</Tag>
                  <Tag>{`邻居 ${topology.neighbors.length}`}</Tag>
                </>
              ) : (
                <span className="muted">等待网络拓扑快照...</span>
              )}
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                网络接口
              </h3>
              <DataTable<InterfaceInfoDto>
                rowKey={(r) => `${r.name}-${r.ifindex}`}
                size="small"
                pagination={false}
                columns={ifaceColumns}
                dataSource={topology?.interfaces ?? []}
                scroll={{ x: 900 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                WireGuard Peers
              </h3>
              <DataTable<WireGuardPeerDto>
                rowKey={(r) => `${r.iface}-${r.public_key_b64}`}
                size="small"
                pagination={false}
                columns={wgColumns}
                dataSource={topology?.wg_peers ?? []}
                scroll={{ x: 910 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                路由表
              </h3>
              <DataTable<RouteEntryDto>
                rowKey={(r, idx) =>
                  `${r.table_id}-${r.dst_ip}/${r.prefix_len}-${r.gateway_ip}-${r.out_iface}-${r.metric}-${idx ?? 0}`
                }
                size="small"
                pagination={false}
                columns={routeColumns}
                dataSource={filteredRoutes}
                scroll={{ x: 640 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                邻居表
              </h3>
              <DataTable<NeighborEntryDto>
                rowKey={(r) => `${r.iface}-${r.ip}`}
                size="small"
                pagination={false}
                columns={neighborColumns}
                dataSource={topology?.neighbors ?? []}
                scroll={{ x: 580 }}
              />
            </div>
          </div>
        )}
      </Card>
    </div>
  );
}
