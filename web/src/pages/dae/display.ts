import { formatBytes } from "../../bytes";
import { formatChartTime, formatChartValue } from "../../components/charts/chartDisplay";

export function timeLabel(time: string | number | undefined): string {
  const timestamp = typeof time === "number" ? time : Date.parse(time ?? "");
  return Number.isFinite(timestamp) && Math.abs(timestamp) <= 8.64e15
    ? formatChartTime(timestamp / 1000) : "—";
}

export function bytes(value: number | null | undefined, rate = false): string {
  return value == null ? "—" : formatBytes(value, rate);
}

export function latency(value: number | null | undefined): string {
  return formatChartValue(value, "ms");
}

const stateLabels: Record<string, string> = {
  active: "运行中",
  running: "运行中",
  inactive: "未运行",
  suspended: "已暂停",
  reloading: "重载中",
  disabled: "已关闭",
  enabled: "已启用",
  degraded: "降级",
  attached: "已挂载",
  detached: "未挂载",
  healthy: "可用",
  available: "可用",
  unhealthy: "不可用",
  unavailable: "不可用",
  timeout: "超时",
  failed: "失败",
  error: "失败",
  cold: "未探测",
  unknown: "未知",
  partial: "部分可见",
  full: "完整",
};

export function stateLabel(state: string | undefined | null): string {
  return state ? (Object.hasOwn(stateLabels, state) ? stateLabels[state] : state) : "未知";
}

export function checkLabel(transport: string, purpose: string): string {
  return `${transport.toUpperCase()} ${purpose === "dns" ? "DNS" : "数据"}`;
}

export function normalizeDomain(domain: string): string {
  return domain.trim().toLowerCase().replace(/\.$/, "");
}

export function normalizeIp(ip: string): string {
  if (!ip.includes(":") || !/^[\da-f:.]+$/i.test(ip)) return ip;
  try {
    const address = new URL(`http://[${ip}]`).hostname.slice(1, -1);
    const mapped = /^::ffff:([\da-f]+):([\da-f]+)$/.exec(address);
    if (!mapped) return address;
    const [high, low] = mapped.slice(1).map((value) => parseInt(value, 16));
    return [high >> 8, high & 255, low >> 8, low & 255].join(".");
  } catch {
    return ip;
  }
}
