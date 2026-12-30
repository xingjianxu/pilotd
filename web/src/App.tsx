import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { MtoneProvider, Tag } from "@bixlab/mtone";
import { fetchNodeTopology, fetchOverview, fetchSession, logout } from "./api/client";
import { PilotdWsClient, type FollowJournal, type SubscribeMessage, type WsConnectionState } from "./api/ws";
import type {
  ActiveLeaseDto,
  FlowSnapshotDto,
  NodeTopologyDto,
  SessionResponseDto,
  WsServerMessage,
} from "./generated";
import { useTheme } from "./useTheme";
import { ConsoleLayout } from "./components/ConsoleLayout";
import { readRoute, routePath, type DetailSubTab, type LanDeviceRoute, type Route } from "./navigation";
import { ConfigSecurityPage } from "./pages/ConfigSecurityPage";
import { LoginPage } from "./pages/LoginPage";
import { monitors } from "./pages/monitors";
import { OverviewPage } from "./pages/OverviewPage";
import { TokensPage } from "./pages/TokensPage";
import {
  applyDelta,
  applySnapshot,
  formatBytes,
  initialOverviewState,
  type OverviewState,
} from "./stores/overviewStore";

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

function hasTimeRange(section: DetailSubTab) {
  return section === "metrics" || monitors.some((monitor) => monitor.id === section);
}

function flowNode(subscription?: SubscribeMessage) {
  return subscription?.requests.find(r => r.module_id === "conntrack" && r.include_details)?.node_id;
}

