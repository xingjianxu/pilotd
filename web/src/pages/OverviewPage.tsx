import { formatSpeed } from "../bytes";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button, Card, DataList, PageLayout, Tag } from "@bixlab/mtone";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import { buildAlignedPair, formatRateDatum, formatPercentDatum, type OverviewState } from "../stores/overviewStore";

const SYNC_KEY = "pilotd-overview-sync";

type Props = {
  overview: OverviewState;
  onTrendNode: (id: string | null) => void;
  theme: "light" | "dark";
  onOpenNodeDetail: (nodeId: string) => void;
};

export function OverviewPage({ overview, theme, onOpenNodeDetail, onTrendNode }: Props) {
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [clockTick, setClockTick] = useState(() => Date.now());
  const [cpuReadout, setCpuReadout] = useState("游标：—");
  const [netReadout, setNetReadout] = useState("游标：—");

  const cpuChartRef = useRef<ChartHandle | null>(null);
  const netChartRef = useRef<ChartHandle | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => setClockTick(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  const effectiveNodeId = useMemo(() => {
    if (selectedNodeId && overview.nodes.some((n) => n.node_id === selectedNodeId)) {
      return selectedNodeId;
    }
    return overview.nodes[0]?.node_id ?? null;
  }, [overview.nodes, selectedNodeId]);

  useEffect(() => {
    onTrendNode(effectiveNodeId);
    return () => onTrendNode(null);
  }, [effectiveNodeId, onTrendNode]);

  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);

  const selectedSeries = effectiveNodeId ? overview.seriesByNode[effectiveNodeId] : undefined;

  const cpuChartData = useMemo(() => {
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.cpu, selectedSeries.softirq, 1);
  }, [selectedSeries]);

  const netChartData = useMemo(() => {
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.net_rx, selectedSeries.net_tx, 1);
  }, [selectedSeries]);

  useEffect(() => {
    cpuChartRef.current?.setData(cpuChartData);
  }, [cpuChartData]);

  useEffect(() => {
    netChartRef.current?.setData(netChartData);
  }, [netChartData]);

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
      `${label} · RX ${v1 !== null ? formatSpeed(v1) : "无数据"} · TX ${v2 !== null ? formatSpeed(v2) : "无数据"}`,
    );
  }, []);

  return (
    <PageLayout title="多节点对比总览" actions={
      <span className="muted tabular">
        {`节点数: ${overview.nodes.length} · 快照: ${overview.snapshotCount} · 增量: ${overview.deltaCount}`}
      </span>
    }>
      <div className="page-stack">
        <DataList
          aria-label="节点列表"
          items={overview.nodes}
          getKey={(node) => node.node_id}
          empty="暂无节点"
          renderItem={(node) => {
            const sample = node.last_sample_at_ms;
            const stale = sample !== null && (!node.online || node.backfilling || estimatedServerNowMs - sample > Math.max(30_000, 2 * (node.modules.find((m) => m.module_id === "sys")?.active_interval_ms ?? 0)));
            return (
              <div className="overview-node">
                <div className="form-row">
                  <Button variant="link" tone="accent" className="overview-node-name"
                    onClick={() => onOpenNodeDetail(node.node_id)}>
                    {node.node_id}
                  </Button>
                  <Tag tone={node.online ? "success" : "warning"}>{node.online ? "在线" : "离线"}</Tag>
                  {stale && <span className="muted">历史快照 · {new Date(sample).toLocaleString()}</span>}
                </div>
                <div className="overview-metrics tabular">
                  <span><span className="muted">CPU 使用率</span> {formatPercentDatum(node.cpu_utilization)}</span>
                  {node.primary_net_if && <span><span className="muted">{node.primary_net_if.iface}</span> ↓ {formatRateDatum(node.primary_net_if.rx_bytes_per_sec)} · ↑ {formatRateDatum(node.primary_net_if.tx_bytes_per_sec)}</span>}
                  <span><span className="muted">MEM 占用率</span> {formatPercentDatum(node.mem_used_pct)}</span>
                </div>
              </div>
            );
          }}
        />

        {overview.nodes.length > 1 && (
          <label className="overview-trend muted">
            趋势节点
            <select className="detail-select" value={effectiveNodeId ?? ""}
              onChange={(event) => setSelectedNodeId(event.target.value)}>
              {overview.nodes.map(({ node_id }) => <option key={node_id}>{node_id}</option>)}
            </select>
          </label>
        )}
        <div className="charts-grid">
          <Card>
            <div className="cursor-bar tabular">
              <span className="overview-chart-node">{`节点: ${effectiveNodeId ?? "无"}`}</span>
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
            />
          </Card>

          <Card>
            <div className="cursor-bar tabular">
              <span>
                {`主网卡: ${selectedSeries?.primary_iface ?? "无"}`}
              </span>
              <span>{netReadout}</span>
            </div>
            <UPlotBridge
              ref={netChartRef}
              title="主网卡实时吞吐"
              labels={["RX", "TX"]}
              unit="B/s"
              themeKey={theme}
              syncKey={SYNC_KEY}
              initialData={netChartData}
              onCursorReadout={onNetCursor}
            />
          </Card>
        </div>
      </div>
    </PageLayout>
  );
}
