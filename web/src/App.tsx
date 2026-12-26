import { useCallback, useEffect, useRef, useState } from "react";
import { Button, Card, MtoneProvider, Tag } from "@bixlab/mtone";
import { fetchNodeTopology, fetchOverview, fetchSession, logout } from "./api/client";
import { PilotdWsClient, type FollowJournal, type SubscribeMessage, type WsConnectionState } from "./api/ws";
import type {
  ActiveLeaseDto,
  FlowSnapshotDto,
  NodeTopologyDto,
  SessionResponseDto,
  WsServerMessage,
} from "./generated";
import { ConfigSecurityPage } from "./pages/ConfigSecurityPage";
import { LoginPage } from "./pages/LoginPage";
import { monitors } from "./pages/monitors";
import { NodeDetailPage, type DetailSubTab } from "./pages/NodeDetailPage";
import { OverviewPage } from "./pages/OverviewPage";
import { TokensPage } from "./pages/TokensPage";
import {
  applyDelta,
  applySnapshot,
  formatBytes,
  initialOverviewState,
  type OverviewState,
} from "./stores/overviewStore";

type ActiveTab = "overview" | "detail" | "config" | "tokens";

declare global {
  interface Window {
    __PILOTD_APP__?: {
      reconnectWs: () => void;
      getOverviewState: () => OverviewState;
      getWsState: () => WsConnectionState;
      getFlowState: () => Record<string, FlowSnapshotDto>;
      getTopologyState: () => Record<string, NodeTopologyDto>;
      getLeasesState: () => Record<string, ActiveLeaseDto[]>;
      getSubscription: () => SubscribeMessage | null;
    };
  }
}

