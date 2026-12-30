import { useEffect, useLayoutEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { Alert, Button, Card, DataTable, Input, PageLayout, Tag, type DataTableColumn } from "@bixlab/mtone";
import { ChevronDown, ChevronUp, Monitor, Search } from "lucide-react";
import type uPlot from "uplot";
import { requestJson } from "../api/client";
import type { LanPeerRowDto as Row, LanPeersDto } from "../generated";
import { formatBytes, formatSpeed as rate } from "../bytes";
import { DeviceAddress, useDeviceHostname } from "../components/DeviceAddress";
import { CompactFields, CompactRow, useCompactLayout } from "../components/CompactList";
import { ChartPanel } from "../components/charts/ChartPanel";
import type { LanDays, LanDeviceRoute, LanDeviceSelection } from "../navigation";
import "./lan-peers.css";

type Source = { nodeId: string; days: LanDays; hidden: boolean; tcReason?: string };
type Result = { url: string; days: LanDays; data?: LanPeersDto; error?: boolean };
type Sort = { key: string; direction: "asc" | "desc" };

const pageSize = 50;
const defaultSort: Sort = { key: "total", direction: "desc" };
const fields = [
  ["up_bps", "发送速率", "平均发送速率", "traffic-up"],
  ["down_bps", "接收速率", "平均接收速率", "traffic-down"],
  ["upload", "发送量", "发送量", ""],
  ["download", "接收量", "接收量", ""],
  ["total", "总流量", "总流量", ""],
] as const;

function selectionOf(row: Row): LanDeviceSelection {
  return row.mac === "unknown" ? { mac: row.mac, scope: row.scope, ip: row.ip } : { mac: row.mac };
}

function queryUrl({ nodeId, days }: Source, params: Record<string, string>) {
  const api = "/api/v1/nodes/" + encodeURIComponent(nodeId) + "/lan_clients/peers";
  return api + (days ? "/history?" : "?") + new URLSearchParams({ days: String(days), ...params });
}

function usePeers(url: string | null, { days, hidden }: Source) {
  const [result, setResult] = useState<Result>();
  useEffect(() => {
    if (!url || hidden) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      try {
        const data = await requestJson<LanPeersDto>(url, { signal: controller.signal });
        if (!controller.signal.aborted) setResult({ url, days, data });
      } catch {
        if (!controller.signal.aborted) setResult({ url, days, error: true });
      } finally {
        if (!days && !controller.signal.aborted) timer = window.setTimeout(load, 1000);
      }
    };
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [url, days, hidden]);
  return { current: result?.url === url ? result : undefined,
    latestInRange: result?.days === days ? result.data : undefined };
}

function listParams(sort: Sort, offset: number) {
  return { sort: sort.key, asc: String(sort.direction === "asc"), offset: String(offset) };
}

function trafficValue(row: Row, key: typeof fields[number][0]) {
  if (key === "up_bps" || key === "down_bps") return rate(row[key]);
  return formatBytes(key === "total" ? row.upload + row.download : row[key]);
}

function TrafficTable({ rows, days, peers, sort, onSort, onSelect, peer, details }: {
  rows: Row[];
  days: LanDays;
  peers?: boolean;
  sort: Sort;
  onSort: (sort: Sort) => void;
  onSelect: (row: Row) => void;
  peer?: string;
  details?: ReactNode;
}) {
  const compact = useCompactLayout(950);
  const rowKey = (row: Row) => peers ? row.peer : JSON.stringify(selectionOf(row));
  const selectable = (row: Row) => peers ? row.peer !== "other" : row.ip !== "other";
  const identity = (row: Row) => selectable(row) ? (
    <div className="traffic-identity">
      <DeviceAddress {...(peers ? { ip: row.peer, reverse: true } : row)}
        expanded={peers ? row.peer === peer : undefined}
        detail={<>
          <span>发送 / 接收</span><b>{formatBytes(row.upload)} / {formatBytes(row.download)}</b>
          <span>最近通信</span><b>{new Date(row.last_ms).toLocaleString()}</b>
        </>}
        onClick={() => onSelect(row)} />
      {!peers && <span className="muted">{row.scopes.join("、")} · {row.mac === "unknown" ? "MAC 未知" : row.mac}</span>}
    </div>
  ) : peers ? "其他对端（合并）" : "其他设备（合并）";
  const label = (field: typeof fields[number]) => field[days ? 2 : 1];
  const sortBy = (key: string) => onSort({ key, direction: sort.key === key && sort.direction === "desc" ? "asc" : "desc" });
  const expandButton = (row: Row) => selectable(row) && <Button size="small" variant="ghost" iconOnly
    aria-label={(row.peer === peer ? "收起曲线 " : "展开曲线 ") + row.peer}
    aria-expanded={row.peer === peer} onClick={() => onSelect(row)}>
    {row.peer === peer ? <ChevronUp size={16} /> : <ChevronDown size={16} />}
  </Button>;

  if (compact) return <>
    <div className="module-badges" role="group" aria-label="流量排序">
      {fields.map(field => <Button key={field[0]} size="small" aria-pressed={sort.key === field[0]}
        onClick={() => sortBy(field[0])}>
        {label(field)}{sort.key === field[0] && <span aria-hidden="true">{sort.direction === "asc" ? "↑" : "↓"}</span>}
      </Button>)}
    </div>
    <ul className="compact-list traffic-compact" role="list">
      {rows.map(row => <CompactRow key={rowKey(row)} label={identity(row)} badge={peers && expandButton(row)}>
        <CompactFields fields={fields.map(field => [label(field), trafficValue(row, field[0])])} />
        {peers && row.peer === peer && details}
      </CompactRow>)}
    </ul>
  </>;

  const columns: DataTableColumn<Row>[] = [
    { key: "identity", title: peers ? "对端" : "设备 / 网络", render: (_, row) => identity(row) },
    ...fields.map((field): DataTableColumn<Row> => ({
      key: field[0], title: label(field), width: 112, align: "right", sorter: true, showSorterTooltip: false,
      render: (_, row) => <span className={field[3]}>{trafficValue(row, field[0])}</span>,
    })),
  ];
  if (peers) columns.push({
    key: "expand", width: 52, align: "right", render: (_, row) => expandButton(row),
  });
  return <DataTable<Row> className="traffic-data-table tabular" rowKey={rowKey} size="small"
    columns={columns} dataSource={rows} manual pagination={false} sort={sort} sortDirections={["descend", "ascend", "descend"]}
    onChange={state => { if (state.sort) onSort(state.sort); }}
    onRow={row => ({
      className: "traffic-row", "data-active": !!peer && row.peer === peer,
      onClick: selectable(row) ? (event: MouseEvent<HTMLTableRowElement>) => {
        if (!(event.target instanceof Element) || !event.currentTarget.contains(event.target)
          || event.target.closest("button, a")) return;
        event.currentTarget.querySelector<HTMLElement>(".device-link")?.focus({ preventScroll: true });
        onSelect(row);
      } : undefined,
    })}
    expandable={peers ? {
      showExpandColumn: false,
      rowExpandable: selectable,
      expandedRowKeys: peer ? [peer] : [],
      expandedRowRender: row => row.peer === peer ? details : null,
    } : undefined}
  />;
}

function Coverage({ data, days }: { data?: LanPeersDto; days: LanDays }) {
  return <div className="module-badges">
    <Tag>{days === 1 ? "24 小时 · 按分钟统计" : days ? days + " 天 · 按小时统计" : "实时速率 · 近 15 分钟流量"}</Tag>
    {data?.offline && <Tag tone="warning">节点离线</Tag>}
    {data?.partial && <Tag tone="warning">部分覆盖或采样缺口</Tag>}
  </div>;
}

function ListStatus({ result, missingInterfaces, empty }: {
  result?: Result; missingInterfaces?: boolean; empty: string;
}) {
  const merged = result?.data?.rows.reduce((count, row) => count + row.merged, 0) ?? 0;
  return <>
    {missingInterfaces && <Alert tone="warning"
      title="未确定内网观测接口。请检查网络是否就绪。软路由可在 agent.toml 的 [ebpf] 中指定 tc_lan_ifaces 和 tc_wan_ifaces，然后重启 Agent。" />}
    {result?.error && <Alert tone="error" title="暂时无法读取通信流量" />}
    {!result && <span className="muted" role="status">正在读取通信数据…</span>}
    {result?.data?.total === 0 && !missingInterfaces && <span className="muted" role="status">{empty}</span>}
    {merged > 0 && <Alert tone="info" title={`本页有 ${merged} 条通信记录因超出统计上限已合并显示。`} />}
  </>;
}

function PageButtons({ offset, total, onPage }: { offset: number; total: number; onPage: (offset: number) => void }) {
  if (offset === 0 && total <= pageSize) return null;
  return <div className="module-badges">
    <Button size="small" disabled={!offset} onClick={() => onPage(offset - pageSize)}>上一页</Button>
    <span>第 {offset / pageSize + 1} 页</span>
    <Button size="small" disabled={offset + pageSize >= total} onClick={() => onPage(offset + pageSize)}>下一页</Button>
  </div>;
}

export function LanRanking({ active, onSelect, ...source }: Source & {
  active: boolean;
  onSelect: (selection: LanDeviceSelection, row: Row) => void;
}) {
  const [sort, setSort] = useState(defaultSort);
  const [page, setPage] = useState({ days: source.days, offset: 0 });
  const offset = page.days === source.days ? page.offset : 0;
  const { current: result } = usePeers(queryUrl(source, listParams(sort, offset)), {
    ...source, hidden: source.hidden || !active,
  });
  const data = result?.data;
  const heading = useRef<HTMLHeadingElement>(null);
  const previousActive = useRef(active);
  const lastPosition = useRef<{ scroll: number; target: HTMLElement | null }>(null);

  useLayoutEffect(() => {
    if (active && !previousActive.current) {
      const saved = lastPosition.current;
      const target = saved?.target?.isConnected ? saved.target : heading.current;
      target?.focus({ preventScroll: true });
      document.getElementById("console-content")?.scrollTo(0, saved?.scroll ?? 0);
    }
    previousActive.current = active;
  }, [active]);

  function open(row: Row) {
    lastPosition.current = {
      scroll: document.getElementById("console-content")?.scrollTop ?? 0,
      target: document.activeElement instanceof HTMLElement ? document.activeElement : null,
    };
    onSelect(selectionOf(row), row);
  }

  return <section aria-label="内网设备流量排行" className="page-stack traffic-panel">
    <div className="topbar">
      <h2 className="section-title" ref={heading} tabIndex={-1}>内网设备流量排行</h2>
      <Coverage data={data} days={source.days} />
    </div>
    {data && <span className="muted">设备记录 {data.total} 条</span>}
    {data?.rows.length ? <TrafficTable rows={data.rows} days={source.days} sort={sort}
      onSort={next => { setSort(next); setPage({ days: source.days, offset: 0 }); }} onSelect={open} /> : null}
    <ListStatus result={result} missingInterfaces={!source.days && source.tcReason?.includes("tc_interfaces_unresolved")}
      empty={data?.last_ms ? "所选区间没有观测到通信" : "暂无通信数据，请检查 Agent 版本、LAN 观测点和采集授权。"} />
    <PageButtons offset={offset} total={data?.total ?? 0} onPage={next => setPage({ days: source.days, offset: next })} />
  </section>;
}

function PeerTrend({ result, theme, peer, days }: {
  result?: Result; theme: "light" | "dark"; peer: string; days: LanDays;
}) {
  const points = result?.data?.points;
  const aligned = useMemo<uPlot.AlignedData>(() => [
    points?.map(p => p.ts / 1000) ?? [], points?.map(p => p.up_bps) ?? [], points?.map(p => p.down_bps) ?? [],
  ], [points]);
  if (!result) return <p className="muted traffic-trend-status" role="status">正在读取 {peer} 的通信速率…</p>;
  if (result.error) return <Alert tone="error" title={`暂时无法读取 ${peer} 的通信速率`} />;
  return <ChartPanel title="对端通信速率" context={peer} theme={theme} syncKey="lan-peer"
    height={185} labels={["↑ 设备发送", "↓ 设备接收"]} unit="B/s" data={aligned}
    emptyLabel="所选区间暂无采样" timeMode={days ? "range" : "latest"} />;
}

export function LanDeviceDetail({ selection, initialRow, theme, rangeControl, onTitle, onDaeConnections, children, ...source }: Source & {
  selection: LanDeviceRoute["selection"];
  initialRow?: Row;
  theme: "light" | "dark";
  rangeControl: ReactNode;
  onTitle: (label: string) => void;
  onDaeConnections?: (sourceIps: string[]) => void;
  children: ReactNode;
}) {
  const { days } = source;
  const [peer, setPeer] = useState("");
  const [via, setVia] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState(defaultSort);
  const [page, setPage] = useState({ days, offset: 0 });
  const offset = page.days === days ? page.offset : 0;
  const params = new URLSearchParams({ mac: selection.mac });
  if (selection.scope && selection.ip) {
    params.set("scope", selection.scope);
    params.set("ip", selection.ip);
  }
  if (!days && via !== null) params.set("via", via);
  const query = Object.fromEntries(params);
  const { current: result, latestInRange: summary } = usePeers(queryUrl(source, {
    ...query, ...listParams(sort, offset), search: search.trim().toLowerCase(),
  }), source);
  const { current: trend } = usePeers(peer ? queryUrl(source, { ...query, peer }) : null, source);
  const data = result?.data;
  // The response carries device-wide totals even when its peer list is filtered.
  const totals = summary?.device;
  const device = totals ?? initialRow;
  const address = device?.ip ?? selection.ip ?? "";
  const hostname = useDeviceHostname({ ip: address, ips: device?.ips, mac: selection.mac,
    hostname: device?.hostname });
  const title = hostname ?? (address || selection.mac);
  const titleElement = useRef<HTMLSpanElement>(null);
  useEffect(() => { onTitle(title); }, [title, onTitle]);
  useLayoutEffect(() => {
    titleElement.current?.focus({ preventScroll: true });
    document.getElementById("console-content")?.scrollTo(0, 0);
  }, []);

  const volume = days ? `${days} 天` : "近 15 分钟";
  const metrics = [
    [days ? "平均发送速率" : "发送速率", rate(totals?.up_bps ?? null), "traffic-up"],
    [days ? "平均接收速率" : "接收速率", rate(totals?.down_bps ?? null), "traffic-down"],
    [volume + "发送量", totals ? formatBytes(totals.upload) : "—", ""],
    [volume + "接收量", totals ? formatBytes(totals.download) : "—", ""],
  ];
  const sourceIps = Array.from(new Set([...(totals?.ips ?? []), totals?.ip ?? ""].filter(Boolean)));
  const inspectConnections = !days && result?.data && !result.data.offline && sourceIps.length > 0
    ? onDaeConnections : undefined;
  const chart = peer && <PeerTrend result={trend} theme={theme} peer={peer} days={days} />;
  const visiblePeer = data?.rows.some(row => row.peer === peer);
  const togglePeer = (row: Row) => setPeer(current => current === row.peer ? "" : row.peer);
  const resetPage = () => setPage({ days, offset: 0 });
  const paths = summary?.interfaces ?? [];

  return <PageLayout className="lan-device-layout" title={<span ref={titleElement} tabIndex={-1}>{title}</span>}
    icon={<Monitor size={24} aria-hidden="true" />} actions={<div className="topbar-group">
      {rangeControl}
      {inspectConnections && <Button size="small" onClick={() => inspectConnections(sourceIps)}>
        查看 dae 代理连接
      </Button>}
    </div>}
    description={<dl className="lan-device-facts tabular">
      <div><dt>IP</dt><dd>{device?.ips.length ? device.ips.join("、") : address || "—"}</dd></div>
      <div><dt>MAC</dt><dd>{selection.mac === "unknown" ? "未知" : selection.mac}</dd></div>
      <div><dt>网络</dt><dd>{device?.scopes.length ? device.scopes.join("、") : selection.scope || "—"}</dd></div>
      {!days && totals && summary?.last_ms ? <div><dt>最近采样</dt>
        <dd>{new Date(summary.last_ms).toLocaleTimeString("zh-CN")}</dd>
      </div> : null}
    </dl>}>
    <div className="page-stack traffic-panel">
      <div className="topbar">
        <h2 className="section-title">流量概览</h2>
        <Coverage data={summary} days={days} />
      </div>
      <div className="lan-device-metrics">
        {metrics.map(([label, value, tone]) => <Card key={label} className="lan-device-metric">
          <dl><dt>{label}</dt><dd className={tone + " tabular"}>{value}</dd></dl>
        </Card>)}
      </div>
      {!days && (paths.length > 0 || via !== null) && <div className="lan-device-interfaces">
        <strong>转发接口</strong>
        <div className="module-badges" role="group" aria-label="按转发接口筛选">
          {[{ name: "设备合计", path: null }, ...paths.map(row => ({
            name: row.via === ":local" ? "路由器本机地址" : row.via || "未归属", path: row.via,
          }))].map(({ name, path }) => <Button size="small" key={JSON.stringify(path)}
            tone={via === path ? "accent" : "neutral"} aria-pressed={via === path}
            onClick={() => { setVia(path); resetPage(); setPeer(""); }}>{name}</Button>)}
        </div>
      </div>}
      <Card className="lan-device-peers">
        <div className="page-stack">
          <div className="topbar">
            <div className="module-badges"><h2 className="section-title">通信对端</h2>
              {data && <span className="muted">对端记录 {data.total} 条</span>}
            </div>
            <Input wrapperClassName="lan-peer-search" aria-label="搜索对端 IP" placeholder="搜索对端 IP"
              prefix={<Search size={15} aria-hidden="true" />} value={search}
              onChange={event => { setSearch(event.target.value); resetPage(); setPeer(""); }} />
          </div>
          {data?.rows.length ? <TrafficTable rows={data.rows} days={days} peers sort={sort} peer={peer}
            onSort={next => { setSort(next); resetPage(); }} onSelect={togglePeer} details={chart} /> : null}
          <ListStatus result={result} missingInterfaces={!days && source.tcReason?.includes("tc_interfaces_unresolved")}
            empty={search.trim() ? "没有匹配的对端" : totals ? "所选范围内没有对端通信" : "所选区间暂无设备采样"} />
          {peer && !visiblePeer && <div className="page-stack traffic-selected-trend">
            <Button size="small" variant="ghost" onClick={() => setPeer("")}>收起曲线 {peer}</Button>
            {chart}
          </div>}
          <PageButtons offset={offset} total={data?.total ?? 0}
            onPage={next => { setPage({ days, offset: next }); setPeer(""); }} />
        </div>
      </Card>
      {children}
    </div>
  </PageLayout>;
}
