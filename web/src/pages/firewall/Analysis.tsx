import { useMemo, useState } from "react";
import { Alert, Button, Card, Input, Tag } from "@bixlab/mtone";
import type { FirewallLogs, LogRank, NftRule } from "../../api/firewall";
import { firewallError } from "../../api/firewall";
import { PagedDetailTable, column } from "../../components/PagedDetailTable";
import { ChartPanel } from "../../components/charts/ChartPanel";
import { formatChartTime } from "../../components/charts/chartDisplay";
import type { ActiveLeaseDto, FlowSnapshotDto } from "../../generated";
import { formatCoverageLabel } from "../../stores/overviewStore";
import { natMappings, ruleKey, type NatMapping, type TrendSample } from "./data";

function Ranking({ title, rows }: { title: string; rows: LogRank[] }) {
  const max = rows.reduce((value, row) => Math.max(value, row.count), 0);
  return <Card className="page-stack">
    <h3 className="section-title">{title}</h3>
    {rows.length === 0 ? <span className="muted">扫描范围内无可归类记录</span> : (
      <ol className="firewall-ranks tabular">
        {rows.map(row => <li key={row.name}>
          <div><code>{row.name}</code><strong>{row.count.toLocaleString("zh-CN")}</strong></div>
          <meter min={0} max={max || 1} value={row.count} aria-label={`${row.name} 记录数`} />
        </li>)}
      </ol>
    )}
  </Card>;
}

type Metric = "packets" | "bytes";
export function FirewallAnalysis({ logs, collectedAt, rules, samples, selection, onSelect, theme }: {
  logs: FirewallLogs;
  collectedAt: number;
  rules: NftRule[];
  samples: TrendSample[];
  selection: string;
  onSelect: (value: string) => void;
  theme: "light" | "dark";
}) {
  const [metric, setMetric] = useState<Metric>("packets");
  const choices = useMemo(() => rules.filter(rule => rule.counter), [rules]);
  const selected = choices.find(rule => ruleKey(rule) === selection) ?? choices[0];
  const key = selected ? ruleKey(selected) : "";
  const data = useMemo(() => [
    samples.map(point => point.at / 1000),
    samples.map(point => point.rates.get(key)?.[metric] ?? null),
    samples.map(() => null),
  ] as [number[], (number | null)[], null[]], [key, metric, samples]);

  return <>
    <div className="page-stack">
      <h2 className="section-title">拦截日志</h2>
      {logs.error ? <Alert tone="warning" title={firewallError(logs.error, "防火墙日志")} /> : <>
        <div className="module-badges tabular">
          <Tag>匹配记录 {logs.total.toLocaleString("zh-CN")}</Tag>
          <span className="muted">{formatChartTime(logs.since_secs)} 至 {formatChartTime(collectedAt)}</span>
          {logs.truncated && <Tag tone="warning">日志扫描范围受限</Tag>}
        </div>
        <div className="firewall-split">
          <Ranking title="来源 IP" rows={logs.sources} />
          <Ranking title="目标端口" rows={logs.ports} />
        </div>
        <p className="muted firewall-note">
          统计近一小时最多 4096 条内核日志中带有本机配置的拦截前缀的记录，各列最多显示十项。日志范围受记录规则、限速和 journal 保留期影响。
        </p>
      </>}
    </div>
    <div className="page-stack">
      <div className="topbar">
        <h2 className="section-title">规则命中趋势</h2>
        {selected && <div className="topbar-group">
          <select className="detail-select firewall-trend-input" aria-label="选择规则趋势" value={key}
            onChange={e => onSelect(e.target.value)}>
            {choices.map(rule => <option key={ruleKey(rule)} value={ruleKey(rule)}>
              {rule.family} {rule.table} › {rule.chain} #{rule.handle}{rule.comment ? ` · ${rule.comment}` : ""}
            </option>)}
          </select>
          <select className="detail-select" aria-label="趋势单位" value={metric}
            onChange={e => setMetric(e.target.value as Metric)}>
            <option value="packets">包/秒</option><option value="bytes">字节/秒</option>
          </select>
        </div>}
      </div>
      {selected ? <>
        <ChartPanel title={metric === "packets" ? "规则计数 · 包/秒" : "规则计数 · 字节/秒"}
          labels={[metric === "packets" ? "命中报文" : "计数流量", ""]} unit={metric === "packets" ? "包/s" : "B/s"}
          theme={theme} syncKey="pilotd-firewall-trend" data={data} waitForTrend={false}
          height={166} emptyLabel="等待相邻两次可比较的采样" />
        <p className="muted firewall-note">
          保留当前页面最近 60 个采样点。规则集变更、计数回退、暂停或采集缺口会断开曲线。
        </p>
      </> : <span className="muted" role="status">快照中没有带独立计数器的规则。</span>}
    </div>
  </>;
}

