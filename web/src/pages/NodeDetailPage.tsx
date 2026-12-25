import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, Card, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type { ActiveLeaseDto, FlowEntryDto, FlowSnapshotDto } from "../generated";
import {
  buildAlignedPair,
  formatBytes,
  formatDataAge,
  formatPercentDatum,
  type OverviewState,
} from "../stores/overviewStore";

const SYNC_KEY = "pilotd-detail-sync";
const MAX_RENDER_FLOWS = 500;

type DetailSubTab = "metrics" | "flows";

type Props = {
  nodeId: string;
  overview: OverviewState;
  liveFlow: FlowSnapshotDto | null;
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

export function NodeDetailPage({
  nodeId,
  overview,
  liveFlow,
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
  const [frozenFlow, setFrozenFlow] = useState<FlowSnapshotDto | null>(null);

  const cpuChartRef = useRef<ChartHandle | null>(null);
  const netChartRef = useRef<ChartHandle | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => setClockTick(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  const node = useMemo(
    () => overview.nodes.find((n) => n.node_id === nodeId) ?? null,
    [overview.nodes, nodeId],
  );
  const selectedSeries = overview.seriesByNode[nodeId];
  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);

  const cpuChartData = useMemo(() => {
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.cpu, selectedSeries.softirq, 1);
  }, [selectedSeries]);

  const netChartData = useMemo(() => {
    if (!selectedSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedSeries.net_rx, selectedSeries.net_tx, 1 / 1024);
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
          const text =
            `${e.src_ip}:${e.src_port} ${e.dst_ip}:${e.dst_port} ${e.tcp_state} ${e.proto}`.toLowerCase();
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
          <span className="tabular">{`${row.packets_orig} / ${row.packets_reply}`}</span>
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
              onClick={() => onHistoryModeChange(false)}
            >
              实时图表
            </Button>
            <Button
              size="small"
              aria-pressed={historyMode}
              onClick={() => onHistoryModeChange(true)}
            >
              历史查询（不提频）
            </Button>
          </div>
        </div>

        <div className="module-badges tabular">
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
          {memStats && (
            <Tag>
              {`Hub 内存 ${formatBytes(memStats.realtime_memory_bytes)} / 峰值 ${formatBytes(memStats.realtime_peak_memory_bytes)}`}
            </Tag>
          )}
          {memStats && memStats.slow_client_disconnects > 0 && (
            <Tag>{`慢客户端断开 ${memStats.slow_client_disconnects}`}</Tag>
          )}
        </div>
      </Card>

      <div className="charts-grid">
        <Card>
          <div className="cursor-bar tabular">
            <span>{historyMode ? "历史查询模式（未申请租约）" : "实时提频模式"}</span>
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
            <span>{`主网卡: ${selectedSeries?.primary_iface ?? "无"}`}</span>
            <span>{netReadout}</span>
          </div>
          <UPlotBridge
            ref={netChartRef}
            title="主网卡实时吞吐 (KiB/s)"
            labels={["RX", "TX"]}
            unit=" KiB/s"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={netChartData}
            onCursorReadout={onNetCursor}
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
        ) : (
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
                </>
              ) : (
                <span className="muted">
                  {historyMode ? "历史查询模式下不拉取实时连接明细" : "等待连接明细快照（需节点允许 allow_conntrack_details）"}
                </span>
              )}
            </div>
            <DataTable<FlowEntryDto>
              rowKey={(row) =>
                `${row.src_ip}:${row.src_port}-${row.dst_ip}:${row.dst_port}-${row.proto}`
              }
              size="small"
              pagination={false}
              columns={flowColumns}
              dataSource={filteredEntries}
              scroll={{ x: 820 }}
            />
          </div>
        )}
      </Card>
    </div>
  );
}
