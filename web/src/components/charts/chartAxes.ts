import type uPlot from "uplot";
import { formatChartValue } from "./chartDisplay";

const day = 86_400;
const dateFormat = new Intl.DateTimeFormat("en-GB", { month: "2-digit", day: "2-digit" });
const yearFormat = new Intl.DateTimeFormat("en-GB", { year: "2-digit", month: "2-digit", day: "2-digit" });
const clock = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const clockWithSeconds = new Intl.DateTimeFormat("en-GB", {
  hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
});

function dateLabel(date: Date, includeYear: boolean): string {
  const [d, m, y] = (includeYear ? yearFormat : dateFormat).format(date).split("/");
  return includeYear ? `${y}/${m}/${d}` : `${m}/${d}`;
}

export function chartAxes(el: HTMLElement, unit: string): uPlot.Axis[] {
  const styles = getComputedStyle(el);
  const stroke = styles.getPropertyValue("--mt-fg-secondary").trim() || "#666";
  const gridColor = styles.getPropertyValue("--mt-border").trim() || "#8884";
  const fontFamily = styles.getPropertyValue("--mt-ui-font").trim() || "system-ui, sans-serif";
  const font = `11px ${fontFamily}`;
  const base = { stroke, font, grid: { stroke: gridColor }, ticks: { stroke: gridColor } };

  return [
    {
      ...base,
      ticks: { ...base.ticks, size: 5 },
      lineGap: 1.25,
      size: (_plot, values) => values?.some((label) => typeof label === "string" && label.includes("\n")) ? 40 : 27,
      space: 64,
      values: (plot, ticks, _axis, _space, step) => {
        const from = new Date((plot.scales.x.min ?? 0) * 1000);
        const to = new Date((plot.scales.x.max ?? 0) * 1000);
        const includeYear = from.getFullYear() !== to.getFullYear();
        const showDate = includeYear || from.getMonth() !== to.getMonth() || from.getDate() !== to.getDate();
        return ticks.map((tick) => {
          if (tick == null) return "";
          const date = new Date(tick * 1000);
          if (step >= day) return dateLabel(date, includeYear);
          const time = (step < 60 ? clockWithSeconds : clock).format(date);
          return showDate ? dateLabel(date, includeYear) + "\n" + time : time;
        });
      },
    },
    {
      ...base,
      size: (plot, values) => {
        const minimum = unit === "B" || unit === "B/s" ? 72 : 40;
        if (!values?.length) return minimum;
        // Measure the actual rendered glyphs, including units and grouping.
        const previousFont = plot.ctx.font;
        plot.ctx.font = font;
        const width = Math.max(...values.map((label) => plot.ctx.measureText(String(label ?? "")).width));
        plot.ctx.font = previousFont;
        return Math.max(minimum, Math.ceil((width + 15) / 8) * 8);
      },
      values: (_plot, ticks) => ticks.map((tick) => tick == null ? "" : formatChartValue(tick, unit)),
    },
  ];
}

export const chartPadding: uPlot.Padding = [8, 26, 3, 4];
