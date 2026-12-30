import {
  Cpu, ChartNoAxesCombined, ChartPie, Database, EthernetPort, Gauge,
  GitFork, Globe, HardDrive, KeyRound, ListTree, MemoryStick,
  MonitorCog, Network, Package, Plug, ScrollText, ServerCog, Shield,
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
    { id: "hardware-assets", title: "硬件资产", icon: Cpu },
    { id: "disks", title: "磁盘", icon: HardDrive },
  ] },
  { title: "网络", items: [
    { id: "ports", title: "监听端口", icon: Plug },
    { id: "flows", title: "实时连接明细", icon: Waypoints },
    { id: "firewall", title: "防火墙", icon: Shield },
    { id: "clients", title: "内网设备", icon: ChartPie },
    { id: "domains", title: "域名流量", icon: Globe },
    { id: "dae", title: "dae 透明代理", icon: GitFork },
    { title: "网络与拓扑", icon: Network, children: [
      { id: "topology", title: "拓扑概览" },
      { id: "wireguard", title: "WireGuard" },
    ] },
    { id: "dhcp", title: "DHCP", icon: EthernetPort },
  ] },
  { title: "系统运维", items: [
    { id: "processes", title: "进程管理", icon: ListTree },
    { id: "systemd", title: "系统服务", icon: ServerCog },
    { id: "packages", title: "软件包管理", icon: Package },
    { id: "systemLogs", title: "系统日志", icon: ScrollText },
    { id: "users", title: "用户与登录", icon: Users },
    { id: "agent", title: "Agent 诊断", icon: MonitorCog },
    { id: "terminal", title: "远程终端", icon: SquareTerminal },
    { id: "shell", title: "Shell", icon: Terminal },
  ] },
] as const;

export type GlobalPage = "overview" | typeof managementPages[number]["id"];
export type ActiveTab = GlobalPage | "detail";

export type LanDeviceSelection = { mac: string; scope?: string; ip?: string };
export type LanDays = 0 | 1 | 7 | 30;
export type LanDeviceRoute = { selection: LanDeviceSelection; days: LanDays };

// Only leaf items have routes. Keep their titles and ancestors together for breadcrumbs.
const detailPages = groups.flatMap(group => group.items.flatMap(item => {
  const parent = "children" in item ? item : undefined;
  const pages = "children" in item ? item.children : [item];
  return pages.map(({ id, title }) => ({ id, title, group, parent }));
}));
export type DetailSubTab = typeof detailPages[number]["id"];

export function detailLocation(section: DetailSubTab) {
  const page = detailPages.find(({ id }) => id === section);
  if (!page) throw new Error("Unknown node section");
  return page;
}

export type Route =
  | { page: GlobalPage }
  | { page: "detail"; nodeId: string; section: DetailSubTab; lanDevice?: LanDeviceRoute };

export function routePath(route: Route): string {
  if (route.page === "detail") {
    // Browsers collapse dot segments, even percent-encoded ones. A literal @ in an ID encodes as %40.
    const id = route.nodeId;
    const segment = id === "." || id === ".." ? `@${id}` : encodeURIComponent(id);
    const base = `/nodes/${segment}/${route.section}`;
    if (route.section !== "clients" || !route.lanDevice) return base;
    const { selection, days } = route.lanDevice;
    const query = new URLSearchParams({ mac: selection.mac });
    if (selection.scope && selection.ip) {
      query.set("scope", selection.scope);
      query.set("ip", selection.ip);
    }
    if (days) query.set("days", String(days));
    return `${base}/device?${query}`;
  }
  return route.page === "overview" ? "/" : `/${route.page}`;
}

export function readRoute(): Route {
  const path = window.location.pathname.replace(/\/$/, "");
  const global = managementPages.find(({ id }) => path === `/${id}`);
  if (global) return { page: global.id };

  const match = /^\/nodes\/([^/]+)\/([^/]+)(\/device)?$/.exec(path);
  if (match) {
    // Bookmarks from before the split pointed to a section within the topology page.
    const section = match[2] === "topology" && window.location.hash === "#wireguard" ? "wireguard" : match[2];
    const item = detailPages.find(({ id }) => id === section);
    if (item) {
      try {
        const segment = match[1];
        const nodeId = segment === "@." || segment === "@.." ? segment.slice(1) : decodeURIComponent(segment);
        const route: Route = { page: "detail", nodeId, section: item.id };
        if (match[3] && item.id === "clients") {
          const query = new URLSearchParams(window.location.search);
          const mac = query.get("mac")?.toLowerCase();
          const scope = query.get("scope");
          const ip = query.get("ip");
          const days = Number(query.get("days"));
          const selection = mac === "unknown" && scope && ip ? { mac, scope, ip }
            : mac && /^(?:[0-9a-f]{2}:){5}[0-9a-f]{2}$/.test(mac) ? { mac } : undefined;
          if (selection) route.lanDevice = { selection, days: days === 1 || days === 7 || days === 30 ? days : 0 };
        }
        return route;
      } catch {
        // An incomplete percent escape in a pasted URL is not a node ID.
      }
    }
  }
  return { page: "overview" };
}
