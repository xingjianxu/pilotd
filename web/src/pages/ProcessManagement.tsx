import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { ProcessDetail } from "./ProcessDetail";
import { Alert, Button, DataTable, Drawer, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import type uPlot from "uplot";
import { ApiError } from "../api/client";
import { processErrorLabel, processQuery, type ProcessRow, type ProcessSnapshot, type ProcessTarget } from "../api/process";
import { CompactDetails, CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import { UPlotBridge, type ChartHandle } from "../components/charts/UPlotBridge";
import { formatBytes, formatDurationSecs } from "../stores/overviewStore";
import { ProcessActions } from "./ProcessActions";
import {
  buildProcessItems, mayBeParent,
  compareRows,
  matchesProcess,
  memoryPercent,
  processKey,
  PROCESS_STATES,
  userLabel,
  type ColumnId,
  type ProcessListItem,
  type ProcessSort,
} from "./processTable";
import "./process.css";

const PAGE_SIZE = 40;
const WINDOW_MS = 5 * 60_000;
const MAX_POINTS = 300;
const DEFAULT_INTERVAL = "5000";
const INTERVALS = [
  { value: DEFAULT_INTERVAL, label: "普通 · 5 秒" },
  { value: "2000", label: "实时 · 2 秒" },
  { value: "1000", label: "实时 · 1 秒" },
  { value: "manual", label: "手动刷新" },
];

const PRIMARY_COLUMNS: ColumnId[] = ["name", "pid", "cpu_pct", "rss_bytes"];
const DEFAULT_OPTIONAL: ColumnId[] = ["user", "state", "threads"];
const OPTIONAL: ColumnId[] = [
  ...DEFAULT_OPTIONAL, "ppid", "memory_pct", "cpu_ms", "elapsed_ms", "virt_bytes",
  "nice", "priority", "last_cpu", "unit", "read_bps", "write_bps",
];

const COLUMNS: Record<ColumnId, { label: string; width: number; text?: boolean; asc?: boolean }> = {
  name: { label: "名称", width: 190, text: true, asc: true },
  pid: { label: "PID", width: 70, asc: true },
  ppid: { label: "PPID", width: 70, asc: true },
  cpu_pct: { label: "CPU%", width: 78 },
  rss_bytes: { label: "RSS", width: 94 },
  user: { label: "用户", width: 110, text: true, asc: true },
  state: { label: "状态", width: 59, text: true, asc: true },
  threads: { label: "线程", width: 64 },
  cpu_ms: { label: "累计 CPU", width: 100 },
  virt_bytes: { label: "VIRT", width: 94 },
  memory_pct: { label: "内存%", width: 77 },
  elapsed_ms: { label: "运行时长", width: 105 },
  nice: { label: "Nice", width: 66, asc: true },
  priority: { label: "优先级", width: 73, asc: true },
  last_cpu: { label: "最近 CPU", width: 87, asc: true },
  unit: { label: "系统服务", width: 166, text: true, asc: true },
  read_bps: { label: "读速率", width: 101 },
  write_bps: { label: "写速率", width: 101 },
};

type Props = {
  nodeId: string;
  online: boolean;
  connected: boolean;
  csrfToken: string;
  pageHidden: boolean;
  theme: "light" | "dark";
  cpuLabel: string;
  memoryLabel: string;
  loadLabel: string;
  initialTarget?: ProcessTarget;
  onDiagnostics?: () => void;
  onService?: (unit: string, showLogs: boolean) => void;
};

type Sample = {
  at: number;
  cpu: number | null;
  rss: number | null;
};

type Selection = {
  target: ProcessTarget;
  row: ProcessRow;
  seenAt: number;
  samples: Sample[];
  following: boolean;
};

type ListFrame = {
  snapshot: ProcessSnapshot;
  nextIntervalMs: number;
  elapsedMs: number | null;
  breakBefore: boolean;
};

type ListError = { label: string; retry: boolean };

function listError(error: unknown): ListError {
  const code = error instanceof ApiError ? error.message : "";
  const retry = !(error instanceof ApiError &&
    ([401, 403, 404].includes(error.status) || ["denied", "permission_denied", "unsupported", "invalid"].includes(code)));
  return { label: processErrorLabel(error), retry };
}

function percent(value: number | null) {
  return value == null ? "—" : `${value.toFixed(1)}%`;
}

function bytes(value: number | null) {
  return value == null ? "—" : formatBytes(value);
}

function duration(value: number | null) {
  return formatDurationSecs(value == null ? null : value / 1000);
}

function timestamp(ms: number) {
  return new Date(ms).toLocaleTimeString();
}

function displayCell(row: ProcessRow, key: ColumnId, memTotal: number | null): ReactNode {
  switch (key) {
    case "cpu_pct": return row.cpu_pct == null ? <span className="muted">采样中</span> : percent(row.cpu_pct);
    case "memory_pct": return percent(memoryPercent(row, memTotal));
    case "rss_bytes":
    case "virt_bytes":
      return bytes(row[key]);
    case "read_bps":
    case "write_bps":
      return row[key] == null ? "—" : `${formatBytes(row[key])}/s`;
    case "cpu_ms":
    case "elapsed_ms":
      return duration(row[key]);
    case "state":
      return <span className={`process-state process-state-${row.state}`} title={PROCESS_STATES[row.state]}>{row.state}</span>;
    case "user": return userLabel(row);
    default: return row[key] ?? "—";
  }
}

function processSample(row: ProcessRow, at: number): Sample {
  return { at, cpu: row.cpu_pct, rss: row.rss_bytes };
}

function updateSelection(previous: Selection | null, frame: ListFrame): Selection | null {
  if (!previous) return null;
  const { snapshot, breakBefore } = frame;
  if (snapshot.session !== previous.target.session) return null;
  const last = previous.samples.at(-1);
  if (last && snapshot.sampled_at_ms === last.at) return previous;
  const row = snapshot.rows.find((row) => row.pid === previous.target.pid &&
    row.start_ticks === previous.target.start_ticks);
  const at = snapshot.sampled_at_ms;
  const previousPoints = last && at < last.at ? [] : previous.samples.filter((p) => p.at >= at - WINDOW_MS);
  if (breakBefore && last && at - last.at > 1) {
    previousPoints.push({ at: last.at + 1, cpu: null, rss: null });
  }
  const samples = [...previousPoints, row ? processSample(row, at) : { at, cpu: null, rss: null }].slice(-MAX_POINTS);
  return { ...previous, following: previous.following && !!row, row: row ?? previous.row, seenAt: row ? at : previous.seenAt, samples };
}

function ProcessTrend({
  samples, kind, theme,
}: {
  samples: Sample[];
  kind: "cpu" | "rss";
  theme: string;
}) {
  const ref = useRef<ChartHandle | null>(null);
  const isCpu = kind === "cpu";
  const title = isCpu ? "CPU 占用（单核 100%）" : "常驻内存（RSS）";
  const data = useMemo<uPlot.AlignedData>(() => [
    samples.map((point) => point.at / 1000),
    samples.map((point) => isCpu ? point.cpu : point.rss),
    samples.map(() => null),
  ], [samples, isCpu]);
  useEffect(() => {
    ref.current?.setData(data);
  }, [data]);
  return (
    <div className="process-trend" role="group" aria-label={title}>
      {samples.filter((point) => point[kind] != null).length >= 2 ? (
        <UPlotBridge
          ref={ref}
          title={title}
          labels={[title, ""]}
          unit={isCpu ? "%" : "B"}
          themeKey={theme}
          syncKey="pilotd-process"
          initialData={data}
          height={138}
        />
      ) : (
        <span className="muted">{title} · 等待后续采样</span>
      )}
    </div>
  );
}

function ProcessDetails({
  selection, shown, snapshot, theme, changeFollow, close, locate, actions, onDiagnostics, onService, paused,
  nodeId, csrfToken, available, intervalMs, manualRefresh, showFamily, selectParent, compact,
}: {
  selection: Selection;
  compact: boolean;
  shown: boolean;
  snapshot: ProcessSnapshot;
  theme: string;
  changeFollow: () => void;
  close: () => void;
  locate: () => void;
  onDiagnostics?: () => void;
  onService?: Props["onService"];
  paused: boolean;
  nodeId: string;
  csrfToken: string;
  available: boolean;
  intervalMs: number;
  manualRefresh: number;
  showFamily: () => void;
  selectParent?: () => void;
  actions?: ReactNode;
}) {
  const [expanded, setExpanded] = useState(false);
  const { row, seenAt, samples, following, target } = selection;
  const unit = row.unit;
  const samePid = snapshot.rows.find((candidate) => candidate.pid === target.pid);
  const present = samePid?.start_ticks === target.start_ticks;
  const missing = samePid ? "PID 已分配给另一进程实例。" : snapshot.incomplete || snapshot.truncated
    ? "该实例未包含在当前快照中。" : "该实例已从可见进程中消失。";
  const fields: [string, ReactNode][] = [
    ["CPU（单核 100%）", displayCell(row, "cpu_pct", null)],
    ["累计 CPU 时间", duration(row.cpu_ms)],
    ["RSS", bytes(row.rss_bytes)],
    ["VIRT", bytes(row.virt_bytes)],
    ["运行时长", duration(row.elapsed_ms)],
    ["用户 / UID", `${userLabel(row)} / ${row.uid ?? "—"}`],
    ["父进程 PID", row.ppid],
    ["线程数", row.threads ?? "—"],
    ["Nice / 优先级", `${row.nice ?? "—"} / ${row.priority ?? "—"}`],
    ["最近运行 CPU", row.last_cpu ?? "—"],
    ["系统服务", row.unit ?? "—"],
  ];

  return (
    <aside className={compact ? "process-details process-details-in-drawer" : "process-details"} aria-label="进程详情" id="process-details">
      <div className="process-details-heading">
        <div>
          <h3>{row.name}</h3>
          <p className="muted tabular">PID {row.pid} · {PROCESS_STATES[row.state] ?? row.state}{row.is_agent ? " · Agent" : ""}</p>
        </div>
        {!compact && <Button size="small" onClick={close}>关闭详情</Button>}
      </div>
      {!present && <Alert tone="info" title={`${missing} 最后可见于 ${timestamp(seenAt)}。`} />}
      {present && !shown && <p className="muted">当前筛选或折叠范围未显示该进程。</p>}
      <div className="topbar-group">
        <Button size="small" aria-pressed={following} disabled={!present} onClick={changeFollow}>
          {following ? "取消跟随" : "跟随进程"}
        </Button>
        {present && selectParent && <Button size="small" onClick={selectParent}>转到父进程</Button>}
        {present && <Button size="small" onClick={showFamily}>只看子树</Button>}
        {present && !shown && <Button size="small" onClick={locate}>定位进程</Button>}
        {present && row.is_agent && onDiagnostics && (
          <Button size="small" disabled={paused} onClick={onDiagnostics}>查看 Agent 诊断</Button>
        )}
        {present && unit && onService && (
          <Button size="small" disabled={paused} onClick={() => onService(unit, false)}>前往系统服务</Button>
        )}
        <Button
          size="small"
          aria-expanded={expanded}
          disabled={paused && !expanded}
          onClick={() => setExpanded((previous) => !previous)}
        >
          {expanded ? "收起深入详情" : "深入查看"}
        </Button>
      </div>
      <dl className="process-details-fields tabular">
        {fields.map(([label, value]) => <div key={label}><dt className="muted">{label}</dt><dd>{value}</dd></div>)}
      </dl>
      {expanded ? (
        <ProcessDetail
          nodeId={nodeId} session={target.session} csrfToken={csrfToken}
          row={row} active={available && !paused && snapshot.session === target.session}
          intervalMs={intervalMs} manualRefresh={manualRefresh} themeKey={theme}
          onService={onService}
        />
      ) : (
        <div className="process-trends">
          <div className="muted">当前查看期间 · 最多 5 分钟</div>
          <ProcessTrend samples={samples} kind="cpu" theme={theme} />
          <ProcessTrend samples={samples} kind="rss" theme={theme} />
        </div>
      )}
      {actions}
    </aside>
  );
}

function ProcessTable({
  items, tableColumns, tree, filtering, collapsed, sort, memTotal, selectedKey, page, setPage,
  setSort, select, toggleFold, emptyText, compact,
}: {
  items: ProcessListItem[];
  compact: boolean;
  tableColumns: ColumnId[];
  tree: boolean;
  filtering: boolean;
  collapsed: ReadonlySet<string>;
  sort: ProcessSort;
  memTotal: number | null;
  selectedKey: string | undefined;
  page: number;
  setPage: (page: number) => void;
  setSort: (key: ColumnId) => void;
  select: (item: ProcessListItem) => void;
  toggleFold: (key: string) => void;
  emptyText: string;
}) {
  function identity(item: ProcessListItem) {
    const label = `${item.row.name}（PID ${item.row.pid}）`;
    const folded = collapsed.has(item.key) && !filtering;
    return (
      <span className="process-name" style={{ paddingInlineStart: Math.min(item.depth, 8) * 10 }}>
        {tree && (item.hasChildren ? (
          <button
            type="button"
            className="process-table-button process-fold"
            disabled={filtering}
            aria-expanded={!folded}
            aria-label={`${folded ? "展开" : "收起"} ${label}`}
            onClick={() => toggleFold(item.key)}
          >
            <span aria-hidden="true">{folded ? "▸" : "▾"}</span>
          </button>
        ) : <span className="process-fold" aria-hidden="true">{item.depth ? "└" : ""}</span>)}
        <button
          type="button"
          className="process-table-button process-name-select"
          data-process-key={item.key}
          aria-pressed={selectedKey === item.key}
          title={item.orphan ? `${label} · 父进程不可见` : label}
          onClick={() => select(item)}
        >
          {item.row.name}
        </button>
        {item.orphan && <span className="muted" title="父进程不可见" aria-label="父进程不可见">↳</span>}
      </span>
    );
  }

  if (compact) {
    const hiddenColumns = tableColumns.filter((key) => !["name", "pid", "cpu_pct", "rss_bytes", "state"].includes(key));
    return (
      <CompactList rows={items} rowKey={(row) => row.key} page={page} onPageChange={setPage}
        pageSize={PAGE_SIZE} emptyText={emptyText}
        render={(item) => (
          <CompactRow label={identity(item)} badge={<Tag>{PROCESS_STATES[item.row.state] ?? item.row.state}</Tag>}
            details={hiddenColumns.length > 0
              ? <CompactDetails fields={hiddenColumns.map((key) => [COLUMNS[key].label, displayCell(item.row, key, memTotal)])} />
              : undefined}>
            <div className="process-row-readings tabular">
              <span>PID {item.row.pid}</span>
              <span>CPU {displayCell(item.row, "cpu_pct", memTotal)}</span>
              <span>RSS {displayCell(item.row, "rss_bytes", memTotal)}</span>
            </div>
          </CompactRow>
        )} />
    );
  }

  const columns: DataTableColumn<ProcessListItem>[] = tableColumns.map((key) => {
    const column = COLUMNS[key];
    return {
      key,
      title: (
        <button type="button" className="process-table-button process-sort" onClick={() => setSort(key)} aria-label={column.label}>
          {column.label}{sort.key === key && <span aria-hidden="true">{sort.ascending ? " ↑" : " ↓"}</span>}
        </button>
      ),
      onHeaderCell: () => ({ "aria-sort": sort.key === key ? sort.ascending ? "ascending" : "descending" : "none" }),
      align: column.text ? "left" : "right",
      width: column.width,
      render: (_value, item) => {
        if (key !== "name") {
          return <span className="process-cell tabular" title={key === "unit" ? item.row.unit ?? undefined : undefined}>
            {displayCell(item.row, key, memTotal)}
          </span>;
        }
        return identity(item);
      },
    };
  });

  return (
    <DataTable<ProcessListItem>
      columns={columns}
      rowKey="key"
      rowClassName={(item) => [
        item.key === selectedKey ? "process-row-selected" : "",
        item.context ? "process-row-ancestor" : "",
      ].filter(Boolean).join(" ")}
      dataSource={items}
      size="small"
      locale={{ emptyText }}
      pagination={{
        current: page,
        pageSize: PAGE_SIZE,
        onPageChange: setPage,
        hideOnSinglePage: true,
        showSizeChanger: false,
        size: "sm",
      }}
      scroll={{ x: tableColumns.reduce((sum, key) => sum + COLUMNS[key].width, 0) }}
    />
  );
}

export function ProcessManagement({
  nodeId, csrfToken, online, connected, pageHidden, theme, cpuLabel, memoryLabel, loadLabel, onDiagnostics, onService, initialTarget,
}: Props) {
  const searchRef = useRef<HTMLDivElement>(null);
  const sectionRef = useRef<HTMLElement>(null);
  const compact = useCompactLayout(920);
  const [detailOpen, setDetailOpen] = useState(false);
  const requestedTarget = useRef(initialTarget);
  const [targetMissing, setTargetMissing] = useState(false);
  const pendingFocus = useRef<string | null>(null);
  const lastFrame = useRef<ProcessSnapshot | null>(null);
  const [frame, setFrame] = useState<ListFrame | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<ListError | null>(null);
  const [paused, setPaused] = useState(false);
  const [refetch, setRefetch] = useState(0);
  const [interval, setIntervalValue] = useState(DEFAULT_INTERVAL);
  const [tree, setTree] = useState(false);
  const [subtree, setSubtree] = useState<ProcessTarget | null>(null);
  const viewPages = useRef({ tree: 1, list: 1 });
  const [showKernel, setShowKernel] = useState(false);
  const [collapsed, setCollapsed] = useState(new Set<string>());
  const [sort, setSort] = useState<ProcessSort>({ key: "cpu_pct", ascending: false });
  const [optionalColumns, setOptionalColumns] = useState(new Set<ColumnId>(DEFAULT_OPTIONAL));
  const [searchValue, setSearchValue] = useState("");
  const [userFilter, setUserFilter] = useState("");
  const [stateFilter, setStateFilter] = useState("");
  const [page, setPage] = useState(1);
  const [selection, setSelection] = useState<Selection | null>(null);

  const io = optionalColumns.has("read_bps") || optionalColumns.has("write_bps");
  const available = online && connected && !pageHidden;
  useEffect(() => {
    if (!available) {
      setFrame(null);
      setSelection(null);
      setDetailOpen(false);
      setSubtree(null);
      setError(null);
      lastFrame.current = null;
    }
    if (!available || paused) {
      setLoading(false);
      return;
    }

    const request = new AbortController();
    let timer: number | undefined;
    let failed = 0;
    let first = true;

    async function refresh() {
      if (request.signal.aborted || document.hidden) return;
      const beganAt = performance.now();
      const requested = Number(interval);
      let delay = Number.isFinite(requested) ? requested : Number(DEFAULT_INTERVAL);
      let retry = interval !== "manual";
      setLoading(true);
      try {
        const snapshot = await processQuery<ProcessSnapshot>(nodeId, { scope: "list", io }, csrfToken, request.signal);
        if (request.signal.aborted || document.hidden) return;
        if (!Array.isArray(snapshot.rows) || typeof snapshot.session !== "string" ||
          !Number.isFinite(snapshot.sampled_at_ms)) throw new ApiError(500, "invalid_snapshot");
        const previous = lastFrame.current;
        const elapsed = previous?.session === snapshot.session ? snapshot.sampled_at_ms - previous.sampled_at_ms : null;
        if (previous && previous.session !== snapshot.session) setCollapsed(new Set());
        const minimum = Number.isFinite(snapshot.min_interval_ms) ? snapshot.min_interval_ms : 1000;
        delay = Math.max(1000, delay, minimum);
        setFrame({
          snapshot,
          nextIntervalMs: delay,
          elapsedMs: elapsed != null && elapsed > 0 ? elapsed : null,
          breakBefore: first || failed > 0 || (elapsed ?? 0) > delay * 2,
        });
        lastFrame.current = snapshot;
        first = false;
        failed = 0;
        setError(null);
      } catch (cause) {
        if (request.signal.aborted || document.hidden) return;
        const failure = listError(cause);
        setFrame(null);
        setError(failure);
        if (!failure.retry || (cause instanceof ApiError && ["offline", "unavailable"].includes(cause.message))) {
          setSelection(null);
          lastFrame.current = null;
        }
        failed += 1;
        delay = Math.max(delay, Math.min(10_000, 1000 * 2 ** Math.min(4, failed)));
        retry = retry && failure.retry;
      } finally {
        if (!request.signal.aborted && !document.hidden) {
          setLoading(false);
          if (retry) {
            timer = window.setTimeout(refresh, Math.max(250, delay - (performance.now() - beganAt)));
          }
        }
      }
    }

    void refresh();
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [available, csrfToken, interval, io, nodeId, paused, refetch]);

  const snapshot = available ? frame?.snapshot : null;
  const rows = useMemo(() => {
    const returned = snapshot?.rows ?? [];
    return showKernel ? returned : returned.filter((row) => !row.kernel_thread);
  }, [snapshot?.rows, showKernel]);
  useEffect(() => {
    if (frame && !paused) setSelection((previous) => updateSelection(previous, frame));
  }, [frame, paused]);

  // Consume the link once. Never let a reused PID or a later connection take its place.
  useEffect(() => {
    const target = requestedTarget.current;
    if (!snapshot || !target) return;
    requestedTarget.current = undefined;
    const row = snapshot.session === target.session && snapshot.rows.find((r) =>
      r.pid === target.pid && r.start_ticks === target.start_ticks);
    if (!row) {
      setTargetMissing(true);
      return;
    }
    const at = snapshot.sampled_at_ms;
    setShowKernel(!!row.kernel_thread);
    setSelection({ target, row, seenAt: at, samples: [processSample(row, at)], following: true });
    setDetailOpen(true);
  }, [snapshot]);

  const search = searchValue.trim().toLowerCase();
  const filtering = Boolean(search || userFilter || stateFilter);
  const memTotal = snapshot?.mem_total_bytes ?? null;
  const summary = useMemo(() => {
    const users = new Set<string>();
    const states: Record<string, number> = {};
    let threads = 0;
    let threadCountsKnown = true;
    for (const row of rows) {
      users.add(userLabel(row));
      states[row.state] = (states[row.state] ?? 0) + 1;
      if (row.threads == null) threadCountsKnown = false;
      else threads += row.threads;
    }
    if (userFilter) users.add(userFilter);
    return {
      users: Array.from(users).sort((a, b) => a.localeCompare(b)),
      states, threads: threadCountsKnown ? threads : null,
    };
  }, [rows, userFilter]);
  const matched = useMemo(
    () => new Set(rows.filter((row) => matchesProcess(row, search, userFilter, stateFilter)).map((row) => row.pid)),
    [rows, search, userFilter, stateFilter],
  );
  const sorted = useMemo(() => [...rows].sort(compareRows(sort, memTotal)), [rows, sort, memTotal]);
  const rootKey = tree && subtree && subtree.session === snapshot?.session ? processKey(subtree) : undefined;
  const items = useMemo(
    () => buildProcessItems(sorted, matched, tree, collapsed, filtering, rootKey),
    [sorted, matched, tree, collapsed, filtering, rootKey],
  );

  const selected = selection?.target.session === snapshot?.session ? selection : null;
  const parent = selected && rows.find((candidate) => candidate.pid === selected.row.ppid && mayBeParent(candidate, selected.row));
  const selectedCurrent = selected && snapshot?.rows.some(row =>
    row.pid === selected.target.pid && row.start_ticks === selected.target.start_ticks);
  const selectedKey = selected ? processKey(selected.target) : undefined;
  const selectedIndex = items.findIndex((item) => item.key === selectedKey);
  const effectivePage = selected?.following && selectedIndex >= 0
    ? Math.floor(selectedIndex / PAGE_SIZE) + 1
    : Math.min(page, Math.max(1, Math.ceil(items.length / PAGE_SIZE)));
  const tableColumns = useMemo(() => [...PRIMARY_COLUMNS, ...OPTIONAL.filter((key) => optionalColumns.has(key))], [optionalColumns]);

  useEffect(() => {
    const key = pendingFocus.current;
    if (key == null) return;
    pendingFocus.current = null;
    sectionRef.current?.querySelector<HTMLButtonElement>(`button[data-process-key="${CSS.escape(key)}"]`)?.focus();
  }, [effectivePage, selectedKey]);

  function select(item: ProcessListItem, revealDetail = false) {
    if (!snapshot) return;
    setTargetMissing(false);
    if (revealDetail) setDetailOpen(true);
    if (item.key === selectedKey) return;
    const at = snapshot.sampled_at_ms;
    setSelection({
      target: { session: snapshot.session, pid: item.row.pid, start_ticks: item.row.start_ticks },
      row: item.row,
      seenAt: at,
      samples: [processSample(item.row, at)],
      following: false,
    });
  }

  function closeDetail() {
    setDetailOpen(false);
    if (!compact) {
      setSelection(null);
      return;
    }
    window.requestAnimationFrame(() => {
      const row = selectedKey && sectionRef.current?.querySelector<HTMLButtonElement>(
        `[data-process-key="${CSS.escape(selectedKey)}"]`,
      );
      if (row) row.focus({ preventScroll: true });
      else searchRef.current?.querySelector("input")?.focus({ preventScroll: true });
    });
  }

  function switchView(asTree: boolean) {
    if (asTree === tree) return;
    viewPages.current[tree ? "tree" : "list"] = effectivePage;
    setPage(viewPages.current[asTree ? "tree" : "list"]);
    setTree(asTree);
  }

  function changePage(next: number) {
    setPage(next);
    setSelection((previous) => previous?.following ? { ...previous, following: false } : previous);
  }

  function toggleFollow() {
    setPage(effectivePage);
    setSelection((previous) => previous ? { ...previous, following: !previous.following } : previous);
  }

  function chooseSort(key: ColumnId, ascending?: boolean) {
    setPage(1);
    setSort((previous) => ({
      key,
      ascending: ascending ?? (previous.key === key ? !previous.ascending : COLUMNS[key].asc === true),
    }));
  }

  function resetFilters() {
    setSearchValue("");
    setUserFilter("");
    setStateFilter("");
  }

  function locateSelected() {
    resetFilters();
    setSubtree(null);
    setCollapsed(new Set());
    setSelection((previous) => previous ? { ...previous, following: true } : previous);
  }

  function toggleFold(key: string) {
    setCollapsed((previous) => {
      const current = new Set(previous);
      if (current.has(key)) current.delete(key);
      else if (current.size < 2000) current.add(key);
      return current;
    });
  }

  function togglePause() {
    if (available && (snapshot || paused || loading)) setPaused((previous) => !previous);
  }

  function handleKeys(event: KeyboardEvent<HTMLElement>) {
    const target = event.target;
    if (!(target instanceof HTMLElement) || event.nativeEvent.isComposing || event.ctrlKey || event.altKey || event.metaKey ||
      target.closest("input,select,textarea,[contenteditable],dialog,summary")) return;
    const key = event.key.toLowerCase();
    if (key === "/") {
      event.preventDefault();
      searchRef.current?.querySelector("input")?.focus();
    } else if (key === "p" || key === "m") {
      event.preventDefault();
      chooseSort(key === "p" ? "cpu_pct" : "rss_bytes", false);
    } else if (key === " " && !target.closest("button")) {
      event.preventDefault();
      togglePause();
    } else if (key === "f" && selected && !event.repeat) {
      event.preventDefault();
      toggleFollow();
    } else if (key === "escape" && selected) {
      setDetailOpen(false);
      setSelection(null);
    } else if ((key === "arrowup" || key === "arrowdown") && (target === sectionRef.current || target.dataset.processKey)) {
      const offset = key === "arrowup" ? -1 : 1;
      const start = selectedIndex >= 0 ? selectedIndex : (effectivePage - 1) * PAGE_SIZE - offset;
      const index = Math.min(items.length - 1, Math.max(0, start + offset));
      const next = items[index];
      if (!next || next.key === selectedKey) return;
      event.preventDefault();
      pendingFocus.current = next.key;
      setPage(Math.floor(index / PAGE_SIZE) + 1);
      select(next);
    } else if (tree && !filtering && (key === "arrowleft" || key === "arrowright") && target.dataset.processKey) {
      const item = items.find((candidate) => candidate.key === target.dataset.processKey);
      if (item?.hasChildren && collapsed.has(item.key) === (key === "arrowright")) {
        event.preventDefault();
        toggleFold(item.key);
      }
    }
  }

  if (!online) return <Alert tone="info" title="节点离线，暂时无法查看进程。" />;
  if (!connected) return <Alert tone="info" title="监控连接暂不可用。正在等待重新连接。" />;
  if (pageHidden) return null;

  const details = selected && snapshot && (!compact || detailOpen) ? (
    <ProcessDetails
      compact={compact}
      selection={selected} shown={selectedIndex >= 0} snapshot={snapshot} theme={theme}
      changeFollow={toggleFollow} locate={locateSelected} close={closeDetail}
      onDiagnostics={onDiagnostics} onService={onService} paused={paused} nodeId={nodeId} csrfToken={csrfToken}
      available={available} intervalMs={interval === "manual" ? 0 : Number(interval)}
      manualRefresh={refetch}
      showFamily={() => {
        switchView(true);
        setSubtree(selected.target);
        resetFilters();
        setCollapsed(new Set());
        setPage(1);
      }}
      selectParent={parent ? () => {
        setSubtree(null);
        resetFilters();
        setCollapsed(new Set());
        setSelection({ target: { session: snapshot.session, pid: parent.pid, start_ticks: parent.start_ticks },
          row: parent, seenAt: snapshot.sampled_at_ms, samples: [processSample(parent, snapshot.sampled_at_ms)], following: true });
      } : undefined}
      actions={(
        <ProcessActions
          nodeId={nodeId}
          present={!!selectedCurrent}
          row={selected.row}
          session={selected.target.session}
          active={available && !paused && !error}
          csrfToken={csrfToken}
        />
      )}
    />
  ) : null;

  return (
    <section className="process-management" aria-label="节点进程管理" tabIndex={0} onKeyDown={handleKeys} ref={sectionRef}>
      <div className="process-controls">
        <div ref={searchRef} className="process-search">
          <Input aria-label="搜索进程" placeholder="名称、用户、PID 或服务" value={searchValue}
            onChange={(event) => { setSearchValue(event.target.value); setPage(1); }} />
        </div>
        <div className="topbar-group" role="group" aria-label="进程视图">
          <Button size="small" tone={!tree ? "accent" : undefined}
            aria-pressed={!tree} onClick={() => switchView(false)}>列表</Button>
          <Button size="small" tone={tree ? "accent" : undefined}
            aria-pressed={tree} onClick={() => switchView(true)}>进程树</Button>
          {rootKey && <Button size="small" onClick={() => { setSubtree(null); setPage(1); }}>显示完整树</Button>}
        </div>
        <div className="topbar-group" role="group" aria-label="刷新进程列表">
          <Button size="small" disabled={paused || loading} onClick={() => setRefetch((previous) => previous + 1)}>刷新进程</Button>
          <Button size="small" disabled={!snapshot && !paused && !loading} aria-pressed={paused} onClick={togglePause}>
            {paused ? "恢复刷新" : "暂停刷新"}
          </Button>
        </div>
      </div>
      <div className="process-subcontrols">
        <details className="process-options">
          <summary className="detail-select">
            更多筛选{userFilter || stateFilter ? " · 已筛选" : ""}
          </summary>
          <div className="topbar-group process-options-body">
            <select className="detail-select" aria-label="筛选进程用户" value={userFilter}
              onChange={(event) => { setUserFilter(event.target.value); setPage(1); }}>
              <option value="">全部用户</option>
              {summary.users.map((user) => <option key={user} value={user}>{user === "—" ? "未知用户" : user}</option>)}
            </select>
            <select className="detail-select" aria-label="筛选进程状态" value={stateFilter}
              onChange={(event) => { setStateFilter(event.target.value); setPage(1); }}>
              <option value="">全部状态</option>
              {Object.entries(PROCESS_STATES).map(([state, label]) => <option key={state} value={state}>{`${state} · ${label}`}</option>)}
            </select>
            <details className="process-column-picker">
              <summary className="detail-select">列设置</summary>
              <div className="process-column-menu" aria-label="可选进程列">
                <label className="process-kernel-option">
                  <input type="checkbox" checked={showKernel} onChange={(event) => {
                    setShowKernel(event.target.checked);
                    setPage(1);
                  }} />
                  显示内核线程
                </label>
                {OPTIONAL.map((key) => (
                  <label key={key}>
                    <input type="checkbox" checked={optionalColumns.has(key)} onChange={(event) => {
                      const checked = event.target.checked;
                      setOptionalColumns((previous) => {
                        const current = new Set(previous);
                        if (checked) current.add(key);
                        else current.delete(key);
                        return current;
                      });
                      if (!checked && sort.key === key) chooseSort("cpu_pct", false);
                    }} />
                    {COLUMNS[key].label}
                  </label>
                ))}
              </div>
            </details>
            <select className="detail-select" aria-label="进程刷新周期" value={interval} disabled={paused}
              onChange={(event) => setIntervalValue(event.target.value)}>
              {INTERVALS.map(({ value, label }) => <option value={value} key={value}>{label}</option>)}
            </select>
          </div>
          {snapshot && (
            <p className="muted tabular">
              Swap 已用 {bytes(snapshot.swap_used_bytes)} · 1 分钟负载 {loadLabel} · 运行 / 等待 / 僵尸 {summary.states.R ?? 0} / {summary.states.D ?? 0} / {summary.states.Z ?? 0}
            </p>
          )}
        </details>
        {compact && (
          <div className="form-row">
            <select className="detail-select" aria-label="进程排序字段" value={sort.key}
              onChange={(event) => chooseSort(event.target.value as ColumnId)}>
              {tableColumns.map((key) => <option value={key} key={key}>{COLUMNS[key].label}</option>)}
            </select>
            <Button size="small" aria-label="反转进程排序" onClick={() => chooseSort(sort.key)}>
              {sort.ascending ? "升序 ↑" : "降序 ↓"}
            </Button>
          </div>
        )}
      </div>
      {snapshot && (
        <div className="process-meta process-overview tabular">
          <span><span className="muted">整机 CPU</span> <strong>{cpuLabel}</strong></span>
          <span><span className="muted">整机内存</span> <strong>{memoryLabel}</strong></span>
          <span><span className="muted">进程 / 线程</span> <strong>{rows.length} / {summary.threads ?? "—"}</strong></span>
        </div>
      )}
      {targetMissing && <Alert tone="warning" title="未找到端口对应的原进程实例。请返回监听端口页重新核对。" />}
      {error && <Alert tone="warning" title={error.label} />}
      {snapshot?.incomplete && <Alert tone="warning" title="扫描覆盖不完整。进程数量和排序只覆盖本次可见范围。" />}
      {snapshot?.truncated && <Alert tone="warning" title="返回的进程列表已截断。搜索和排序只覆盖已返回项。" />}
      {io && snapshot?.io_available === false && <Alert tone="info" title="Agent 本机未授权全表 I/O 采集。" />}
      {snapshot && (
        <div className="process-meta muted tabular">
          <span>{paused ? "已冻结" : "实时快照"} {timestamp(snapshot.sampled_at_ms)}</span>
          {io && snapshot.io_available && <span>读写速率可用 {rows.filter((r) => r.read_bps != null && r.write_bps != null).length} / {rows.length}</span>}
          <span>{`匹配 ${rootKey ? items.filter((r) => !r.context).length : matched.size} / ${rows.length} 条${tree && filtering ? " · 含可见父级" : ""}`}</span>
          {!compact && <span>{`扫描 ${snapshot.scanned} 项 · ${snapshot.scan_ms.toFixed(1)} ms`}</span>}
          {!compact && !paused && interval !== "manual" && frame && (
            <span>{`刷新 ${(frame.nextIntervalMs / 1000).toFixed(1)} 秒${frame.elapsedMs ? ` · 实际采样间隔 ${(frame.elapsedMs / 1000).toFixed(1)} 秒` : ""}`}</span>
          )}
          {!compact && <span>CPU 按单核计 · 进程数据仅驻内存</span>}
        </div>
      )}
      <div className={selected && !compact ? "process-workspace process-workspace-selected" : "process-workspace"}>
        <div className="process-table">
          <ProcessTable
            compact={compact}
            items={items}
            tableColumns={tableColumns}
            tree={tree}
            filtering={filtering}
            collapsed={collapsed}
            sort={sort}
            memTotal={memTotal}
            selectedKey={selectedKey}
            page={effectivePage}
            setPage={changePage}
            setSort={chooseSort}
            select={(item) => select(item, true)}
            toggleFold={toggleFold}
            emptyText={loading && !snapshot ? "正在查询进程…" : paused && !snapshot ? "已暂停刷新" :
              error ? "进程快照不可用" : filtering ? "没有符合条件的进程" : "暂无可见进程"}
          />
        </div>
        {details && (compact ? (
          <Drawer open onOpenChange={(open) => { if (!open) closeDetail(); }} title="进程详情"
            placement="right" size="lg" closeButton={{ label: "关闭详情" }}>
            {details}
          </Drawer>
        ) : (
          <div className="process-details-wrap">{details}</div>
        ))}
      </div>
      <span className="muted process-keyboard-help">/ 搜索 · P 按 CPU 排序 · M 按内存排序 · F 跟随 · 空格暂停或恢复</span>
    </section>
  );
}