export default function App() {
  const { theme, toggleTheme } = useTheme();
  const [checkingAuth, setCheckingAuth] = useState(true);
  const [session, setSession] = useState<SessionResponseDto | null>(null);
  const [route, setRoute] = useState(readRoute);
  const [rangeHistory, setRangeHistory] = useState(false);
  const [detailCpuMode, setDetailCpuMode] = useState<"total" | "cores">("total");
  const [memoryLive, setMemoryLive] = useState(false);
  const [clientsHistoryMode, setClientsHistoryMode] = useState(false);
  const [deviceTitle, setDeviceTitle] = useState<{ key: string; label: string }>();
  const [domainsHistoryMode, setDomainsHistoryMode] = useState(false);
  const [trendNode, setTrendNode] = useState<string | null>(null);
  const [flowPaused, setFlowPaused] = useState(false);
  const [firewallNatNode, setFirewallNatNode] = useState<string | null>(null);
  const [pageHidden, setPageHidden] = useState(() => document.hidden);
  const [wsState, setWsState] = useState<WsConnectionState>("closed");
  const [overview, setOverview] = useState<OverviewState>(() => initialOverviewState());
  const [knownNodes, setKnownNodes] = useState(() => new Map<string, boolean>());
  const [liveFlow, setLiveFlow] = useState<FlowSnapshotDto | null>(null);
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
  const flowRef = useRef(liveFlow);
  flowRef.current = liveFlow;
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
      if (msg.snapshot.node_id === flowNode(wsRef.current?.getLastSubscription())) {
        setLiveFlow(msg.snapshot);
      }
    } else if (msg.type === "flow_cleared") {
      setLiveFlow(prev => prev?.node_id === msg.node_id ? null : prev);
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

  // Detail snapshots contain only the subscribed node. Keep the last observed
  // status for the other devices without subscribing to their metrics.
  useEffect(() => {
    setKnownNodes((prev) => {
      if (overview.nodes.every((n) => prev.get(n.node_id) === n.online)) return prev;
      const next = new Map(prev);
      for (const node of overview.nodes) next.set(node.node_id, node.online);
      return next;
    });
  }, [overview.nodes]);

  // Resolve pasted node IDs against the initial overview before requesting details.
  const pendingNode = route.page === "detail" && !knownNodes.has(route.nodeId)
    && !overview.nodes.some((node) => node.node_id === route.nodeId);
  const activeTab = pendingNode ? "overview" : route.page;
  const detailNodeId = route.page === "detail" && !pendingNode ? route.nodeId : null;
  const detailSubTab = route.page === "detail" ? route.section : "metrics";
  const lanDevice = route.page === "detail" ? route.lanDevice : undefined;
  const lanDeviceKey = lanDevice && JSON.stringify([detailNodeId, lanDevice.selection]);
  const lanHistory = lanDevice ? lanDevice.days > 0 : clientsHistoryMode;

  // Load once per tab. Until the page can render, keep the node selected
  // without requesting live collection or connection snapshots.
  const [detailModule, setDetailModule] = useState<typeof import("./pages/NodeDetailPage") | null>();
  const NodeDetailPage = detailModule?.NodeDetailPage;
  useEffect(() => {
    if (session && detailNodeId && detailModule === undefined) {
      void import("./pages/NodeDetailPage").then(setDetailModule, () => setDetailModule(null));
    }
  }, [session, detailNodeId, detailModule]);

  // Only the charts with a common time range share a history selection.
  const detailHistoryMode = rangeHistory && hasTimeRange(detailSubTab);

  const nodeOptions = useMemo(() => Array.from(knownNodes, ([id, online]) => ({
    id, online, cached: activeTab === "detail" && id !== detailNodeId,
  })).sort((a, b) => a.id.localeCompare(b.id)), [knownNodes, activeTab, detailNodeId]);

  const detailNode = detailNodeId
    ? overview.nodes.find((n) => n.node_id === detailNodeId) ?? null
    : null;
  const canProbe = detailNode?.modules.some((m) => m.module_id === "probe" && ["ok", "degraded"].includes(m.state));
  const domainAttrMod = detailNode?.modules.find((m) => m.module_id === "domain_attr");
  const domainAttrEnabled =
    domainAttrMod?.state === "ok" || domainAttrMod?.state === "degraded";
  const cpuDetailsSupported = detailNode?.capabilities.some(
    (capability) => capability.module_id === "sys" && capability.supports_details,
  ) ?? false;
  const cpuDetailsRequested = detailCpuMode === "cores"
    && detailSubTab === "metrics" && cpuDetailsSupported;

  // Resubscribing would make the Hub send the same topology snapshot again.
  const subscriptionTab = detailSubTab === "wireguard" ? "topology" : detailSubTab;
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
      const history = subscriptionTab === "clients" ? lanHistory
        : subscriptionTab === "domains" ? domainsHistoryMode
        : subscriptionTab === "memory" ? !memoryLive
        : detailHistoryMode;
      if (!NodeDetailPage || history) {
        return {
          type: "subscribe",
          node_ids: [detailNodeId],
          modules: [],
          requests: [],
          view: history ? "history" : "detail",
        };
      }
      if (subscriptionTab === "memory" || monitors.some((m) => m.id === subscriptionTab)) {
        return {
          type: "subscribe",
          node_ids: [detailNodeId],
          modules: ["sys"],
          requests: [{ node_id: detailNodeId, module_id: "sys", interval_ms: 1000, include_details: false }],
          view: "detail",
        };
      }
      const baseCharts = subscriptionTab === "metrics" || subscriptionTab === "flows";
      const requests: SubscribeMessage["requests"] = baseCharts ? [
        { node_id: detailNodeId, module_id: "sys", interval_ms: 1000, include_details: cpuDetailsRequested },
        { node_id: detailNodeId, module_id: "net_if", interval_ms: 1000, include_details: false },
      ] : [];
      if (subscriptionTab === "metrics" && canProbe) {
        requests.push({ node_id: detailNodeId, module_id: "probe", interval_ms: 1000, include_details: false });
      }
      if ((subscriptionTab === "flows" && !flowPaused) ||
          (subscriptionTab === "firewall" && firewallNatNode === detailNodeId)) {
        requests.push({
          node_id: detailNodeId,
          module_id: "conntrack",
          interval_ms: 1000,
          include_details: true,
        });
      }
      if (subscriptionTab === "clients") {
        requests.push({
          node_id: detailNodeId,
          module_id: "ebpf_net",
          interval_ms: 1000,
          include_details: false,
        }, {
          node_id: detailNodeId,
          module_id: "lan_clients",
          interval_ms: 1000,
          include_details: false,
        });
      }
      if (subscriptionTab === "domains" && domainAttrEnabled) {
        requests.push({
          node_id: detailNodeId,
          module_id: "ebpf_net",
          interval_ms: 1000,
          include_details: false,
        }, {
          node_id: detailNodeId,
          module_id: "domain_attr",
          interval_ms: 1000,
          include_details: false,
        });
      }
      return {
        type: "subscribe",
        node_ids: [detailNodeId],
        modules: baseCharts ? ["sys", "net_if"] : ["sys"],
        requests,
        view: "detail",
      };
    }
    if (activeTab === "overview") {
      return {
        type: "subscribe",
        node_ids: [],
        modules: ["sys", "net_if"],
        requests: trendNode ? ["sys", "net_if"].map((module_id) => ({
          node_id: trendNode, module_id, interval_ms: 1000, include_details: false,
        })) : [],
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
    NodeDetailPage,
    trendNode,
    canProbe,
    lanHistory,
    cpuDetailsRequested,
    detailHistoryMode,
    detailNodeId,
    subscriptionTab,
    memoryLive,
    domainAttrEnabled,
    domainsHistoryMode,
    flowPaused,
    firewallNatNode,
    pageHidden,
  ]);

  useEffect(() => {
    if (!session) {
      wsRef.current?.close();
      wsRef.current = null;
      return;
    }

    const client = new PilotdWsClient({
      onState: state => {
        setWsState(state);
        if (state !== "connected") setLiveFlow(null);
      },
      onMessage: handleWsMessage,
    });
    wsRef.current = client;
    client.setSubscription(computeSubscription());
    client.connect();

    fetchOverview()
      .then((snap) => {
        if (wsRef.current === client) setOverview((prev) => applySnapshot(prev, snap));
      })
      .catch(() => {});

    return () => {
      client.close();
      if (wsRef.current === client) {
        wsRef.current = null;
      }
    };
  }, [session, handleWsMessage]);

  useEffect(() => {
    if (!session || !wsRef.current) return;
    const subscription = computeSubscription();
    wsRef.current.setSubscription(subscription);
    // Other clients may still hold the lease. FlowPanel owns any frozen copy.
    const node = flowNode(subscription);
    setLiveFlow(prev => prev?.node_id === node ? prev : null);
  }, [session, computeSubscription]);

  useEffect(() => {
    if (!session || !NodeDetailPage || !detailNodeId) return;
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
  }, [session, NodeDetailPage, detailNodeId]);

  useEffect(() => {
    window.__PILOTD_APP__ = {
      reconnectWs: () => wsRef.current?.reconnectNow(),
      getOverviewState: () => overviewRef.current,
      getWsState: () => wsStateRef.current,
      getFlowState: () => {
        const flow = flowRef.current;
        return flow ? { [flow.node_id]: flow } : {};
      },
      getTopologyState: () => topologyRef.current,
      getLeasesState: () => leasesRef.current,
      getSubscription: () => wsRef.current?.getLastSubscription() ?? null,
    };
  }, []);

  const navigate = useCallback((next: Route, replace = false, state: object | null = null) => {
    const path = routePath(next);
    if (window.location.pathname + window.location.search !== path) {
      if (replace) window.history.replaceState(state, "", path);
      else window.history.pushState(state, "", path);
    }
    const changingNode = next.page !== "detail" || next.nodeId !== detailNodeId;
    if (changingNode || !hasTimeRange(next.section)) setRangeHistory(false);
    if (changingNode) {
      setDetailCpuMode("total");
      setClientsHistoryMode(false);
      setDomainsHistoryMode(false);
    }
    if (changingNode || next.section !== "memory") setMemoryLive(false);
    if (changingNode || next.section !== "flows") setFlowPaused(false);
    setRoute(next);
  }, [detailNodeId]);

  useEffect(() => {
    const restore = () => navigate(readRoute(), true);
    window.addEventListener("popstate", restore);
    return () => window.removeEventListener("popstate", restore);
  }, [navigate]);

  useEffect(() => {
    if (pendingNode && overview.snapshotCount > 0) navigate({ page: "overview" }, true);
  }, [pendingNode, overview.snapshotCount, navigate]);

  useEffect(() => {
    // Canonicalize a pasted URL without adding an invalid entry to history.
    const path = routePath(readRoute());
    if (window.location.pathname + window.location.search !== path) {
      window.history.replaceState(window.history.state, "", path);
    }
  }, []);

  const handleOpenNodeDetail = (nodeId: string) => {
    navigate({ page: "detail", nodeId, section: "metrics" });
  };

  const handleLanDevice = (device: LanDeviceRoute) => {
    if (!detailNodeId) return;
    navigate({ page: "detail", nodeId: detailNodeId, section: "clients", lanDevice: device },
      !!lanDevice, lanDevice ? window.history.state : { fromLanRanking: true });
  };

  const handleDeviceTitle = useCallback((label: string) => {
    if (lanDeviceKey) setDeviceTitle({ key: lanDeviceKey, label });
  }, [lanDeviceKey]);

  const handleLanRanking = () => {
    if (!detailNodeId) return;
    if (window.history.state?.fromLanRanking) window.history.back();
    else navigate({ page: "detail", nodeId: detailNodeId, section: "clients" }, true);
  };

  const handleSectionChange = (section: DetailSubTab) => {
    if (section === "clients" && lanDevice) handleLanRanking();
    else if (detailNodeId) navigate({ page: "detail", nodeId: detailNodeId, section });
  };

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
    setKnownNodes(new Map());
    setTopologyByNode({});
    setLeasesByNode({});
    navigate({ page: "overview" }, true);
  };

  if (checkingAuth) {
    return (
      <MtoneProvider theme={theme}>
        <div className="login-shell">
          <span className="muted">正在检查会话…</span>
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
      <ConsoleLayout
        page={activeTab}
        nodeId={activeTab === "detail" ? detailNodeId : null}
        nodes={nodeOptions}
        onSelectNode={handleOpenNodeDetail}
        section={detailSubTab}
        lanDeviceLabel={lanDevice && (deviceTitle?.key === lanDeviceKey ? deviceTitle?.label
          : lanDevice.selection.ip ?? lanDevice.selection.mac)}
        onLanRanking={handleLanRanking}
        onNavigate={(page) => navigate({ page })}
        onSection={handleSectionChange}
        theme={theme}
        onTheme={toggleTheme}
        onLogout={() => void handleLogout()}
        connection={
          <Tag data-testid="ws-state-tag" tone={wsState === "connected" ? "success" : "warning"}>{wsLabel}</Tag>
        }
        storage={overview.storage && (
          <Tag tone={overview.storage.storage_ok ? "neutral" : "error"}>
            {overview.storage.storage_ok
              ? `SQLite ${formatBytes(overview.storage.db_size_bytes)} · ${overview.storage.committed_batches} 批`
              : `存储异常 (${overview.storage.write_errors})`}
          </Tag>
        )}
      >
        {/* Keep drafts and the in-flight write together until the user signs out. */}
        <ConfigSecurityPage csrfToken={session.csrf_token} active={activeTab === "config"} />
        {detailNodeId && detailModule === null ? (
          <p role="alert">节点详情加载失败，请保存草稿后刷新页面重试。</p>
        ) : (pendingNode && wsState !== "reconnecting") || (detailNodeId && !NodeDetailPage) ? (
          <span className="muted" role="status">正在加载节点…</span>
        ) : activeTab === "overview" ? (
          <OverviewPage
            onOpenTokens={() => navigate({ page: "tokens" })}
            onTrendNode={setTrendNode}
            overview={overview}
            theme={theme}
            onOpenNodeDetail={handleOpenNodeDetail}
          />
        ) : detailNodeId && NodeDetailPage ? (
          <NodeDetailPage
            key={detailNodeId}
            nodeId={detailNodeId}
            overview={overview}
            liveFlow={liveFlow?.node_id === detailNodeId ? liveFlow : null}
            topology={topologyByNode[detailNodeId] ?? null}
            leases={leasesByNode[detailNodeId] ?? []}
            theme={theme}
            historyMode={detailHistoryMode}
            cpuMode={detailCpuMode}
            cpuDetailsSupported={cpuDetailsSupported}
            cpuDetailsLive={cpuDetailsRequested && !detailHistoryMode && !pageHidden
              && wsState === "connected" && detailNode?.online === true}
            clientsHistoryMode={clientsHistoryMode}
            lanDevice={lanDevice}
            onLanDevice={handleLanDevice}
            onLanDeviceTitle={handleDeviceTitle}
            domainsHistoryMode={domainsHistoryMode}
            flowPaused={flowPaused}
            csrfToken={session.csrf_token}
            pageHidden={pageHidden}
            wsState={wsState}
            followJournal={followJournal}
            subTab={detailSubTab}
            memoryLive={memoryLive}
            onMemoryLiveChange={setMemoryLive}
            onHistoryModeChange={setRangeHistory}
            onCpuModeChange={setDetailCpuMode}
            onClientsHistoryModeChange={setClientsHistoryMode}
            onDomainsHistoryModeChange={setDomainsHistoryMode}
            onSubTabChange={handleSectionChange}
            onFlowPausedChange={setFlowPaused}
            onFirewallNatNode={setFirewallNatNode}
          />
        ) : activeTab === "tokens" ? (
          <TokensPage csrfToken={session.csrf_token} />
        ) : null}
      </ConsoleLayout>
    </MtoneProvider>
  );
}
