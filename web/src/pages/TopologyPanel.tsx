import { useMemo, useState, type ReactNode } from "react";
import { Alert, Input, Tag } from "@bixlab/mtone";
import { DeviceAddress } from "../components/DeviceAddress";
import { DetailTable, type DetailColumn } from "../components/DetailTable";
import type { InterfaceInfoDto, NeighborEntryDto, NodeTopologyDto, RouteEntryDto, WireGuardPeerDto } from "../generated";
import { formatBytes, formatCoverageLabel, formatDurationSecs } from "../stores/overviewStore";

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

const stateNames: Record<string, string> = {
  UP: "已连接", DOWN: "已断开", LOWERLAYERDOWN: "下层链路断开", UNKNOWN: "状态未知",
  DORMANT: "休眠", NOTPRESENT: "设备不存在", TESTING: "检测中",
  PERMANENT: "静态", REACHABLE: "可达", STALE: "待确认", DELAY: "延迟探测",
  PROBE: "探测中", INCOMPLETE: "解析中", FAILED: "解析失败", NOARP: "无需解析",
};

function NetworkState({ code }: { code: string }) {
  const state = code.toUpperCase();
  const tone = ["UP", "REACHABLE"].includes(state) ? "success"
    : ["DOWN", "LOWERLAYERDOWN", "FAILED"].includes(state) ? "warning" : "neutral";
  return <Tag tone={tone} title={code}>{stateNames[state] ?? code}</Tag>;
}

const ifaceColumns: DetailColumn<InterfaceInfoDto>[] = [
  { key: "name", compact: "label", title: "接口", dataIndex: "name", width: 130 },
  { key: "ifindex", title: "ifindex", dataIndex: "ifindex", width: 70 },
  {
    key: "kind", compact: "summary",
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
    key: "mtu", compact: "summary",
    title: "MTU",
    dataIndex: "mtu",
    width: 70,
    render: (_v, r) => (r.mtu > 0 ? String(r.mtu) : "-"),
  },
  {
    key: "state", compact: "badge", rawLabel: "链路原值",
    title: "状态",
    dataIndex: "operstate",
    width: 90,
    render: (_v, r) => <NetworkState code={r.operstate || "unknown"} />,
  },
  {
    key: "pppoe",
    title: "PPPoE 在线",
    dataIndex: "pppoe_uptime_secs",
    width: 110,
    render: (_v, r) => formatDurationSecs(r.pppoe_uptime_secs),
  },
  {
    key: "mac",
    title: "MAC",
    dataIndex: "mac",
    width: 150,
    render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
  },
];

const wgColumns: DetailColumn<WireGuardPeerDto>[] = [
  { key: "iface", compact: "label", title: "接口", dataIndex: "iface", width: 90 },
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
    key: "endpoint", compact: "summary",
    title: "端点",
    dataIndex: "endpoint_ip",
    width: 170,
    render: (_v, r) => (
      <span className="tabular">
        {r.endpoint_ip ? <DeviceAddress ip={r.endpoint_ip} port={r.endpoint_port} /> : "-"}
      </span>
    ),
  },
  {
    key: "handshake", compact: "badge",
    title: "最近握手",
    dataIndex: "latest_handshake_sec",
    width: 155,
    render: (_v, r) =>
      r.latest_handshake_sec > 0
        ? new Date(r.latest_handshake_sec * 1000).toLocaleString()
        : "从未",
  },
  {
    key: "bytes", compact: "summary",
    title: "发送 / 接收",
    dataIndex: "rx_bytes",
    width: 155,
    render: (_v, r) => (
      <span className="tabular">{`${formatBytes(r.tx_bytes)} / ${formatBytes(r.rx_bytes)}`}</span>
    ),
  },
];

const routeColumns: DetailColumn<RouteEntryDto>[] = [
  {
    key: "dst", compact: "label",
    title: "目的网段",
    dataIndex: "dst_ip",
    width: 175,
    render: (_v, r) => <span className="tabular">{`${r.dst_ip}/${r.prefix_len}`}</span>,
  },
  {
    key: "gw", compact: "summary",
    title: "网关",
    dataIndex: "gateway_ip",
    width: 145,
    render: (_v, r) => r.gateway_ip ? <DeviceAddress ip={r.gateway_ip} scope={r.out_iface} /> : "—",
  },
  {
    key: "iface", compact: "badge",
    title: "出口",
    dataIndex: "out_iface",
    width: 110,
    render: (_v, r) => r.out_iface || "-",
  },
  { key: "metric", title: "Metric", dataIndex: "metric", width: 85 },
  { key: "table", title: "表ID", dataIndex: "table_id", width: 75 },
];

