import { useMemo, useState } from "react";
import { Button, Input, Tag } from "@bixlab/mtone";
import type { DaeConnection, DaeConnectionFilter, DaeConnections as Connections, DaeDiagnostics as Diagnostics,
  DaeDns as Dns, DaeRule } from "../../api/dae";
import { bytes, latency, normalizeDomain, normalizeIp, stateLabel, timeLabel } from "./display";
import { Facts } from "./DaeOverview";
import { column, PagedDetailTable as DaeTable } from "../../components/PagedDetailTable";

export function DaeConnections({ data, initialFilter, nodeNames }: {
  data: Connections;
  initialFilter?: DaeConnectionFilter;
  nodeNames: ReadonlyMap<string, string>;
}) {
  const [filter, setFilter] = useState(initialFilter);
  const [search, setSearch] = useState("");
  const [protocol, setProtocol] = useState("");
  const ips = useMemo(() => new Set(filter && "sourceIps" in filter ? filter.sourceIps.map(normalizeIp) : []), [filter]);
  const domain = filter && "domain" in filter ? normalizeDomain(filter.domain) : "";
  const query = search.trim().toLowerCase();
  const rows = data.rows.filter((row) => {
    if (ips.size && (!row.source_ip || !ips.has(normalizeIp(row.source_ip)))) return false;
    if (domain && normalizeDomain(row.domain ?? "") !== domain) return false;
    if (protocol && row.transport !== protocol) return false;
    return !query || [row.src, row.dst, row.domain, row.outbound, row.node_id,
      row.node_id ? nodeNames.get(row.node_id) : null]
      .some((value) => value?.toLowerCase().includes(query));
  });
  const columns = [
    column<DaeConnection>("domain", "目标域名", 185, (row) => row.domain || "未知", "label"),
    column<DaeConnection>("transport", "协议", 72, (row) => row.transport.toUpperCase(), "badge"),
    column<DaeConnection>("src", "来源", 163, (row) => row.src || row.source_ip || "未知", "summary"),
    column<DaeConnection>("dst", "目的地址", 163, (row) => row.dst || "未知"),
    column<DaeConnection>("outbound", "出站", 144, (row) => row.outbound || row.group_id || "未知", "summary"),
    column<DaeConnection>("node_id", "实际代理节点", 170, (row) => row.node_id
      ? <span title={row.node_id}>{nodeNames.get(row.node_id) ?? row.node_id}</span> : "未知", "summary"),
    column<DaeConnection>("chain_source", "归属依据", 117,
      (row) => row.chain_source === "evaluation" ? "连接记录" : "未知"),
    column<DaeConnection>("state", "状态", 82, (row) => stateLabel(row.state)),
    column<DaeConnection>("upload_bytes", "累计发送", 115, (row) => bytes(row.upload_bytes)),
    column<DaeConnection>("download_bytes", "累计接收", 115, (row) => bytes(row.download_bytes)),
  ];
  return <>
    <div className="topbar-group dae-filters">
      <Input aria-label="筛选代理连接" placeholder="搜索地址、域名、出站或节点"
        value={search} onChange={(event) => setSearch(event.target.value)} />
      <select aria-label="筛选代理连接协议" className="detail-select"
        value={protocol} onChange={(event) => setProtocol(event.target.value)}>
        <option value="">全部协议</option><option value="tcp">TCP</option><option value="udp">UDP</option>
      </select>
    </div>
    {filter && <div className="topbar-group dae-connection-scope">
      <span className="muted">{"domain" in filter ? `域名 ${filter.domain}` : `源 IP ${filter.sourceIps.join("、")}`}</span>
      <Button size="small" onClick={() => setFilter(undefined)}>清除关联筛选</Button>
    </div>}
    <div className="module-badges tabular">
      <Tag>TCP {data.total_tcp}</Tag>
      <Tag>UDP {data.total_udp}</Tag>
      <Tag>匹配 {rows.length} / 快照 {data.rows.length}</Tag>
      {data.visibility && data.visibility !== "full" && <Tag tone="warning">连接可见性 {stateLabel(data.visibility)}</Tag>}
    </div>
    <p className="muted dae-note">仅显示 dae 可见的活跃连接。只有连接本身携带的拨号记录可以确认实际出站节点。</p>
    {ips.size > 0 && <p className="muted dae-note">按当前设备的源 IP 匹配。不同网段复用地址时，请同时核对连接目标。</p>}
    <DaeTable rows={rows} columns={columns} rowKey={(row) => JSON.stringify([row.transport, row.id])}
      empty="本次快照范围内没有匹配的代理连接。" />
  </>;
}

function Rules({ rows, direction }: { rows: DaeRule[]; direction: "dns" | "routing" }) {
  const columns = [
    column<DaeRule>("index", "顺序", 76, undefined, "badge"),
    ...(direction === "dns" ? [column<DaeRule>("direction", "阶段", 98,
      (row) => row.direction === "request" ? "请求" : row.direction === "response" ? "响应" : row.direction, "summary")] : []),
    column<DaeRule>("expression", "匹配条件", 330, (row) => <code>{row.expression || "—"}</code>, "label"),
    column<DaeRule>("action", "动作", 148, undefined, "summary"),
    column<DaeRule>("upstream", direction === "dns" ? "解析上游" : "出站目标", 148, undefined, "summary"),
    column<DaeRule>("kind", "类型", 112),
    ...(direction === "routing" ? [column<DaeRule>("must", "强制匹配", 96,
      (row) => row.must ? "是" : "—")] : []),
  ];
  return <DaeTable rows={rows} columns={columns}
    rowKey={(row) => JSON.stringify([row.direction, row.index, row.expression])}
    empty="本次采集未取得规则条目。" />;
}

