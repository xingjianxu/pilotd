import { useEffect, useImperativeHandle, useRef, forwardRef } from "react";
import uPlot from "uplot";

export type ChartHandle = {
  setData: (data: uPlot.AlignedData) => number;
  setSize: (w: number, h: number) => void;
};

type Props = {
  title: string;
  labels: [string, string];
  unit: string;
  height?: number;
  themeKey: string;
  syncKey: string;
  initialData: uPlot.AlignedData;
  onCursorReadout?: (ts: number | null, v1: number | null, v2: number | null) => void;
};

function readTokens(el: HTMLElement) {
  const cs = getComputedStyle(el);
  return {
    fg: cs.getPropertyValue("--mt-fg-secondary").trim() || "#666",
    fgText: cs.getPropertyValue("--mt-fg-text").trim() || "#111",
    border: cs.getPropertyValue("--mt-border").trim() || "#e5e5e5",
    c1: cs.getPropertyValue("--mt-accent-blue").trim() || "#2563eb",
    c2: cs.getPropertyValue("--mt-accent-teal").trim() || "#0d9488",
    font: cs.getPropertyValue("--mt-ui-font").trim() || "system-ui, sans-serif",
  };
}

export const UPlotBridge = forwardRef<ChartHandle, Props>(function UPlotBridge(
  { title, labels, unit, height = 190, themeKey, syncKey, initialData, onCursorReadout },
  ref,
) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const plotRef = useRef<uPlot | null>(null);
  const dataRef = useRef<uPlot.AlignedData>(initialData);

  useImperativeHandle(ref, () => ({
    setData(data: uPlot.AlignedData) {
      dataRef.current = data;
      const t0 = performance.now();
      plotRef.current?.setData(data);
      return performance.now() - t0;
    },
    setSize(w: number, h: number) {
      plotRef.current?.setSize({ width: w, height: h });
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
          size: 48,
          grid: { stroke: tok.border, width: 1 },
          ticks: { stroke: tok.border, width: 1 },
          values: (_u, vals) => vals.map((v) => `${v.toFixed(0)}${unit}`),
        },
      ],
      series: [
        {},
        { label: labels[0], stroke: tok.c1, width: 1.5 },
        { label: labels[1], stroke: tok.c2, width: 1.5 },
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
            onCursorReadout(
              u.data[0][idx] ?? null,
              (u.data[1][idx] as number | undefined) ?? null,
              (u.data[2][idx] as number | undefined) ?? null,
            );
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
  }, [title, labels[0], labels[1], unit, height, themeKey, syncKey]);

  return <div ref={hostRef} className="chart-host" />;
});
