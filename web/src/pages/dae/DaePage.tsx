import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { Alert, Button, Tag } from "@bixlab/mtone";
import { ApiError } from "../../api/client";
import {
  daeErrorLabel, fetchDae, retryDae, type DaeConnectionFilter, type DaeOverview, type DaeSnapshot, type DaeView,
} from "../../api/dae";
import { DaeConnections, DaeDiagnostics, DaeDns } from "./DaeDetails";
import { DaeHistory } from "./DaeHistory";
import { DaeGroups, DaeNodes, DaeRuntime } from "./DaeOverview";
import { timeLabel } from "./display";
import "./dae.css";

const tabs = [
  { id: "overview", name: "运行概览" },
  { id: "groups", name: "出站组" },
  { id: "nodes", name: "代理节点" },
  { id: "history", name: "历史" },
  { id: "connections", name: "代理连接" },
  { id: "dns", name: "DNS" },
  { id: "diagnostics", name: "诊断" },
] as const;
type Tab = typeof tabs[number]["id"];
type LiveTab = Exclude<Tab, "history">;

const sectionNames: Record<string, string> = {
  version: "dae 版本", runtime: "运行状态", outbounds: "出站流量", groups: "出站组", nodes: "代理节点",
  connections: "代理连接", cache: "DNS 缓存", log: "DNS 查询记录", dns_rules: "DNS 规则",
  datapath: "eBPF 数据路径", rules: "路由规则",
};

type Props = {
  nodeId: string;
  theme: "light" | "dark";
  online: boolean;
  connected: boolean;
  hidden: boolean;
  initialFilter?: DaeConnectionFilter;
  onService: () => void;
};

type Frame = {
  snapshot: DaeSnapshot;
  previous?: DaeSnapshot;
};

type LiveProps = Omit<Props, "theme"> & {
  tab: LiveTab;
  view: DaeView;
  group: string;
  onGroup: (id: string) => void;
  onShowGroup: (id: string) => void;
  nodeNames: ReadonlyMap<string, string>;
  onOverview: (overview: DaeOverview) => void;
  nextReadAt: RefObject<Partial<Record<DaeView, number>>>;
};

