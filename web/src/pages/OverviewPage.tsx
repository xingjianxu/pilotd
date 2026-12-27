import { useEffect, useMemo, useState } from "react";
import { Button, Card, DataList, PageLayout, Tag } from "@bixlab/mtone";
import { ArrowDown, ArrowUp, Server } from "lucide-react";
import { ChartPanel } from "../components/charts/ChartPanel";
import { formatChartTime } from "../components/charts/chartDisplay";
import { buildAlignedPair, formatRateDatum, formatPercentDatum, type OverviewState } from "../stores/overviewStore";
import type { NodeOverviewDto } from "../generated";
import "./overview.css";

const SYNC_KEY = "pilotd-overview-sync";
const INIT_GUIDE = "https://xingjianxu.github.io/pilotd/guide/quick-start#token";

type Props = {
  overview: OverviewState;
  onTrendNode: (id: string | null) => void;
  theme: "light" | "dark";
  onOpenNodeDetail: (nodeId: string) => void;
  onOpenTokens: () => void;
};

function sampleStatus(node: NodeOverviewDto, nowMs: number): string | null {
  if (node.last_sample_at_ms === null) return "暂无样本";
  const sysInterval = node.modules.find((m) => m.module_id === "sys")?.active_interval_ms ?? 0;
  if (!node.online || nowMs - node.last_sample_at_ms > Math.max(30_000, 2 * sysInterval)) {
    return `上次采样 ${formatChartTime(node.last_sample_at_ms / 1000)}`;
  }
  return null;
}

export function OverviewPage({ overview, theme, onOpenNodeDetail, onOpenTokens, onTrendNode }: Props) {
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [clockTick, setClockTick] = useState(() => Date.now());

  useEffect(() => {
    const id = window.setInterval(() => setClockTick(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  const effectiveNodeId = overview.nodes.find(({ node_id }) => node_id === selectedNodeId)?.node_id ??
    overview.nodes[0]?.node_id ?? null;

  useEffect(() => {
    onTrendNode(effectiveNodeId);
    return () => onTrendNode(null);
  }, [effectiveNodeId, onTrendNode]);

  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);
  const selectedNode = overview.nodes.find(({ node_id }) => node_id === effectiveNodeId);
  const selectedSeries = selectedNode ? overview.seriesByNode[selectedNode.node_id] : undefined;
  const cpuChartData = useMemo(() => buildAlignedPair(selectedSeries?.cpu ?? [], selectedSeries?.softirq ?? []), [
    selectedSeries?.cpu, selectedSeries?.softirq,
  ]);
  const netChartData = useMemo(() => buildAlignedPair(selectedSeries?.net_tx ?? [], selectedSeries?.net_rx ?? []), [
    selectedSeries?.net_tx, selectedSeries?.net_rx,
  ]);
  const online = overview.nodes.filter(({ online }) => online).length;

  return (
    <PageLayout title="多节点对比总览" actions={(
      <span className="muted tabular overview-count">{online} 个在线 / {overview.nodes.length} 个节点</span>
    )}>
      <div className="page-stack overview-page">
        {overview.nodes.length === 0 ? (
          <Card className="overview-empty">
            {overview.snapshotCount === 0 ? (
              <p className="muted" role="status">等待 Hub 节点快照…</p>
            ) : (
              <>
                <Server size={24} className="overview-empty-icon" aria-hidden="true" />
                <h2>等待首个节点接入</h2>
                <p>为新节点签发 Token，然后按指南安装并启动 Agent。</p>
                <div className="form-row">
                  <Button tone="accent" variant="solid" onClick={onOpenTokens}>签发节点 Token</Button>
                  <a className="overview-guide" href={INIT_GUIDE} target="_blank" rel="noreferrer">查看安装与接入指南</a>
                </div>
              </>
            )}
          </Card>
        ) : (
          <>
            <DataList
              className="overview-list"
              aria-label="节点列表"
              items={overview.nodes}
              getKey={(node) => node.node_id}
              toolbar={(
                <div className="overview-columns overview-list-heading muted" aria-hidden="true">
                  <span>节点</span><span>连接状态</span><span>CPU 使用率</span><span>MEM 占用率</span>
                  <span>发送</span><span>接收</span>
                </div>
              )}
              renderItem={(node) => {
                const freshness = sampleStatus(node, estimatedServerNowMs);
                const selected = node.node_id === effectiveNodeId;
                const network = node.primary_net_if;
                return (
                  <div className="overview-columns overview-list-row tabular" data-trend={selected}>
                    <div className="overview-identity">
                      <Button variant="link" tone="accent" className="overview-node-name"
                        onClick={() => onOpenNodeDetail(node.node_id)}>
                        {node.node_id}
                      </Button>
                      <div className="overview-node-meta muted">
                        {selected && <span className="overview-current-trend">当前趋势</span>}
                        {network && <span title="主网卡">{network.iface}</span>}
                      </div>
                    </div>
                    <div className="overview-node-state">
                      <div>
                        <Tag tone={node.online ? "success" : "warning"}>{node.online ? "在线" : "离线"}</Tag>
                        {node.online && node.backfilling && <Tag tone="warning">补传中</Tag>}
                      </div>
                      {freshness && <span className="muted overview-node-freshness">{freshness}</span>}
                    </div>
                    <div className="overview-value">
                      <span className="overview-value-label muted">CPU 使用率</span>
                      <strong>{formatPercentDatum(node.cpu_utilization)}</strong>
                    </div>
                    <div className="overview-value">
                      <span className="overview-value-label muted">MEM 占用率</span>
                      <strong>{formatPercentDatum(node.mem_used_pct)}</strong>
                    </div>
                    <div className="overview-value">
                      <span className="overview-value-label muted">发送</span>
                      <strong className="overview-rate">
                        <ArrowUp className="overview-tx" size={14} aria-hidden="true" />
                        {network ? formatRateDatum(network.tx_bytes_per_sec) : "—"}
                      </strong>
                    </div>
                    <div className="overview-value">
                      <span className="overview-value-label muted">接收</span>
                      <strong className="overview-rate">
                        <ArrowDown className="overview-rx" size={14} aria-hidden="true" />
                        {network ? formatRateDatum(network.rx_bytes_per_sec) : "—"}
                      </strong>
                    </div>
                  </div>
                );
              }}
            />
            <section aria-label="节点趋势" className="page-stack">
              <div className="overview-trend-toolbar">
                <h2 className="section-title">节点趋势</h2>
                {overview.nodes.length > 1 && (
                  <label className="overview-trend muted">
                    趋势节点
                    <select className="detail-select" value={effectiveNodeId ?? ""}
                      onChange={(event) => setSelectedNodeId(event.target.value)}>
                      {overview.nodes.map(({ node_id }) => <option key={node_id}>{node_id}</option>)}
                    </select>
                  </label>
                )}
              </div>
              <div className="charts-grid">
                <ChartPanel key={`cpu:${effectiveNodeId}`} title="CPU 与 SoftIRQ 时间占比"
                  labels={["CPU", "SoftIRQ"]} unit="%" theme={theme} syncKey={SYNC_KEY} data={cpuChartData}
                  context={`节点: ${effectiveNodeId}`} />
                <ChartPanel key={`net:${effectiveNodeId}`} title="主网卡吞吐"
                  labels={["↑ 发送", "↓ 接收"]} unit="B/s" theme={theme} syncKey={SYNC_KEY} data={netChartData}
                  context={`主网卡: ${selectedSeries?.primary_iface ?? selectedNode?.primary_net_if?.iface ?? "—"}`} />
              </div>
            </section>
          </>
        )}
      </div>
    </PageLayout>
  );
}