const neighborColumns: DetailColumn<NeighborEntryDto>[] = [
  {
    key: "ip", compact: "label",
    title: "设备 / IP",
    dataIndex: "ip",
    width: 160,
    render: (_v, r) => <DeviceAddress ip={r.ip} scope={r.iface} mac={r.mac} />,
  },
  {
    key: "mac",
    title: "MAC",
    dataIndex: "mac",
    width: 160,
    render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
  },
  { key: "iface", compact: "summary", title: "接口", dataIndex: "iface", width: 110 },
  {
    key: "state", compact: "badge", rawLabel: "邻居状态码",
    title: "状态",
    dataIndex: "state",
    width: 120,
    render: (_v, r) => <NetworkState code={formatNeighborState(r.state)} />,
  },
];

function Section({ id, title, count, action, children }: {
  id: string; title: string; count: number; action?: ReactNode; children: ReactNode;
}) {
  return <section className="topology-section" aria-labelledby={id}>
    <div className="section-header">
      <h3 id={id} tabIndex={-1} className="section-title">{title} <span className="muted">{count || "暂无记录"}</span></h3>
      {count > 0 && action}
    </div>
    {count > 0 && children}
  </section>;
}

export function TopologyPanel({ topology, online }: { topology: NodeTopologyDto | null; online: boolean }) {
  const [routeFilter, setRouteFilter] = useState("");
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
  if (!topology) return <span role="status" className="muted">{online ? "等待网络拓扑快照…" : "节点离线，暂无拓扑快照"}</span>;
  const { interfaces, wg_peers: peers, routes, neighbors } = topology;
  const degraded = topology.coverage !== "full" || !!topology.degraded_reason;
  return <div className="page-stack">
    <nav className="network-jumps tabular" aria-label="拓扑分区">
      <a href="#interfaces">接口 <b>{interfaces.length}</b></a>
      <a href="#wireguard">WireGuard <b>{peers.length}</b></a>
      <a href="#routes">路由 <b>{routes.length}</b></a>
      <a href="#neighbors">邻居 <b>{neighbors.length}</b></a>
    </nav>
    <div className="module-badges tabular">
      <Tag tone={degraded ? "warning" : "success"} title={topology.coverage}>覆盖 {formatCoverageLabel(topology.coverage)}</Tag>
      <span className="muted">{online ? "快照" : "离线快照"} #{topology.snapshot_seq} · {new Date(topology.collected_at_ms).toLocaleString("zh-CN", { hour12: false })}</span>
    </div>
    {degraded && <Alert tone="warning" title="拓扑采集不完整，部分接口或路由可能未上报。" />}
    {topology.degraded_reason && <details className="node-diagnostics">
      <summary>采集诊断</summary><code>{topology.degraded_reason}</code>
    </details>}
    <Section id="interfaces" title="网络接口" count={interfaces.length}>
      <DetailTable rowKey={r => `${r.name}-${r.ifindex}`} columns={ifaceColumns} dataSource={interfaces} width={900} />
    </Section>
    <Section id="wireguard" title="WireGuard 对端" count={peers.length}>
      <DetailTable rowKey={r => `${r.iface}-${r.public_key_b64}`} columns={wgColumns} dataSource={peers} width={910} />
    </Section>
    <Section id="routes" title="路由表" count={routes.length}
      action={<Input aria-label="筛选路由" placeholder="筛选目的 / 网关 / 接口 / 表 ID"
        value={routeFilter} onChange={e => setRouteFilter(e.target.value)} />}>
      {routeFilter && <p className="muted" role="status">{filteredRoutes.length ? `匹配 ${filteredRoutes.length} 条路由` : "没有匹配的路由"}</p>}
      {filteredRoutes.length > 0 && <DetailTable key={routeFilter}
        rowKey={r => `${r.table_id}-${r.dst_ip}/${r.prefix_len}-${r.gateway_ip}-${r.out_iface}-${r.metric}`}
        columns={routeColumns} dataSource={filteredRoutes} width={640} />}
    </Section>
    <Section id="neighbors" title="邻居表" count={neighbors.length}>
      <DetailTable rowKey={r => `${r.iface}-${r.ip}`} columns={neighborColumns} dataSource={neighbors} width={580} />
    </Section>
  </div>;
}
