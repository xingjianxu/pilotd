import { useEffect, useId, useMemo, useRef, useState } from "react";
import uPlot from "uplot";
import { Button } from "@bixlab/mtone";
import { formatBytes } from "../../bytes";
import { chartAxes, chartPadding } from "./chartAxes";
import { formatChartTime } from "./chartDisplay";
import { layers, lines, stack, summarize, swap, total, used, type MemoryData } from "./memoryData";

export type Range = { start: number; end: number };
type Props = {
  data: MemoryData;
  theme: "light" | "dark";
  disabled: Set<string>;
  toggle: (id: string) => void;
  onZoom?: (range: Range | null) => void;
  zoomed?: boolean;
};

const bytes = (n?: number | null) => n == null ? "—" : formatBytes(n);
const legacy = [[used, "已用", "#299250"], [swap, "Swap 已用", "#dc4545"]];
const bounds = (range: Range) => ({ min: range.start / 1000, max: range.end / 1000 });

export function MemoryChart({ data, theme, disabled, toggle, onZoom, zoomed }: Props) {
  const host = useRef<HTMLDivElement>(null);
  const chart = useRef<uPlot | null>(null);
  const statsId = useId();
  const [showStats, setShowStats] = useState(false);
  const [cursor, setCursor] = useState<number | null>(null);
  const [selection, setSelection] = useState<Range | null>(null);
  const history = Boolean(onZoom);
  const zoom = useRef(onZoom);
  zoom.current = onZoom;
  const { rows } = data;
  const { base, columns } = useMemo(() => stack(rows), [rows]);
  const hasStack = base.some((v) => v != null);
  const refs = useMemo(() => hasStack ? lines : [...lines, ...legacy], [hasStack]);
  const legend = useMemo(() => (hasStack ? [...layers, ...refs] : refs), [refs, hasStack]);
  const visibleRows = useMemo(() => selection
    ? rows.filter((r) => r.time >= selection.start && r.time <= selection.end)
    : rows, [rows, selection]);
  const stats = useMemo(() => legend.map(([id]) => summarize(visibleRows, id)), [legend, visibleRows]);

  const plotData = useMemo<uPlot.AlignedData>(() => [
    rows.map((r) => r.time / 1000), base, ...columns,
    ...refs.map(([id]) => rows.map((r) => r.samples.get(id)?.value ?? null)),
  ], [rows, base, columns, refs]);

  useEffect(() => {
    const el = host.current;
    if (!el) return;
    const styles = getComputedStyle(el);
    const transparent = { stroke: "transparent", width: 0, spanGaps: false, points: { show: false } };
    const plot = new uPlot({
      width: Math.max(el.clientWidth, 240),
      height: history ? 230 : 330,
      legend: { show: false },
      scales: { y: { range: (_u, _min, max) => [0, Math.max(1, max * 1.05)] } },
      padding: chartPadding,
      axes: chartAxes(el, "B"),
      cursor: { drag: { x: true, y: false, setScale: false }, points: { show: false } },
      series: [
        {}, transparent,
        ...layers.map(() => ({ ...transparent })),
        ...refs.map(([id, label, color]) => ({
          label, show: !disabled.has(id), stroke: id === total ? styles.color : color,
          width: id === total ? 2 : 1.5, dash: id === total ? [6, 3] : [],
          spanGaps: false,
        })),
      ],
      bands: layers.map(([id, , color], i) => ({
        series: [i + 2, i + 1], fill: disabled.has(id) ? "transparent" : color,
      })),
      hooks: {
        setCursor: [(u) => {
          const { idx, left } = u.cursor;
          if (idx == null || left == null || left < 0) setCursor(null);
          else {
            const distance = Math.abs(u.valToPos(u.data[0][idx], "x") - left);
            setCursor(distance < 24 ? idx : -1);
          }
        }],
        setSelect: [(u) => {
          const { left, width } = u.select;
          u.setSelect({ left: 0, top: 0, width: 0, height: 0 }, false);
          if (width < 6) return;
          const start = Math.floor(u.posToVal(left, "x") * 1000);
          const end = Math.ceil(u.posToVal(left + width, "x") * 1000);
          if (end <= start) return;
          setCursor(null);
          if (zoom.current) zoom.current({ start, end });
          else setSelection({ start, end });
        }],
      },
    }, undefined, el);
    chart.current = plot;
    const observer = new ResizeObserver(() => {
      if (el.clientWidth > 0) plot.setSize({ width: el.clientWidth, height: plot.height });
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
      plot.destroy();
      chart.current = null;
    };
  }, [theme, disabled, refs, history]);

  useEffect(() => {
    const plot = chart.current;
    if (!plot) return;
    plot.batch(() => {
      plot.setData(plotData);
      plot.setScale("x", bounds(selection ?? data));
    });
  }, [plotData, data, selection, theme, disabled]);

  const current = cursor == null ? visibleRows.at(-1) : rows[cursor];
  const index = current ? rows.indexOf(current) : -1;
  const combined = columns.at(-1)?.[index] ?? columns.at(-2)?.[index] ?? 0;
  return <>
    <div className="monitor-meta muted tabular memory-time">
      <span>{current?.samples.size ? formatChartTime(current.time / 1000) : "无数据"}</span>
      <span>{data.notice}</span>
      {(zoomed || selection) && <Button size="small" onClick={() => {
        setSelection(null);
        onZoom?.(null);
      }}>恢复范围</Button>}
    </div>
    <div className="chart-host" ref={host} />
    {hasStack && <div className="memory-strip" aria-label="当前时刻分层">
      {base[index] != null && combined > 0 && layers.map(([id, name, color]) => {
        const value = current?.samples.get(id)?.value;
        if (id === swap && columns.at(-1)?.[index] == null) return null;
        return value != null && <span key={id} title={name + " " + bytes(value)} style={{
          width: (100 * value / combined) + "%",
          background: disabled.has(id) ? "transparent" : color,
        }} />;
      })}
    </div>}
    {!hasStack && <p className="muted">暂无可用分层，仅展示基础指标。旧版 Agent 请升级后采集。</p>}
    <Button className="memory-stats-toggle" size="small" aria-controls={statsId}
      aria-expanded={showStats} onClick={() => setShowStats((show) => !show)}>
      {showStats ? "收起区间统计" : "展开区间统计"}
    </Button>
    <div className="memory-table" id={statsId} data-expanded={showStats}>
      <table className="tabular">
        <thead><tr><th>指标</th><th>{cursor == null ? "最新" : "游标"}</th>
          <th>最小</th><th>平均</th><th>最大</th></tr></thead>
        <tbody>{legend.map(([id, name, color], i) => (
          <tr key={id}>
            <th scope="row">
              <button type="button" aria-pressed={!disabled.has(id)} onClick={() => toggle(id)}>
                <i className={hasStack && i < layers.length ? "area" : "line"} style={{ background: color }} />
                {name}
              </button>
            </th>
            <td>{bytes(current?.samples.get(id)?.value)}</td>
            {stats[i].map((n, j) => <td key={j}>{bytes(n)}</td>)}
          </tr>
        ))}</tbody>
      </table>
    </div>
  </>;
}