type CacheEntry = Dns["entries"][number];
const cacheColumns = [
  column<CacheEntry>("domain", "域名", 215, (row) => row.domain || "未知", "label"),
  column<CacheEntry>("qtype", "记录类型", 98, undefined, "badge"),
  column<CacheEntry>("status", "状态", 114, undefined, "summary"),
  column<CacheEntry>("answers", "应答", 305, (row) => row.answers.join(" · ") || "—", "summary"),
  column<CacheEntry>("expires_at", "过期时间", 168, (row) => timeLabel(row.expires_at)),
];

type DnsRecord = Dns["records"][number];
const logColumns = [
  column<DnsRecord>("domain", "域名", 215, (row) => row.domain || "未知", "label"),
  column<DnsRecord>("qtype", "记录类型", 95, undefined, "badge"),
  column<DnsRecord>("observed_at", "观察时间", 168, (row) => timeLabel(row.observed_at), "summary"),
  column<DnsRecord>("src", "请求来源", 146),
  column<DnsRecord>("status", "状态", 104, undefined, "summary"),
  column<DnsRecord>("upstream", "上游", 136, (row) => row.cached ? "缓存命中" : row.upstream || "未知", "summary"),
  column<DnsRecord>("elapsed_ms", "耗时", 88, (row) => latency(row.elapsed_ms)),
  column<DnsRecord>("answers", "应答", 312, (row) => row.answers.join(" · ") || "—"),
];

export function DaeDns({ data }: { data: Dns }) {
  const [search, setSearch] = useState("");
  const query = normalizeDomain(search);
  const entries = data.entries.filter((row) => !query || row.domain.toLowerCase().includes(query));
  const records = data.records.map((row, index) => ({ ...row, index }))
    .filter((row) => !query || row.domain.toLowerCase().includes(query));
  return <>
    <div className="topbar-group dae-filters">
      <Input aria-label="筛选 DNS 域名" placeholder="筛选缓存与查询域名" value={search}
        onChange={(event) => setSearch(event.target.value)} />
      <Tag>缓存条目 {data.total_entries ?? "—"} / {data.capacity ?? "—"}</Tag>
      <Tag>查询记录 {data.total_records ?? "—"}</Tag>
    </div>
    <section className="page-stack" aria-label="DNS 缓存">
      <h2 className="section-title">DNS 缓存</h2>
      <DaeTable rows={entries} columns={cacheColumns}
        rowKey={(row) => JSON.stringify([row.domain, row.qtype, row.status, row.expires_at])}
        empty="本次采集范围内没有匹配的缓存条目。" />
    </section>
    <section className="page-stack" aria-label="DNS 查询记录">
      <h2 className="section-title">最近 DNS 查询</h2>
      <DaeTable rows={records} columns={logColumns}
        rowKey={(row) => JSON.stringify([row.observed_at, row.domain, row.qtype, row.index])}
        empty="本次采集范围内没有匹配的 DNS 查询记录。" />
    </section>
    <section className="page-stack" aria-label="DNS 分流规则">
      <h2 className="section-title">DNS 分流规则</h2>
      <Rules rows={data.rules} direction="dns" />
    </section>
  </>;
}

type Attachment = NonNullable<Diagnostics["datapath"]>["attachments"][number];
const attachmentColumns = [
  column<Attachment>("name", "程序", 214, undefined, "label"),
  column<Attachment>("interface", "接口", 126, undefined, "summary"),
  column<Attachment>("kind", "类型", 115),
  column<Attachment>("direction", "方向", 86, undefined, "summary"),
  column<Attachment>("hook", "挂载点", 158),
  column<Attachment>("state", "状态", 120, (row) => stateLabel(row.state), "badge"),
];

export function DaeDiagnostics({ data }: { data: Diagnostics }) {
  const path = data.datapath;
  return <>
    <section className="page-stack" aria-label="eBPF 数据路径">
      <h2 className="section-title">eBPF 数据路径</h2>
      {path ? <>
        <Facts values={[
          ["状态", stateLabel(path.state)],
          ["可见性", stateLabel(path.visibility)],
          ["后端", path.backend],
          ["健康状态", stateLabel(path.health)],
          ["程序状态", stateLabel(path.programs)],
          ["挂载状态", stateLabel(path.hooks)],
          ["路由状态", stateLabel(path.routing_state)],
          ["路由代次", path.routing_generation_id],
          ["内核路由纪元", path.epoch],
          ["Map 状态", stateLabel(path.maps_state)],
          ["Map 占用 / 容量", `${path.occupancy ?? "—"} / ${path.capacity ?? "—"}`],
        ]} />
        <DaeTable rows={path.attachments} columns={attachmentColumns}
          rowKey={(row) => JSON.stringify([row.name, row.kind, row.interface, row.direction, row.hook])}
          empty="本次采集未取得 eBPF 挂载条目。" />
      </> : <p className="muted">数据路径诊断暂不可用。</p>}
    </section>
    <section className="page-stack" aria-label="路由规则">
      <div className="topbar-group">
        <h2 className="section-title">路由规则</h2>
        {data.generation_id && <Tag>代次 {data.generation_id}</Tag>}
        {data.fallback && <Tag>默认出站 {data.fallback}</Tag>}
      </div>
      <p className="muted dae-note">显示 dae 当前加载的已配置规则。</p>
      <Rules rows={data.rules} direction="routing" />
    </section>
  </>;
}
