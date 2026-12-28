import { DetailTable, type DetailColumn } from "../components/DetailTable";
import { DeviceAddress } from "../components/DeviceAddress";
import type { WireGuardPeerDto } from "../generated";
import { formatBytes } from "../stores/overviewStore";
import { TopologySection } from "./TopologySnapshot";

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

export function WireGuardPanel({ peers }: { peers: WireGuardPeerDto[] }) {
  return <TopologySection id="wireguard" title="WireGuard 对端" count={peers.length}>
    <DetailTable rowKey={r => `${r.iface}-${r.public_key_b64}`} columns={wgColumns} dataSource={peers} width={910} />
  </TopologySection>;
}
