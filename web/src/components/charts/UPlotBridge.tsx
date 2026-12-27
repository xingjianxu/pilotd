import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import { formatBytes } from "../../bytes";
import uPlot from "uplot";

export type ChartHandle = {
  setData: (data: uPlot.AlignedData) => void;
};

type Props = {
  title: string;
  labels: [string, string, string?];
  unit: string;
  height?: number;
  themeKey: string;
  syncKey: string;
  initialData: uPlot.AlignedData;
  onCursorReadout?: (ts: number | null, v1: number | null, v2: number | null, v3?: number | null) => void;
  onZoomRange?: (startMs: number, endMs: number) => void;
};

function readTokens(el: HTMLElement) {
  const cs = getComputedStyle(el);
  return {
    fg: cs.getPropertyValue("--mt-fg-secondary").trim() || "#666",
    border: cs.getPropertyValue("--mt-border").trim() || "#e5e5e5",
    c1: cs.getPropertyValue("--mt-accent-blue").trim() || "#2563eb",
    c2: cs.getPropertyValue("--mt-accent-teal").trim() || "#0d9488",
    c3: cs.getPropertyValue("--mt-accent-orange").trim() || "#b45309",
    font: cs.getPropertyValue("--mt-ui-font").trim() || "system-ui, sans-serif",
  };
}

export const UPlotBridge = forwardRef<ChartHandle, Props>(function UPlotBridge(
  { title, labels, unit, height = 180, themeKey, syncKey, initialData, onCursorReadout, onZoomRange },
  ref,
) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const plotRef = useRef<uPlot | null>(null);
  const dataRef = useRef<uPlot.AlignedData>(initialData);
  const zoomCbRef = useRef(onZoomRange);
  zoomCbRef.current = onZoomRange;

  useImperativeHandle(ref, () => ({
    setData(data: uPlot.AlignedData) {
      dataRef.current = data;
      plotRef.current?.setData(data);
    },
  }));

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const tok = readTokens(host);
    const width = Math.max(host.clientWidth, 260);
    const sync = uPlot.sync(syncKey);

    const opts: uPlot.Options = {
      title,
      width,
      height,
      legend: { show: false },
      cursor: {
        sync: { key: sync.key, setSeries: false },
        drag: { x: Boolean(onZoomRange), y: false },
      },
      axes: [
        {
          stroke: tok.fg,
          font: `11px ${tok.font}`,
          grid: { stroke: tok.border, width: 1 },
          ticks: { stroke: tok.border, width: 1 },
        },
        {
          stroke: tok.fg,
          font: `11px ${tok.font}`,
          size: unit === "B" || unit === "B/s" ? 92 : 56,
          grid: { stroke: tok.border, width: 1 },
          ticks: { stroke: tok.border, width: 1 },
          values: (_u, vals) =>
            vals.map((v) => (v == null ? "" : unit === "B" || unit === "B/s" ? formatBytes(v, unit === "B/s") : `${v.toFixed(v >= 10 ? 0 : 1)}${unit}`)),
        },
      ],
      series: [
        {},
        { label: labels[0], stroke: tok.c1, width: 1.6, spanGaps: false },
        { label: labels[1], stroke: tok.c2, width: 1.6, spanGaps: false },
        ...(labels[2] ? [{ label: labels[2], stroke: tok.c3, width: 1.6, spanGaps: false }] : []),
      ],
      hooks: {
        setCursor: [
          (u) => {
            if (!onCursorReadout) return;
            const idx = u.cursor.idx;
            if (idx == null) {
              onCursorReadout(null, null, null);
              return;
            }
            const t = u.data[0][idx];
            const v1 = u.data[1][idx];
            const v2 = u.data[2][idx];
            const v3 = u.data[3]?.[idx];
            onCursorReadout(
              typeof t === "number" ? t : null,
              typeof v1 === "number" ? v1 : null,
              typeof v2 === "number" ? v2 : null,
              typeof v3 === "number" ? v3 : null,
            );
          },
        ],
        setSelect: [
          (u) => {
            const cb = zoomCbRef.current;
            if (!cb || u.select.width < 6) return;
            const s = u.posToVal(u.select.left, "x");
            const e = u.posToVal(u.select.left + u.select.width, "x");
            u.setSelect({ left: 0, width: 0, top: 0, height: 0 }, false);
            if (Number.isFinite(s) && Number.isFinite(e) && e > s) {
              cb(Math.floor(s * 1000), Math.ceil(e * 1000));
            }
          },
        ],
      },
    };

    const plot = new uPlot(opts, dataRef.current, host);
    plotRef.current = plot;

    const ro = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect && rect.width > 80) {
        plot.setSize({ width: Math.floor(rect.width), height });
      }
    });
    ro.observe(host);

    return () => {
      ro.disconnect();
      plot.destroy();
      plotRef.current = null;
    };
  }, [title, labels[0], labels[1], labels[2], unit, height, themeKey, syncKey]);

  return <div ref={hostRef} className="chart-host" />;
});
