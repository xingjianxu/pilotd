import { DetailTable, type DetailColumn } from "../components/DetailTable";
import { DeviceAddress, NetworkNames } from "../components/DeviceAddress";
import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react";
import type uPlot from "uplot";
import { Alert, Button, Card, Collapse, PageLayout, Tag, Toolbar } from "@bixlab/mtone";
import {
  fetchNodeConntrack,
  fetchNodeDetailSeries,
  fetchNodeDomains,
  fetchNodeDomainsHistory,
  fetchNodeHistory,
  fetchNodeLanClients,
  fetchNodeLanClientsHistory,
  fetchNodeProbes,
} from "../api/client";
import type { DaeConnectionFilter } from "../api/dae";
import type { FollowJournal, WsConnectionState } from "../api/ws";
import { ChartPanel } from "../components/charts/ChartPanel";
import type {
  ActiveLeaseDto,
  ConntrackSummaryDto,
  FlowSnapshotDto,
  HistoryPointDto,
  HistoryQueryResponseDto,
  LanClientHourlyRankDto,
  LanClientPolicyRankDto,
  LanClientRankDto,
  LanPeerRowDto,
  ModuleHealthDto,
  NodeDetailSeriesDto,
  NodeDomainsHistoryResponseDto,
  NodeDomainsResponseDto,
  NodeLanClientsHistoryResponseDto,
  NodeLanClientsResponseDto,
  NodeTopologyDto,
  ProbeTargetSummaryDto,
} from "../generated";
import {
  buildAlignedPair,
  buildAlignedSeries,
  formatBytes,
  formatCountDatum,
  formatCoverageLabel,
  formatDataAge,
  formatDurationSecs,
  formatLossPpmDatum,
  formatModuleStateLabel,
  formatMsDatum,
  formatPercentDatum,
  type OverviewState,
} from "../stores/overviewStore";
import { Users } from "./Users";
import { DomainsPanel } from "./DomainsPanel";
import type { ProcessTarget } from "../api/process";
import { ListeningPorts } from "./ListeningPorts";
import { Packages } from "./Packages";
import { FlowPanel } from "./FlowPanel";
import { TopologyPanel } from "./TopologyPanel";
import { TopologySnapshot } from "./TopologySnapshot";
import { WireGuardPanel } from "./WireGuardPanel";
import { LanDeviceDetail, LanRanking } from "./LanPeers";
import { DhcpLeases } from "./DhcpLeases";
import { SystemMonitor } from "./SystemMonitor";
import { detailLocation, type DetailSubTab, type LanDeviceRoute, type LanDeviceSelection } from "../navigation";
import { monitors } from "./monitors";
import { MemoryPanel } from "./MemoryPanel";
import { HardwareAssets } from "./HardwareAssets";
import { DiskUsage } from "./DiskUsage";
import { AgentDiagnostics } from "./AgentDiagnostics";
import { ProcessManagement } from "./ProcessManagement";
import { SystemLogs } from "../components/SystemdJournal";
import { SystemdServices } from "./SystemdServices";

const SYNC_KEY = "pilotd-detail-sync";
type Days = 1 | 7 | 30;

function TrafficRange({ history, days, onHistory, onDays }: {
  history: boolean; days: Days; onHistory: (history: boolean) => void; onDays: (days: Days) => void;
}) {
  return <div className="topbar-group">
    <div className="mode-switch" role="group" aria-label="流量模式">
      <Button size="small" tone={!history ? "accent" : "neutral"} aria-pressed={!history}
        onClick={() => onHistory(false)}>实时监控</Button>
      <Button size="small" tone={history ? "accent" : "neutral"} aria-pressed={history}
        onClick={() => onHistory(true)}>历史查询</Button>
    </div>
    {history && (
      <div className="mode-switch" role="group" aria-label="历史天数">
        {([1, 7, 30] as const).map(value => (
          <Button size="small" key={value} aria-pressed={days === value}
            onClick={() => onDays(value)}>{value}天</Button>
        ))}
      </div>
    )}
  </div>;
}

function deviceIdentitySource(value: string): string {
  switch (value) {
    case "neighbor": return "邻居表";
    case "dhcp": return "DHCP 租约";
    case "neighbor+dhcp": return "邻居表和 DHCP";
    case "neighbor+dhcp_mac": return "邻居表和 DHCP（按 MAC）";
    case "merged": return "已合并";
    case "unknown": return "未知";
    default: return value;
  }
}

// Bit order follows QUALITY_FLAG_* in pilotd-hub/src/ingest/aggregate.rs.
const qualityFlags = ["无数据", "部分覆盖", "估算", "采样缺口", "时钟异常", "计数器重置"];

function deviceQuality(flags: number): string {
  const labels = qualityFlags.filter((_, bit) => flags & (1 << bit));
  const extra = flags & ~((1 << qualityFlags.length) - 1);
  if (extra) labels.push(`0x${(extra >>> 0).toString(16)}`);
  return labels.join("、") || "无标记";
}

function deviceField(value: string): string {
  return value === "unknown" ? "未知" : value === "other" ? "其他" : value;
}

const RemoteTerminal = lazy(() => import("./RemoteTerminal").catch(() => ({
  default: () => <p role="alert">终端加载失败，请保存草稿后刷新页面重试。</p>,
})));

const FirewallPage = lazy(() => import("./firewall/FirewallPage").catch(() => ({
  default: () => <p role="alert">防火墙页面加载失败，请刷新重试。</p>,
})));

const DaePage = lazy(() => import("./dae/DaePage").catch(() => ({
  default: () => <p role="alert">dae 页面加载失败，请刷新重试。</p>,
})));

type RangePreset = "live" | "1h" | "24h" | "7d" | "30d" | "1y";

const RANGE_OPTIONS: { key: RangePreset; label: string; spanMs: number }[] = [
  { key: "1h", label: "1小时", spanMs: 3_600_000 },
  { key: "24h", label: "24小时", spanMs: 24 * 3_600_000 },
  { key: "7d", label: "7天", spanMs: 7 * 24 * 3_600_000 },
  { key: "30d", label: "30天", spanMs: 30 * 24 * 3_600_000 },
  { key: "1y", label: "1年", spanMs: 365 * 24 * 3_600_000 },
];

type Props = {
  nodeId: string;
  overview: OverviewState;
  liveFlow: FlowSnapshotDto | null;
  topology: NodeTopologyDto | null;
  leases: ActiveLeaseDto[];
  theme: "light" | "dark";
  historyMode: boolean;
  cpuMode: "total" | "cores";
  cpuDetailsSupported: boolean;
  cpuDetailsLive: boolean;
  clientsHistoryMode: boolean;
  lanDevice?: LanDeviceRoute;
  onLanDevice: (device: LanDeviceRoute) => void;
  onLanDeviceTitle: (title: string) => void;
  domainsHistoryMode: boolean;
  flowPaused: boolean;
  csrfToken: string;
  pageHidden: boolean;
  wsState: WsConnectionState;
  followJournal: FollowJournal;
  subTab: DetailSubTab;
  memoryLive: boolean;
  onMemoryLiveChange: (live: boolean) => void;
  onHistoryModeChange: (history: boolean) => void;
  onCpuModeChange: (mode: "total" | "cores") => void;
  onClientsHistoryModeChange: (history: boolean) => void;
  onDomainsHistoryModeChange: (history: boolean) => void;
  onSubTabChange: (tab: DetailSubTab) => void;
  onFlowPausedChange: (paused: boolean) => void;
  onFirewallNatNode: (nodeId: string | null) => void;
};

