import { useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { ChevronDown, ChevronRight } from "lucide-react";
import { ApiError, fetchPorts } from "../api/client";
import type { ProcessTarget } from "../api/process";
import { CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import type { PortEndpointDto, PortsResponseDto } from "../generated";
import "./ports.css";

const PAGE_SIZE = 40;
const CHANGE_MS = 60_000;
const REFRESH_MS = 5000;
const addressOrder = new Intl.Collator(undefined, { numeric: true });

type Props = {
  nodeId: string;
  online: boolean;
  connected: boolean;
  pageHidden: boolean;
  onProcess: (target: ProcessTarget) => void;
  onService: (unit: string) => void;
};

type Row = PortEndpointDto & { change?: "new" | "gone"; changedAt?: number };
type BindingItem = { port: number; binding: Row; children?: never };
type PortGroup = { port: number; binding?: never; children: BindingItem[] };
type ListItem = BindingItem | PortGroup;
type Frame = { snapshot: PortsResponseDto; rows: Row[] };

function key(row: PortEndpointDto) {
  return [row.protocol, row.address, row.port, row.ifindex].join("/");
}

function itemKey(item: ListItem) {
  return item.binding ? key(item.binding) : String(item.port);
}

function portItems(rows: Row[], grouped: boolean): ListItem[] {
  const items = rows.map((binding) => ({ port: binding.port, binding }));
  if (!grouped) return items;
  const byPort = new Map<number, BindingItem[]>();
  for (const item of items) {
    const entries = byPort.get(item.port);
    if (entries) entries.push(item);
    else byPort.set(item.port, [item]);
  }
  return Array.from(byPort, ([port, children]) => children.length === 1
    ? children[0] : { port, children });
}

function protocolLabel(row: Row) {
  return row.protocol === "tcp" ? "TCP 监听" : "UDP 绑定";
}

function groupRanges(group: PortGroup) {
  const ranges = new Set(group.children.map(({ binding }) => scope(binding)));
  return ranges.size === 1 ? Array.from(ranges)[0] : "混合";
}

function groupProtocols(group: PortGroup) {
  const protocols = new Set(group.children.map(({ binding }) => binding.protocol.toUpperCase()));
  return Array.from(protocols).sort().join("、");
}

function groupOwners(group: PortGroup, restricted: boolean) {
  const processes = new Map<string, string>();
  const services = new Set<string>();
  let unknown = 0;
  let current = 0;
  for (const { binding } of group.children) {
    if (binding.change === "gone") continue;
    current++;
    if (!binding.owners.length) unknown++;
    for (const owner of binding.owners) {
      processes.set(`${owner.pid}/${owner.start_ticks}`, `${owner.name} · ${owner.pid}`);
      if (owner.unit) services.add(owner.unit);
    }
  }
  if (!current) return "—";
  if (!processes.size) return restricted ? "未授权" : "未识别";
  return [
    processes.size > 2 ? `${processes.size} 个进程` : Array.from(processes.values()).join("、"),
    services.size > 2 ? `${services.size} 个服务` : Array.from(services).join("、"),
    unknown ? `${unknown} 个绑定归属未识别` : "",
  ].filter(Boolean).join(" / ");
}

function scope(row: PortEndpointDto) {
  const address = row.address.replace(/^::ffff:/, "");
  if (address === "::1" || address.startsWith("127.")) return "回环";
  if (address === "::" || address === "0.0.0.0") return row.ifindex ? "指定接口" : "通配地址";
  return "指定地址";
}

function complete(snapshot: PortsResponseDto) {
  return !snapshot.truncated && !snapshot.partial;
}

function compare(previous: Frame | null, snapshot: PortsResponseDto, now: number): Frame {
  if (!previous || previous.snapshot.session !== snapshot.session ||
    !complete(previous.snapshot) || !complete(snapshot)) {
    return { snapshot, rows: snapshot.endpoints };
  }
  const before = new Map(previous.rows.map((row) => [key(row), row]));
  const rows: Row[] = snapshot.endpoints.map((row) => {
    const old = before.get(key(row));
    before.delete(key(row));
    if (!old || old.change === "gone") return { ...row, change: "new", changedAt: now };
    if (old.change === "new" && now - old.changedAt! < CHANGE_MS) {
      return { ...row, change: "new", changedAt: old.changedAt };
    }
    return row;
  });
  // Retain only endpoint identities, never stale actions or process metadata.
  const gone: Row[] = [];
  for (const row of before.values()) {
    const changedAt = row.change === "gone" ? row.changedAt! : now;
    if (now - changedAt < CHANGE_MS) gone.push({ ...row, owners: [], change: "gone", changedAt });
  }
  return { snapshot, rows: rows.concat(gone.slice(0, 2000)) };
}

function errorLabel(error: unknown) {
  if (error instanceof ApiError) {
    if (error.status === 401) return "会话已失效，请重新登录。";
    switch (error.message) {
      case "denied": return "Agent 本机未授权查看监听端口。";
      case "permission_denied": return "Agent 缺少读取本机套接字的权限。";
      case "unsupported": return "该节点的 Agent 或内核不支持端口查询。";
      case "offline": return "节点离线，暂时无法查看监听端口。";
      case "unavailable": return "端口查询连接暂不可用。";
      case "busy": return "端口查询繁忙，稍后将自动重试。";
      case "timeout": return "端口查询超时，稍后将自动重试。";
    }
  }
  return "读取端口失败，请稍后刷新。";
}

export function ListeningPorts({ nodeId, online, connected, pageHidden, onProcess, onService }: Props) {
  const compact = useCompactLayout(860);
  const [frame, setFrame] = useState<Frame | null>(null);
  const [error, setError] = useState("");
  const [paused, setPaused] = useState(false);
  const [loading, setLoading] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [search, setSearch] = useState("");
  const [protocol, setProtocol] = useState("");
  const [status, setStatus] = useState("");
  const [order, setOrder] = useState("port");
  const [page, setPage] = useState(1);
  const [grouped, setGrouped] = useState(true);
  const [expandedPorts, setExpandedPorts] = useState<Set<number>>(() => new Set());
  const [collapsedSearchPorts, setCollapsedSearchPorts] = useState<Set<number>>(() => new Set());
  const searching = search.trim() !== "";
  const nextAllowed = useRef(0);
  const available = online && connected && !pageHidden;

  useEffect(() => {
    if (!available) {
      setFrame(null);
      setError("");
      setExpandedPorts(new Set());
      setCollapsedSearchPorts(new Set());
    }
    if (paused || !available) {
      setLoading(false);
      return;
    }
    const request = new AbortController();
    let timer: number | undefined;
    async function load() {
      if (request.signal.aborted || document.hidden) return;
      setLoading(true);
      let retry = true;
      let delay = REFRESH_MS;
      try {
        const result = await fetchPorts(nodeId, request.signal);
        if (request.signal.aborted || document.hidden) return;
        const now = performance.now();
        nextAllowed.current = now + 1000;
        setFrame((prev) => compare(prev, result, now));
        setError("");
      } catch (cause) {
        if (request.signal.aborted || document.hidden) return;
        setFrame(null);
        setError(errorLabel(cause));
        // Stagger clients that arrived just after another user's in-flight read.
        if (cause instanceof ApiError && cause.message === "busy") delay = 1200;
        retry = !(cause instanceof ApiError && [401, 403, 404, 501].includes(cause.status));
      } finally {
        if (!request.signal.aborted) {
          setLoading(false);
          if (retry) timer = window.setTimeout(load, delay);
        }
      }
    }
    timer = window.setTimeout(load, Math.max(0, nextAllowed.current - performance.now()));
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [available, nodeId, paused, refresh]);

  const snapshot = frame?.snapshot;
  const visible = useMemo(() => {
    const query = search.trim().toLowerCase();
    return (frame?.rows ?? []).filter((row) => {
      if (protocol && row.protocol !== protocol) return false;
      if (status === "current" ? row.change === "gone" : status && row.change !== status) return false;
      return !query || [row.port, row.address, scope(row), row.protocol,
        ...row.owners.flatMap((owner) => [owner.name, owner.pid, owner.user, owner.unit])]
        .some((value) => String(value ?? "").toLowerCase().includes(query));
    }).sort((a, b) => {
      if (order === "address") return addressOrder.compare(a.address, b.address) || a.port - b.port;
      if (order === "recent") return (b.changedAt ?? 0) - (a.changedAt ?? 0) || a.port - b.port;
      return order === "desc" ? b.port - a.port : a.port - b.port;
    });
  }, [frame, order, protocol, search, status]);

  const items = useMemo(() => portItems(visible, grouped), [visible, grouped]);
  const expandedRowKeys = items.flatMap((item) => item.children && isExpanded(item.port) ? [itemKey(item)] : []);

  function isExpanded(port: number) {
    return searching ? !collapsedSearchPorts.has(port) : expandedPorts.has(port);
  }

  function togglePort(port: number) {
    const setPorts = searching ? setCollapsedSearchPorts : setExpandedPorts;
    setPorts((previous) => {
      const next = new Set(previous);
      if (next.has(port)) next.delete(port);
      else next.add(port);
      return next;
    });
  }

  const endpoints = snapshot?.endpoints ?? [];
  const portCount = new Set(endpoints.map((row) => row.port)).size;
  const tcp = endpoints.filter((row) => row.protocol === "tcp").length;
  const changes = frame?.rows.filter((row) => row.change).length ?? 0;
  const badge = (row: Row) => row.change === "gone" ? <Tag tone="warning">已消失</Tag>
    : row.change === "new" ? <Tag tone="success">新增</Tag> : null;
  const address = (row: Row) => <code className="port-address">{row.address}
    {row.ifindex > 0 && <span className="muted"> · 接口 #{row.ifindex}</span>}</code>;
  const owners = (row: Row) => {
    if (row.change === "gone") return "—";
    if (!snapshot || !row.owners.length) return <span className="muted">{snapshot?.owners_restricted ? "未授权" : "未识别"}</span>;
    return row.owners.map((owner) => (
      <div className="port-owner" key={owner.pid}>
        <button type="button" onClick={() => onProcess({
          session: snapshot.session, pid: owner.pid, start_ticks: owner.start_ticks,
        })}>{owner.name} · {owner.pid}</button>
        <span className="muted">{owner.user}</span>
        {owner.unit && <button type="button" onClick={() => onService(owner.unit!)}>{owner.unit}</button>}
      </div>
    ));
  };
  const groupButton = (group: PortGroup) => {
    const expanded = isExpanded(group.port);
    const Chevron = expanded ? ChevronDown : ChevronRight;
    return <button type="button" className="port-group-toggle tabular" aria-expanded={expanded}
      aria-label={`${expanded ? "收起" : "展开"}端口 ${group.port}`} onClick={() => togglePort(group.port)}>
      <Chevron size={16} aria-hidden="true" /><strong>{group.port}</strong>
    </button>;
  };
  const groupBadges = (group: PortGroup) => {
    const added = group.children.filter(({ binding }) => binding.change === "new").length;
    const gone = group.children.filter(({ binding }) => binding.change === "gone").length;
    return <>
      {added > 0 && <Tag tone="success">新增 {added}</Tag>}
      {gone > 0 && <Tag tone="warning">消失 {gone}</Tag>}
    </>;
  };
  const groupAddresses = (group: PortGroup) => {
    const addresses = new Set(group.children.map(({ binding }) => binding.address));
    if (addresses.size > 2) return `${group.children.length} 个绑定`;
    return <>
      <code className="port-address">{Array.from(addresses).join("、")}</code>
      {addresses.size < group.children.length && <span className="muted"> · {group.children.length} 个绑定</span>}
    </>;
  };
  const bindingDetails = (row: Row) => <>
    <div>{address(row)} · {scope(row)}</div>
    {owners(row)}
  </>;
  const columns: DataTableColumn<ListItem>[] = [
    { title: "端口", dataIndex: "port", width: 156, render: (_, item) =>
      <span className="port-cell-content">{item.binding
        ? <><strong className="tabular">{item.port}</strong>{badge(item.binding)}</>
        : <>{groupButton(item)}<span className="module-badges">{groupBadges(item)}</span></>}</span> },
    { title: "协议", key: "protocol", width: 110, render: (_, item) =>
      item.binding ? protocolLabel(item.binding) : groupProtocols(item) },
    { title: "本机地址", key: "address", width: 220, render: (_, item) =>
      item.binding ? address(item.binding) : groupAddresses(item) },
    { title: "绑定范围", key: "scope", width: 110, render: (_, item) =>
      item.binding ? scope(item.binding) : groupRanges(item) },
    { title: "进程 · PID / 用户 / 系统服务", key: "owners", width: 350, render: (_, item) =>
      item.binding ? owners(item.binding)
        : <span className="port-owner">{groupOwners(item, snapshot?.owners_restricted ?? false)}</span> },
  ];
  const emptyText = search || status || protocol ? "没有符合筛选条件的端口"
    : snapshot && complete(snapshot) ? "当前没有监听或绑定的端口" : "本次采集范围内没有端口记录";

  if (!online || !connected) return <Alert tone="info" title={!online ? "节点离线，暂时无法查看监听端口。" : "与 Hub 的连接已中断，等待恢复。"} />;
  if (pageHidden) return null;
  return <section className="page-stack" aria-label="节点监听端口">
    <div className="topbar">
      <div className="module-badges tabular">
        {snapshot && <>
          <Tag>端口 {portCount}</Tag><Tag>绑定 {endpoints.length}</Tag><Tag>TCP {tcp}</Tag><Tag>UDP {endpoints.length - tcp}</Tag>
          <Tag>非回环 {endpoints.filter((row) => scope(row) !== "回环").length}</Tag>
          {changes > 0 && <Tag>最近变化 {changes}</Tag>}
        </>}
      </div>
      <div className="topbar-group">
        {snapshot && <span className="muted tabular">采集于 {new Date(snapshot.collected_at_secs * 1000).toLocaleTimeString()}</span>}
        <Button size="small" onClick={() => setPaused(!paused)}>{paused ? "恢复刷新" : "暂停刷新"}</Button>
        <Button size="small" loading={loading} disabled={paused || loading} onClick={() => setRefresh((n) => n+1)}>刷新端口</Button>
      </div>
    </div>
    <div className="topbar-group">
      <Input className="ops-search" aria-label="搜索监听端口" placeholder="端口、地址、进程、用户或服务"
        autoComplete="off" value={search} onChange={(e) => { setSearch(e.target.value); setCollapsedSearchPorts(new Set()); setPage(1); }} />
      <select className="detail-select" aria-label="端口视图" value={grouped ? "grouped" : "flat"}
        onChange={(e) => { setGrouped(e.target.value === "grouped"); setPage(1); }}>
        <option value="grouped">按端口聚合</option><option value="flat">平铺明细</option>
      </select>
      <select className="detail-select" aria-label="端口协议" value={protocol}
        onChange={(e) => { setProtocol(e.target.value); setPage(1); }}>
        <option value="">全部协议</option><option value="tcp">TCP</option><option value="udp">UDP</option>
      </select>
      <select className="detail-select" aria-label="端口变化" value={status}
        onChange={(e) => { setStatus(e.target.value); setPage(1); }}>
        <option value="">全部状态</option><option value="current">当前端口</option>
        <option value="new">最近新增</option><option value="gone">最近消失</option>
      </select>
      <select className="detail-select" aria-label="端口排序" value={order}
        onChange={(e) => { setOrder(e.target.value); setPage(1); }}>
        <option value="port">端口升序</option><option value="desc">端口降序</option>
        <option value="address">按地址</option><option value="recent">变化优先</option>
      </select>
    </div>
    <span className="muted">每 5 秒采集一次，标记最近 60 秒的变化。本机绑定情况无法证明外网可达。</span>
    {paused && <Alert tone="info" title="刷新已暂停，当前显示冻结的快照。" />}
    {error && <Alert tone="warning" title={error} />}
    {snapshot && !complete(snapshot) && <Alert tone="warning"
      title={`${snapshot.truncated ? "结果已截断" : "端口采集不完整"}，仅统计已返回的端口，本次不判断增减。`} />}
    {snapshot?.owners_restricted && <Alert tone="info" title="Agent 本机未授权查询进程归属。" />}
    {snapshot?.owners_partial && <span className="muted">进程归属仅覆盖权限和扫描额度内可读取的部分。</span>}
    {!snapshot && !error && !paused && <span role="status">正在读取监听端口…</span>}
    {snapshot && (compact ? <CompactList rows={items} rowKey={itemKey} pageSize={PAGE_SIZE} page={page}
      onPageChange={setPage} emptyText={emptyText} render={(item) => item.binding ? (
        <CompactRow label={`${item.binding.protocol.toUpperCase()} · ${item.port}`} badge={badge(item.binding)}>
          {bindingDetails(item.binding)}
        </CompactRow>
      ) : (
        <CompactRow label={groupButton(item)} badge={<div className="module-badges">{groupBadges(item)}</div>}>
          <div>{groupProtocols(item)} · {groupAddresses(item)} · {groupRanges(item)}</div>
          <div className="port-owner">{groupOwners(item, snapshot.owners_restricted)}</div>
          {isExpanded(item.port) && <ul className="port-group-bindings">
            {item.children.map(({ binding }) => (
              <li key={key(binding)}>
                <div className="module-badges"><strong>{protocolLabel(binding)}</strong>{badge(binding)}</div>
                {bindingDetails(binding)}
              </li>
            ))}
          </ul>}
        </CompactRow>
      )} /> : <DataTable<ListItem> rowKey={itemKey} size="small" columns={columns} dataSource={items}
        expandable={{ expandedRowKeys, expandIcon: () => null }}
        locale={{ emptyText }} scroll={{ x: 946 }} pagination={{
          current: Math.min(page, Math.max(1, Math.ceil(items.length / PAGE_SIZE))),
          onPageChange: setPage, pageSize: PAGE_SIZE, hideOnSinglePage: true, showSizeChanger: false, size: "sm",
        }} />)}
  </section>;
}
