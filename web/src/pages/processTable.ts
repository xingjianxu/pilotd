import type { ProcessRow } from "../api/process";

export const PROCESS_STATES: Record<string, string> = {
  R: "运行或就绪",
  S: "睡眠",
  D: "不可中断等待",
  T: "停止",
  t: "跟踪停止",
  Z: "僵尸",
  I: "空闲",
  X: "死亡",
};

export type ColumnId = "name" | "pid" | "ppid" | "cpu_pct" | "rss_bytes" | "user" | "state" |
  "threads" | "cpu_ms" | "virt_bytes" | "memory_pct" | "elapsed_ms" | "nice" | "priority" |
  "last_cpu" | "unit" | "read_bps" | "write_bps";

export type ProcessListItem = {
  row: ProcessRow;
  key: string;
  depth: number;
  hasChildren: boolean;
  orphan: boolean;
  context: boolean;
};

export type ProcessSort = { key: ColumnId; ascending: boolean };

const COLLATOR = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

export function processKey(row: Pick<ProcessRow, "pid" | "start_ticks">) {
  return `${row.pid}:${row.start_ticks}`;
}

export function userLabel(row: ProcessRow) {
  return row.user || (row.uid == null ? "—" : String(row.uid));
}

export function memoryPercent(row: ProcessRow, memTotal: number | null) {
  return row.rss_bytes != null && memTotal && memTotal > 0 ? row.rss_bytes * 100 / memTotal : null;
}

function sortValue(row: ProcessRow, key: ColumnId, memTotal: number | null): string | number | null {
  switch (key) {
    case "memory_pct": return memoryPercent(row, memTotal);
    case "user": return row.user || (row.uid == null ? null : String(row.uid));
    default: return row[key];
  }
}

export function compareRows(sort: ProcessSort, memTotal: number | null) {
  return (a: ProcessRow, b: ProcessRow) => {
    const va = sortValue(a, sort.key, memTotal);
    const vb = sortValue(b, sort.key, memTotal);
    if (va == null || vb == null) return va == null && vb == null ? a.pid - b.pid : va == null ? 1 : -1;
    const delta = typeof va === "number" && typeof vb === "number"
      ? va - vb
      : COLLATOR.compare(String(va), String(vb));
    return (sort.ascending ? delta : -delta) || a.pid - b.pid;
  };
}

export function matchesProcess(row: ProcessRow, search: string, user: string, state: string) {
  return (!user || userLabel(row) === user)
    && (!state || row.state === state)
    && (!search || [row.name, row.user, row.uid, row.pid, row.ppid, row.unit].some(
      (value) => value != null && String(value).toLowerCase().includes(search),
    ));
}

// Linux reports integer start ticks as decimal strings. Compare without losing 64-bit precision.
export function mayBeParent(parent: ProcessRow, child: ProcessRow) {
  return parent.pid !== child.pid && (
    parent.start_ticks.length < child.start_ticks.length ||
    (parent.start_ticks.length === child.start_ticks.length && parent.start_ticks <= child.start_ticks)
  );
}

export function buildProcessItems(
  sorted: ProcessRow[],
  matched: ReadonlySet<number>,
  tree: boolean,
  collapsed: ReadonlySet<string>,
  filtering: boolean,
  rootKey?: string,
): ProcessListItem[] {
  const item = (
    row: ProcessRow, depth = 0, hasChildren = false, orphan = false,
  ): ProcessListItem => ({
    row, key: processKey(row), depth, hasChildren, orphan, context: !matched.has(row.pid),
  });

  if (!tree) return sorted.filter((row) => matched.has(row.pid)).map((row) => item(row));

  const byPid = new Map(sorted.map((row) => [row.pid, row]));
  const parents = new Map<number, number>();
  for (const row of sorted) {
    const parent = byPid.get(row.ppid);
    if (parent && mayBeParent(parent, row)) parents.set(row.pid, parent.pid);
  }

  // Reparenting and partially read snapshots can yield cyclic relationships.
  const checked = new Set<number>();
  for (const row of sorted) {
    const chain = new Set<number>();
    let pid: number | undefined = row.pid;
    while (pid !== undefined && !checked.has(pid)) {
      if (chain.has(pid)) {
        parents.delete(pid);
        break;
      }
      chain.add(pid);
      pid = parents.get(pid);
    }
    for (const child of chain) checked.add(child);
  }

  const included = new Set<number>();
  for (const match of matched) {
    let pid: number | undefined = match;
    while (pid !== undefined && !included.has(pid)) {
      included.add(pid);
      pid = parents.get(pid);
    }
  }

  const roots: ProcessRow[] = [];
  const children = new Map<number, ProcessRow[]>();
  for (const row of sorted) {
    if (!included.has(row.pid)) continue;
    const parent = parents.get(row.pid);
    if (parent === undefined) {
      roots.push(row);
    } else {
      const siblings = children.get(parent) ?? [];
      siblings.push(row);
      children.set(parent, siblings);
    }
  }

  const result: ProcessListItem[] = [];
  const root = rootKey && sorted.find((row) => processKey(row) === rootKey && included.has(row.pid));
  const pending = (rootKey ? (root ? [root] : []) : roots.reverse()).map((row) => ({ row, depth: 0 }));
  while (pending.length) {
    const current = pending.pop();
    if (!current) break;
    const { row, depth } = current;
    const descendants = children.get(row.pid) ?? [];
    const entry = item(row, depth, descendants.length > 0, row.ppid > 0 && !parents.has(row.pid));
    result.push(entry);
    if (filtering || !collapsed.has(entry.key)) {
      for (let i = descendants.length - 1; i >= 0; i--) {
        pending.push({ row: descendants[i], depth: depth + 1 });
      }
    }
  }
  return result;
}