function buildHistoryPair(
  p1: HistoryPointDto[],
  p2: HistoryPointDto[],
  field: "weighted_mean" | "effective_rate_per_sec",
  scale: number,
  granularityMs: number,
  p3?: HistoryPointDto[],
): uPlot.AlignedData {
  const tsSet = new Set<number>();
  const series = p3 ? [p1, p2, p3] : [p1, p2];
  const values = series.map((points) => {
    const bySecond = new Map<number, number | null>();
    for (const point of points) {
      const second = Math.floor(point.bucket_start_ms / 1000);
      tsSet.add(second);
      const value = point[field];
      bySecond.set(second, value !== null && point.sample_count > 0 ? value * scale : null);
    }
    return bySecond;
  });
  const sorted = Array.from(tsSet).sort((a, b) => a - b);
  const stepSec = Math.max(1, Math.floor(granularityMs / 1000));
  const xs: number[] = [];
  for (const t of sorted) {
    if (xs.length > 0 && t - xs[xs.length - 1] > stepSec * 1.5) {
      xs.push(xs[xs.length - 1] + stepSec);
    }
    xs.push(t);
  }
  return [xs, ...values.map((bySecond) => xs.map((second) => bySecond.get(second) ?? null))];
}

function findHistorySeriesByLabel(
  historyData: HistoryQueryResponseDto,
  metricId: string,
  labelKey: "cpu" | "iface",
  labelValue: string,
): HistoryPointDto[] {
  if (!labelValue) return [];
  return historyData.series.find((series) => series.metric_id === metricId
    && JSON.parse(series.labels_json)[labelKey] === labelValue)?.points ?? [];
}

