import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import type uPlot from "uplot";
import { Alert, Button, Card, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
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
import type { FollowJournal, WsConnectionState } from "../api/ws";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import type {
  ActiveLeaseDto,
  ConntrackSummaryDto,
  DomainHourlyBucketDto,
  DomainLiveRankDto,
  DomainObsCoverageDto,
  DomainRankDto,
  FlowEntryDto,
  FlowSnapshotDto,
  HistoryPointDto,
  HistoryQueryResponseDto,
  InterfaceInfoDto,
  LanClientHourlyRankDto,
  LanClientPolicyRankDto,
  LanClientRankDto,
  ModuleHealthDto,
  NeighborEntryDto,
  NodeDetailSeriesDto,
  NodeDomainsHistoryResponseDto,
  NodeDomainsResponseDto,
  NodeLanClientsHistoryResponseDto,
  NodeLanClientsResponseDto,
  NodeTopologyDto,
  ProbeTargetSummaryDto,
  RouteEntryDto,
  WireGuardPeerDto,
} from "../generated";
import {
  buildAlignedPair,
  buildAlignedSeries,
  formatAttributionRatio,
  formatBytes,
  formatCountDatum,
  formatCoverageLabel,
  formatDataAge,
  formatDirectionLabel,
  formatDomainEvidenceLabel,
  formatDurationSecs,
  formatLossPpmDatum,
  formatModuleStateLabel,
  formatMsDatum,
  formatPercentDatum,
  type OverviewState,
} from "../stores/overviewStore";
import { Users } from "./Users";
import { DhcpLeases } from "./DhcpLeases";
import { SystemMonitor } from "./SystemMonitor";
import { monitors, type MonitorId } from "./monitors";
import { MemoryPanel } from "./MemoryPanel";
import { DiskUsage } from "./DiskUsage";
import { AgentDiagnostics } from "./AgentDiagnostics";
import { ProcessManagement } from "./ProcessManagement";
import { SystemLogs } from "../components/SystemdJournal";
import { SystemdServices } from "./SystemdServices";

const SYNC_KEY = "pilotd-detail-sync";
const MAX_RENDER_FLOWS = 500;

const RemoteTerminal = lazy(() => import("./RemoteTerminal"));

export type DetailSubTab = MonitorId | "memory" | "metrics" | "flows" | "clients" | "domains" | "topology" | "systemd" | "systemLogs" | "users" | "dhcp" | "disks" | "processes" | "agent" | "terminal";
type RangePreset = "live" | "1h" | "24h" | "7d" | "30d" | "1y";

function formatNeighborState(state: number): string {
  if (state & 0x80) return "PERMANENT";
  if (state & 0x02) return "REACHABLE";
  if (state & 0x04) return "STALE";
  if (state & 0x08) return "DELAY";
  if (state & 0x10) return "PROBE";
  if (state & 0x01) return "INCOMPLETE";
  if (state & 0x20) return "FAILED";
  if (state & 0x40) return "NOARP";
  return String(state);
}

const RANGE_OPTIONS: { key: RangePreset; label: string; spanMs: number }[] = [
  { key: "live", label: "实时", spanMs: 0 },
  { key: "1h", label: "1小时", spanMs: 3_600_000 },
  { key: "24h", label: "24小时", spanMs: 24 * 3_600_000 },
  { key: "7d", label: "7天", spanMs: 7 * 24 * 3_600_000 },
  { key: "30d", label: "30天", spanMs: 30 * 24 * 3_600_000 },
  { key: "1y", label: "1年", spanMs: 365 * 24 * 3_600_000 },
];

type Props = {
  nodeId: string;
  availableNodeIds?: string[];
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
  domainsHistoryMode: boolean;
  flowPaused: boolean;
  csrfToken: string;
  pageHidden: boolean;
  wsState: WsConnectionState;
  followJournal: FollowJournal;
  subTab: DetailSubTab;
  memoryLive: boolean;
  onMemoryLiveChange: (live: boolean) => void;
  onBack: () => void;
  onSelectNode?: (nodeId: string) => void;
  onHistoryModeChange: (history: boolean) => void;
  onCpuModeChange: (mode: "total" | "cores") => void;
  onClientsHistoryModeChange: (history: boolean) => void;
  onDomainsHistoryModeChange: (history: boolean) => void;
  onSubTabChange: (tab: DetailSubTab) => void;
  onFlowPausedChange: (paused: boolean) => void;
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
  labelKey: string,
  labelValue: string | null | undefined,
): HistoryPointDto[] {
  const candidates = historyData.series.filter((s) => s.metric_id === metricId);
  if (candidates.length === 0) return [];
  if (labelValue) {
    const needle = `"${labelKey}":"${labelValue}"`;
    const exact = candidates.find((s) => s.labels_json.includes(needle));
    if (exact) return exact.points;
  }
  return candidates[0].points;
}

export function NodeDetailPage({
  nodeId,
  availableNodeIds,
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
  domainsHistoryMode,
  flowPaused,
  csrfToken,
  pageHidden,
  wsState,
  followJournal,
  subTab,
  memoryLive,
  onMemoryLiveChange,
  onBack,
  onSelectNode,
  onHistoryModeChange,
  onCpuModeChange,
  onClientsHistoryModeChange,
  onDomainsHistoryModeChange,
  onSubTabChange,
  onFlowPausedChange,
}: Props) {
  const [clockTick, setClockTick] = useState(() => Date.now());
  const [serviceTarget, setServiceTarget] = useState<{ nodeId: string; unit: string; showLogs: boolean }>();
  useEffect(() => {
    if (subTab !== "systemd" || serviceTarget?.nodeId !== nodeId) setServiceTarget(undefined);
  }, [nodeId, serviceTarget?.nodeId, subTab]);
  const [selectedCpu, setSelectedCpu] = useState<string>("total");
  const [selectedIface, setSelectedIface] = useState<string>("");
  const [detailSeries, setDetailSeries] = useState<NodeDetailSeriesDto | null>(null);
  const [probesFallback, setProbesFallback] = useState<ProbeTargetSummaryDto[]>([]);
  const [conntrackFallback, setConntrackFallback] = useState<ConntrackSummaryDto | null>(null);
  const [lanClients, setLanClients] = useState<NodeLanClientsResponseDto | null>(null);
  const [lanClientsHistory, setLanClientsHistory] =
    useState<NodeLanClientsHistoryResponseDto | null>(null);
  const [lanClientsRangeDays, setLanClientsRangeDays] = useState<1 | 7 | 30>(30);
  const [lanClientsHistoryErr, setLanClientsHistoryErr] = useState<string | null>(null);
  const [domainsLive, setDomainsLive] = useState<NodeDomainsResponseDto | null>(null);
  const [domainsHistory, setDomainsHistory] = useState<NodeDomainsHistoryResponseDto | null>(null);
  const [domainsRangeDays, setDomainsRangeDays] = useState<1 | 7 | 30>(30);
  const [domainsObsFilter, setDomainsObsFilter] = useState<string>("");
  const [domainsDirFilter, setDomainsDirFilter] = useState<string>("");
  const [domainsKnownObs, setDomainsKnownObs] = useState<string[]>([]);
  const [domainsErr, setDomainsErr] = useState<string | null>(null);
  const [cpuReadout, setCpuReadout] = useState("游标：—");
  const [softirqRateReadout, setSoftirqRateReadout] = useState("游标：—");
  const [netReadout, setNetReadout] = useState("游标：—");
  const [ppsReadout, setPpsReadout] = useState("游标：—");
  const [flowFilter, setFlowFilter] = useState("");
  const [routeFilter, setRouteFilter] = useState("");
  const [frozenFlow, setFrozenFlow] = useState<FlowSnapshotDto | null>(null);
  const [rangePreset, setRangePreset] = useState<RangePreset>("live");
  const [customRange, setCustomRange] = useState<{ startMs: number; endMs: number } | null>(null);
  const [historyData, setHistoryData] = useState<HistoryQueryResponseDto | null>(null);
  const [historyError, setHistoryError] = useState<string | null>(null);

  const cpuChartRef = useRef<ChartHandle | null>(null);
  const softirqRateChartRef = useRef<ChartHandle | null>(null);
  const netChartRef = useRef<ChartHandle | null>(null);
  const ppsChartRef = useRef<ChartHandle | null>(null);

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
    setFrozenFlow(null);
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
    if (monitor || subTab === "processes" || subTab === "agent" || subTab === "terminal" || (historyMode && !fetchMemory)) return;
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
  }, [nodeId, cpuRequest, activeIface, historyMode, aggregateRefresh, cpuDetailsLive, fetchMemory, subTab, monitor]);

  useEffect(() => {
    if (subTab !== "clients" || clientsHistoryMode) return;
    let alive = true;
    fetchNodeLanClients(nodeId)
      .then((res) => {
        if (alive) setLanClients(res);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, clientsHistoryMode, overview.deltaCount, overview.snapshotCount]);

  useEffect(() => {
    if (subTab !== "clients" || !clientsHistoryMode) return;
    let alive = true;
    setLanClientsHistoryErr(null);
    const endMs = Date.now() + 3_600_000;
    const startMs = endMs - lanClientsRangeDays * 24 * 3_600_000;
    fetchNodeLanClientsHistory(nodeId, { startMs, endMs, limit: 200 })
      .then((res) => {
        if (alive) setLanClientsHistory(res);
      })
      .catch((err) => {
        if (alive) {
          setLanClientsHistoryErr(err instanceof Error ? err.message : "历史排行查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, clientsHistoryMode, lanClientsRangeDays]);

  useEffect(() => {
    if (subTab !== "domains" || domainsHistoryMode) return;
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
          setDomainsErr(err instanceof Error ? err.message : "域名实时估算查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [
    nodeId,
    subTab,
    domainsHistoryMode,
    domainsObsFilter,
    domainsDirFilter,
    overview.deltaCount,
    overview.snapshotCount,
  ]);

  useEffect(() => {
    if (subTab !== "domains" || !domainsHistoryMode) return;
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
          setDomainsErr(err instanceof Error ? err.message : "域名历史排行查询失败");
        }
      });
    return () => {
      alive = false;
    };
  }, [nodeId, subTab, domainsHistoryMode, domainsRangeDays, domainsObsFilter, domainsDirFilter]);

  useEffect(() => {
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
  }, [nodeId, overview.snapshotCount]);

  const loadHistory = useCallback(
    async (startMs: number, endMs: number) => {
      setHistoryError(null);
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
          maxPoints: 300,
        });
        setHistoryData(res);
      } catch (err) {
        setHistoryError(err instanceof Error ? err.message : "历史查询失败");
      }
    },
    [nodeId],
  );

  useEffect(() => {
    if (monitor || !historyMode || subTab === "processes" || subTab === "agent" || subTab === "terminal") return;
    if (customRange) {
      void loadHistory(customRange.startMs, customRange.endMs);
      return;
    }
    const opt = RANGE_OPTIONS.find((r) => r.key === rangePreset && r.spanMs > 0);
    const span = opt?.spanMs ?? 3_600_000;
    const endMs = Date.now() + 10_000;
    void loadHistory(endMs - span, endMs);
  }, [historyMode, rangePreset, customRange, loadHistory, subTab, monitor]);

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
      return buildHistoryPair(s1, s2, "effective_rate_per_sec", 1, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.cpu === activeCpu) {
      return buildAlignedPair(
        detailSeries.softirq_net_rx_rate,
        detailSeries.softirq_net_tx_rate,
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
      return buildHistoryPair(rx, tx, "effective_rate_per_sec", 1 / 1024, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.iface === activeIface) {
      return buildAlignedPair(detailSeries.if_rx_bytes_rate, detailSeries.if_tx_bytes_rate, 1 / 1024);
    }
    if (!selectedOverviewSeries) return [[], [], []] as [number[], number[], number[]];
    return buildAlignedPair(selectedOverviewSeries.net_rx, selectedOverviewSeries.net_tx, 1 / 1024);
  }, [historyMode, historyData, detailSeries, nodeId, activeIface, selectedOverviewSeries]);

  const ppsChartData = useMemo(() => {
    if (historyMode) {
      if (!historyData) return [[], [], []] as [number[], number[], number[]];
      const rx = findHistorySeriesByLabel(historyData, "net_if.rx_packets_rate", "iface", activeIface);
      const tx = findHistorySeriesByLabel(historyData, "net_if.tx_packets_rate", "iface", activeIface);
      return buildHistoryPair(rx, tx, "effective_rate_per_sec", 1, historyData.granularity_ms);
    }
    if (detailSeries && detailSeries.node_id === nodeId && detailSeries.iface === activeIface) {
      return buildAlignedPair(detailSeries.if_rx_pps, detailSeries.if_tx_pps, 1);
    }
    return [[], [], []] as [number[], number[], number[]];
  }, [historyMode, historyData, detailSeries, nodeId, activeIface]);

  useEffect(() => {
    cpuChartRef.current?.setData(cpuChartData);
  }, [cpuChartData]);
  useEffect(() => {
    softirqRateChartRef.current?.setData(softirqRateChartData);
  }, [softirqRateChartData]);
  useEffect(() => {
    netChartRef.current?.setData(netChartData);
  }, [netChartData]);
  useEffect(() => {
    ppsChartRef.current?.setData(ppsChartData);
  }, [ppsChartData]);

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

  const onCpuCursor = useCallback((ts: number | null, v1: number | null, v2: number | null, v3?: number | null) => {
    if (ts == null) {
      setCpuReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setCpuReadout(
      `${label} · CPU ${v1 !== null ? `${v1.toFixed(1)}%` : "无数据"} · SoftIRQ 时间占比 ${v2 !== null ? `${v2.toFixed(1)}%` : "无数据"} · IOwait ${v3 != null ? `${v3.toFixed(1)}%` : "无数据"}`,
    );
  }, []);

  const onSoftirqRateCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setSoftirqRateReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setSoftirqRateReadout(
      `${label} · NET_RX ${v1 !== null ? `${v1.toFixed(1)} 次/s` : "无数据"} · NET_TX ${v2 !== null ? `${v2.toFixed(1)} 次/s` : "无数据"}`,
    );
  }, []);

  const onNetCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setNetReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setNetReadout(
      `${label} · RX ${v1 !== null ? `${v1.toFixed(1)} KiB/s` : "无数据"} · TX ${v2 !== null ? `${v2.toFixed(1)} KiB/s` : "无数据"}`,
    );
  }, []);

  const onPpsCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setPpsReadout("游标：—");
      return;
    }
    const label = new Date(ts * 1000).toLocaleTimeString();
    setPpsReadout(
      `${label} · RX ${v1 !== null ? `${v1.toFixed(1)} pkt/s` : "无数据"} · TX ${v2 !== null ? `${v2.toFixed(1)} pkt/s` : "无数据"}`,
    );
  }, []);

  const displayedFlow = flowPaused ? frozenFlow : liveFlow;

  const handleTogglePause = () => {
    if (!flowPaused) {
      setFrozenFlow(liveFlow);
      onFlowPausedChange(true);
    } else {
      setFrozenFlow(null);
      onFlowPausedChange(false);
    }
  };

  const filteredEntries = useMemo(() => {
    const entries = displayedFlow?.entries ?? [];
    const q = flowFilter.trim().toLowerCase();
    const matched = q
      ? entries.filter((e) => {
          const isSnat = Boolean(e.nat_src_ip);
          const isDnat = Boolean(e.nat_dst_ip);
          const natTag = `${isSnat ? "snat nat" : ""} ${isDnat ? "dnat nat" : ""}`;
          const natSrc = e.nat_src_ip ? `${e.nat_src_ip}:${e.nat_src_port}` : "";
          const natDst = e.nat_dst_ip ? `${e.nat_dst_ip}:${e.nat_dst_port}` : "";
          const text =
            `${e.src_ip}:${e.src_port} ${e.dst_ip}:${e.dst_port} ${natSrc} ${natDst} ${natTag} ${e.tcp_state} ${e.proto}`.toLowerCase();
          return text.includes(q);
        })
      : entries;
    return matched.slice(0, MAX_RENDER_FLOWS);
  }, [displayedFlow, flowFilter]);

  const flowColumns: DataTableColumn<FlowEntryDto>[] = useMemo(
    () => [
      {
        key: "src",
        title: "源地址",
        dataIndex: "src_ip",
        width: 170,
        render: (_v, row) => <span className="tabular">{`${row.src_ip}:${row.src_port}`}</span>,
      },
      {
        key: "dst",
        title: "目的地址",
        dataIndex: "dst_ip",
        width: 170,
        render: (_v, row) => <span className="tabular">{`${row.dst_ip}:${row.dst_port}`}</span>,
      },
      {
        key: "nat",
        title: "NAT 映射",
        dataIndex: "nat_src_ip",
        width: 220,
        render: (_v, row) => {
          const parts: string[] = [];
          if (row.nat_src_ip) parts.push(`SNAT ${row.nat_src_ip}:${row.nat_src_port}`);
          if (row.nat_dst_ip) parts.push(`DNAT ${row.nat_dst_ip}:${row.nat_dst_port}`);
          return parts.length > 0 ? (
            <span className="tabular">{parts.join(" · ")}</span>
          ) : (
            <span className="muted">-</span>
          );
        },
      },
      {
        key: "proto",
        title: "协议/状态",
        dataIndex: "tcp_state",
        width: 140,
        render: (_v, row) => (
          <Tag>{`${row.proto === 6 ? "TCP" : row.proto === 17 ? "UDP" : row.proto} · ${row.tcp_state || "-"}`}</Tag>
        ),
      },
      {
        key: "pkts",
        title: "报文 (去/回)",
        dataIndex: "packets_orig",
        width: 130,
        render: (_v, row) => (
          <span className="tabular">
            {row.acct_available ? `${row.packets_orig} / ${row.packets_reply}` : "无计数"}
          </span>
        ),
      },
      {
        key: "bytes",
        title: "字节 (去/回)",
        dataIndex: "bytes_orig",
        width: 165,
        render: (_v, row) => (
          <span className="tabular">
            {row.acct_available
              ? `${formatBytes(row.bytes_orig)} / ${formatBytes(row.bytes_reply)}`
              : "无计数"}
          </span>
        ),
      },
    ],
    [],
  );

  const probeColumns: DataTableColumn<ProbeTargetSummaryDto>[] = useMemo(
    () => [
      { key: "target", title: "目标", dataIndex: "target", width: 200 },
      {
        key: "protocol",
        title: "协议",
        dataIndex: "protocol",
        width: 90,
        render: (_v, r) => <Tag>{r.protocol.toUpperCase()}</Tag>,
      },
      {
        key: "rtt",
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
        key: "loss",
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

  const lanClientColumns: DataTableColumn<LanClientRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
      {
        key: "ip",
        title: "终端 IP",
        dataIndex: "ip",
        width: 155,
        render: (_v, r) => <span className="tabular">{r.ip}</span>,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 155,
        render: (_v, r) => <span className="tabular">{r.mac}</span>,
      },
      { key: "hostname", title: "租约主机名", dataIndex: "hostname", width: 130 },
      {
        key: "evidence",
        title: "身份证据",
        dataIndex: "evidence",
        width: 120,
        render: (_v, r) => <Tag>{r.evidence}</Tag>,
      },
      {
        key: "policy",
        title: "策略标记",
        dataIndex: "policy",
        width: 105,
        render: (_v, r) => <Tag>{r.policy}</Tag>,
      },
      {
        key: "upload",
        title: "上行",
        dataIndex: "upload_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "下行",
        dataIndex: "download_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total",
        title: "合计",
        dataIndex: "total_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
    ],
    [],
  );

  const lanClientHistoryColumns: DataTableColumn<LanClientHourlyRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 95 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 105 },
      {
        key: "ip",
        title: "终端 IP",
        dataIndex: "ip",
        width: 150,
        render: (_v, r) => <span className="tabular">{r.is_overflow ? "other（溢出归并）" : r.ip}</span>,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 150,
        render: (_v, r) => <span className="tabular">{r.mac}</span>,
      },
      { key: "hostname", title: "主机名", dataIndex: "hostname", width: 120 },
      {
        key: "evidence",
        title: "证据",
        dataIndex: "evidence",
        width: 115,
        render: (_v, r) => <Tag>{r.evidence}</Tag>,
      },
      {
        key: "policy",
        title: "策略标记",
        dataIndex: "policy",
        width: 100,
        render: (_v, r) => <Tag>{r.policy}</Tag>,
      },
      {
        key: "upload",
        title: "上行",
        dataIndex: "upload_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "下行",
        dataIndex: "download_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total",
        title: "合计",
        dataIndex: "total_bytes",
        width: 105,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
      {
        key: "flags",
        title: "质量",
        dataIndex: "quality_flags",
        width: 90,
        render: (_v, r) => (
          <Tag>{r.is_overflow ? "已归并" : r.quality_flags > 0 ? `部分/0x${r.quality_flags.toString(16)}` : "完整"}</Tag>
        ),
      },
    ],
    [],
  );

  const lanPolicyColumns: DataTableColumn<LanClientPolicyRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
      {
        key: "policy",
        title: "策略标记",
        dataIndex: "policy",
        width: 120,
        render: (_v, r) => <Tag>{r.policy}</Tag>,
      },
      {
        key: "client_count",
        title: "终端数",
        dataIndex: "client_count",
        width: 90,
        render: (_v, r) => <span className="tabular">{String(r.client_count)}</span>,
      },
      {
        key: "upload",
        title: "上行",
        dataIndex: "upload_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.upload_bytes)}</span>,
      },
      {
        key: "download",
        title: "下行",
        dataIndex: "download_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.download_bytes)}</span>,
      },
      {
        key: "total",
        title: "合计",
        dataIndex: "total_bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.total_bytes)}</span>,
      },
    ],
    [],
  );

  const domainCoverageColumns: DataTableColumn<DomainObsCoverageDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 115 },
      {
        key: "observed",
        title: "已观测字节",
        dataIndex: "observed_bytes",
        width: 115,
        render: (_v, r) => <span className="tabular">{formatBytes(r.observed_bytes)}</span>,
      },
      {
        key: "attributed",
        title: "已归属（含 other）",
        dataIndex: "attributed_bytes",
        width: 135,
        render: (_v, r) => <span className="tabular">{formatBytes(r.attributed_bytes)}</span>,
      },
      {
        key: "other",
        title: "other（估算）",
        dataIndex: "other_bytes",
        width: 115,
        render: (_v, r) => <span className="tabular">{formatBytes(r.other_bytes)}</span>,
      },
      {
        key: "unknown",
        title: "unknown（未归属）",
        dataIndex: "unknown_bytes",
        width: 130,
        render: (_v, r) => <span className="tabular">{formatBytes(r.unknown_bytes)}</span>,
      },
      {
        key: "attr_cov",
        title: "归属覆盖率",
        dataIndex: "attribution_coverage_ratio",
        width: 110,
        render: (_v, r) => (
          <Tag>{formatAttributionRatio(r.attribution_coverage_ratio)}</Tag>
        ),
      },
      {
        key: "meter_cov",
        title: "计量覆盖状态",
        dataIndex: "metering_coverage",
        width: 115,
        render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
      },
      {
        key: "estimated",
        title: "口径",
        dataIndex: "estimated",
        width: 90,
        render: (_v, r) => <Tag>{r.estimated ? "估算" : "观测"}</Tag>,
      },
    ],
    [],
  );

  const domainHistoryColumns: DataTableColumn<DomainRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 95 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
      {
        key: "direction",
        title: "方向",
        dataIndex: "direction",
        width: 110,
        render: (_v, r) => <Tag>{formatDirectionLabel(r.direction)}</Tag>,
      },
      {
        key: "domain",
        title: "域名 / 分类",
        dataIndex: "domain",
        width: 210,
        render: (_v, r) => (
          <span className="tabular">
            {r.domain === "other"
              ? "other（长尾/溢出归并 · 估算）"
              : r.domain === "unknown"
                ? "unknown（未归属）"
                : r.domain}
          </span>
        ),
      },
      {
        key: "evidence",
        title: "证据 / 未归属原因",
        dataIndex: "evidence",
        width: 145,
        render: (_v, r) => <Tag>{formatDomainEvidenceLabel(r.evidence)}</Tag>,
      },
      {
        key: "metering_coverage",
        title: "计量覆盖",
        dataIndex: "metering_coverage",
        width: 100,
        render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
      },
      {
        key: "bytes",
        title: "流量",
        dataIndex: "bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.bytes)}</span>,
      },
      {
        key: "attr",
        title: "性质",
        dataIndex: "is_estimated",
        width: 95,
        render: (_v, r) => (
          <Tag>
            {r.is_estimated || r.domain === "other"
              ? "估算"
              : r.domain === "unknown"
                ? "未归属"
                : "已识别"}
          </Tag>
        ),
      },
    ],
    [],
  );

  const domainLiveColumns: DataTableColumn<DomainLiveRankDto>[] = useMemo(
    () => [
      { key: "scope", title: "网络范围", dataIndex: "scope", width: 95 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
      {
        key: "direction",
        title: "方向",
        dataIndex: "direction",
        width: 110,
        render: (_v, r) => <Tag>{formatDirectionLabel(r.direction)}</Tag>,
      },
      {
        key: "domain",
        title: "域名 / 分类",
        dataIndex: "domain",
        width: 210,
        render: (_v, r) => (
          <span className="tabular">
            {r.domain === "other"
              ? "other（长尾归并 · 估算）"
              : r.domain === "unknown"
                ? "unknown（未归属）"
                : r.domain}
          </span>
        ),
      },
      {
        key: "evidence",
        title: "证据 / 未归属原因",
        dataIndex: "evidence",
        width: 145,
        render: (_v, r) => <Tag>{formatDomainEvidenceLabel(r.evidence)}</Tag>,
      },
      {
        key: "metering_coverage",
        title: "计量覆盖",
        dataIndex: "metering_coverage",
        width: 100,
        render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
      },
      {
        key: "bytes",
        title: "流量",
        dataIndex: "bytes",
        width: 110,
        render: (_v, r) => <span className="tabular">{formatBytes(r.bytes)}</span>,
      },
      {
        key: "attr",
        title: "性质",
        dataIndex: "is_estimated",
        width: 95,
        render: (_v, r) => (
          <Tag>
            {r.is_estimated || r.domain === "other"
              ? "估算"
              : r.domain === "unknown"
                ? "未归属"
                : "已识别"}
          </Tag>
        ),
      },
    ],
    [],
  );

  const domainHourlyColumns: DataTableColumn<DomainHourlyBucketDto>[] = useMemo(
    () => [
      {
        key: "bucket",
        title: "UTC 小时桶",
        dataIndex: "bucket_start_ms",
        width: 170,
        render: (_v, r) => (
          <span className="tabular">
            {new Date(r.bucket_start_ms).toISOString().slice(0, 16).replace("T", " ")}
          </span>
        ),
      },
      { key: "scope", title: "范围", dataIndex: "scope", width: 90 },
      { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
      {
        key: "observed",
        title: "已观测",
        dataIndex: "observed_bytes",
        width: 100,
        render: (_v, r) => <span className="tabular">{formatBytes(r.observed_bytes)}</span>,
      },
      {
        key: "attributed",
        title: "已归属",
        dataIndex: "attributed_bytes",
        width: 100,
        render: (_v, r) => <span className="tabular">{formatBytes(r.attributed_bytes)}</span>,
      },
      {
        key: "other",
        title: "other",
        dataIndex: "other_bytes",
        width: 95,
        render: (_v, r) => <span className="tabular">{formatBytes(r.other_bytes)}</span>,
      },
      {
        key: "unknown",
        title: "unknown",
        dataIndex: "unknown_bytes",
        width: 95,
        render: (_v, r) => <span className="tabular">{formatBytes(r.unknown_bytes)}</span>,
      },
      {
        key: "attr_cov",
        title: "归属覆盖率",
        dataIndex: "attribution_coverage_ratio",
        width: 105,
        render: (_v, r) => <Tag>{formatAttributionRatio(r.attribution_coverage_ratio)}</Tag>,
      },
      {
        key: "meter_cov",
        title: "计量覆盖",
        dataIndex: "metering_coverage",
        width: 100,
        render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
      },
      {
        key: "merged",
        title: "归并 / 口径",
        dataIndex: "merged_rows",
        width: 150,
        render: (_v, r) => (
          <Tag>
            {r.merged_rows > 0
              ? `估算 · 归并 ${r.merged_rows} (${formatBytes(r.merged_bytes)})`
              : r.estimated
                ? "估算"
                : "观测"}
          </Tag>
        ),
      },
    ],
    [],
  );

  const moduleColumns: DataTableColumn<ModuleHealthDto>[] = useMemo(
    () => [
      { key: "module_id", title: "模块", dataIndex: "module_id", width: 130 },
      {
        key: "state",
        title: "状态",
        dataIndex: "state",
        width: 120,
        render: (_v, m) => <Tag>{formatModuleStateLabel(m.state)}</Tag>,
      },
      {
        key: "coverage",
        title: "覆盖",
        dataIndex: "coverage",
        width: 110,
        render: (_v, m) => <Tag>{formatCoverageLabel(m.coverage)}</Tag>,
      },
      {
        key: "interval",
        title: "生效周期",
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
        key: "errors",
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
        render: (_v, m) => <span className="muted">{m.reason || "—"}</span>,
      },
    ],
    [],
  );

  const filteredRoutes = useMemo(() => {
    const routes = topology?.routes ?? [];
    const q = routeFilter.trim().toLowerCase();
    return q
      ? routes.filter((r) =>
          `${r.dst_ip}/${r.prefix_len} ${r.gateway_ip} ${r.out_iface} ${r.table_id}`
            .toLowerCase()
            .includes(q),
        )
      : routes;
  }, [topology, routeFilter]);

  const ifaceColumns: DataTableColumn<InterfaceInfoDto>[] = useMemo(
    () => [
      { key: "name", title: "接口", dataIndex: "name", width: 130 },
      { key: "ifindex", title: "ifindex", dataIndex: "ifindex", width: 70 },
      {
        key: "kind",
        title: "类型",
        dataIndex: "kind",
        width: 100,
        render: (_v, r) => r.kind || "-",
      },
      {
        key: "parent",
        title: "父接口",
        dataIndex: "parent_iface",
        width: 110,
        render: (_v, r) => r.parent_iface || "-",
      },
      {
        key: "vlan",
        title: "VLAN",
        dataIndex: "vlan_id",
        width: 75,
        render: (_v, r) => (r.vlan_id > 0 ? String(r.vlan_id) : "-"),
      },
      {
        key: "mtu",
        title: "MTU",
        dataIndex: "mtu",
        width: 70,
        render: (_v, r) => (r.mtu > 0 ? String(r.mtu) : "-"),
      },
      {
        key: "state",
        title: "状态",
        dataIndex: "operstate",
        width: 90,
        render: (_v, r) => <Tag>{r.operstate || "unknown"}</Tag>,
      },
      {
        key: "pppoe",
        title: "PPPoE 在线",
        dataIndex: "pppoe_uptime_secs",
        width: 110,
        render: (_v, r) => formatDurationSecs(r.pppoe_uptime_secs),
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 150,
        render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
      },
    ],
    [],
  );

  const wgColumns: DataTableColumn<WireGuardPeerDto>[] = useMemo(
    () => [
      { key: "iface", title: "接口", dataIndex: "iface", width: 90 },
      {
        key: "pubkey",
        title: "公钥",
        dataIndex: "public_key_b64",
        width: 340,
        render: (_v, r) => (
          <span className="tabular" style={{ wordBreak: "break-all" }}>
            {r.public_key_b64}
          </span>
        ),
      },
      {
        key: "endpoint",
        title: "端点",
        dataIndex: "endpoint_ip",
        width: 170,
        render: (_v, r) => (
          <span className="tabular">
            {r.endpoint_ip ? `${r.endpoint_ip}:${r.endpoint_port}` : "-"}
          </span>
        ),
      },
      {
        key: "handshake",
        title: "最近握手",
        dataIndex: "latest_handshake_sec",
        width: 155,
        render: (_v, r) =>
          r.latest_handshake_sec > 0
            ? new Date(r.latest_handshake_sec * 1000).toLocaleString()
            : "从未",
      },
      {
        key: "bytes",
        title: "RX / TX",
        dataIndex: "rx_bytes",
        width: 155,
        render: (_v, r) => (
          <span className="tabular">{`${formatBytes(r.rx_bytes)} / ${formatBytes(r.tx_bytes)}`}</span>
        ),
      },
    ],
    [],
  );

  const routeColumns: DataTableColumn<RouteEntryDto>[] = useMemo(
    () => [
      {
        key: "dst",
        title: "目的网段",
        dataIndex: "dst_ip",
        width: 175,
        render: (_v, r) => <span className="tabular">{`${r.dst_ip}/${r.prefix_len}`}</span>,
      },
      {
        key: "gw",
        title: "网关",
        dataIndex: "gateway_ip",
        width: 145,
        render: (_v, r) => <span className="tabular">{r.gateway_ip || "-"}</span>,
      },
      {
        key: "iface",
        title: "出口",
        dataIndex: "out_iface",
        width: 110,
        render: (_v, r) => r.out_iface || "-",
      },
      { key: "metric", title: "Metric", dataIndex: "metric", width: 85 },
      { key: "table", title: "表ID", dataIndex: "table_id", width: 75 },
    ],
    [],
  );

  const neighborColumns: DataTableColumn<NeighborEntryDto>[] = useMemo(
    () => [
      {
        key: "ip",
        title: "IP",
        dataIndex: "ip",
        width: 160,
        render: (_v, r) => <span className="tabular">{r.ip}</span>,
      },
      {
        key: "mac",
        title: "MAC",
        dataIndex: "mac",
        width: 160,
        render: (_v, r) => <span className="tabular">{r.mac || "-"}</span>,
      },
      { key: "iface", title: "接口", dataIndex: "iface", width: 110 },
      {
        key: "state",
        title: "状态",
        dataIndex: "state",
        width: 120,
        render: (_v, r) => <Tag>{formatNeighborState(r.state)}</Tag>,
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
    node.backfilling ||
    (node.last_sample_at_ms !== null && estimatedServerNowMs - node.last_sample_at_ms > 30_000);
  const probeModule = node?.modules.find((m) => m.module_id === "probe");

  return (
    <div style={{ display: "grid", gridTemplateColumns: "minmax(0, 1fr)", gap: 12, minWidth: 0 }}>
      <Card>
        <div className="section-header">
          <div className="topbar-group">
            <Button size="small" onClick={onBack}>
              返回总览
            </Button>
            <h2 className="section-title">{`软路由详情 · ${nodeId}`}</h2>
            {onSelectNode &&
              (() => {
                const options = Array.from(
                  new Set([
                    ...(availableNodeIds ?? []),
                    ...overview.nodes.map((n) => n.node_id),
                    nodeId,
                  ]),
                ).sort();
                if (options.length <= 1) return null;
                return (
                  <select
                    aria-label="切换节点"
                    className="detail-select"
                    value={nodeId}
                    onChange={(e) => onSelectNode(e.target.value)}
                  >
                    {options.map((id) => {
                      const info = overview.nodes.find((n) => n.node_id === id);
                      const status = info ? (info.online ? "在线" : "离线") : "";
                      return (
                        <option key={id} value={id}>
                          {status ? `${id} (${status})` : id}
                        </option>
                      );
                    })}
                  </select>
                );
              })()}
            <Tag>{node?.online ? "在线" : "离线"}</Tag>
            <Button size="small" aria-pressed={subTab === "agent"} onClick={() => onSubTabChange("agent")}>Agent 诊断</Button>
            {isStale && node?.last_sample_at_ms !== null && (
              <Tag>{`历史快照 · ${sampleTimestampText}`}</Tag>
            )}
          </div>
          <div className="topbar-group">
            <Button
              size="small"
              aria-pressed={!historyMode}
              onClick={() => handleSelectRange("live")}
            >
              实时图表
            </Button>
            <Button
              size="small"
              aria-pressed={historyMode}
              onClick={() => handleSelectRange(rangePreset === "live" ? "1h" : rangePreset)}
            >
              历史查询（不提频）
            </Button>
          </div>
        </div>

        <div className="summary-kv-grid tabular" style={{ marginBottom: 10 }}>
          <div className="summary-kv">
            <span className="muted">主机 / 架构</span>
            <span>{`${node?.hostname || "-"} · ${node?.arch || "-"}`}</span>
          </div>
          <div className="summary-kv">
            <span className="muted">内核 / Agent 版本</span>
            <span>{`${node?.kernel_release || "-"} · v${node?.agent_version || "-"}`}</span>
          </div>
          <div className="summary-kv">
            <span className="muted">PPPoE 在线时长</span>
            <span>{pppoeUptime !== null ? formatDurationSecs(pppoeUptime) : "无 PPPoE 接口"}</span>
          </div>
          <div className="summary-kv">
            <span className="muted">数据年龄 / 采集时间</span>
            <span>{`${formatDataAge(node?.last_sample_at_ms ?? null, estimatedServerNowMs)} · ${sampleTimestampText}`}</span>
          </div>
          <div className="summary-kv">
            <span className="muted">CPU / SoftIRQ 时间占比</span>
            <span>
              {node
                ? `${formatPercentDatum(node.cpu_utilization)} / ${formatPercentDatum(node.softirq_pct)}`
                : "无数据"}
            </span>
          </div>
          <div className="summary-kv">
            <span className="muted">Conntrack 使用率</span>
            <span>
              {conntrack?.capacity_available
                ? `${formatPercentDatum(conntrack.utilization_pct)} (${formatCountDatum(conntrack.count)}/${formatCountDatum(conntrack.max)})`
                : conntrack
                  ? formatModuleStateLabel(conntrack.module_state)
                  : "无数据"}
            </span>
          </div>
        </div>

        <div className="module-badges tabular" style={{ marginBottom: 8 }}>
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

        {subTab !== "processes" && subTab !== "agent" && subTab !== "terminal" && <div className="module-badges tabular">
          {RANGE_OPTIONS.map((opt) => (
            <Button
              key={opt.key}
              size="small"
              aria-pressed={!customRange && rangePreset === opt.key}
              onClick={() => handleSelectRange(opt.key)}
            >
              {opt.label}
            </Button>
          ))}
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
          {effectiveLeases.length === 0 ? (
            <span className="muted">当前无活跃提频租约</span>
          ) : (
            effectiveLeases.map((l) => (
              <Tag key={l.lease_id}>
                {l.accepted
                  ? `提频 ${l.module_id} ${l.effective_interval_ms}ms (x${l.subscriber_count}${l.effective_include_details ? " · 明细" : ""})`
                  : `拒绝 ${l.module_id}: ${l.reason || "受限"}`}
              </Tag>
            ))
          )}
          {!monitor && historyMode && historyData && (
            <>
              <Tag>{`数据源 ${historyData.source_tier}`}</Tag>
              <Tag>{`粒度 ${Math.round(historyData.granularity_ms / 1000)}s`}</Tag>
              {historyData.pending_recompute && <Tag>待修正重算</Tag>}
              {historyData.gaps.length > 0 && <Tag>{`缺口 ${historyData.gaps.length}`}</Tag>}
            </>
          )}
          {memStats && (
            <Tag>
              {`Hub 内存 ${formatBytes(memStats.realtime_memory_bytes)} / 峰值 ${formatBytes(memStats.realtime_peak_memory_bytes)}`}
            </Tag>
          )}
          {memStats && memStats.slow_client_disconnects > 0 && (
            <Tag>{`慢客户端断开 ${memStats.slow_client_disconnects}`}</Tag>
          )}
        </div>}
        {subTab !== "processes" && subTab !== "agent" && subTab !== "terminal" && !monitor && historyError && <Alert tone="error" title={historyError} style={{ marginTop: 8 }} />}
      </Card>

      {subTab !== "processes" && subTab !== "agent" && subTab !== "terminal" && !monitor && <>
      <div className="charts-grid">
        <Card>
          <div className="cursor-bar tabular">
            <span>
              {historyMode && historyData
                ? `历史趋势 · ${activeCpu}（${historyData.source_tier} · ${Math.round(historyData.granularity_ms / 1000)}s）`
                : `实时 · ${activeCpu}`}
            </span>
            <span>{cpuReadout}</span>
          </div>
          <UPlotBridge
            ref={cpuChartRef}
            title="CPU、SoftIRQ 与 IOwait 时间占比 (%)"
            labels={["CPU", "SoftIRQ%", "IOwait%"]}
            unit="%"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={cpuChartData}
            onCursorReadout={onCpuCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>

        <Card>
          <div className="cursor-bar tabular">
            <span>{`SoftIRQ 触发频次（非 CPU 占比） · ${activeCpu}`}</span>
            <span>{softirqRateReadout}</span>
          </div>
          <UPlotBridge
            ref={softirqRateChartRef}
            title="NET_RX / NET_TX 次数/秒"
            labels={["NET_RX", "NET_TX"]}
            unit="/s"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={softirqRateChartData}
            onCursorReadout={onSoftirqRateCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>

        <Card>
          <div className="cursor-bar tabular">
            <span>{`接口吞吐 · ${activeIface || "无"}`}</span>
            <span>{netReadout}</span>
          </div>
          <UPlotBridge
            ref={netChartRef}
            title="接口吞吐 (KiB/s)"
            labels={["RX", "TX"]}
            unit=" KiB/s"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={netChartData}
            onCursorReadout={onNetCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>

        <Card>
          <div className="cursor-bar tabular">
            <span>{`接口包速率 · ${activeIface || "无"}`}</span>
            <span>{ppsReadout}</span>
          </div>
          <UPlotBridge
            ref={ppsChartRef}
            title="接口 PPS (pkt/s)"
            labels={["RX PPS", "TX PPS"]}
            unit=" pps"
            themeKey={theme}
            syncKey={SYNC_KEY}
            initialData={ppsChartData}
            onCursorReadout={onPpsCursor}
            onZoomRange={handleZoomRange}
          />
        </Card>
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
              {conntrack.reason && <Alert tone="info" title={conntrack.reason} />}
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
            <DataTable<ProbeTargetSummaryDto>
              rowKey={(r) => `${r.protocol}-${r.target}`}
              size="small"
              pagination={false}
              columns={probeColumns}
              dataSource={probes}
              scroll={{ x: 760 }}
            />
          )}
        </Card>
      </div>
      </>}

      <Card>
        <div className="section-header">
          <div className="topbar-group">
            <Button
              size="small"
              aria-pressed={subTab === "metrics"}
              onClick={() => onSubTabChange("metrics")}
            >
              模块状态
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "memory"}
              onClick={() => onSubTabChange("memory")}
            >
              内存
            </Button>
            {monitors.map(({ id, title }) => (
              <Button key={id} size="small" aria-pressed={subTab === id} onClick={() => onSubTabChange(id)}>
                {title}
              </Button>
            ))}
            <Button
              size="small"
              aria-pressed={subTab === "flows"}
              onClick={() => onSubTabChange("flows")}
            >
              实时连接明细
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "clients"}
              onClick={() => onSubTabChange("clients")}
            >
              终端排行
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "domains"}
              onClick={() => onSubTabChange("domains")}
            >
              域名分析
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "topology"}
              onClick={() => onSubTabChange("topology")}
            >
              网络与拓扑
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "dhcp"}
              onClick={() => onSubTabChange("dhcp")}
            >
              DHCP
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "disks"}
              onClick={() => onSubTabChange("disks")}
            >
              磁盘
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "systemd"}
              onClick={() => onSubTabChange("systemd")}
            >
              系统服务
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "processes"}
              onClick={() => onSubTabChange("processes")}
            >
              进程管理
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "users"}
              onClick={() => onSubTabChange("users")}
            >
              用户与登录
            </Button>
            <Button
              size="small"
              aria-pressed={subTab === "systemLogs"}
              onClick={() => onSubTabChange("systemLogs")}
            >
              系统日志
            </Button>
            <Button size="small" aria-pressed={subTab === "terminal"} onClick={() => onSubTabChange("terminal")}>
              远程终端
            </Button>
          </div>
          {subTab === "flows" && (
            <div className="topbar-group">
              <Button size="small" onClick={handleTogglePause}>
                {flowPaused ? "恢复明细" : "暂停明细"}
              </Button>
              <Input
                aria-label="筛选连接明细"
                placeholder="筛选 IP / 端口 / 状态"
                value={flowFilter}
                onChange={(e) => setFlowFilter(e.target.value)}
                style={{ width: 220 }}
              />
            </div>
          )}
          {subTab === "clients" && (
            <div className="topbar-group">
              <Button
                size="small"
                aria-pressed={!clientsHistoryMode}
                onClick={() => onClientsHistoryModeChange(false)}
              >
                实时排行
              </Button>
              <Button
                size="small"
                aria-pressed={clientsHistoryMode}
                onClick={() => onClientsHistoryModeChange(true)}
              >
                30 天历史排行
              </Button>
              {clientsHistoryMode &&
                ([1, 7, 30] as const).map((days) => (
                  <Button
                    key={days}
                    size="small"
                    aria-pressed={lanClientsRangeDays === days}
                    onClick={() => setLanClientsRangeDays(days)}
                  >
                    {`${days}天`}
                  </Button>
                ))}
            </div>
          )}
          {subTab === "domains" && (
            <div className="topbar-group">
              <Button
                size="small"
                aria-pressed={!domainsHistoryMode}
                onClick={() => onDomainsHistoryModeChange(false)}
              >
                实时估算
              </Button>
              <Button
                size="small"
                aria-pressed={domainsHistoryMode}
                onClick={() => onDomainsHistoryModeChange(true)}
              >
                30 天历史排行
              </Button>
              {domainsHistoryMode &&
                ([1, 7, 30] as const).map((days) => (
                  <Button
                    key={days}
                    size="small"
                    aria-pressed={domainsRangeDays === days}
                    onClick={() => setDomainsRangeDays(days)}
                  >
                    {`${days}天`}
                  </Button>
                ))}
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
                <option value="upload">上行 (upload)</option>
                <option value="download">下行 (download)</option>
                <option value="ingress">入站 (ingress)</option>
                <option value="egress">出站 (egress)</option>
              </select>
            </div>
          )}
          {subTab === "topology" && (
            <Input
              aria-label="筛选路由"
              placeholder="筛选目的 / 网关 / 接口 / 表ID"
              value={routeFilter}
              onChange={(e) => setRouteFilter(e.target.value)}
              style={{ width: 240 }}
            />
          )}
        </div>

        {monitor ? (
          <SystemMonitor key={JSON.stringify([nodeId, monitor.id, spanMs, customRange])}
            monitor={monitor} nodeId={nodeId} theme={theme} online={node?.online === true}
            hidden={pageHidden} spanMs={spanMs} range={customRange}
            reason={node?.modules.find((m) => m.module_id === "sys")?.reason} />
        ) : subTab === "metrics" ? (
          <DataTable<ModuleHealthDto>
            rowKey="module_id"
            size="small"
            pagination={false}
            columns={moduleColumns}
            dataSource={node?.modules ?? []}
            scroll={{ x: 860 }}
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
        ) : subTab === "flows" ? (
          <div style={{ display: "grid", gap: 10 }}>
            {flowPaused && (
              <Alert tone="info" title="已冻结快照：已释放明细订阅，本地筛选基于冻结数据，图表继续按策略提频。" />
            )}
            <div className="module-badges tabular">
              {displayedFlow ? (
                <>
                  <Tag>{`快照 #${displayedFlow.snapshot_id}`}</Tag>
                  <Tag>{`覆盖 ${displayedFlow.aggregation_coverage}`}</Tag>
                  <Tag>{`扫描 ${displayedFlow.total_scanned} · 显示 ${filteredEntries.length}`}</Tag>
                  {displayedFlow.display_truncated && <Tag>已截断显示</Tag>}
                  {displayedFlow.scan_incomplete && <Tag>扫描未完整</Tag>}
                  {displayedFlow.filter_scope && <Tag>{displayedFlow.filter_scope}</Tag>}
                  {displayedFlow.tcp_state_counts.map((s) => (
                    <Tag key={s.state}>{`${s.state}:${s.count}`}</Tag>
                  ))}
                  {displayedFlow.client_active_flows.slice(0, 8).map((c) => (
                    <Tag key={`cli-${c.client_ip}`}>
                      {`终端 ${c.client_ip}:${c.active_flows}${c.truncated ? "+" : ""}`}
                    </Tag>
                  ))}
                </>
              ) : (
                <span className="muted">
                  {historyMode ? "历史查询模式下不拉取实时连接明细" : "等待连接明细快照（需节点允许 allow_conntrack_details）"}
                </span>
              )}
            </div>
            <DataTable<FlowEntryDto>
              rowKey={(row, idx) =>
                `${row.src_ip}:${row.src_port}-${row.dst_ip}:${row.dst_port}-${row.nat_src_ip ?? ""}:${row.nat_src_port}-${row.nat_dst_ip ?? ""}:${row.nat_dst_port}-${row.proto}-${idx ?? 0}`
              }
              size="small"
              pagination={false}
              columns={flowColumns}
              dataSource={filteredEntries}
              scroll={{ x: 1020 }}
            />
          </div>
        ) : subTab === "clients" ? (
          clientsHistoryMode ? (
            <div style={{ display: "grid", gap: 12 }}>
              {lanClientsHistoryErr && <Alert tone="error" title={lanClientsHistoryErr} />}
              {lanClientsHistory?.truncated && (
                <Alert
                  tone="info"
                  title={`已触发维度归并或返回截断：归并 ${lanClientsHistory.merged_rows} 项（${formatBytes(lanClientsHistory.merged_bytes)}），返回 ${lanClientsHistory.returned_clients} / ${lanClientsHistory.total_clients} 项。`}
                />
              )}
              <div className="module-badges tabular">
                <Tag>{`保留期 ${lanClientsHistory?.retention_days ?? 30} 天`}</Tag>
                <Tag>{`归档终端 ${lanClientsHistory?.total_clients ?? 0}`}</Tag>
                <Tag>{`策略数 ${lanClientsHistory?.policies.length ?? 0}`}</Tag>
                <Tag>{`小时桶 ${lanClientsHistory?.hourly.length ?? 0}`}</Tag>
                {lanClientsHistory?.truncated && <Tag>已截断/归并</Tag>}
                <span className="muted">
                  {lanClientsHistory?.source_note ?? "只读查询小时归档，不产生提频租约。"}
                </span>
              </div>
              <div>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  终端历史排行
                </h3>
                <DataTable<LanClientHourlyRankDto>
                  rowKey={(r) =>
                    `${r.scope}-${r.observation_point}-${r.source}-${r.ip}-${r.mac}-${r.hostname}-${r.evidence}-${r.policy}-${r.is_overflow ? "ov" : "n"}`
                  }
                  size="small"
                  pagination={false}
                  columns={lanClientHistoryColumns}
                  dataSource={lanClientsHistory?.clients ?? []}
                  scroll={{ x: 1220 }}
                />
              </div>
              <div>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  策略流量排行
                </h3>
                <DataTable<LanClientPolicyRankDto>
                  rowKey={(r) => `${r.scope}-${r.observation_point}-${r.source}-${r.policy}`}
                  size="small"
                  pagination={false}
                  columns={lanPolicyColumns}
                  dataSource={lanClientsHistory?.policies ?? []}
                  scroll={{ x: 760 }}
                />
              </div>
            </div>
          ) : (
            <div style={{ display: "grid", gap: 10 }}>
              {lanClients?.reason && <Alert tone="info" title={lanClients.reason} />}
              <div className="module-badges tabular">
                <Tag>
                  {`状态 ${formatModuleStateLabel(lanClients?.module_state ?? "no_data")}`}
                </Tag>
                <Tag>
                  {`覆盖 ${formatCoverageLabel(lanClients?.coverage ?? "unspecified")}`}
                </Tag>
                <Tag>{`终端数 ${lanClients?.clients.length ?? 0}`}</Tag>
                {lanClients?.source_note && <span className="muted">{lanClients.source_note}</span>}
              </div>
              <DataTable<LanClientRankDto>
                rowKey={(r) => `${r.scope}-${r.ip}-${r.mac}-${r.hostname}-${r.policy}`}
                size="small"
                pagination={false}
                columns={lanClientColumns}
                dataSource={lanClients?.clients ?? []}
                scroll={{ x: 1080 }}
              />
            </div>
          )
        ) : subTab === "domains" ? (
          domainsHistoryMode ? (
            <div style={{ display: "grid", gridTemplateColumns: "minmax(0, 1fr)", gap: 12, minWidth: 0 }}>
              {domainsErr && <Alert tone="error" title={domainsErr} />}
              <Alert
                tone="info"
                title={
                  domainsHistory?.estimated
                    ? `长期排行为估算值（含周期 Top-N / 维度归并）：已归并 ${domainsHistory.merged_rows} 项（${formatBytes(domainsHistory.merged_bytes)}）。other 计入已归属，unknown 单独列示；零分母显示无数据。`
                    : "30 天域名历史排行基于周期归档估算口径，不可视为精确计费结果；归属覆盖率与计量覆盖状态分别展示，零分母显示无数据。"
                }
              />
              {domainsHistory?.truncated && (
                <Alert
                  tone="info"
                  title={`已触发维度归并或返回截断：返回 ${domainsHistory.returned_domains} / ${domainsHistory.total_domains} 项。`}
                />
              )}
              <div className="module-badges tabular">
                <Tag>{`保留期 ${domainsHistory?.retention_days ?? 30} 天`}</Tag>
                <Tag>{domainsHistory?.estimated ? "估算口径" : "归档估算"}</Tag>
                <Tag>{`域名项 ${domainsHistory?.total_domains ?? 0}`}</Tag>
                <Tag>{`观测点组 ${domainsHistory?.coverage_by_obs.length ?? 0}`}</Tag>
                <Tag>{`小时桶 ${domainsHistory?.hourly.length ?? 0}`}</Tag>
                {domainsHistory?.coverage_by_obs.length === 0 && <Tag>归属覆盖率: 无数据</Tag>}
                <span className="muted">
                  {domainsHistory?.source_note ?? "只读查询小时归档，不产生提频租约。"}
                </span>
              </div>
              <div style={{ minWidth: 0 }}>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  双重覆盖状态（按观测点独立核算）
                </h3>
                {(domainsHistory?.coverage_by_obs.length ?? 0) === 0 ? (
                  <span className="muted">当前筛选范围内无已观测流量（分母为 0，归属覆盖率：无数据）。</span>
                ) : (
                  <DataTable<DomainObsCoverageDto>
                    rowKey={(r) => `${r.scope}-${r.observation_point}-${r.source}`}
                    size="small"
                    pagination={false}
                    columns={domainCoverageColumns}
                    dataSource={domainsHistory?.coverage_by_obs ?? []}
                    scroll={{ x: 1020 }}
                  />
                )}
              </div>
              <div style={{ minWidth: 0 }}>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  域名流量排行（估算）
                </h3>
                <DataTable<DomainRankDto>
                  rowKey={(r) =>
                    `${r.scope}-${r.observation_point}-${r.direction}-${r.source}-${r.domain}-${r.evidence}-${r.metering_coverage}`
                  }
                  size="small"
                  pagination={false}
                  columns={domainHistoryColumns}
                  dataSource={domainsHistory?.domains ?? []}
                  scroll={{ x: 980 }}
                />
              </div>
              <div style={{ minWidth: 0 }}>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  小时归档汇总与覆盖明细
                </h3>
                <DataTable<DomainHourlyBucketDto>
                  rowKey={(r) => `${r.bucket_start_ms}-${r.scope}-${r.observation_point}`}
                  size="small"
                  pagination={false}
                  columns={domainHourlyColumns}
                  dataSource={domainsHistory?.hourly ?? []}
                  scroll={{ x: 1120 }}
                />
              </div>
            </div>
          ) : (
            <div style={{ display: "grid", gridTemplateColumns: "minmax(0, 1fr)", gap: 12, minWidth: 0 }}>
              {domainsErr && <Alert tone="error" title={domainsErr} />}
              {domainsLive?.reason && <Alert tone="info" title={domainsLive.reason} />}
              {domainsLive?.estimated && (
                <Alert
                  tone="info"
                  title="当前实时窗口包含 Top-N / other 估算归并条目，不可作为精确值解读。"
                />
              )}
              <div className="module-badges tabular">
                <Tag>{`模块 ${formatModuleStateLabel(domainsLive?.module_state ?? "no_data")}`}</Tag>
                <Tag>{`计量覆盖 ${formatCoverageLabel(domainsLive?.coverage ?? "unspecified")}`}</Tag>
                <Tag>{domainsLive?.estimated ? "含估算" : "实时窗口"}</Tag>
                <Tag>{`域名项 ${domainsLive?.domains.length ?? 0}`}</Tag>
                {domainsLive?.coverage_by_obs.length === 0 && <Tag>归属覆盖率: 无数据</Tag>}
                {domainsLive?.source_note && <span className="muted">{domainsLive.source_note}</span>}
              </div>
              <div style={{ minWidth: 0 }}>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  双重覆盖状态（实时窗口）
                </h3>
                {(domainsLive?.coverage_by_obs.length ?? 0) === 0 ? (
                  <span className="muted">当前筛选范围内无已观测流量（分母为 0，归属覆盖率：无数据）。</span>
                ) : (
                  <DataTable<DomainObsCoverageDto>
                    rowKey={(r) => `${r.scope}-${r.observation_point}-${r.source}`}
                    size="small"
                    pagination={false}
                    columns={domainCoverageColumns}
                    dataSource={domainsLive?.coverage_by_obs ?? []}
                    scroll={{ x: 1020 }}
                  />
                )}
              </div>
              <div style={{ minWidth: 0 }}>
                <h3 className="section-title" style={{ marginBottom: 6 }}>
                  实时域名估算排行
                </h3>
                <DataTable<DomainLiveRankDto>
                  rowKey={(r) =>
                    `${r.scope}-${r.observation_point}-${r.direction}-${r.source}-${r.domain}-${r.evidence}-${r.metering_coverage}`
                  }
                  size="small"
                  pagination={false}
                  columns={domainLiveColumns}
                  dataSource={domainsLive?.domains ?? []}
                  scroll={{ x: 980 }}
                />
              </div>
            </div>
          )
        ) : subTab === "terminal" ? (
          node?.online ? (
            <Suspense fallback={<span className="muted">加载终端…</span>}>
              <RemoteTerminal key={nodeId} nodeId={nodeId} csrfToken={csrfToken} />
            </Suspense>
          ) : <Alert tone="info" title="节点离线，无法打开远程终端。" />
        ) : subTab === "processes" || subTab === "agent" ? (
          historyMode ? (
            <div className="topbar-group">
              <Alert tone="info" title="未保存进程历史。请切回实时查看当前进程。" />
              <Button size="small" onClick={() => handleSelectRange("live")}>返回实时查看</Button>
            </div>
          ) : subTab === "agent" ? (
            <AgentDiagnostics key={nodeId} nodeId={nodeId} csrfToken={csrfToken}
              active={!pageHidden && node?.online === true && wsState === "connected"} theme={theme} />
          ) : (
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
              onService={(unit, showLogs) => {
                setServiceTarget({ nodeId, unit, showLogs });
                onSubTabChange("systemd");
              }}
            />
          )
        ) : subTab === "dhcp" ? (
          <DhcpLeases key={nodeId} nodeId={nodeId} online={node?.online === true} pageHidden={pageHidden} />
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
        ) : (
          <div style={{ display: "grid", gap: 12 }}>
            {topology && (topology.coverage !== "full" || topology.degraded_reason) && (
              <Alert
                tone="info"
                title={`拓扑采集降级（${topology.coverage}）：${topology.degraded_reason || "部分数据不可用"}`}
              />
            )}
            <div className="module-badges tabular">
              {topology ? (
                <>
                  <Tag>{`快照 #${topology.snapshot_seq}`}</Tag>
                  <Tag>{`覆盖 ${topology.coverage}`}</Tag>
                  <Tag>{`接口 ${topology.interfaces.length}`}</Tag>
                  <Tag>{`WireGuard ${topology.wg_peers.length}`}</Tag>
                  <Tag>{`路由 ${filteredRoutes.length} / ${topology.routes.length}`}</Tag>
                  <Tag>{`邻居 ${topology.neighbors.length}`}</Tag>
                </>
              ) : (
                <span className="muted">等待网络拓扑快照...</span>
              )}
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                网络接口
              </h3>
              <DataTable<InterfaceInfoDto>
                rowKey={(r) => `${r.name}-${r.ifindex}`}
                size="small"
                pagination={false}
                columns={ifaceColumns}
                dataSource={topology?.interfaces ?? []}
                scroll={{ x: 900 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                WireGuard Peers
              </h3>
              <DataTable<WireGuardPeerDto>
                rowKey={(r) => `${r.iface}-${r.public_key_b64}`}
                size="small"
                pagination={false}
                columns={wgColumns}
                dataSource={topology?.wg_peers ?? []}
                scroll={{ x: 910 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                路由表
              </h3>
              <DataTable<RouteEntryDto>
                rowKey={(r, idx) =>
                  `${r.table_id}-${r.dst_ip}/${r.prefix_len}-${r.gateway_ip}-${r.out_iface}-${r.metric}-${idx ?? 0}`
                }
                size="small"
                pagination={false}
                columns={routeColumns}
                dataSource={filteredRoutes}
                scroll={{ x: 640 }}
              />
            </div>
            <div>
              <h3 className="section-title" style={{ marginBottom: 6 }}>
                邻居表
              </h3>
              <DataTable<NeighborEntryDto>
                rowKey={(r) => `${r.iface}-${r.ip}`}
                size="small"
                pagination={false}
                columns={neighborColumns}
                dataSource={topology?.neighbors ?? []}
                scroll={{ x: 580 }}
              />
            </div>
          </div>
        )}
      </Card>
    </div>
  );
}
