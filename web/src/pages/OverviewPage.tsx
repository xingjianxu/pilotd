import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button, Card, DataTable, Tag, type DataTableColumn } from "@bixlab/mtone";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type { ActiveLeaseDto, NodeOverviewDto } from "../generated";
import {
  buildAlignedPair,
  formatBytes,
  formatDataAge,
  formatLossPpmDatum,
  formatModuleStateLabel,
  formatMsDatum,
  formatPercentDatum,
  formatRateDatum,
  type OverviewState,
} from "../stores/overviewStore";

const SYNC_KEY = "pilotd-overview-sync";

type Props = {
  overview: OverviewState;
  leasesByNode?: Record<string, ActiveLeaseDto[]>;
  theme: "light" | "dark";
  onOpenNodeDetail?: (nodeId: string) => void;
};

export function OverviewPage({ overview, leasesByNode, theme, onOpenNodeDetail }: Props) {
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

  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);

  const selectedSeries = effectiveNodeId ? overview.seriesByNode[effectiveNodeId] : undefined;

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

  const columns: DataTableColumn<NodeOverviewDto>[] = useMemo(
    () => [
      {
        key: "node_id",
        title: "节点",
        dataIndex: "node_id",
        width: 190,
        render: (_v, row) => (
          <div
            className={row.node_id === effectiveNodeId ? "cell-stack row-selected" : "cell-stack"}
            style={{ cursor: "pointer" }}
            onClick={() => setSelectedNodeId(row.node_id)}
          >
            <span>{row.node_id}</span>
            <span className="muted">{`${row.hostname || "-"} · ${row.arch || "-"}`}</span>
          </div>
        ),
      },
      {
        key: "online",
        title: "状态",
        dataIndex: "online",
        width: 96,
        render: (_v, row) => (
          <Tag>{row.online ? "在线" : "离线"}</Tag>
        ),
      },
      {
        key: "age",
        title: "数据年龄",
        dataIndex: "last_sample_at_ms",
        width: 150,
        render: (_v, row) => {
          const ageText = formatDataAge(row.last_sample_at_ms, estimatedServerNowMs);
          const stale =
            !row.online ||
            row.backfilling ||
            (row.last_sample_at_ms !== null && estimatedServerNowMs - row.last_sample_at_ms > 30_000);
          return (
            <div className="cell-stack tabular">
              <span>{ageText}</span>
              {stale && row.last_sample_at_ms !== null && <span className="muted">历史快照</span>}
              {row.backfilling && row.buffer && (
                <span className="muted">
                  {`补传积压 ${row.buffer.buffered_batches} 批 (${Math.round(row.buffer.oldest_batch_age_ms / 1000)}s)`}
                </span>
              )}
              {row.buffer && (row.buffer.evicted_batches > 0 || row.buffer.dropped_oversize_samples > 0) && (
                <span className="muted">
                  {`淘汰 ${row.buffer.evicted_batches} · 超限丢弃 ${row.buffer.dropped_oversize_samples}`}
                </span>
              )}
            </div>
          );
        },
      },
      {
        key: "cpu",
        title: "CPU",
        dataIndex: "cpu_utilization",
        width: 96,
        render: (_v, row) => <span className="tabular">{formatPercentDatum(row.cpu_utilization)}</span>,
      },
      {
        key: "softirq",
        title: "SoftIRQ",
        dataIndex: "softirq_pct",
        width: 96,
        render: (_v, row) => <span className="tabular">{formatPercentDatum(row.softirq_pct)}</span>,
      },
      {
        key: "mem",
        title: "内存",
        dataIndex: "mem_used_pct",
        width: 155,
        render: (_v, row) => (
          <div className="cell-stack tabular">
            <span>{formatPercentDatum(row.mem_used_pct)}</span>
            {row.mem_used_bytes.quality === "ok" &&
              row.mem_used_bytes.value !== null &&
              row.mem_total_bytes.quality === "ok" &&
              row.mem_total_bytes.value !== null && (
                <span className="muted">
                  {`${formatBytes(row.mem_used_bytes.value)} / ${formatBytes(row.mem_total_bytes.value)}`}
                </span>
              )}
          </div>
        ),
      },
      {
        key: "net",
        title: "主网卡速率",
        dataIndex: "primary_net_if",
        width: 210,
        render: (_v, row) => {
          const p = row.primary_net_if;
          if (!p) return <span className="muted">无数据</span>;
          return (
            <div className="cell-stack tabular">
              <span>{`${p.iface} (${p.operstate})`}</span>
              <span className="muted">
                {`RX ${formatRateDatum(p.rx_bytes_per_sec)} · TX ${formatRateDatum(p.tx_bytes_per_sec)}`}
              </span>
            </div>
          );
        },
      },
      {
        key: "conntrack",
        title: "Conntrack",
        dataIndex: "conntrack",
        width: 145,
        render: (_v, row) => {
          const ct = row.conntrack;
          if (!ct) return <span className="muted">无数据</span>;
          if (!ct.capacity_available) {
            return (
              <div className="cell-stack">
                <Tag>{formatModuleStateLabel(ct.module_state)}</Tag>
                {ct.reason && <span className="muted">{ct.reason}</span>}
              </div>
            );
          }
          return (
            <div className="cell-stack tabular">
              <span>{formatPercentDatum(ct.utilization_pct)}</span>
              <span className="muted">
                {`${ct.count.value?.toFixed(0) ?? "—"} / ${ct.max.value?.toFixed(0) ?? "—"}`}
              </span>
            </div>
          );
        },
      },
      {
        key: "probe",
        title: "探测 RTT",
        dataIndex: "probes",
        width: 170,
        render: (_v, row) => {
          const probes = row.probes ?? [];
          if (probes.length === 0) {
            const mod = row.modules.find((m) => m.module_id === "probe");
            return (
              <span className="muted">
                {mod ? formatModuleStateLabel(mod.state) : "无数据"}
              </span>
            );
          }
          const primary = probes[0];
          const rttText = formatMsDatum(primary.rtt_ms);
          const lossText =
            primary.loss_ppm.quality === "ok" && primary.loss_ppm.value !== null
              ? formatLossPpmDatum(primary.loss_ppm)
              : null;
          return (
            <div className="cell-stack tabular">
              <span>{`${rttText}${lossText ? ` · 丢包 ${lossText}` : ""}`}</span>
              <span className="muted">
                {`${primary.protocol} ${primary.target}${probes.length > 1 ? ` (+${probes.length - 1})` : ""}`}
              </span>
            </div>
          );
        },
      },
      {
        key: "modules",
        title: "模块 / 提频",
        dataIndex: "modules",
        width: 220,
        render: (_v, row) => {
          const leases = leasesByNode?.[row.node_id] ?? row.active_leases ?? [];
          return (
            <div className="module-badges">
              {row.modules.length === 0 ? (
                <span className="muted">—</span>
              ) : (
                row.modules.map((m) => (
                  <Tag key={m.module_id}>{`${m.module_id}:${m.state}`}</Tag>
                ))
              )}
              {leases.map((l) => (
                <Tag key={l.lease_id}>
                  {l.accepted
                    ? `提频 ${l.module_id} ${l.effective_interval_ms}ms`
                    : `租约拒绝 ${l.module_id}`}
                </Tag>
              ))}
              {onOpenNodeDetail && (
                <Button size="small" onClick={() => onOpenNodeDetail(row.node_id)}>
                  详情
                </Button>
              )}
            </div>
          );
        },
      },
    ],
    [effectiveNodeId, estimatedServerNowMs, leasesByNode, onOpenNodeDetail],
  );

  return (
    <div style={{ display: "grid", gridTemplateColumns: "minmax(0, 1fr)", gap: 12, minWidth: 0 }}>
      <Card>
        <div className="section-header">
          <h2 className="section-title">多节点对比总览</h2>
          <span className="muted tabular">
            {`节点数: ${overview.nodes.length} · 快照: ${overview.snapshotCount} · 增量: ${overview.deltaCount}`}
          </span>
        </div>
        <DataTable<NodeOverviewDto>
          rowKey="node_id"
          size="small"
          pagination={false}
          columns={columns}
          dataSource={overview.nodes}
          scroll={{ x: 1380 }}
        />
      </Card>

      <div className="charts-grid">
        <Card>
          <div className="cursor-bar tabular">
            <span>{`节点: ${effectiveNodeId ?? "无"}`}</span>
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
    </div>
  );
}
