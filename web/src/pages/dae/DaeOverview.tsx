import { useState, type ReactNode } from "react";
import { Button, Input, Tag } from "@bixlab/mtone";
import type { DaeGroup, DaeHealth, DaeOutbound, DaeOverview as Overview, DaeSnapshot } from "../../api/dae";
import { formatDurationSecs } from "../../stores/overviewStore";
import { bytes, checkLabel, latency, stateLabel, timeLabel } from "./display";
import { column, PagedDetailTable as DaeTable } from "../../components/PagedDetailTable";

type OutboundRow = DaeOutbound & { up_bps: number | null; down_bps: number | null };

function observedRates(now: DaeSnapshot, previous: DaeSnapshot | undefined): OutboundRow[] {
  const current = now.overview;
  if (!current) return [];
  const earlier = previous?.overview;
  const elapsed = (now.collected_at_ms - (previous?.collected_at_ms ?? 0)) / 1000;
  const comparable = elapsed > 0 && elapsed <= 12
    && Boolean(current.counter_since) && current.counter_since === earlier?.counter_since
    && current.runtime?.generation_id === earlier?.runtime?.generation_id
    && Boolean(current.runtime?.instance_id) && current.runtime?.instance_id === earlier?.runtime?.instance_id;
  const key = (row: DaeOutbound) => JSON.stringify([row.kind, row.name]);
  const before = new Map((comparable ? earlier?.outbounds ?? [] : []).map((row) => [key(row), row]));
  return current.outbounds.map((row) => {
    const old = before.get(key(row));
    // A missing, reset, or imprecisely represented counter cannot produce a rate.
    function rate(value: number, prior: number | undefined) {
      return prior !== undefined && value >= prior && Number.isSafeInteger(value) && Number.isSafeInteger(prior)
        ? (value - prior) / elapsed : null;
    }
    return {
      ...row,
      up_bps: rate(row.upload_bytes, old?.upload_bytes),
      down_bps: rate(row.download_bytes, old?.download_bytes),
    };
  });
}

const outboundColumns = [
  column<OutboundRow>("name", "出站", 175, undefined, "label"),
  column<OutboundRow>("kind", "类型", 98, undefined, "badge"),
  column<OutboundRow>("active_connections", "活跃连接", 110, undefined, "summary"),
  column<OutboundRow>("up_bps", "发送速率", 115, (row) => bytes(row.up_bps, true), "summary"),
  column<OutboundRow>("down_bps", "接收速率", 115, (row) => bytes(row.down_bps, true), "summary"),
  column<OutboundRow>("upload_bytes", "累计发送", 115, (row) => bytes(row.upload_bytes)),
  column<OutboundRow>("download_bytes", "累计接收", 115, (row) => bytes(row.download_bytes)),
  column<OutboundRow>("errors", "错误数", 80),
];

export function Facts({ values }: { values: [string, ReactNode][] }) {
  return <dl className="summary-kv-grid dae-facts tabular">
    {values.map(([name, value]) => <div key={name} className="summary-kv">
      <dt className="muted">{name}</dt>
      <dd>{value ?? "—"}</dd>
    </div>)}
  </dl>;
}

export function DaeRuntime({ snapshot, previous, onService }: {
  snapshot: DaeSnapshot;
  previous?: DaeSnapshot;
  onService: () => void;
}) {
  const overview = snapshot.overview;
  if (!overview) return null;
  const { runtime, process } = overview;
  if (process) {
    const api = {
      unconfigured: "未检测到可用的原生 API",
      permission_denied: "需要配置 API 密钥或检查密钥文件权限",
      unsupported: "原生 API 版本不兼容",
    }[process.api_status];
    return <div className="page-stack">
      <div className="topbar">
        <h2 className="section-title">本机进程</h2>
        <Button variant="ghost" size="small" onClick={onService}>查看 dae 服务日志</Button>
      </div>
      <Facts values={[
        ["运行状态", "运行中"],
        ["进程 ID", process.pid],
        ["运行时长", process.uptime_seconds == null ? null : formatDurationSecs(process.uptime_seconds)],
        ["常驻内存", bytes(process.rss_bytes)],
        ["线程数", process.threads],
      ]} />
      <p className="muted dae-note">{api}。接口可读后将自动显示出站组、代理节点和流量，并开始采集历史。</p>
    </div>;
  }
  const facts: [string, ReactNode][] = [
    ["dae 版本", overview.version],
    ["运行状态", stateLabel(runtime?.state)],
    ["数据路径", stateLabel(runtime?.datapath_state)],
    ["运行时长", runtime?.uptime_seconds == null ? null : formatDurationSecs(runtime.uptime_seconds)],
    ["活跃 TCP", runtime?.tcp],
    ["活跃 UDP", runtime?.udp],
    ["代理发送速率", bytes(runtime?.upload_bps, true)],
    ["代理接收速率", bytes(runtime?.download_bps, true)],
    ["代理累计发送", bytes(runtime?.upload_bytes)],
    ["代理累计接收", bytes(runtime?.download_bytes)],
  ];
  return <div className="page-stack">
    <div className="topbar">
      <h2 className="section-title">运行状态</h2>
      <Button variant="ghost" size="small" onClick={onService}>查看 dae 服务日志</Button>
    </div>
    <Facts values={facts} />
    <div className="topbar-group">
      <h2 className="section-title">dae 出站流量</h2>
      {overview.counter_since && <Tag>累计起点 {timeLabel(overview.counter_since)}</Tag>}
    </div>
    <p className="muted dae-note">
      代理汇总使用 dae 的用户态流量口径。启用 dae 直连统计时，直连出站可包含内核链路字节。
    </p>
    <DaeTable rows={observedRates(snapshot, previous)} columns={outboundColumns}
      rowKey={(row) => JSON.stringify([row.kind, row.name])} empty="本次采集未取得出站计数。" />
  </div>;
}

