import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button, Card, DataTable, Input, MtoneProvider, Tag, type DataTableColumn, type MtoneTheme } from "@bixlab/mtone";
import { generateSeries, generateSnapshot, type FlowRow } from "./data";
import { UPlotBridge, type ChartHandle } from "./UPlotBridge";

type TableMode = "virtual" | "paged-500" | "full-2000";
type RangeMode = "live-1hz" | "history-1y";

const SYNC_KEY = "pilotd-p0-sync";

declare global {
  interface Window {
    __PILOTD_BENCH__?: {
      setTableMode: (mode: TableMode) => void;
      setTheme: (theme: "light" | "dark") => void;
      setPaused: (paused: boolean) => void;
      setFilter: (text: string) => void;
      setRangeMode: (mode: RangeMode) => void;
      setContainerWidth: (w: number | null) => void;
      pushSnapshot: (seq: number) => void;
      tickCharts: () => number;
      getState: () => {
        theme: MtoneTheme;
        tableMode: TableMode;
        rangeMode: RangeMode;
        paused: boolean;
        filter: string;
        renderedSeq: number;
        latestIncomingSeq: number;
        droppedStaleCount: number;
        rowCount: number;
        domNodes: number;
        resolvedTokens: Record<string, string>;
      };
    };
  }
}