function DaeLiveView({
  nodeId, online, connected, hidden, initialFilter, onService,
  tab, view, group, onGroup, onShowGroup, nodeNames, onOverview, nextReadAt,
}: LiveProps) {
  const [frame, setFrame] = useState<Frame>();
  const [error, setError] = useState<{ message: string; waiting: boolean }>();
  const [paused, setPaused] = useState(false);
  const [loading, setLoading] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const askedForNames = useRef(false);
  const manual = view === "diagnostics";
  const available = online && connected && !hidden;
  useEffect(() => {
    if (!available) {
      setFrame(undefined);
      setError(undefined);
    }
    if (!available || paused) {
      setLoading(false);
      return;
    }
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number | undefined;
    const minInterval = manual ? 15_000 : 1000;
    async function poll() {
      if (document.hidden || signal.aborted) return;
      nextReadAt.current[view] = performance.now() + minInterval;
      let retry = !manual;
      try {
        const snapshot = await fetchDae<DaeSnapshot>(nodeId, view, signal);
        if (signal.aborted || document.hidden) return;
        if (snapshot.view !== view) throw new ApiError(502, "invalid_response");
        setFrame((current) => ({ snapshot, previous: current?.snapshot }));
        setError(undefined);
        if (snapshot.overview) onOverview(snapshot.overview);
      } catch (cause) {
        if (signal.aborted || document.hidden) return;
        setFrame(undefined);
        setError({
          message: daeErrorLabel(cause),
          waiting: cause instanceof ApiError && cause.message === "not_found",
        });
        retry = retry && retryDae(cause);
      } finally {
        if (!signal.aborted) {
          setLoading(false);
          if (retry) timer = window.setTimeout(() => {
            setLoading(true);
            void poll();
          }, 5000);
        }
      }
    }
    setLoading(true);
    timer = window.setTimeout(poll, Math.max(0, (nextReadAt.current[view] ?? 0) - performance.now()));
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [available, paused, manual, nodeId, view, refresh, onOverview, nextReadAt]);

  const snapshot = available ? frame?.snapshot : undefined;
  const needsNames = !paused && !!snapshot?.connections?.rows
    .some((row) => row.node_id && !nodeNames.has(row.node_id));
  useEffect(() => {
    if (!needsNames || askedForNames.current) return;
    const controller = new AbortController();
    const signal = controller.signal;
    // Resolve display names once after the connection snapshot. Connection
    // identity always comes from its own row, even if this lookup fails.
    const timer = window.setTimeout(async () => {
      if (signal.aborted || document.hidden) return;
      askedForNames.current = true;
      nextReadAt.current.overview = performance.now() + 1000;
      try {
        const result = await fetchDae<DaeSnapshot>(nodeId, "overview", signal);
        if (!signal.aborted && !document.hidden && result.overview) onOverview(result.overview);
      } catch {
        // IDs remain visible when the names cannot be read.
      }
    }, Math.max(1000, (nextReadAt.current.overview ?? 0) - performance.now()));
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [needsNames, nextReadAt, nodeId, onOverview]);

  if (hidden) return null;
  return <>
    <div className="topbar">
      <div className="module-badges tabular">
        {snapshot && <span className="muted">采样 {timeLabel(snapshot.collected_at_ms)}</span>}
        {snapshot?.truncated && <Tag tone="warning">结果已截断</Tag>}
        {paused && snapshot && <Tag tone="warning">已暂停刷新</Tag>}
      </div>
      <div className="topbar-group">
        {!manual && <Button size="small" aria-pressed={paused} disabled={!available}
          onClick={() => setPaused(!paused)}>{paused ? "恢复刷新" : "暂停刷新"}</Button>}
        <Button size="small" disabled={!available || paused || loading}
          onClick={() => setRefresh((value) => value + 1)}>刷新</Button>
      </div>
    </div>
    {manual && <p className="muted dae-note">诊断在打开时读取，手动刷新间隔至少 15 秒。</p>}
    {!online && <Alert tone="warning" title="节点离线，实时 dae 数据暂不可用。" />}
    {online && !connected && <Alert tone="info" title="正在恢复监控连接。" />}
    {available && error && <>
      <Alert tone={error.waiting ? "info" : "warning"} title={error.message} />
      {view === "overview" && <Button size="small" variant="ghost" onClick={onService}>查看 dae 服务日志</Button>}
    </>}
    {available && loading && !snapshot && <p className="muted" role="status">正在读取 dae 数据…</p>}
    {snapshot && <>
      {snapshot.errors.length > 0 && <div className="page-stack" aria-label="dae 数据来源状态">
        {snapshot.errors.map(({ section, code }) => <Alert key={section} tone="warning"
          title={`${sectionNames[section] ?? "部分数据"} · ${daeErrorLabel(new ApiError(502, code))}`} />)}
      </div>}
      {(tab === "overview" || snapshot.overview?.process) && <DaeRuntime snapshot={snapshot} previous={frame?.previous} onService={onService} />}
      {tab === "groups" && snapshot.overview && !snapshot.overview.process && <DaeGroups snapshot={snapshot} previous={frame?.previous} onGroup={onShowGroup} />}
      {tab === "nodes" && snapshot.overview && !snapshot.overview.process && <DaeNodes overview={snapshot.overview} group={group} onGroup={onGroup} />}
      {tab === "connections" && snapshot.connections && <DaeConnections data={snapshot.connections}
        initialFilter={initialFilter} nodeNames={nodeNames} />}
      {tab === "dns" && snapshot.dns && <DaeDns data={snapshot.dns} />}
      {tab === "diagnostics" && snapshot.diagnostics && <DaeDiagnostics data={snapshot.diagnostics} />}
    </>}
  </>;
}

export default function DaePage(props: Props) {
  const { initialFilter, nodeId, theme, hidden } = props;
  const [tab, setTab] = useState<Tab>(initialFilter ? "connections" : "overview");
  const [group, setGroup] = useState("");
  const [nodeNames, setNodeNames] = useState<ReadonlyMap<string, string>>(() => new Map());
  const nextReadAt = useRef<Partial<Record<DaeView, number>>>({});
  const saveNames = useCallback((overview: DaeOverview) => {
    const names = new Map(overview.nodes.filter((node) => node.name).map((node) => [node.id, node.name]));
    if (names.size || !overview.nodes.length) setNodeNames(names);
  }, []);
  const view = tab === "groups" || tab === "nodes" ? "overview" : tab;

  return <section className="page-stack dae-panel" aria-label="dae 透明代理监测">
    <div className="mode-switch dae-tabs" role="group" aria-label="dae 监测视图">
      {tabs.map(({ id, name }) => <Button key={id} size="small"
        aria-pressed={tab === id} tone={tab === id ? "accent" : "neutral"} onClick={() => setTab(id)}>{name}</Button>)}
    </div>
    {tab === "history" ? <DaeHistory nodeId={nodeId} theme={theme} hidden={hidden} names={nodeNames} /> :
      <DaeLiveView key={view} {...props} view={tab === "groups" || tab === "nodes" ? "overview" : tab} tab={tab} group={group} onGroup={setGroup}
        nodeNames={nodeNames} nextReadAt={nextReadAt} onOverview={saveNames}
        onShowGroup={(id) => { setGroup(id); setTab("nodes"); }} />}
  </section>;
}