const policyLabels: Record<string, string> = {
  selector: "手动选择",
  select: "手动选择",
  fixed: "固定节点",
  random: "按连接随机",
  urltest: "按探测结果选择",
  min: "最低最近延迟",
  min_avg10: "最低近 10 次平均延迟",
  min_moving_avg: "最低移动平均延迟",
};

type GroupRow = DaeGroup & { down_bps: number | null };

export function DaeGroups({ snapshot, previous, onGroup }: {
  snapshot: DaeSnapshot;
  previous?: DaeSnapshot;
  onGroup: (id: string) => void;
}) {
  const overview = snapshot.overview;
  if (!overview) return null;
  const nodes = overview.nodes;
  const nodeById = new Map(nodes.map((node) => [node.id, node]));
  const rates = new Map(observedRates(snapshot, previous).filter((row) => row.kind === "group")
    .map((row) => [row.name, row.down_bps]));
  const rows: GroupRow[] = overview.groups.map((group) => ({ ...group, down_bps: rates.get(group.name) ?? null }));
  function memberHealth(group: DaeGroup) {
    const counts = new Map<string, { healthy: number; observed: number }>();
    for (const node of nodes) {
      if (!node.group_ids.includes(group.id)) continue;
      for (const health of node.health) {
        if (health.state !== "healthy" && health.state !== "unavailable") continue;
        const key = checkLabel(health.transport, health.purpose) + " IPv" + health.ip_version;
        const count = counts.get(key) ?? { healthy: 0, observed: 0 };
        if (health.state === "healthy") count.healthy++;
        count.observed++;
        counts.set(key, count);
      }
    }
    return <div className="cell-stack">
      <span>{group.member_count} 个成员</span>
      {Array.from(counts, ([key, count]) => <span key={key}>
        {key} 可用 {count.healthy}/{count.observed}
      </span>)}
    </div>;
  }
  function selected(group: DaeGroup, transport: "tcp" | "udp") {
    const id = transport === "tcp" ? group.tcp_member_id : group.udp_member_id;
    if (!id) return group.policy === "random" ? "随连接变化" : "未知";
    const node = nodeById.get(id);
    const observations = node?.health.filter((row) => row.transport === transport) ?? [];
    return <div className="cell-stack">
      <span title={id}>{node?.name || id}</span>
      <div className="module-badges">
        {observations.map((row) => <Tag key={`${row.purpose}/${row.ip_version}`}>
          IPv{row.ip_version}{row.purpose === "dns" ? " DNS" : " 数据"} · {row.latency_ms == null
            ? stateLabel(row.state) : latency(row.latency_ms)}
        </Tag>)}
      </div>
    </div>;
  }
  const columns = [
    column<GroupRow>("name", "出站组", 185, (row) =>
      <Button size="small" variant="ghost" aria-label={`查看 ${row.name} 的代理节点`}
        onClick={() => onGroup(row.id)}>{row.name}</Button>, "label"),
    column<GroupRow>("policy", "选路策略", 145, (row) => Object.hasOwn(policyLabels, row.policy) ? policyLabels[row.policy] : row.policy || "未知", "badge"),
    column<GroupRow>("member_count", "组成员与可用数", 191, memberHealth, "summary"),
    column<GroupRow>("tcp_member_id", "当前 TCP 节点", 234, (row) => selected(row, "tcp"), "summary"),
    column<GroupRow>("udp_member_id", "当前 UDP 节点", 234, (row) => selected(row, "udp"), "summary"),
    column<GroupRow>("down_bps", "接收速率", 110, (row) => bytes(row.down_bps, true)),
  ];
  return <>
    <p className="muted dae-note">可用数和延迟来自全局节点探测，仅统计有明确结果的成员。同一节点在不同组的探测配置和实际健康状态可能不同。已建立连接可继续使用此前的节点。</p>
    <DaeTable rows={rows} columns={columns} rowKey={(row) => row.id}
      empty="本次采集未取得出站组。" />
  </>;
}