export default function App() {
  const [theme, setTheme] = useState<"light" | "dark">("light");
  const [checkingAuth, setCheckingAuth] = useState(true);
  const [session, setSession] = useState<SessionResponseDto | null>(null);
  const [activeTab, setActiveTab] = useState<ActiveTab>("overview");
  const [detailNodeId, setDetailNodeId] = useState<string | null>(null);
  const [detailHistoryMode, setDetailHistoryMode] = useState(false);
  const [detailCpuMode, setDetailCpuMode] = useState<"total" | "cores">("total");
  const [memoryLive, setMemoryLive] = useState(false);
  const [detailSubTab, setDetailSubTab] = useState<DetailSubTab>("metrics");
  const [clientsHistoryMode, setClientsHistoryMode] = useState(false);
  const [domainsHistoryMode, setDomainsHistoryMode] = useState(false);
  const [flowPaused, setFlowPaused] = useState(false);
  const [pageHidden, setPageHidden] = useState(() => document.hidden);
  const [wsState, setWsState] = useState<WsConnectionState>("closed");
  const [overview, setOverview] = useState<OverviewState>(() => initialOverviewState());
  const [knownNodeIds, setKnownNodeIds] = useState<string[]>([]);
  const [flowsByNode, setFlowsByNode] = useState<Record<string, FlowSnapshotDto>>({});
  const [topologyByNode, setTopologyByNode] = useState<Record<string, NodeTopologyDto>>({});
  const [leasesByNode, setLeasesByNode] = useState<Record<string, ActiveLeaseDto[]>>({});

  const wsRef = useRef<PilotdWsClient | null>(null);
  const followJournal: FollowJournal = useCallback(
    (request, onMessage) => wsRef.current?.followJournal(request, onMessage) ?? null,
    [],
  );
  const overviewRef = useRef(overview);
  overviewRef.current = overview;
  const wsStateRef = useRef(wsState);
  wsStateRef.current = wsState;
  const flowsRef = useRef(flowsByNode);
  flowsRef.current = flowsByNode;
  const topologyRef = useRef(topologyByNode);
  topologyRef.current = topologyByNode;
  const leasesRef = useRef(leasesByNode);
  leasesRef.current = leasesByNode;

  useEffect(() => {
    const onVis = () => setPageHidden(document.hidden);
    document.addEventListener("visibilitychange", onVis);
    return () => document.removeEventListener("visibilitychange", onVis);
  }, []);

  useEffect(() => {
    let alive = true;
    fetchSession()
      .then((s) => {
        if (alive) setSession(s);
      })
      .catch(() => {
        if (alive) setSession(null);
      })
      .finally(() => {
        if (alive) setCheckingAuth(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  const handleWsMessage = useCallback((msg: WsServerMessage) => {
    if (msg.type === "snapshot") {
      setOverview((prev) => applySnapshot(prev, msg.snapshot));
      setKnownNodeIds((prev) => {
        const next = new Set(prev);
        for (const n of msg.snapshot.nodes) next.add(n.node_id);
        return Array.from(next).sort();
      });
      setLeasesByNode((prev) => {
        const next = { ...prev };
        for (const n of msg.snapshot.nodes) {
          next[n.node_id] = n.active_leases ?? [];
        }
        return next;
      });
    } else if (msg.type === "delta") {
      setOverview((prev) =>
        applyDelta(prev, msg.server_time_ms, msg.node, msg.points, msg.storage),
      );
      setLeasesByNode((prev) => ({
        ...prev,
        [msg.node.node_id]: msg.node.active_leases ?? [],
      }));
    } else if (msg.type === "flow_snapshot") {
      setFlowsByNode((prev) => ({
        ...prev,
        [msg.snapshot.node_id]: msg.snapshot,
      }));
    } else if (msg.type === "flow_cleared") {
      setFlowsByNode((prev) => {
        if (!(msg.node_id in prev)) return prev;
        const next = { ...prev };
        delete next[msg.node_id];
        return next;
      });
    } else if (msg.type === "topology") {
      setTopologyByNode((prev) => ({
        ...prev,
        [msg.topology.node_id]: msg.topology,
      }));
    } else if (msg.type === "lease_status") {
      setLeasesByNode((prev) => ({
        ...prev,
        [msg.node_id]: msg.leases,
      }));
    }
  }, []);

  const detailNode = detailNodeId
    ? overview.nodes.find((n) => n.node_id === detailNodeId) ?? null
    : null;
  const domainAttrMod = detailNode?.modules.find((m) => m.module_id === "domain_attr");
  const domainAttrEnabled =
    domainAttrMod?.state === "ok" || domainAttrMod?.state === "degraded";
  const cpuDetailsSupported = detailNode?.capabilities.some(
    (capability) => capability.module_id === "sys" && capability.supports_details,
  ) ?? false;
  const cpuDetailsRequested = detailCpuMode === "cores"
    && detailSubTab === "metrics" && cpuDetailsSupported;

  const computeSubscription = useCallback((): SubscribeMessage => {
    if (pageHidden) {
      return {
        type: "subscribe",
        node_ids: [],
        modules: ["sys", "net_if"],
        requests: [],
        view: "hidden",
      };
    }
    if (activeTab === "detail" && detailNodeId) {
      if ((detailHistoryMode && detailSubTab === "memory" && memoryLive)
        || (!detailHistoryMode && monitors.some((m) => m.id === detailSubTab))) {
        return {
          type: "subscribe",
          node_ids: [detailNodeId],
          modules: ["sys"],
          requests: [{ node_id: detailNodeId, module_id: "sys", interval_ms: 1000, include_details: false }],
          view: "detail",
        };
      }
      if (detailHistoryMode) {
        return {
          type: "subscribe",
          node_ids: [detailNodeId],
          modules: [],
          requests: [],
          view: "history",
        };
      }
      if (detailSubTab === "processes" || detailSubTab === "agent" || detailSubTab === "terminal" || detailSubTab === "shell") {
        return {
          type: "subscribe",
          node_ids: [detailNodeId],
          modules: ["sys"],
          requests: [],
          view: "detail",
        };
      }
      const requests: SubscribeMessage["requests"] = [
        { node_id: detailNodeId, module_id: "sys", interval_ms: 1000, include_details: cpuDetailsRequested },
        { node_id: detailNodeId, module_id: "net_if", interval_ms: 1000, include_details: false },
      ];
      if (detailSubTab === "flows" && !flowPaused) {
        requests.push({
          node_id: detailNodeId,
          module_id: "conntrack",
          interval_ms: 1000,
          include_details: true,
        });
      }
      if (detailSubTab === "clients" && !clientsHistoryMode) {
        requests.push({
          node_id: detailNodeId,
          module_id: "lan_clients",
          interval_ms: 2000,
          include_details: false,
        });
      }
      if (detailSubTab === "domains" && !domainsHistoryMode && domainAttrEnabled) {
        requests.push({
          node_id: detailNodeId,
          module_id: "domain_attr",
          interval_ms: 3000,
          include_details: false,
        });
      }
      return {
        type: "subscribe",
        node_ids: [detailNodeId],
        modules: ["sys", "net_if"],
        requests,
        view: "detail",
      };
    }
    if (activeTab === "overview") {
      return {
        type: "subscribe",
        node_ids: [],
        modules: ["sys", "net_if"],
        requests: [],
        view: "overview",
      };
    }
    return {
      type: "subscribe",
      node_ids: [],
      modules: [],
      requests: [],
      view: activeTab,
    };
  }, [
    activeTab,
    clientsHistoryMode,
    cpuDetailsRequested,
    detailHistoryMode,
    detailNodeId,
    detailSubTab,
    memoryLive,
    domainAttrEnabled,
    domainsHistoryMode,
    flowPaused,
    pageHidden,
  ]);

  useEffect(() => {
    if (!session) {
      wsRef.current?.close();
      wsRef.current = null;
      return;
    }

    fetchOverview()
      .then((snap) => setOverview((prev) => applySnapshot(prev, snap)))
      .catch(() => {});

    const client = new PilotdWsClient({
      onState: setWsState,
      onMessage: handleWsMessage,
    });
    wsRef.current = client;
    client.setSubscription(computeSubscription());
    client.connect();

    return () => {
      client.close();
      if (wsRef.current === client) {
        wsRef.current = null;
      }
    };
  }, [session, handleWsMessage]);

  useEffect(() => {
    if (!session || !wsRef.current) return;
    wsRef.current.setSubscription(computeSubscription());
  }, [session, computeSubscription]);

  useEffect(() => {
    if (!session || activeTab !== "detail" || !detailNodeId) return;
    let alive = true;
    fetchNodeTopology(detailNodeId)
      .then((topo) => {
        if (alive && topo.snapshot_seq > 0) {
          setTopologyByNode((prev) => ({ ...prev, [detailNodeId]: topo }));
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [session, activeTab, detailNodeId]);

  useEffect(() => {
    window.__PILOTD_APP__ = {
      reconnectWs: () => wsRef.current?.reconnectNow(),
      getOverviewState: () => overviewRef.current,
      getWsState: () => wsStateRef.current,
      getFlowState: () => flowsRef.current,
      getTopologyState: () => topologyRef.current,
      getLeasesState: () => leasesRef.current,
      getSubscription: () => wsRef.current?.getLastSubscription() ?? null,
    };
  }, []);

  const handleOpenNodeDetail = useCallback((nodeId: string) => {
    setDetailNodeId(nodeId);
    setDetailHistoryMode(false);
    setDetailCpuMode("total");
    setDetailSubTab("metrics");
    setMemoryLive(false);
    setFlowPaused(false);
    setActiveTab("detail");
  }, []);

  const handleLogout = async () => {
    if (session) {
      try {
        await logout(session.csrf_token);
      } catch {
        // clear local session regardless
      }
    }
    wsRef.current?.close();
    setSession(null);
    setOverview(initialOverviewState());
    setKnownNodeIds([]);
    setFlowsByNode({});
    setTopologyByNode({});
    setLeasesByNode({});
    setActiveTab("overview");
  };

  if (checkingAuth) {
    return (
      <MtoneProvider theme={theme}>
        <div className="login-shell">
          <span className="muted">正在检查会话...</span>
        </div>
      </MtoneProvider>
    );
  }

  if (!session) {
    return (
      <MtoneProvider theme={theme}>
        <LoginPage onLoggedIn={setSession} />
      </MtoneProvider>
    );
  }

  const wsLabel =
    wsState === "connected"
      ? "WS 已连接"
      : wsState === "reconnecting"
        ? "WS 重连中"
        : wsState === "connecting"
          ? "WS 连接中"
          : "WS 离线";

  return (
    <MtoneProvider theme={theme}>
      <div className="app-shell">
        <Card>
          <div className="topbar">
            <div className="topbar-group">
              <h1 className="brand-title">pilotd</h1>
              <Button
                size="small"
                onClick={() => setActiveTab("overview")}
                aria-pressed={activeTab === "overview"}
              >
                多节点总览
              </Button>
              <Button
                size="small"
                onClick={() => setActiveTab("config")}
                aria-pressed={activeTab === "config"}
              >
                节点配置
              </Button>
              <Button
                size="small"
                onClick={() => setActiveTab("tokens")}
                aria-pressed={activeTab === "tokens"}
              >
                节点 Token
              </Button>
            </div>
            <div className="topbar-group tabular">
              <Tag data-testid="ws-state-tag">{wsLabel}</Tag>
              {overview.storage && (
                <Tag>
                  {overview.storage.storage_ok
                    ? `SQLite ${formatBytes(overview.storage.db_size_bytes)} · ${overview.storage.committed_batches} 批`
                    : `存储异常 (${overview.storage.write_errors})`}
                </Tag>
              )}
              <Button
                size="small"
                onClick={() => setTheme((t) => (t === "light" ? "dark" : "light"))}
              >
                {theme === "light" ? "深色" : "浅色"}
              </Button>
              <Button size="small" onClick={() => void handleLogout()}>
                登出
              </Button>
            </div>
          </div>
        </Card>

        {activeTab === "overview" ? (
          <OverviewPage
            overview={overview}
            leasesByNode={leasesByNode}
            theme={theme}
            onOpenNodeDetail={handleOpenNodeDetail}
          />
        ) : activeTab === "detail" && detailNodeId ? (
          <NodeDetailPage
            nodeId={detailNodeId}
            availableNodeIds={knownNodeIds}
            overview={overview}
            liveFlow={flowsByNode[detailNodeId] ?? null}
            topology={topologyByNode[detailNodeId] ?? null}
            leases={leasesByNode[detailNodeId] ?? []}
            theme={theme}
            historyMode={detailHistoryMode}
            cpuMode={detailCpuMode}
            cpuDetailsSupported={cpuDetailsSupported}
            cpuDetailsLive={cpuDetailsRequested && !detailHistoryMode && !pageHidden
              && wsState === "connected" && detailNode?.online === true}
            clientsHistoryMode={clientsHistoryMode}
            domainsHistoryMode={domainsHistoryMode}
            flowPaused={flowPaused}
            csrfToken={session.csrf_token}
            pageHidden={pageHidden}
            wsState={wsState}
            followJournal={followJournal}
            subTab={detailSubTab}
            memoryLive={memoryLive}
            onMemoryLiveChange={setMemoryLive}
            onBack={() => setActiveTab("overview")}
            onSelectNode={handleOpenNodeDetail}
            onHistoryModeChange={setDetailHistoryMode}
            onCpuModeChange={setDetailCpuMode}
            onClientsHistoryModeChange={setClientsHistoryMode}
            onDomainsHistoryModeChange={setDomainsHistoryMode}
            onSubTabChange={(t) => {
              setDetailSubTab(t);
              if (t !== "memory") setMemoryLive(false);
              if (t !== "flows") {
                setFlowPaused(false);
              }
            }}
            onFlowPausedChange={setFlowPaused}
          />
        ) : activeTab === "config" ? (
          <ConfigSecurityPage csrfToken={session.csrf_token} />
        ) : (
          <TokensPage csrfToken={session.csrf_token} />
        )}
      </div>
    </MtoneProvider>
  );
}
