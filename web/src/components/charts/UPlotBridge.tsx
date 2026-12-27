import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import uPlot from "uplot";
import { chartAxes, chartPadding } from "./chartAxes";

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
  seriesStyles?: readonly { dash?: number[] }[];
  onCursorReadout?: (ts: number | null, v1: number | null, v2: number | null, v3?: number | null) => void;
  onZoomRange?: (startMs: number, endMs: number) => void;
};

const defaultColors = ["#2563eb", "#0d9488", "#b45309"];

export const UPlotBridge = forwardRef<ChartHandle, Props>(function UPlotBridge(
  { title, labels, unit, height = 180, themeKey, syncKey, initialData, seriesStyles, onCursorReadout, onZoomRange },
  ref,
) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const plotRef = useRef<uPlot | null>(null);
  const dataRef = useRef<uPlot.AlignedData>(initialData);
  const cursorCbRef = useRef(onCursorReadout);
  cursorCbRef.current = onCursorReadout;
  const zoomCbRef = useRef(onZoomRange);
  zoomCbRef.current = onZoomRange;
  const zoomable = Boolean(onZoomRange);
  const dashKey = seriesStyles?.map((style) => style.dash?.join(",") ?? "").join("|") ?? "";

  useImperativeHandle(ref, () => ({
    setData(data: uPlot.AlignedData) {
      dataRef.current = data;
      plotRef.current?.setData(data);
    },
  }));

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const styles = getComputedStyle(host);
    const width = Math.max(host.clientWidth, 144);
    const colors = ["blue", "teal", "orange"].map((color, i) =>
      styles.getPropertyValue(`--mt-accent-${color}`).trim() || defaultColors[i]);
    const dashes = dashKey.split("|").map((style) => style ? style.split(",").map(Number) : undefined);
    const sync = uPlot.sync(syncKey);

    const opts: uPlot.Options = {
      title,
      width,
      height,
      legend: { show: false },
      cursor: {
        sync: { key: sync.key, setSeries: false },
        drag: { x: zoomable, y: false, setScale: false },
      },
      padding: chartPadding,
      axes: chartAxes(host, unit),
      scales: { x: {
        range: (plot, min, max) => {
          const times = plot.data?.[0];
          if (times && times.length > 1 && times[0] < times[times.length - 1]) return [min, max];
          // uPlot passes an expanded time range to this callback even for
          // a single point. Anchor to the actual sample instead.
          const time = times?.[0] ?? Date.now() / 1000;
          return [time - 10, time + 1];
        },
      } },
      series: [
        {},
        ...(labels[2] ? labels : labels.slice(0, 2)).map((label, i) => ({
          label,
          stroke: colors[i],
          dash: dashes[i],
          width: 1.6,
          spanGaps: false,
        })),
      ],
      hooks: {
        setCursor: [
          (u) => {
            const readout = cursorCbRef.current;
            if (!readout) return;
            const { idx, left } = u.cursor;
            if (idx == null || left == null || left < 0) {
              readout(null, null, null);
              return;
            }
            const t = u.data[0][idx];
            const v1 = u.data[1]?.[idx];
            const v2 = u.data[2]?.[idx];
            const v3 = u.data[3]?.[idx];
            readout(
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
  }, [title, labels[0], labels[1], labels[2], unit, height, themeKey, syncKey, zoomable, dashKey]);

  return <div ref={hostRef} className="chart-host" />;
});
