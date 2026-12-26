import {
  ChartNoAxesCombined, ChartPie, Database, EthernetPort, Gauge,
  Globe, HardDrive, KeyRound, ListTree, MemoryStick,
  MonitorCog, Network, ScrollText, ServerCog,
  SlidersHorizontal, SquareTerminal, Terminal, Thermometer, Users, Waypoints,
} from "lucide-react";
import { monitors } from "./pages/monitors";

export const managementPages = [
  { id: "config", title: "节点配置", icon: SlidersHorizontal },
  { id: "tokens", title: "节点 Token", icon: KeyRound },
] as const;

const monitorIcons = { "disk-io": Database, psi: Gauge, hardware: Thermometer };
export const groups = [
  { title: "节点监控", items: [
    { id: "metrics", title: "节点概览", icon: ChartNoAxesCombined },
    { id: "memory", title: "内存", icon: MemoryStick },
    ...monitors.map(({ id, title }) => ({ id, title, icon: monitorIcons[id] })),
    { id: "disks", title: "磁盘", icon: HardDrive },
  ] },
  { title: "网络", items: [
    { id: "flows", title: "实时连接明细", icon: Waypoints },
    { id: "clients", title: "终端排行", icon: ChartPie },
    { id: "domains", title: "域名分析", icon: Globe },
    { id: "topology", title: "网络与拓扑", icon: Network },
    { id: "dhcp", title: "DHCP", icon: EthernetPort },
  ] },
  { title: "系统运维", items: [
    { id: "processes", title: "进程管理", icon: ListTree },
    { id: "systemd", title: "系统服务", icon: ServerCog },
    { id: "systemLogs", title: "系统日志", icon: ScrollText },
    { id: "users", title: "用户与登录", icon: Users },
    { id: "agent", title: "Agent 诊断", icon: MonitorCog },
    { id: "terminal", title: "远程终端", icon: SquareTerminal },
    { id: "shell", title: "Shell", icon: Terminal },
  ] },
] as const;

export type GlobalPage = "overview" | typeof managementPages[number]["id"];
export type ActiveTab = GlobalPage | "detail";
export type DetailSubTab = typeof groups[number]["items"][number]["id"];

export function detailLocation(section: DetailSubTab) {
  for (const group of groups) {
    const item = group.items.find(({ id }) => id === section);
    if (item) return { group: group.title, title: item.title };
  }
  throw new Error("Unknown node section");
}

export type Route =
  | { page: GlobalPage }
  | { page: "detail"; nodeId: string; section: DetailSubTab };

export function routePath(route: Route): string {
  if (route.page === "detail") {
    // Browsers collapse dot segments, even percent-encoded ones. A literal @ in an ID encodes as %40.
    const id = route.nodeId;
    const segment = id === "." || id === ".." ? `@${id}` : encodeURIComponent(id);
    return `/nodes/${segment}/${route.section}`;
  }
  return route.page === "overview" ? "/" : `/${route.page}`;
}

export function readRoute(): Route {
  const path = window.location.pathname.replace(/\/$/, "");
  const global = managementPages.find(({ id }) => path === `/${id}`);
  if (global) return { page: global.id };

  const match = /^\/nodes\/([^/]+)\/([^/]+)$/.exec(path);
  if (match) {
    for (const group of groups) {
      const item = group.items.find(({ id }) => id === match[2]);
      if (!item) continue;
      try {
        const segment = match[1];
        const nodeId = segment === "@." || segment === "@.." ? segment.slice(1) : decodeURIComponent(segment);
        return { page: "detail", nodeId, section: item.id };
      } catch {
        // An incomplete percent escape in a pasted URL is not a node ID.
        break;
      }
    }
  }
  return { page: "overview" };
}