type HealthRow = {
  id: string;
  name: string;
  proxy: string | null;
  groups: string;
  check: string;
  ip_version: string;
  state: string | undefined;
  latency_ms: number | null;
  moving_avg_ms: number | null;
  avg10_ms: number | null;
  observed_at: string | undefined;
};

const healthColumns = [
  column<HealthRow>("name", "代理节点", 177, (row) => row.name || row.id, "label"),
  column<HealthRow>("proxy", "代理协议", 90),
  column<HealthRow>("groups", "所属组", 155),
  column<HealthRow>("check", "探测类型", 98, undefined, "summary"),
  column<HealthRow>("ip_version", "地址族", 78, (row) => row.ip_version ? `IPv${row.ip_version}` : "—", "summary"),
  column<HealthRow>("state", "探测状态", 92, (row) => <Tag
    tone={row.state === "healthy" ? "success" : row.state === "unavailable" ? "warning" : "neutral"}>
    {row.state ? stateLabel(row.state) : "未探测"}
  </Tag>, "badge"),
  column<HealthRow>("latency_ms", "最近延迟", 92, (row) => latency(row.latency_ms), "summary"),
  column<HealthRow>("moving_avg_ms", "移动平均", 92, (row) => latency(row.moving_avg_ms)),
  column<HealthRow>("avg10_ms", "近 10 次均值", 108, (row) => latency(row.avg10_ms)),
  column<HealthRow>("observed_at", "观测时间", 172, (row) => timeLabel(row.observed_at)),
];

export function DaeNodes({ overview, group, onGroup }: {
  overview: Overview;
  group: string;
  onGroup: (id: string) => void;
}) {
  const [search, setSearch] = useState("");
  const [family, setFamily] = useState("");
  const [transport, setTransport] = useState("");
  const query = search.trim().toLowerCase();
  const groupNames = new Map(overview.groups.map((row) => [row.id, row.name]));
  const rows = overview.nodes.filter((node) => (!group || node.group_ids.includes(group))
      && (!query || node.name.toLowerCase().includes(query) || node.id.toLowerCase().includes(query)))
    .flatMap((node) => {
      function row(health: DaeHealth | undefined): HealthRow {
        return {
          id: node.id, name: node.name, proxy: node.protocol,
          groups: node.group_ids.map((id) => groupNames.get(id) || id).join("、"),
          check: health ? checkLabel(health.transport, health.purpose) : "—", ip_version: health?.ip_version ?? "",
          state: health?.state, latency_ms: health?.latency_ms ?? null, moving_avg_ms: health?.moving_avg_ms ?? null,
          avg10_ms: health?.avg10_ms ?? null, observed_at: health?.observed_at,
        };
      }
      if (!node.health.length && !family && !transport) return [row(undefined)];
      return node.health.filter((health) => (!family || health.ip_version === family)
        && (!transport || `${health.transport}/${health.purpose}` === transport)).map(row);
    });
  return <>
    <div className="topbar-group dae-filters">
      <Input aria-label="搜索代理节点" placeholder="搜索代理节点" value={search}
        onChange={(event) => setSearch(event.target.value)} />
      <select className="detail-select" aria-label="筛选出站组" value={group} onChange={(e) => onGroup(e.target.value)}>
        <option value="">全部出站组</option>
        {group && !groupNames.has(group) && <option value={group}>{group}</option>}
        {overview.groups.map((row) => <option key={row.id} value={row.id}>{row.name}</option>)}
      </select>
      <select className="detail-select" aria-label="筛选探测类型" value={transport} onChange={(e) => setTransport(e.target.value)}>
        <option value="">全部探测类型</option>
        <option value="tcp/data">TCP 数据</option>
        <option value="udp/dns">UDP DNS</option>
        <option value="udp/data">UDP 数据</option>
      </select>
      <select className="detail-select" aria-label="筛选探测地址族" value={family} onChange={(e) => setFamily(e.target.value)}>
        <option value="">全部地址族</option>
        <option value="4">IPv4</option>
        <option value="6">IPv6</option>
      </select>
    </div>
    <p className="muted dae-note">此处展示 dae 合并后的全局节点探测结果。UDP 数据健康状态可能沿用同一节点的 DNS 探测。</p>
    <DaeTable rows={rows} columns={healthColumns}
      rowKey={(row) => JSON.stringify([row.id, row.check, row.ip_version])}
      empty="本次采集范围内没有符合条件的代理节点记录。" />
  </>;
}