export default function App() {
  const [theme, setTheme] = useState<"light" | "dark">("light");
  const [tableMode, setTableMode] = useState<TableMode>("virtual");
  const [rangeMode, setRangeMode] = useState<RangeMode>("live-1hz");
  const [paused, setPaused] = useState(false);
  const [filter, setFilter] = useState("");
  const [containerWidth, setContainerWidth] = useState<number | null>(null);
  const [snapshot, setSnapshot] = useState<FlowRow[]>(() => generateSnapshot(1, 2000));
  const [renderedSeq, setRenderedSeq] = useState(1);
  const [latestIncomingSeq, setLatestIncomingSeq] = useState(1);
  const [droppedStaleCount, setDroppedStaleCount] = useState(0);
  const [netReadout, setNetReadout] = useState("游标：—");
  const [cpuReadout, setCpuReadout] = useState("游标：—");

  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const pendingLatestRef = useRef<{ seq: number; rows: FlowRow[] } | null>(null);

  const netChartRef = useRef<ChartHandle | null>(null);
  const cpuChartRef = useRef<ChartHandle | null>(null);
  const liveNetRef = useRef<[number[], number[], number[]]>(
    generateSeries(300, Math.floor(Date.now() / 1000) - 300, 1),
  );
  const liveCpuRef = useRef<[number[], number[], number[]]>(
    generateSeries(300, Math.floor(Date.now() / 1000) - 300, 1),
  );
  const histNetRef = useRef<[number[], number[], number[]]>(
    generateSeries(8760, Math.floor(Date.now() / 1000) - 8760 * 3600, 3600),
  );
  const histCpuRef = useRef<[number[], number[], number[]]>(
    generateSeries(8760, Math.floor(Date.now() / 1000) - 8760 * 3600, 3600),
  );

  const pushSnapshot = useCallback((seq: number) => {
    const nextRows = generateSnapshot(seq, 2000);
    setLatestIncomingSeq(seq);
    if (pausedRef.current) {
      if (pendingLatestRef.current !== null) {
        setDroppedStaleCount((c) => c + 1);
      }
      pendingLatestRef.current = { seq, rows: nextRows };
      return;
    }
    setSnapshot(nextRows);
    setRenderedSeq(seq);
  }, []);

  const handleTogglePause = useCallback((nextPaused: boolean) => {
    setPaused(nextPaused);
    if (!nextPaused && pendingLatestRef.current) {
      const latest = pendingLatestRef.current;
      pendingLatestRef.current = null;
      setSnapshot(latest.rows);
      setRenderedSeq(latest.seq);
    }
  }, []);

  const tickCharts = useCallback(() => {
    const n = liveNetRef.current;
    const c = liveCpuRef.current;
    const nextTs = n[0][n[0].length - 1] + 1;
    n[0].shift(); n[1].shift(); n[2].shift();
    n[0].push(nextTs);
    n[1].push(50 + Math.sin(nextTs / 7) * 30);
    n[2].push(20 + Math.cos(nextTs / 9) * 14);
    c[0].shift(); c[1].shift(); c[2].shift();
    c[0].push(nextTs);
    c[1].push(12 + Math.abs(Math.sin(nextTs / 5)) * 20);
    c[2].push(3 + Math.abs(Math.cos(nextTs / 6)) * 6);
    const t1 = netChartRef.current?.setData(n) ?? 0;
    const t2 = cpuChartRef.current?.setData(c) ?? 0;
    return t1 + t2;
  }, []);

  useEffect(() => {
    if (rangeMode === "history-1y") {
      netChartRef.current?.setData(histNetRef.current);
      cpuChartRef.current?.setData(histCpuRef.current);
      return;
    }
    netChartRef.current?.setData(liveNetRef.current);
    cpuChartRef.current?.setData(liveCpuRef.current);
    const id = window.setInterval(() => {
      tickCharts();
    }, 1000);
    return () => window.clearInterval(id);
  }, [rangeMode, tickCharts]);

  const filteredRows = useMemo(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return snapshot;
    return snapshot.filter(
      (r) =>
        r.src.includes(q) ||
        r.dst.includes(q) ||
        r.proto.toLowerCase().includes(q) ||
        r.state.toLowerCase().includes(q),
    );
  }, [snapshot, filter]);

  const displayRows = useMemo(() => {
    if (tableMode === "paged-500") return filteredRows.slice(0, 500);
    return filteredRows;
  }, [filteredRows, tableMode]);

  const columns: DataTableColumn<FlowRow>[] = useMemo(
    () => [
      { key: "proto", title: "协议", dataIndex: "proto", width: 72 },
      { key: "state", title: "状态", dataIndex: "state", width: 120 },
      { key: "src", title: "源地址", dataIndex: "src", width: 150, render: (v) => <span className="tabular">{String(v)}</span> },
      { key: "srcPort", title: "源端口", dataIndex: "srcPort", width: 90, render: (v) => <span className="tabular">{String(v)}</span> },
      { key: "dst", title: "目的地址", dataIndex: "dst", width: 150, render: (v) => <span className="tabular">{String(v)}</span> },
      { key: "dstPort", title: "目的端口", dataIndex: "dstPort", width: 90, render: (v) => <span className="tabular">{String(v)}</span> },
      { key: "natSrc", title: "NAT 映射", dataIndex: "natSrc", width: 165, render: (v) => <span className="tabular">{String(v)}</span> },
      { key: "ageSecs", title: "时长(s)", dataIndex: "ageSecs", width: 85, render: (v) => <span className="tabular">{String(v)}</span> },
    ],
    [],
  );

  useEffect(() => {
    window.__PILOTD_BENCH__ = {
      setTableMode,
      setTheme,
      setPaused: handleTogglePause,
      setFilter,
      setRangeMode,
      setContainerWidth,
      pushSnapshot,
      tickCharts,
      getState: () => {
        const host = document.querySelector(".app-shell") || document.body;
        const cs = getComputedStyle(host);
        return {
          theme,
          tableMode,
          rangeMode,
          paused,
          filter,
          renderedSeq,
          latestIncomingSeq,
          droppedStaleCount,
          rowCount: displayRows.length,
          domNodes: document.querySelectorAll("*").length,
          resolvedTokens: {
            bg: cs.getPropertyValue("--mt-bg").trim(),
            fgText: cs.getPropertyValue("--mt-fg-text").trim(),
            border: cs.getPropertyValue("--mt-border").trim(),
            accentBlue: cs.getPropertyValue("--mt-accent-blue").trim(),
          },
        };
      },
    };
  }, [
    theme,
    tableMode,
    rangeMode,
    paused,
    filter,
    renderedSeq,
    latestIncomingSeq,
    droppedStaleCount,
    displayRows.length,
    handleTogglePause,
    pushSnapshot,
    tickCharts,
  ]);

  const onNetCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setNetReadout("游标：—");
      return;
    }
    setNetReadout(`t=${ts} · RX ${v1?.toFixed(1) ?? "—"} Mbps · TX ${v2?.toFixed(1) ?? "—"} Mbps`);
  }, []);

  const onCpuCursor = useCallback((ts: number | null, v1: number | null, v2: number | null) => {
    if (ts == null) {
      setCpuReadout("游标：—");
      return;
    }
    setCpuReadout(`t=${ts} · CPU ${v1?.toFixed(1) ?? "—"}% · SoftIRQ ${v2?.toFixed(1) ?? "—"}%`);
  }, []);

  return (
    <MtoneProvider theme={theme}>
      <div
        className="app-shell"
        style={containerWidth ? { maxWidth: `${containerWidth}px`, width: `${containerWidth}px` } : undefined}
      >
        <div className="toolbar-row">
          <Tag>{`模式: ${tableMode}`}</Tag>
          <Button size="small" onClick={() => setTableMode("virtual")}>虚拟滚动(2000)</Button>
          <Button size="small" onClick={() => setTableMode("paged-500")}>单页限流(500)</Button>
          <Button size="small" onClick={() => setTableMode("full-2000")}>全量渲染(2000)</Button>
          <Button size="small" onClick={() => handleTogglePause(!paused)}>
            {paused ? "恢复快照" : "暂停冻结"}
          </Button>
          <Button size="small" onClick={() => setRangeMode(rangeMode === "live-1hz" ? "history-1y" : "live-1hz")}>
            {rangeMode === "live-1hz" ? "切换1年(8760点)" : "切换实时(1Hz)"}
          </Button>
          <Button size="small" onClick={() => setTheme(theme === "light" ? "dark" : "light")}>
            {theme === "light" ? "切换深色" : "切换浅色"}
          </Button>
          <Input
            placeholder="筛选 IP / 协议 / 状态"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            style={{ width: 200 }}
          />
        </div>

        <div className="status-strip tabular">
          <span>显示快照: #{renderedSeq}</span>
          <span>最新到达: #{latestIncomingSeq}</span>
          <span>丢弃过期帧: {droppedStaleCount}</span>
          <span>显示行数: {displayRows.length} / 筛选后 {filteredRows.length}</span>
        </div>

        <div className="charts-grid">
          <Card>
            <div className="cursor-bar tabular">{netReadout}</div>
            <UPlotBridge
              ref={netChartRef}
              title={rangeMode === "live-1hz" ? "WAN/LAN 速率 (1 Hz)" : "WAN/LAN 速率 (1 年 8760 点)"}
              labels={["RX", "TX"]}
              unit="M"
              themeKey={theme}
              syncKey={SYNC_KEY}
              initialData={liveNetRef.current}
              onCursorReadout={onNetCursor}
            />
          </Card>
          <Card>
            <div className="cursor-bar tabular">{cpuReadout}</div>
            <UPlotBridge
              ref={cpuChartRef}
              title={rangeMode === "live-1hz" ? "CPU / SoftIRQ (1 Hz)" : "CPU / SoftIRQ (1 年 8760 点)"}
              labels={["CPU", "SoftIRQ"]}
              unit="%"
              themeKey={theme}
              syncKey={SYNC_KEY}
              initialData={liveCpuRef.current}
              onCursorReadout={onCpuCursor}
            />
          </Card>
        </div>

        <Card>
          <DataTable<FlowRow>
            rowKey="id"
            size="small"
            pagination={false}
            columns={columns}
            dataSource={displayRows}
            virtual={tableMode === "virtual"}
            virtualItemHeight={32}
            scroll={{ x: 920, y: 360 }}
          />
        </Card>
      </div>
    </MtoneProvider>
  );
}