const natColumns = [
  column<NatMapping>("kind", "类型", 90, row => <Tag>{row.kind}</Tag>, "badge"),
  column<NatMapping>("proto", "协议", 85, undefined, "summary"),
  column<NatMapping>("before", "转换前", 210, row => <code>{row.before}</code>, "label"),
  column<NatMapping>("after", "转换后", 210, row => <code>{row.after}</code>, "summary"),
  column<NatMapping>("count", "连接记录", 100, row => row.count.toLocaleString("zh-CN"), "summary"),
];

export function NatAnalysis({ snapshot, lease, onFlows }: {
  snapshot: FlowSnapshotDto | null;
  lease?: ActiveLeaseDto;
  onFlows: () => void;
}) {
  const [filter, setFilter] = useState("");
  const query = filter.trim().toLowerCase();
  const inventory = useMemo(() => snapshot ? natMappings(snapshot.entries) : undefined, [snapshot]);
  const rows = useMemo(() => inventory?.rows.filter(row => !query ||
    [row.kind, row.proto, row.before, row.after].some(value => value.toLowerCase().includes(query))) ?? [], [inventory, query]);
  const denied = lease && (!lease.accepted || !lease.effective_include_details);
  const permissionDenied = snapshot?.filter_scope.includes("permission_denied") || lease?.reason?.includes("permission_denied");
  const partial = snapshot && (snapshot.scan_incomplete || snapshot.display_truncated || snapshot.aggregation_coverage !== "full");
  return <>
    <div className="topbar">
      <h2 className="section-title">活动 NAT 映射</h2>
      <Button size="small" onClick={onFlows}>查看实时连接明细</Button>
    </div>
    <p className="muted firewall-note">按协议、转换类型与地址端口汇总当前 Conntrack 快照。端口转发配置可在规则集或规则管理中查看。</p>
    {permissionDenied ? <Alert tone="warning" title="Agent 缺少读取 Conntrack 明细的网络管理权限。" />
      : denied ? <Alert tone="warning" title="节点未提供连接明细，请检查 Agent 的 Conntrack 授权与采集状态。" />
      : snapshot?.aggregation_coverage === "unavailable" ? <Alert tone="warning" title="节点的 Conntrack 明细不可用。" />
      : !snapshot || !inventory ? <span className="muted" role="status">等待连接明细快照…</span>
      : <>
        <div className="module-badges tabular">
          <Tag tone={partial ? "warning" : "success"}>覆盖 {formatCoverageLabel(snapshot.aggregation_coverage)}</Tag>
          <Tag>采样范围内 NAT 连接 {inventory.translated} / {snapshot.entries.length}</Tag>
          {snapshot.display_truncated && <Tag tone="warning">显示已截断</Tag>}
          {snapshot.scan_incomplete && <Tag tone="warning">扫描未完整</Tag>}
          <span className="muted">{formatChartTime(snapshot.collected_at_ms / 1000)}</span>
        </div>
        <details className="node-diagnostics"><summary>采集范围</summary>
          <div><code>{snapshot.filter_scope}</code> · 扫描 {snapshot.total_scanned}</div>
        </details>
        <Input className="ops-search" aria-label="筛选 NAT 映射" autoComplete="off" maxLength={160}
          placeholder="协议、地址或端口" value={filter} onChange={e => setFilter(e.target.value)} />
        <PagedDetailTable key={query} rows={rows} columns={natColumns} rowKey={row => row.key}
          empty={query ? "没有符合筛选条件的映射" : "本次快照未观察到 NAT 映射"} />
      </>}
  </>;
}
