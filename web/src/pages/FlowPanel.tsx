import { useMemo, useState } from "react";
import { Alert, Button, Input, Tag } from "@bixlab/mtone";
import { DetailTable, type DetailColumn } from "../components/DetailTable";
import { DeviceAddress } from "../components/DeviceAddress";
import type { ActiveLeaseDto, FlowEntryDto, FlowSnapshotDto } from "../generated";
import { formatBytes, formatCoverageLabel } from "../stores/overviewStore";

const MAX_RENDER_FLOWS = 500;

const flowColumns: DetailColumn<FlowEntryDto>[] = [
  {
    key: "src", compact: "label",
    title: "源地址",
    dataIndex: "src_ip",
    width: 170,
    render: (_v, row) => <DeviceAddress reverse ip={row.src_ip} port={row.src_port} />,
  },
  {
    key: "dst", compact: "summary",
    title: "目的地址",
    dataIndex: "dst_ip",
    width: 170,
    render: (_v, row) => <DeviceAddress reverse ip={row.dst_ip} port={row.dst_port} />,
  },
  {
    key: "nat",
    title: "NAT 映射",
    dataIndex: "nat_src_ip",
    width: 220,
    render: (_v, row) => <>
      {row.nat_src_ip && <div>SNAT <DeviceAddress reverse ip={row.nat_src_ip} port={row.nat_src_port} /></div>}
      {row.nat_dst_ip && <div>DNAT <DeviceAddress reverse ip={row.nat_dst_ip} port={row.nat_dst_port} /></div>}
      {!row.nat_src_ip && !row.nat_dst_ip && "—"}
    </>,
  },
  {
    key: "proto", compact: "badge",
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
];

type Props = {
  live: FlowSnapshotDto | null;
  lease?: ActiveLeaseDto;
  paused: boolean;
  onPause: (paused: boolean) => void;
  online: boolean;
  connected: boolean;
};

function matchesFilter(row: FlowEntryDto, query: string) {
  const source = row.nat_src_ip ? `snat nat ${row.nat_src_ip}:${row.nat_src_port}` : "";
  const destination = row.nat_dst_ip ? `dnat nat ${row.nat_dst_ip}:${row.nat_dst_port}` : "";
  const proto = row.proto === 6 ? "tcp" : row.proto === 17 ? "udp" : "";
  return `${row.src_ip}:${row.src_port} ${row.dst_ip}:${row.dst_port} ${source} ${destination} ${row.tcp_state} ${row.proto} ${proto}`
    .toLowerCase().includes(query);
}

function flowKey(row: FlowEntryDto) {
  return JSON.stringify([row.proto, row.src_ip, row.src_port, row.dst_ip, row.dst_port,
    row.nat_src_ip, row.nat_src_port, row.nat_dst_ip, row.nat_dst_port, row.ctmark, row.fwmark]);
}

export function FlowPanel({ live, lease, paused, onPause, online, connected }: Props) {
  const [frozen, setFrozen] = useState<FlowSnapshotDto | null>(null);
  const [filter, setFilter] = useState("");
  const snapshot = paused ? frozen : live;
  const query = filter.toLowerCase().trim();
  const matches = useMemo(() => {
    const entries = snapshot?.entries ?? [];
    return query ? entries.filter(row => matchesFilter(row, query)) : entries;
  }, [snapshot, query]);
  const denied = !paused && lease && (!lease.accepted || !lease.effective_include_details);
  const reason = denied ? lease.reason : snapshot?.filter_scope;
  const warning = !paused && !online ? "节点离线，重新上线后才能查看实时连接。"
    : !paused && !connected ? "与 Hub 的连接已中断，等待恢复。"
    : denied ? "节点未允许查看连接明细，请检查 Agent 的 allow_conntrack_details 策略。"
    : reason?.includes("permission_denied") ? "权限不足，Agent 无法读取连接跟踪表。请检查节点的网络管理权限。"
    : snapshot?.aggregation_coverage === "unavailable" ? "连接跟踪不可用，请检查节点内核的 Conntrack 支持与采集配置。"
    : null;
  const partial = snapshot && (snapshot.scan_incomplete || snapshot.display_truncated || snapshot.aggregation_coverage !== "full");
  return <section className="page-stack" aria-label="连接快照">
    <div className="topbar-group">
      <Button size="small" onClick={() => { setFrozen(paused ? null : live); onPause(!paused); }}>
        {paused ? "恢复明细" : "暂停明细"}
      </Button>
      {!warning && <Input aria-label="筛选连接明细" placeholder="筛选 IP / 端口 / 状态"
        value={filter} onChange={e => setFilter(e.target.value)} />}
      {!warning && filter && <Button size="small" onClick={() => setFilter("")}>清除筛选</Button>}
    </div>
    {paused && <Alert tone="info" title={snapshot
      ? "已冻结快照并释放明细订阅，可继续筛选当前数据。"
      : "明细订阅已暂停。恢复后可接收新快照。"} />}
    {warning ? <>
      <Alert tone="warning" title={warning} />
      {reason && <details className="node-diagnostics"><summary>采集诊断</summary><code>{reason}</code></details>}
    </> : !snapshot ? (
      !paused && <span className="muted" role="status">等待连接明细快照…</span>
    ) : <>
      <div className="module-badges tabular">
        <Tag tone={partial ? "warning" : "success"}>覆盖 {formatCoverageLabel(snapshot.aggregation_coverage)}</Tag>
        <Tag>扫描 {snapshot.total_scanned} · 显示 {Math.min(matches.length, MAX_RENDER_FLOWS)}</Tag>
        {(snapshot.display_truncated || matches.length > MAX_RENDER_FLOWS) && <Tag tone="warning">已截断显示</Tag>}
        {snapshot.scan_incomplete && <Tag tone="warning">扫描未完整</Tag>}
        <span className="muted">快照 #{snapshot.snapshot_id} · {new Date(snapshot.collected_at_ms).toLocaleTimeString("zh-CN", { hour12: false })}</span>
      </div>
      <details className="node-diagnostics">
        <summary>采集范围、TCP 状态与活跃终端</summary>
        <div className="module-badges">
          <code>{snapshot.filter_scope}</code>
          {snapshot.tcp_state_counts.map(s => <Tag key={s.state}>{s.state} {s.count}</Tag>)}
          {snapshot.client_active_flows.slice(0, 8).map(c => <Tag key={c.client_ip}>
            {c.client_ip} · {c.active_flows}{c.truncated ? "+" : ""}
          </Tag>)}
        </div>
      </details>
      {matches.length > 0 ? (
        <DetailTable key={query} rowKey={flowKey} columns={flowColumns}
          dataSource={matches.slice(0, MAX_RENDER_FLOWS)} width={1020} />
      ) : <span role="status" className="muted">
        {query ? "没有匹配的连接" : partial ? "本次采集范围内没有连接记录" : "当前没有活动连接"}
      </span>}
    </>}
  </section>;
}