export function NodeDetailPage({
  nodeId,
  overview,
  liveFlow,
  topology,
  leases,
  theme,
  historyMode,
  cpuMode,
  cpuDetailsSupported,
  cpuDetailsLive,
  clientsHistoryMode,
  lanDevice,
  onLanDevice,
  onLanDeviceTitle,
  domainsHistoryMode,
  flowPaused,
  csrfToken,
  pageHidden,
  wsState,
  followJournal,
  subTab,
  memoryLive,
  onMemoryLiveChange,
  onHistoryModeChange,
  onCpuModeChange,
  onClientsHistoryModeChange,
  onDomainsHistoryModeChange,
  onSubTabChange,
  onFlowPausedChange,
  onFirewallNatNode,
}: Props) {
  const onNatFlow = useCallback((active: boolean) => {
    onFirewallNatNode(active ? nodeId : null);
  }, [nodeId, onFirewallNatNode]);

  const [daeFilter, setDaeFilter] = useState<DaeConnectionFilter>();
  useEffect(() => {
    if (subTab !== "dae") setDaeFilter(undefined);
  }, [subTab]);
  function openDaeConnections(filter: DaeConnectionFilter) {
    setDaeFilter(filter);
    onSubTabChange("dae");
  }

  const [clockTick, setClockTick] = useState(() => Date.now());
  const [processTarget, setProcessTarget] = useState<{ nodeId: string; target: ProcessTarget }>();
  useEffect(() => {
    if (subTab !== "processes" || processTarget?.nodeId !== nodeId) setProcessTarget(undefined);
  }, [nodeId, processTarget?.nodeId, subTab]);
  const [serviceTarget, setServiceTarget] = useState<{ nodeId: string; unit: string; showLogs: boolean }>();
  useEffect(() => {
    if (subTab !== "systemd" || serviceTarget?.nodeId !== nodeId) setServiceTarget(undefined);
  }, [nodeId, serviceTarget?.nodeId, subTab]);
  function openService(unit: string, showLogs = false) {
    setServiceTarget({ nodeId, unit, showLogs });
    onSubTabChange("systemd");
  }
  const [selectedCpu, setSelectedCpu] = useState<string>("total");
  const [selectedIface, setSelectedIface] = useState<string>("");
  const [detailSeries, setDetailSeries] = useState<NodeDetailSeriesDto | null>(null);
  const [probesFallback, setProbesFallback] = useState<ProbeTargetSummaryDto[]>([]);
  const [conntrackFallback, setConntrackFallback] = useState<ConntrackSummaryDto | null>(null);
  const [openPoliciesFor, setOpenPoliciesFor] = useState<string>();
  const lanDeviceKey = lanDevice ? JSON.stringify(lanDevice.selection) : undefined;
  const policyScope = lanDeviceKey ?? "ranking";
  const showPolicies = openPoliciesFor === policyScope;
  const [selectedLanRow, setSelectedLanRow] = useState<{ key: string; days: number; row: LanPeerRowDto }>();
  const [lanClients, setLanClients] = useState<NodeLanClientsResponseDto | null>(null);
  const [lanClientsHistory, setLanClientsHistory] =
    useState<NodeLanClientsHistoryResponseDto | null>(null);
  const [lanClientsRangeDays, setLanClientsRangeDays] = useState<Days>(30);
  const [detailHistoryDays, setDetailHistoryDays] = useState<Days>();
  const effectiveLanDays = lanDevice?.days ?? (clientsHistoryMode ? lanClientsRangeDays : 0);
  const [lanClientsHistoryErr, setLanClientsHistoryErr] = useState<string | null>(null);
  const [domainsLive, setDomainsLive] = useState<NodeDomainsResponseDto | null>(null);
  const [domainsHistory, setDomainsHistory] = useState<NodeDomainsHistoryResponseDto | null>(null);
  const [domainsRangeDays, setDomainsRangeDays] = useState<Days>(30);
  const [domainsObsFilter, setDomainsObsFilter] = useState<string>("");
  const [domainsDirFilter, setDomainsDirFilter] = useState<string>("");
  const [domainsKnownObs, setDomainsKnownObs] = useState<string[]>([]);
  const [domainsErr, setDomainsErr] = useState<string | null>(null);
  const [rangePreset, setRangePreset] = useState<RangePreset>("live");
  const [customRange, setCustomRange] = useState<{ startMs: number; endMs: number } | null>(null);
  const [historyData, setHistoryData] = useState<HistoryQueryResponseDto | null>(null);
  const [historyError, setHistoryError] = useState<string | null>(null);

  const showOverview = subTab === "metrics";
  useEffect(() => {
    setSelectedCpu("total");
    setSelectedIface("");
    setDetailSeries(null);
    setProbesFallback([]);
    setConntrackFallback(null);
    setLanClients(null);
    setLanClientsHistory(null);
    setLanClientsHistoryErr(null);
    setDomainsLive(null);
    setDomainsHistory(null);
    setDomainsKnownObs([]);
    setDomainsObsFilter("");
    setDomainsDirFilter("");
    setDomainsErr(null);
    setHistoryData(null);
    setHistoryError(null);
    setCustomRange(null);
  }, [nodeId]);

  useEffect(() => {
    const id = window.setInterval(() => setClockTick(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (!historyMode && rangePreset !== "live") {
      setRangePreset("live");
      setCustomRange(null);
    } else if (historyMode && rangePreset === "live") {
      setRangePreset("1h");
    }
  }, [historyMode, rangePreset]);

  const node = useMemo(
    () => overview.nodes.find((n) => n.node_id === nodeId) ?? null,
    [overview.nodes, nodeId],
  );
  const selectedOverviewSeries = overview.seriesByNode[nodeId];
  const estimatedServerNowMs = overview.serverTimeMs + Math.max(0, clockTick - overview.receivedAtMs);

  const availableCpus = cpuDetailsLive && detailSeries?.node_id === nodeId
    ? detailSeries.available_cpus.filter((cpu) => cpu !== "total")
    : [];

  const availableIfaces = useMemo(() => {
    const list = detailSeries?.available_ifaces?.length
      ? detailSeries.available_ifaces
      : (node?.available_ifaces ?? []);
    if (list.length > 0) return list;
    return selectedOverviewSeries?.primary_iface ? [selectedOverviewSeries.primary_iface] : [];
  }, [detailSeries?.available_ifaces, node?.available_ifaces, selectedOverviewSeries?.primary_iface]);

  const activeIface = useMemo(() => {
    if (selectedIface && availableIfaces.includes(selectedIface)) return selectedIface;
    if (node?.primary_net_if?.iface && availableIfaces.includes(node.primary_net_if.iface)) {
      return node.primary_net_if.iface;
    }
    return availableIfaces[0] ?? "";
  }, [selectedIface, availableIfaces, node?.primary_net_if?.iface]);

  const activeCpu = availableCpus.includes(selectedCpu) ? selectedCpu : (availableCpus[0] ?? "total");
  const cpuRequest = cpuDetailsLive ? (activeCpu === "total" ? "cores" : activeCpu) : "total";
  const monitor = monitors.find((item) => item.id === subTab);
  const spanMs = historyMode ? RANGE_OPTIONS.find((r) => r.key === rangePreset)?.spanMs || 3_600_000 : 0;
  const fetchMemory = subTab === "memory" && memoryLive && !pageHidden;
  const [memoryError, setMemoryError] = useState(false);
  const aggregateRefresh = cpuDetailsLive || fetchMemory ? 0 : overview.deltaCount + overview.snapshotCount;

  useEffect(() => {
    if (!cpuDetailsLive) setDetailSeries((series) => series?.cpu === "total" ? series : null);
  }, [cpuDetailsLive, nodeId]);

  useEffect(() => {
    if (pageHidden || (!fetchMemory && (!showOverview || historyMode))) return;
    const controller = new AbortController();
    let alive = true;
    let refresh: number | undefined;
    const load = async () => {
      try {
        const res = await fetchNodeDetailSeries(nodeId, {
          cpu: cpuRequest,
          memory: fetchMemory,
          signal: controller.signal,
          iface: activeIface || undefined,
        });
        if (alive) {
          setDetailSeries(res);
          setMemoryError(false);
        }
      } catch {
        if (alive && fetchMemory) setMemoryError(true);
      } finally {
        if (alive && (cpuDetailsLive || fetchMemory)) refresh = window.setTimeout(load, 1000);
      }
    };
    void load();
    return () => {
      alive = false;
      controller.abort();
      window.clearTimeout(refresh);
    };
  }, [nodeId, cpuRequest, activeIface, historyMode, aggregateRefresh, cpuDetailsLive, fetchMemory, showOverview, pageHidden]);

  useEffect(() => {
    if (!showPolicies || pageHidden || subTab !== "clients" || effectiveLanDays) return;
    let alive = true;
    fetchNodeLanClients(nodeId)
      .then((res) => {
        if (alive) setLanClients(res);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, showPolicies, pageHidden, effectiveLanDays, overview.deltaCount, overview.snapshotCount]);

  useEffect(() => {
    if (!showPolicies || pageHidden || subTab !== "clients" || !effectiveLanDays) return;
    let alive = true;
    setLanClientsHistoryErr(null);
    setLanClientsHistory(null);
    const endMs = Date.now();
    const startMs = endMs - effectiveLanDays * 24 * 3_600_000;
    fetchNodeLanClientsHistory(nodeId, { startMs, endMs, limit: 200 })
      .then((res) => {
        if (alive) setLanClientsHistory(res);
      })
      .catch((err) => {
        if (alive) {
          setLanClientsHistoryErr(err instanceof Error ? err.message : "历史设备流量查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, showPolicies, pageHidden, effectiveLanDays]);

  useEffect(() => {
    setDomainsLive(null);
    setDomainsHistory(null);
    setDomainsErr(null);
  }, [subTab, domainsHistoryMode, domainsRangeDays, domainsObsFilter, domainsDirFilter]);

  useEffect(() => {
    if (pageHidden || subTab !== "domains" || domainsHistoryMode) return;
    let alive = true;
    setDomainsErr(null);
    fetchNodeDomains(nodeId, {
      obs: domainsObsFilter || undefined,
      direction: domainsDirFilter || undefined,
    })
      .then((res) => {
        if (!alive) return;
        setDomainsLive(res);
        setDomainsKnownObs((prev) => {
          const next = new Set(prev);
          for (const c of res.coverage_by_obs) next.add(c.observation_point);
          return Array.from(next).sort();
        });
      })
      .catch((err) => {
        if (alive) {
          setDomainsErr(err instanceof Error ? err.message : "实时域名流量查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [
    nodeId,
    subTab,
    domainsHistoryMode,
    pageHidden,
    domainsObsFilter,
    domainsDirFilter,
    overview.deltaCount,
    overview.snapshotCount,
  ]);

  useEffect(() => {
    if (pageHidden || subTab !== "domains" || !domainsHistoryMode) return;
    let alive = true;
    setDomainsErr(null);
    const endMs = Date.now() + 3_600_000;
    const startMs = endMs - domainsRangeDays * 24 * 3_600_000;
    fetchNodeDomainsHistory(nodeId, {
      startMs,
      endMs,
      obs: domainsObsFilter || undefined,
      direction: domainsDirFilter || undefined,
      limit: 200,
    })
      .then((res) => {
        if (!alive) return;
        setDomainsHistory(res);
        setDomainsKnownObs((prev) => {
          const next = new Set(prev);
          for (const c of res.coverage_by_obs) next.add(c.observation_point);
          return Array.from(next).sort();
        });
      })
      .catch((err) => {
        if (alive) {
          setDomainsErr(err instanceof Error ? err.message : "历史域名流量查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, pageHidden, domainsHistoryMode, domainsRangeDays, domainsObsFilter, domainsDirFilter]);

  useEffect(() => {
    if (!showOverview || pageHidden) return;
    let alive = true;
    fetchNodeProbes(nodeId)
      .then((res) => {
        if (alive) setProbesFallback(res.targets);
      })
      .catch(() => {});
    fetchNodeConntrack(nodeId)
      .then((res) => {
        if (alive) setConntrackFallback(res);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [nodeId, overview.snapshotCount, showOverview, pageHidden]);

  const loadHistory = useCallback(
    async (startMs: number, endMs: number, signal: AbortSignal) => {
      setHistoryError(null);
      setHistoryData(null);
      try {
        const res = await fetchNodeHistory(nodeId, {
          metricIds: [
            "sys.cpu.utilization",
            "sys.cpu.softirq_pct",
            "sys.cpu.iowait_pct",
            "sys.softirq.net_rx_rate",
            "sys.softirq.net_tx_rate",
            "net_if.rx_bytes_rate",
            "net_if.tx_bytes_rate",
            "net_if.rx_packets_rate",
            "net_if.tx_packets_rate",
          ],
          startMs,
          endMs,
          maxPoints: 300, signal,
        });
        if (!signal.aborted) setHistoryData(res);
      } catch (err) {
        if (!signal.aborted) setHistoryError(err instanceof Error ? err.message : "历史查询失败");
      }
    },
    [nodeId],
  );

  useEffect(() => {
    if (!showOverview || !historyMode || pageHidden) return;
    const controller = new AbortController();
    const endMs = customRange?.endMs ?? Date.now() + 30_000;
    void loadHistory(customRange?.startMs ?? endMs - spanMs, endMs, controller.signal);
    return () => controller.abort();
  }, [historyMode, spanMs, customRange, loadHistory, showOverview, pageHidden]);

  const cpuChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], [], []] as uPlot.AlignedData;
      const s1 = findHistorySeriesByLabel(historyData, "sys.cpu.utilization", "cpu", "total");
      const s2 = findHistorySeriesByLabel(historyData, "sys.cpu.softirq_pct", "cpu", "total");
      const s3 = findHistorySeriesByLabel(historyData, "sys.cpu.iowait_pct", "cpu", "total");
      return buildHistoryPair(s1, s2, "weighted_mean", 1, historyData.granularity_ms, s3);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.cpu === activeCpu) {
      return buildAlignedSeries([detailSeries.cpu_util, detailSeries.cpu_softirq_pct, detailSeries.cpu_iowait_pct]);
    }
    if (!selectedOverviewSeries) return [[], [], [], []] as uPlot.AlignedData;
    return buildAlignedSeries([selectedOverviewSeries.cpu, selectedOverviewSeries.softirq, []]);
  }, [historyMode, historyData, detailSeries, nodeId, activeCpu, selectedOverviewSeries]);

  const softirqRateChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const s1 = findHistorySeriesByLabel(historyData, "sys.softirq.net_rx_rate", "cpu", activeCpu);
      const s2 = findHistorySeriesByLabel(historyData, "sys.softirq.net_tx_rate", "cpu", activeCpu);
      return buildHistoryPair(s2, s1, "effective_rate_per_sec", 1, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.cpu === activeCpu) {
      return buildAlignedPair(
        detailSeries.softirq_net_tx_rate,
        detailSeries.softirq_net_rx_rate,
        1,
      );
    }
    return [[], [], []] as [number[], number[], number[]];
  }, [historyMode, historyData, detailSeries, nodeId, activeCpu]);

  const netChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const rx = findHistorySeriesByLabel(historyData, "net_if.rx_bytes_rate", "iface", activeIface);
      const tx = findHistorySeriesByLabel(historyData, "net_if.tx_bytes_rate", "iface", activeIface);
      return buildHistoryPair(tx, rx, "effective_rate_per_sec", 1, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.iface === activeIface) {
      return buildAlignedPair(detailSeries.if_tx_bytes_rate, detailSeries.if_rx_bytes_rate, 1);
    }
    if (!selectedOverviewSeries || selectedOverviewSeries.primary_iface !== activeIface) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedOverviewSeries.net_tx, selectedOverviewSeries.net_rx, 1);
  }, [historyMode, historyData, detailSeries, nodeId, activeIface, selectedOverviewSeries]);

  const ppsChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const rx = findHistorySeriesByLabel(historyData, "net_if.rx_packets_rate", "iface", activeIface);
      const tx = findHistorySeriesByLabel(historyData, "net_if.tx_packets_rate", "iface", activeIface);
      return buildHistoryPair(tx, rx, "effective_rate_per_sec", 1, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.iface === activeIface) {
      return buildAlignedPair(detailSeries.if_tx_pps, detailSeries.if_rx_pps, 1);
    }
    return [[], [], []] as [number[], number[], number[]];
  }, [historyMode, historyData, detailSeries, nodeId, activeIface]);

  const handleSelectRange = (preset: RangePreset) => {
    setCustomRange(null);
    setRangePreset(preset);
    onHistoryModeChange(preset !== "live");
  };

  const handleZoomRange = useCallback(
    (startMs: number, endMs: number) => {
      if (endMs - startMs < 10_000) return;
      onHistoryModeChange(true);
      setCustomRange({ startMs, endMs });
    },
    [onHistoryModeChange],
  );

  const probeColumns: DetailColumn<ProbeTargetSummaryDto>[] = useMemo(
    () => [
      { key: "target", compact: "label", title: "目标", dataIndex: "target", width: 200 },
      {
        key: "protocol", compact: "summary",
        title: "协议",
        dataIndex: "protocol",
        width: 90,
        render: (_v, r) => <Tag>{r.protocol.toUpperCase()}</Tag>,
      },
      {
        key: "rtt", compact: "badge",
        title: "RTT",
        dataIndex: "rtt_ms",
        width: 100,
        render: (_v, r) => <span className="tabular">{formatMsDatum(r.rtt_ms)}</span>,
      },
      {
        key: "jitter",
        title: "Jitter",
        dataIndex: "jitter_ms",
        width: 100,
        render: (_v, r) => <span className="tabular">{formatMsDatum(r.jitter_ms)}</span>,
      },
      {
        key: "loss", compact: "summary",
        title: "丢包率",
        dataIndex: "loss_ppm",
        width: 100,
        render: (_v, r) => <span className="tabular">{formatLossPpmDatum(r.loss_ppm)}</span>,
      },
      {
        key: "counts",
        title: "发送 / 丢失",
        dataIndex: "sent",
        width: 120,
        render: (_v, r) => (
          <span className="tabular">{`${formatCountDatum(r.sent)} / ${formatCountDatum(r.lost)}`}</span>
        ),
      },
      {
        key: "dns",
        title: "DNS 耗时",
        dataIndex: "dns_duration_ms",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatMsDatum(r.dns_duration_ms)}</span>,
      },
    ],
    [],
  );

  const lanClientColumns: DetailColumn<LanClientRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
      {
        key: "ip", compact: "label",
        title: "设备",
        dataIndex: "ip",
        width: 155,
        render: (_v, r) => <DeviceAddress {...r} />,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 155,
        render: (_v, r) => <span className="tabular">{deviceField(r.mac)}</span>,
      },
      {
        key: "evidence",
        title: "识别依据",
        dataIndex: "evidence",
        width: 120,
        render: (_v, r) => <Tag>{deviceIdentitySource(r.evidence)}</Tag>,
      },
      {
        key: "policy", compact: "summary",
        title: "策略标记",
        dataIndex: "policy",
        width: 105,
        render: (_v, r) => <Tag>{deviceField(r.policy)}</Tag>,
      },
      {
        key: "upload",
        title: "发送量",
        dataIndex: "upload_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "接收量",
        dataIndex: "download_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total", compact: "badge",
        title: "总流量",
        dataIndex: "total_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
    ],
    [],
  );

  const lanClientHistoryColumns: DetailColumn<LanClientHourlyRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 95 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 105 },
      {
        key: "ip", compact: "label",
        title: "设备",
        dataIndex: "ip",
        width: 150,
        render: (_v, r) => r.is_overflow ? "其他设备（合并）" : <DeviceAddress {...r} />,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 150,
        render: (_v, r) => <span className="tabular">{deviceField(r.mac)}</span>,
      },
      {
        key: "evidence",
        title: "识别依据",
        dataIndex: "evidence",
        width: 115,
        render: (_v, r) => <Tag>{deviceIdentitySource(r.evidence)}</Tag>,
      },
      {
        key: "policy", compact: "summary",
        title: "策略标记",
        dataIndex: "policy",
        width: 100,
        render: (_v, r) => <Tag>{deviceField(r.policy)}</Tag>,
      },
      {
        key: "upload",
        title: "发送量",
        dataIndex: "upload_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "接收量",
        dataIndex: "download_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total", compact: "badge",
        title: "总流量",
        dataIndex: "total_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
      {
        key: "flags",
        title: "质量标记",
        dataIndex: "quality_flags",
        width: 140,
        render: (_v, r) => (
          <Tag>{r.is_overflow ? "已合并" : deviceQuality(r.quality_flags)}</Tag>
        ),
      },
    ],
    [],
  );

  const lanPolicyColumns: DetailColumn<LanClientPolicyRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
      {
        key: "policy", compact: "label",
        title: "策略标记",
        dataIndex: "policy",
        width: 120,
        render: (_v, r) => <Tag>{deviceField(r.policy)}</Tag>,
      },
      {
        key: "client_count", compact: "summary",
        title: "IP/MAC 组合数",
        dataIndex: "client_count",
        width: 130,
        render: (_v, r) => <span className="tabular">{String(r.client_count)}</span>,
      },
      {
        key: "upload",
        title: "发送量",
        dataIndex: "upload_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "接收量",
        dataIndex: "download_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total", compact: "badge",
        title: "总流量",
        dataIndex: "total_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
    ],
    [],
  );

  const moduleColumns: DetailColumn<ModuleHealthDto>[] = useMemo(
    () => [
      { key: "module_id", compact: "label", title: "模块", dataIndex: "module_id", width: 130 },
      {
        key: "state", compact: "badge",
        title: "状态",
        dataIndex: "state",
        width: 120,
        render: (_v, m) => m.module_id === "dae" && m.state === "ok" && m.coverage === "unavailable"
          ? <Tag tone="neutral">等待发现</Tag>
          : <Tag tone={m.state === "ok" ? "success" : m.state === "error" ? "error" : m.state === "degraded" ? "warning" : "neutral"}>{formatModuleStateLabel(m.state)}</Tag>,
      },
      {
        key: "coverage", compact: "summary",
        title: "覆盖",
        dataIndex: "coverage",
        width: 110,
        render: (_v, m) => <Tag>{formatCoverageLabel(m.coverage)}</Tag>,
      },
      {
        key: "interval",
        title: "当前采集周期",
        dataIndex: "active_interval_ms",
        width: 100,
        render: (_v, m) => <span className="tabular">{`${m.active_interval_ms}ms`}</span>,
      },
      {
        key: "samples",
        title: "样本数",
        dataIndex: "samples_emitted",
        width: 100,
        render: (_v, m) => <span className="tabular">{String(m.samples_emitted)}</span>,
      },
      {
        key: "errors", compact: "summary",
        title: "错误 / 丢弃",
        dataIndex: "errors",
        width: 115,
        render: (_v, m) => <span className="tabular">{`${m.errors} / ${m.drops}`}</span>,
      },
      {
        key: "reason",
        title: "说明",
        dataIndex: "reason",
        width: 260,
        render: (_v, m) => <span className="muted">{m.module_id === "dae" && m.reason === "dae awaiting discovery"
          ? "服务可用后自动采集" : m.module_id === "dae" && m.reason === "dae process only"
            ? "已监测进程，等待原生 API 可用" : m.reason || "—"}</span>,
      },
    ],
    [],
  );

  const effectiveLeases = leases.length > 0 ? leases : (node?.active_leases ?? []);
  const memStats = overview.storage;
  const conntrack = node?.conntrack ?? conntrackFallback;
  const probes = (node?.probes && node.probes.length > 0) ? node.probes : probesFallback;
  const pppoeUptime =
    node?.pppoe_uptime_secs ??
    topology?.interfaces.find((i) => i.pppoe_uptime_secs !== null)?.pppoe_uptime_secs ??
    null;
  const sampleTimestampText = node?.last_sample_at_ms
    ? new Date(node.last_sample_at_ms).toLocaleString()
    : "无样本";
  const isStale =
    !node?.online ||
    (node.last_sample_at_ms !== null && estimatedServerNowMs - node.last_sample_at_ms > Math.max(30_000, 2 * (node.modules.find((m) => m.module_id === "sys")?.active_interval_ms ?? 0)));
  const probeModule = node?.modules.find((m) => m.module_id === "probe");

  const showRange = showOverview || !!monitor;
  const showTopology = subTab === "topology" || subTab === "wireguard";
  const showNames = !pageHidden && node?.online && (subTab === "flows" || showTopology
    || (subTab === "clients" && !effectiveLanDays));
  const realtimeOnly = subTab === "firewall" || subTab === "ports" || subTab === "processes" || subTab === "flows" || subTab === "agent";
  const issues = node?.modules.filter(m => ["degraded", "error", "permission_denied"].includes(m.state)) ?? [];
  const domains = domainsHistoryMode ? domainsHistory : domainsLive;
  const sharedChart = {
    theme, syncKey: SYNC_KEY, onZoomRange: handleZoomRange,
    timeMode: historyMode ? "range" as const : "latest" as const,
  };
  const cpuContext = activeCpu === "total" ? "整机" : activeCpu;
  const ifaceContext = activeIface || "无接口";

  const lanTcReason = node?.online ? node.modules.find(m => m.module_id === "ebpf_net")?.reason : undefined;
  function openLanDevice(selection: LanDeviceSelection, row: LanPeerRowDto) {
    setSelectedLanRow({ key: JSON.stringify(selection), days: effectiveLanDays, row });
    onLanDevice({ selection, days: effectiveLanDays });
  }

  function matchesDevice(row: LanClientRankDto | LanClientHourlyRankDto) {
    const selection = lanDevice?.selection;
    if (!selection) return true;
    return !("is_overflow" in row && row.is_overflow) && row.mac.toLowerCase() === selection.mac
      && (selection.mac !== "unknown" || row.scope === selection.scope && row.ip === selection.ip);
  }

  const liveIdentityRows = showPolicies ? (lanClients?.clients ?? []).filter(matchesDevice) : [];
  const historyIdentityRows = showPolicies ? (lanClientsHistory?.clients ?? []).filter(matchesDevice) : [];
  const lanPolicies = subTab === "clients" && (
    <Collapse size="sm" variant="bordered" indicatorPlacement="end"
      value={showPolicies ? ["identity"] : []}
      onValueChange={values => setOpenPoliciesFor(values.length ? policyScope : undefined)}
      items={[{
        value: "identity",
        label: "设备身份与策略明细",
        content: showPolicies && (effectiveLanDays ? (
            <div className="page-stack">
              {lanClientsHistoryErr && <Alert tone="error" title={lanClientsHistoryErr} />}
              {lanClientsHistory?.truncated && (
                <Alert
                  tone="info"
                  title={`当前显示 ${lanClientsHistory.returned_clients} / ${lanClientsHistory.total_clients} 项。${
                    lanClientsHistory.merged_rows
                      ? `已合并 ${lanClientsHistory.merged_rows} 条记录（${formatBytes(lanClientsHistory.merged_bytes)}）。`
                      : ""
                  }`}
                />
              )}
              <div className="module-badges tabular">
                <Tag>{`保留期 ${lanClientsHistory?.retention_days ?? 30} 天`}</Tag>
                <Tag>{`身份记录 ${lanDevice ? historyIdentityRows.length : lanClientsHistory?.total_clients ?? 0}`}</Tag>
                {!lanDevice && <Tag>{`策略记录 ${lanClientsHistory?.policies.length ?? 0}`}</Tag>}
                {!lanDevice && <Tag>{`每小时统计记录 ${lanClientsHistory?.hourly.length ?? 0}`}</Tag>}
                <span className="muted">
                  {lanClientsHistory?.source_note ?? "按小时汇总历史流量。"}
                </span>
              </div>
              <div>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  按地址与策略统计的历史流量
                </h3>
                <DetailTable<LanClientHourlyRankDto>
                  rowKey={(r) =>
                    `${r.scope}-${r.observation_point}-${r.source}-${r.ip}-${r.mac}-${r.hostname}-${r.evidence}-${r.policy}-${r.is_overflow ? "ov" : "n"}`
                  }
                  columns={lanClientHistoryColumns}
                  dataSource={historyIdentityRows}
                  width={1220}
                />
              </div>
              {!lanDevice && <div>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  策略流量排行
                </h3>
                <DetailTable<LanClientPolicyRankDto>
                  rowKey={(r) => `${r.scope}-${r.observation_point}-${r.source}-${r.policy}`}
                  columns={lanPolicyColumns}
                  dataSource={lanClientsHistory?.policies ?? []}
                  width={760}
                />
              </div>}
            </div>
          ) : (
            <div className="page-stack">
              {lanClients?.reason && <Alert tone="info" title={lanClients.reason} />}
              <div className="module-badges tabular">
                <Tag>
                  {`状态 ${formatModuleStateLabel(lanClients?.module_state ?? "no_data")}`}
                </Tag>
                <Tag>
                  {`计量覆盖 ${formatCoverageLabel(lanClients?.coverage ?? "unspecified")}`}
                </Tag>
                <Tag>{`身份记录 ${liveIdentityRows.length}`}</Tag>
                {lanClients?.source_note && <span className="muted">{lanClients.source_note}</span>}
              </div>
              <DetailTable<LanClientRankDto>
                rowKey={(r) => `${r.scope}-${r.ip}-${r.mac}-${r.hostname}-${r.policy}`}
                columns={lanClientColumns}
                dataSource={liveIdentityRows}
                width={1080}
              />
            </div>
          )),
      }]} />
  );

  return (
    <NetworkNames node={showNames ? nodeId : undefined}>
    <PageLayout hidden={!!lanDevice} style={lanDevice ? { display: "none" } : undefined}
      title={detailLocation(subTab).title}
      actions={
        <div className="topbar-group node-actions">
          <strong title={nodeId}>{nodeId}</strong>
          <Tag tone={node?.online ? "success" : "warning"}>{node?.online ? "在线" : "离线"}</Tag>
          {isStale && node?.last_sample_at_ms != null && (
            <Tag tone="warning">{`历史快照 · ${sampleTimestampText}`}</Tag>
          )}
          {node?.backfilling && <Tag tone="warning">补传中</Tag>}
          {realtimeOnly && <Tag>仅实时</Tag>}
          {showRange && <div className="mode-switch" role="group" aria-label="图表模式">
            <Button
              size="small"
              tone={!historyMode ? "accent" : "neutral"}
              aria-pressed={!historyMode}
              onClick={() => handleSelectRange("live")}
            >
              实时监控
            </Button>
            <Button
              size="small"
              tone={historyMode ? "accent" : "neutral"}
              aria-pressed={historyMode}
              onClick={() => handleSelectRange(rangePreset === "live" ? "1h" : rangePreset)}
            >
              历史查询
            </Button>
          </div>}
        </div>
      }
    >
      <div className="page-stack">
        {showOverview && (
          <div className="node-vitals tabular">
            <span>CPU <b>{node ? formatPercentDatum(node.cpu_utilization) : "—"}</b></span>
            <span>SoftIRQ <b>{node ? formatPercentDatum(node.softirq_pct) : "—"}</b></span>
            <span>Conntrack <b>{conntrack?.capacity_available ? formatPercentDatum(conntrack.utilization_pct)
              : conntrack ? formatModuleStateLabel(conntrack.module_state) : "—"}</b></span>
            <span title={sampleTimestampText}>采样 <b>{formatDataAge(node?.last_sample_at_ms ?? null, estimatedServerNowMs)}</b></span>
            {pppoeUptime !== null && <span>PPPoE <b>{formatDurationSecs(pppoeUptime)}</b></span>}
            {issues.length > 0 && <a href="#module-health">需关注的模块 {issues.length}</a>}
          </div>
        )}
        {showRange && <Toolbar aria-label="图表时间与指标" start={
          <div className="module-badges tabular range-controls">
            <div className="mode-switch" role="group" aria-label="历史时间范围">
              {RANGE_OPTIONS.map((opt) => (
                <Button
                  key={opt.key}
                  size="small"
                  tone={!customRange && rangePreset === opt.key ? "accent" : "neutral"}
                  aria-pressed={!customRange && rangePreset === opt.key}
                  onClick={() => handleSelectRange(opt.key)}
                >
                  {opt.label}
                </Button>
              ))}
            </div>
            {customRange && (
              <Button size="small" onClick={() => setCustomRange(null)}>
                重置缩放
              </Button>
            )}
            {!historyMode && subTab === "metrics" && (
              <select
                aria-label="CPU 视图"
                className="detail-select"
                value={cpuMode}
                onChange={(e) => onCpuModeChange(e.target.value === "cores" ? "cores" : "total")}
              >
                <option value="total">整机</option>
                <option value="cores">分核心</option>
              </select>
            )}
            {!historyMode && subTab === "metrics" && cpuMode === "cores" && (availableCpus.length > 0 ? (
              <select
                aria-label="选择 CPU 核心"
                className="detail-select"
                value={activeCpu}
                onChange={(e) => setSelectedCpu(e.target.value)}
              >
                {availableCpus.map((cpu) => <option key={cpu} value={cpu}>{cpu}</option>)}
              </select>
            ) : (
              <span role="status" className="muted">
                {cpuDetailsLive && cpuDetailsSupported ? "等待逐核采样" : "逐核明细不可用"}
              </span>
            ))}
            {!monitor && <select
              aria-label="选择网络接口"
              className="detail-select"
              value={activeIface}
              onChange={(e) => setSelectedIface(e.target.value)}
            >
              {availableIfaces.length === 0 ? (
                <option value="">无接口</option>
              ) : (
                availableIfaces.map((name) => (
                  <option key={name} value={name}>
                    {`接口: ${name}`}
                  </option>
                ))
              )}
            </select>}
            {!monitor && historyMode && historyData && (
              <>
                <Tag>{`数据源 ${historyData.source_tier}`}</Tag>
                <Tag>{`粒度 ${Math.round(historyData.granularity_ms / 1000)}s`}</Tag>
                {historyData.pending_recompute && <Tag>待修正重算</Tag>}
                {historyData.gaps.length > 0 && <Tag>{`缺口 ${historyData.gaps.length}`}</Tag>}
              </>
            )}
          </div>
        } />}
        {showRange && (
          <details className="node-diagnostics">
            <summary>节点信息与采集诊断</summary>
            <div className="node-facts tabular">
              <span>主机 {node?.hostname || "—"} · {node?.arch || "—"}</span>
              <span>内核 {node?.kernel_release || "—"}</span>
              <span>Agent {node?.agent_version || "—"}</span>
              <span>采集于 {sampleTimestampText}</span>
              <span>{pppoeUptime !== null ? `PPPoE 在线 ${formatDurationSecs(pppoeUptime)}` : "无 PPPoE 接口"}</span>
            </div>
            <div className="module-badges">
              <span className="muted">内核能力：</span>
              {(node?.capabilities ?? []).length === 0 ? (
                <span className="muted">无上报</span>
              ) : (
                (node?.capabilities ?? []).map((c) => (
                  <Tag key={`cap-${c.module_id}`} title={c.reason || undefined}>
                    {`${c.module_id}:${formatModuleStateLabel(c.state)}${c.supports_details ? "·明细" : ""}`}
                  </Tag>
                ))
              )}
            </div>
            <div className="module-badges tabular">
              {effectiveLeases.length === 0 ? (
                <span className="muted">常规监控</span>
              ) : (
                effectiveLeases.map((l) => (
                  <Tag key={l.lease_id}>
                    {l.accepted
                      ? `实时监控 ${l.module_id} ${l.effective_interval_ms}ms (x${l.subscriber_count}${l.effective_include_details ? " · 明细" : ""})`
                      : `拒绝 ${l.module_id}: ${l.reason || "受限"}`}
                  </Tag>
                ))
              )}
              {memStats && (
                <Tag>
                  {`Hub 内存 ${formatBytes(memStats.realtime_memory_bytes)} / 峰值 ${formatBytes(memStats.realtime_peak_memory_bytes)}`}
                </Tag>
              )}
              {memStats && memStats.slow_client_disconnects > 0 && (
                <Tag>{`慢客户端断开 ${memStats.slow_client_disconnects}`}</Tag>
              )}
            </div>
          </details>
        )}
        {showOverview && historyMode && historyError && <Alert tone="error" title={historyError} />}

        {showOverview && <>
          <div className="charts-grid">
            <ChartPanel {...sharedChart} title="CPU 时间占比" context={cpuContext}
              labels={["CPU", "SoftIRQ", "IOwait"]} unit="%" data={cpuChartData} />
            <ChartPanel {...sharedChart} title="SoftIRQ 触发频次" context={cpuContext}
              labels={["↑ NET_TX", "↓ NET_RX"]} unit="/s" data={softirqRateChartData} />
            <ChartPanel {...sharedChart} title="接口吞吐" context={ifaceContext}
              labels={["↑ 发送", "↓ 接收"]} unit="B/s" data={netChartData} />
            <ChartPanel {...sharedChart} title="接口包速率" context={ifaceContext}
              labels={["↑ 发送", "↓ 接收"]} unit=" pps" data={ppsChartData} />
          </div>

          <div className="charts-grid">
            <Card>
              <div className="section-header">
                <h3 className="section-title">Conntrack 容量与异常统计</h3>
                {conntrack && <Tag>{formatModuleStateLabel(conntrack.module_state)}</Tag>}
              </div>
              {!conntrack ? (
                <span className="muted">暂无 Conntrack 上报</span>
              ) : (
                <div style={{ display: "grid", gap: 8 }}>
                  {conntrack.reason && <details className="node-diagnostics">
                    <summary>Conntrack 采集诊断</summary><code>{conntrack.reason}</code>
                  </details>}
                  <div className="summary-kv-grid tabular">
                    <div className="summary-kv">
                      <span className="muted">当前 / 上限</span>
                      <span>
                        {`${formatCountDatum(conntrack.count)} / ${formatCountDatum(conntrack.max)}`}
                      </span>
                    </div>
                    <div className="summary-kv">
                      <span className="muted">使用率</span>
                      <span>{formatPercentDatum(conntrack.utilization_pct)}</span>
                    </div>
                    <div className="summary-kv">
                      <span className="muted">insert_failed</span>
                      <span>{formatCountDatum(conntrack.insert_failed)}</span>
                    </div>
                    <div className="summary-kv">
                      <span className="muted">drop</span>
                      <span>{formatCountDatum(conntrack.drop)}</span>
                    </div>
                    <div className="summary-kv">
                      <span className="muted">early_drop</span>
                      <span>{formatCountDatum(conntrack.early_drop)}</span>
                    </div>
                  </div>
                  {!conntrack.stats_available && (
                    <span className="muted">每 CPU 异常统计不可用或受权限限制，容量统计独立展示。</span>
                  )}
                </div>
              )}
            </Card>

            <Card>
              <div className="section-header">
                <h3 className="section-title">主动探测结果</h3>
                {probeModule && <Tag>{formatModuleStateLabel(probeModule.state)}</Tag>}
              </div>
              {probes.length === 0 ? (
                <span className="muted">
                  {probeModule
                    ? `探测模块状态：${formatModuleStateLabel(probeModule.state)}${probeModule.reason ? `（${probeModule.reason}）` : ""}`
                    : "未配置或暂无探测结果"}
                </span>
              ) : (
                <DetailTable<ProbeTargetSummaryDto>
                  rowKey={(r) => `${r.protocol}-${r.target}`}
                  columns={probeColumns}
                  dataSource={probes}
                  width={760}
                />
              )}
            </Card>
          </div>
        </>}

        {showOverview && <h2 className="section-title" id="module-health">模块状态</h2>}
        {subTab === "clients" && (
          <TrafficRange history={clientsHistoryMode} days={lanClientsRangeDays}
            onHistory={onClientsHistoryModeChange} onDays={setLanClientsRangeDays} />
        )}
        {subTab === "domains" && (
          <div className="topbar-group domain-filters">
            <TrafficRange history={domainsHistoryMode} days={domainsRangeDays}
              onHistory={onDomainsHistoryModeChange} onDays={setDomainsRangeDays} />
            <select
              aria-label="筛选观测点"
              className="detail-select"
              value={domainsObsFilter}
              onChange={(e) => setDomainsObsFilter(e.target.value)}
            >
              <option value="">观测点: 全部</option>
              {Array.from(
                new Set([
                  ...domainsKnownObs,
                  "lan_ingress",
                  "lan_egress",
                  "wan_ingress",
                  "wan_egress",
                ]),
              )
                .sort()
                .map((obs) => (
                  <option key={obs} value={obs}>
                    {`观测点: ${obs}`}
                  </option>
                ))}
            </select>
            <select
              aria-label="筛选方向"
              className="detail-select"
              value={domainsDirFilter}
              onChange={(e) => setDomainsDirFilter(e.target.value)}
            >
              <option value="">方向: 全部</option>
              <option value="upload">上行</option>
              <option value="download">下行</option>
              <option value="ingress">入站</option>
              <option value="egress">出站</option>
            </select>
          </div>
        )}
        {monitor ? (
          <SystemMonitor key={JSON.stringify([nodeId, monitor.id, spanMs, customRange])}
            monitor={monitor} nodeId={nodeId} theme={theme} online={node?.online === true}
            hidden={pageHidden} spanMs={spanMs} range={customRange}
            reason={node?.modules.find((m) => m.module_id === "sys")?.reason} />
        ) : subTab === "metrics" ? (
          <DetailTable<ModuleHealthDto>
            rowKey={r => r.module_id}
            columns={moduleColumns}
            dataSource={node?.modules ?? []}
            width={860}
          />
        ) : subTab === "memory" ? (
          <MemoryPanel
            key={nodeId}
            nodeId={nodeId}
            online={node?.online === true}
            theme={theme}
            hidden={pageHidden}
            live={memoryLive}
            onLiveChange={onMemoryLiveChange}
            realtime={detailSeries?.node_id === nodeId ? detailSeries.memory : undefined}
            failed={memoryError}
          />
        ) : subTab === "ports" ? (
          <ListeningPorts key={nodeId} nodeId={nodeId} online={node?.online === true}
            connected={wsState === "connected"} pageHidden={pageHidden} onService={openService}
            onProcess={(target) => {
              setProcessTarget({ nodeId, target });
              onSubTabChange("processes");
            }} />
        ) : subTab === "flows" ? (
          <FlowPanel live={liveFlow} paused={flowPaused} onPause={onFlowPausedChange}
            online={node?.online === true} connected={wsState === "connected"}
            lease={effectiveLeases.find(lease => lease.module_id === "conntrack")} />
        ) : subTab === "clients" ? (
          <div className="page-stack">
            <LanRanking nodeId={nodeId} days={clientsHistoryMode ? lanClientsRangeDays : 0}
              active={!lanDevice} hidden={pageHidden} tcReason={lanTcReason} onSelect={openLanDevice} />
            {!lanDevice && lanPolicies}
          </div>
        ) : subTab === "domains" ? (
          domainsErr ? <Alert tone="error" title={domainsErr} />
          : !domains ? <span className="muted" role="status">正在读取域名流量…</span>
          : <DomainsPanel data={domains} onDaeConnections={!domainsHistoryMode && node?.online
            && wsState === "connected" ? (domain) => openDaeConnections({ domain }) : undefined} />
        ) : subTab === "firewall" ? (
          <Suspense fallback={<span className="muted" role="status">正在加载防火墙页面…</span>}>
            <FirewallPage key={nodeId} nodeId={nodeId} csrfToken={csrfToken} theme={theme}
              online={node?.online === true} connected={wsState === "connected"} hidden={pageHidden}
              flow={liveFlow} lease={effectiveLeases.find(lease => lease.module_id === "conntrack")}
              onNatFlow={onNatFlow} onFlows={() => onSubTabChange("flows")}
              onService={() => openService("nftables.service")} />
          </Suspense>
        ) : subTab === "dae" ? (
          <Suspense fallback={<span className="muted" role="status">正在加载 dae 页面…</span>}>
            <DaePage key={nodeId} nodeId={nodeId} theme={theme} online={node?.online === true}
              connected={wsState === "connected"} hidden={pageHidden} initialFilter={daeFilter}
              onService={() => openService("dae.service", true)} />
          </Suspense>
        ) : subTab === "terminal" || subTab === "shell" ? (
          <Suspense fallback={<span className="muted">加载终端…</span>}>
            <RemoteTerminal key={nodeId + ":" + subTab} nodeId={nodeId} csrfToken={csrfToken}
              shell={subTab === "shell"} online={node?.online === true} />
          </Suspense>
        ) : subTab === "packages" ? (
          <Packages key={nodeId} nodeId={nodeId} csrfToken={csrfToken} online={node?.online === true} hidden={pageHidden} />
        ) : subTab === "agent" ? (
            <AgentDiagnostics key={nodeId} nodeId={nodeId} csrfToken={csrfToken}
              active={!pageHidden && node?.online === true && wsState === "connected"} theme={theme} />
        ) : subTab === "processes" ? (
            <ProcessManagement
              onDiagnostics={() => onSubTabChange("agent")}
              key={nodeId}
              nodeId={nodeId}
              csrfToken={csrfToken}
              online={node?.online === true}
              connected={wsState === "connected"}
              pageHidden={pageHidden}
              theme={theme}
              cpuLabel={node ? formatPercentDatum(node.cpu_utilization) : "—"}
              memoryLabel={node ? formatPercentDatum(node.mem_used_pct) : "—"}
              loadLabel={node?.load_1m?.quality === "ok" ? node.load_1m.value?.toFixed(2) ?? "—" : "—"}
              onService={openService}
              initialTarget={processTarget?.nodeId === nodeId ? processTarget.target : undefined}
            />
        ) : subTab === "dhcp" ? (
          <DhcpLeases key={nodeId} nodeId={nodeId} online={node?.online === true} pageHidden={pageHidden} />
        ) : subTab === "hardware-assets" ? (
          <HardwareAssets key={JSON.stringify([nodeId, node?.connected_at_ms])} nodeId={nodeId}
            online={node?.online === true} connected={wsState === "connected"} pageHidden={pageHidden} />
        ) : subTab === "disks" ? (
          <DiskUsage key={nodeId} nodeId={nodeId} online={node?.online === true} pageHidden={pageHidden} />
        ) : subTab === "users" ? (
          <Users key={nodeId} nodeId={nodeId} online={node?.online === true} pageHidden={pageHidden} />
        ) : subTab === "systemLogs" ? (
          <SystemLogs
            key={nodeId}
            nodeId={nodeId}
            online={node?.online === true}
            pageHidden={pageHidden}
            wsState={wsState}
            followJournal={followJournal}
          />
        ) : subTab === "systemd" ? (
          <SystemdServices
            key={nodeId}
            nodeId={nodeId}
            online={node?.online === true}
            csrfToken={csrfToken}
            pageHidden={pageHidden}
            wsState={wsState}
            followJournal={followJournal}
            initialTarget={serviceTarget?.nodeId === nodeId ? serviceTarget : undefined}
          />
        ) : showTopology ? (
          <TopologySnapshot topology={topology} online={node?.online === true}>
            {snapshot => subTab === "wireguard"
              ? <WireGuardPanel peers={snapshot.wg_peers} />
              : <TopologyPanel topology={snapshot} />}
          </TopologySnapshot>
        ) : null}
      </div>
    </PageLayout>
    {lanDevice && <LanDeviceDetail key={lanDeviceKey} selection={lanDevice.selection}
      initialRow={selectedLanRow?.key === lanDeviceKey && selectedLanRow?.days === lanDevice.days
        ? selectedLanRow?.row : undefined}
      nodeId={nodeId} days={lanDevice.days} tcReason={lanTcReason} hidden={pageHidden} theme={theme}
      onTitle={onLanDeviceTitle}
      onDaeConnections={node?.online && wsState === "connected"
        ? (sourceIps) => openDaeConnections({ sourceIps }) : undefined}
      rangeControl={<TrafficRange history={lanDevice.days > 0}
        days={lanDevice.days || detailHistoryDays || lanClientsRangeDays}
        onHistory={history => {
          if (history === (lanDevice.days > 0)) return;
          if (lanDevice.days) setDetailHistoryDays(lanDevice.days);
          onLanDevice({ ...lanDevice, days: history ? detailHistoryDays ?? lanClientsRangeDays : 0 });
        }}
        onDays={days => onLanDevice({ ...lanDevice, days })} />}>
      {lanPolicies}
    </LanDeviceDetail>}
    </NetworkNames>
  );
}
