import { formatBytes } from "../../bytes";

export const chartColors = ["var(--mt-accent-blue)", "var(--mt-accent-teal)", "var(--mt-accent-orange)"];
const timeFormat = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric", month: "2-digit", day: "2-digit",
  hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
});
const numberFormat = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 3 });

export function formatChartTime(seconds: number): string {
  return timeFormat.format(seconds * 1000);
}

export function formatChartValue(value: number | null | undefined, unit: string): string {
  if (value == null || !Number.isFinite(value)) return "—";
  if (unit === "B" || unit === "B/s") return formatBytes(value, unit === "B/s");
  const text = numberFormat.format(value);
  if (unit === "%" || unit.startsWith("/") || !unit) return text + unit;
  return text + " " + unit.trim();
}
