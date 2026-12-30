import { useCallback, useEffect, useRef, useState } from "react";
import { Alert, Button, Tag } from "@bixlab/mtone";
import { fetchFirewall, firewallError, retryFirewall, type FirewallSnapshot } from "../../api/firewall";
import { FirewallEditor } from "../../components/FirewallEditor";
import { formatChartTime } from "../../components/charts/chartDisplay";
import type { ActiveLeaseDto, FlowSnapshotDto } from "../../generated";
import { FirewallAnalysis, NatAnalysis } from "./Analysis";
import { RuleBrowser } from "./Ruleset";
import { appendSnapshot, emptyHistory, POLL_MS, ruleKey } from "./data";
import "./firewall.css";

const views = [
  { id: "rules", label: "规则集" },
  { id: "analysis", label: "拦截与趋势" },
  { id: "nat", label: "NAT 映射" },
  { id: "manage", label: "规则管理" },
] as const;
type View = typeof views[number]["id"];

type Props = {
  nodeId: string;
  csrfToken: string;
  online: boolean;
  connected: boolean;
  hidden: boolean;
  theme: "light" | "dark";
  flow: FlowSnapshotDto | null;
  lease?: ActiveLeaseDto;
  onNatFlow: (active: boolean) => void;
  onService: () => void;
  onFlows: () => void;
};

export default function FirewallPage({
  nodeId, csrfToken, online, connected, hidden, theme, flow, lease, onNatFlow, onService, onFlows,
}: Props) {
  const [view, setView] = useState<View>("rules");
  const [paused, setPaused] = useState(false);
  const [fresh, setFresh] = useState(false);
  const [snapshot, setSnapshot] = useState<FirewallSnapshot>();
  const [history, setHistory] = useState(emptyHistory);
  const [selectedRule, setSelectedRule] = useState("");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const nextReadAt = useRef(0);
  const request = useRef<AbortController | null>(null);
  const available = !hidden && online && connected;
  const reading = available && !paused && view !== "nat";
  const natActive = available && view === "nat";
  useEffect(() => {
    if (!natActive) return;
    onNatFlow(true);
    return () => onNatFlow(false);
  }, [natActive, onNatFlow]);
  const refreshNow = useCallback(() => {
    request.current?.abort();
    setRefresh(value => value + 1);
  }, []);
  const refreshAfterWrite = useCallback(() => {
    setFresh(false);
    setSnapshot(undefined);
    refreshNow();
  }, [refreshNow]);

  useEffect(() => {
    if (!available) {
      setSnapshot(undefined);
      setError("");
      setHistory(emptyHistory);
    } else if (!reading) {
      setHistory(current => current.previous ? { ...current, previous: undefined } : current);
    }
    if (!reading) {
      setFresh(false);
      setLoading(false);
      return;
    }
    const controller = new AbortController();
    request.current = controller;
    const signal = controller.signal;
    let timer: number | undefined;
    async function read() {
      if (signal.aborted || document.hidden) return;
      setLoading(true);
      nextReadAt.current = performance.now() + 1000;
      let retry = true;
      try {
        const result = await fetchFirewall(nodeId, signal);
        if (signal.aborted || document.hidden) return;
        setSnapshot(result);
        setFresh(true);
        setHistory(current => appendSnapshot(current, result.ruleset));
        setError("");
      } catch (cause) {
        if (signal.aborted || document.hidden) return;
        retry = retryFirewall(cause);
        setSnapshot(undefined);
        setHistory(current => retry ? { ...current, previous: undefined } : emptyHistory);
        setError(firewallError(cause));
      } finally {
        if (!signal.aborted) {
          setLoading(false);
          if (retry) timer = window.setTimeout(read, POLL_MS);
        }
      }
    }
    timer = window.setTimeout(read, Math.max(0, nextReadAt.current - performance.now()));
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      request.current = null;
    };
  }, [available, nodeId, reading, refresh]);

  const current = available ? snapshot : undefined;
  return <section className="page-stack firewall-panel" aria-label="nftables 防火墙" hidden={hidden}>
    <div className="topbar">
      <div className="mode-switch firewall-tabs" role="group" aria-label="防火墙视图">
        {views.map(({ id, label }) => <Button key={id} size="small" onClick={() => setView(id)}
          tone={view === id ? "accent" : "neutral"} aria-pressed={view === id}>{label}</Button>)}
      </div>
      <Button size="small" variant="ghost" onClick={onService}>查看 nftables 服务</Button>
    </div>
    {!online && <Alert tone="warning" title="节点离线，防火墙数据暂不可用。" />}
    {online && !connected && <Alert tone="info" title="正在恢复监控连接。" />}
    {view !== "nat" && available && <>
      <div className="topbar">
        <div className="module-badges tabular">
          {current && <span className="muted">规则集采样 {formatChartTime(current.ruleset.collected_at_ms / 1000)}</span>}
          {current?.ruleset.truncated && <Tag tone="warning">规则集结果已截断</Tag>}
          {paused && <Tag tone="warning">已暂停刷新</Tag>}
        </div>
        <div className="topbar-group">
          <Button size="small" aria-pressed={paused} onClick={() => setPaused(value => !value)}>
            {paused ? "恢复刷新" : "暂停刷新"}
          </Button>
          <Button size="small" loading={loading} disabled={paused || loading} onClick={refreshNow}>刷新</Button>
        </div>
      </div>
      {current?.ruleset.truncated && <Alert tone="warning"
        title={current.ruleset.omitted_items > 0
          ? `已省略 ${current.ruleset.omitted_items} 个规则集条目，本次不比较规则变化与命中速率。`
          : "当前只显示已采集的规则集条目，本次不比较规则变化与命中速率。"} />}
      {error && <Alert tone="warning" title={error} />}
      {!current && !error && !paused && <span className="muted" role="status">正在读取防火墙快照…</span>}
    </>}
    {view === "rules" && current && <RuleBrowser snapshot={current.ruleset} changes={history.changes} onTrend={rule => {
      setSelectedRule(ruleKey(rule));
      setView("analysis");
    }} />}
    {view === "analysis" && current && <FirewallAnalysis logs={current.logs} collectedAt={current.collected_at_secs}
      rules={current.ruleset.rules} samples={history.trend} selection={selectedRule} onSelect={setSelectedRule} theme={theme} />}
    {view === "nat" && available && <NatAnalysis snapshot={flow} lease={lease} onFlows={onFlows} />}
    <div hidden={view !== "manage"}>
      <FirewallEditor nodeId={nodeId} csrfToken={csrfToken}
        active={view === "manage" && reading && fresh && !!current && !error}
        status={current?.management ?? null} onRefresh={refreshAfterWrite} />
    </div>
  </section>;
}
