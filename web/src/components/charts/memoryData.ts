import type { HistoryQueryResponseDto, MemorySeriesDto } from "../../generated";

const breakdown = "sys.mem.breakdown_bytes";
export const total = "sys.mem.total_bytes";
export const used = "sys.mem.used_bytes";
export const available = "sys.mem.available_bytes";
export const swap = "sys.swap.used_bytes";
export const swapTotal = "sys.swap.total_bytes";

export const layers = [
  ["apps", "应用及其他", "#4caa72"],
  ["page_tables", "页表", "#467bc4"],
  ["per_cpu", "每 CPU 分配", "#976ac3"],
  ["swap_cache", "交换缓存", "#34b8b8"],
  ["slab", "Slab", "#eac04e"],
  ["shmem", "共享内存", "#df89b5"],
  ["cached", "文件缓存", "#e89341"],
  ["buffers", "缓冲区", "#81bee3"],
  ["free", "空闲", "#bac5cf"],
  [swap, "Swap 已用", "#dc4545"],
];
const physical = layers.slice(0, -1);
export const lines = [
  [total, "物理内存", "currentColor"],
  ["sys.mem.committed_bytes", "已提交", "#b348a0"],
  ["sys.mem.mapped_bytes", "文件映射", "#164a87"],
  ["sys.mem.active_bytes", "活跃", "#874222"],
  ["sys.mem.inactive_bytes", "非活跃", "#413488"],
  [available, "可用", "#02756b"],
];
export const memoryIds = [breakdown, swap, swapTotal, used, ...lines.map(([id]) => id)];

type Sample = { value: number; min: number; max: number; weight: number };
type Row = { time: number; samples: Map<string, Sample> };
export type MemoryData = {
  rows: Row[];
  start: number;
  end: number;
  notice: string;
};

function row(time: number): Row {
  return { time, samples: new Map() };
}

export function historyMemory(data: HistoryQueryResponseDto): MemoryData {
  const byTime = new Map<number, Row>();
  let partial = false;
  for (const series of data.series) {
    const id = series.metric_id === breakdown
      ? JSON.parse(series.labels_json).layer
      : series.metric_id;
    if (series.metric_id === breakdown) {
      if (!physical.some(([name]) => name === id)) continue;
    } else if (series.labels_json !== "{}") continue;
    for (const p of series.points) {
      const t = p.bucket_start_ms;
      const r = byTime.get(t) ?? row(t);
      byTime.set(t, r);
      if (p.weighted_mean === null || !p.covered_duration_ms) continue;
      if (p.coverage_ratio < 1 || p.quality_flags) partial = true;
      r.samples.set(id, {
        value: p.weighted_mean,
        min: p.min_val ?? p.weighted_mean,
        max: p.max_val ?? p.weighted_mean,
        weight: p.covered_duration_ms,
      });
    }
  }
  const rows: Row[] = [];
  const step = data.granularity_ms;
  for (const r of [...byTime.values()].sort((a, b) => a.time - b.time)) {
    const previous = rows.at(-1);
    if (previous && r.time - previous.time > step) {
      rows.push(row(previous.time + step));
      partial = true;
    }
    rows.push(r);
  }
  const shorterLayers = rows.some(({ samples }) => {
    const apps = samples.get("apps");
    return apps && apps.weight < (samples.get(total)?.weight ?? 0);
  });
  const granularity = step < 60_000 ? `${step / 1000} 秒` : step < 3_600_000
    ? `${step / 60_000} 分钟` : `${step / 3_600_000} 小时`;
  const notice = [
    `${granularity} / 点`,
    shorterLayers ? "分层部分覆盖" : partial || data.gaps.length ? "部分覆盖" : "",
    data.pending_recompute ? "等待重算" : "",
  ].filter(Boolean).join(" · ");
  return { rows, start: data.start_ms, end: data.end_ms, notice };
}

export function liveMemory(data: MemorySeriesDto): MemoryData {
  const rows: Row[] = [];
  data.timestamps_ms.forEach((time, i) => {
    const r = row(time);
    const interval = data.intervals_ms[i];
    const previous = rows.at(-1);
    if (previous && interval && time - previous.time > interval * 1.5) {
      rows.push(row(previous.time + interval));
    }
    for (const [id, column] of Object.entries(data.values)) {
      const value = column?.[i];
      if (value != null) r.samples.set(id, { value, min: value, max: value, weight: interval || 1 });
    }
    rows.push(r);
  });
  const end = rows.at(-1)?.time ?? Date.now();
  const start = Math.min(rows[0]?.time ?? end, end - 10_000);
  return { rows, start, end, notice: data.provisional.some(Boolean) ? "含待确认采样" : "" };
}

export function summarize(rows: Row[], id: string) {
  let min = Infinity, max = -Infinity, sum = 0, weight = 0;
  for (const r of rows) {
    const p = r.samples.get(id);
    if (!p) continue;
    min = Math.min(min, p.min);
    max = Math.max(max, p.max);
    sum += p.value * p.weight;
    weight += p.weight;
  }
  return weight ? [min, sum / weight, max] : [null, null, null];
}

// Only stack contemporaneous layers. Missing optional layers are already
// included in Apps by the Agent. A partially evicted or mixed bucket may
// no longer balance and must not be drawn as a complete stack.
export function stack(rows: Row[]) {
  const columns: (number | null)[][] = layers.map(() => []);
  const base: (number | null)[] = [];
  for (const { samples } of rows) {
    const capacity = samples.get(total);
    const apps = samples.get("apps");
    let sum = 0;
    const tops = layers.map(([id]) => {
      sum += samples.get(id)?.value ?? 0;
      return sum;
    });
    // In the upgrade bucket the total may also include pre-upgrade data.
    // Only compare means for identical coverage. Otherwise the simultaneous
    // layers must still add up to a capacity observed within that bucket.
    const ram = tops[physical.length - 1];
    const valid = capacity && apps && samples.has("free") &&
      physical.every(([id]) => {
        const p = samples.get(id);
        return !p || p.weight === apps.weight;
      }) && (apps.weight === capacity.weight
        ? Math.abs(ram - capacity.value) < 1
        : apps.weight < capacity.weight && ram >= capacity.min - 1 && ram <= capacity.max + 1);
    base.push(valid ? 0 : null);
    columns.forEach((column, i) => {
      column.push(valid && (i < physical.length || samples.get(swap)?.weight === capacity.weight) ? tops[i] : null);
    });
  }
  return { base, columns };
}
