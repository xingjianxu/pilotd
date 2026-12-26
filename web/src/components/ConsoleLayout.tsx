import { useEffect, useLayoutEffect, useState, type ReactNode } from "react";
import { AdminLayout, Breadcrumb, Button, Drawer, NavGroup, NavItem } from "@bixlab/mtone";
import {
  Activity, ChartNoAxesCombined, ChartPie, Database, EthernetPort, Gauge,
  Globe, HardDrive, KeyRound, LayoutDashboard, ListTree, LogOut, MemoryStick,
  Menu, MonitorCog, Moon, Network, ScrollText, ServerCog,
  SlidersHorizontal, SquareTerminal, Sun, Terminal, Thermometer, Users, Waypoints,
} from "lucide-react";
import { monitors } from "../pages/monitors";

const pages = [
  { id: "overview", title: "多节点总览", icon: LayoutDashboard },
  { id: "config", title: "节点配置", icon: SlidersHorizontal },
  { id: "tokens", title: "节点 Token", icon: KeyRound },
] as const;

const monitorIcons = { "disk-io": Database, psi: Gauge, hardware: Thermometer };
const groups = [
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

type GlobalPage = typeof pages[number]["id"];
export type ActiveTab = GlobalPage | "detail";
export type DetailSubTab = typeof groups[number]["items"][number]["id"];

export function detailLocation(section: DetailSubTab) {
  for (const group of groups) {
    const item = group.items.find(({ id }) => id === section);
    if (item) return { group: group.title, title: item.title };
  }
  throw new Error("Unknown node section");
}

type Props = {
  page: ActiveTab;
  nodeId: string | null;
  section: DetailSubTab;
  onNavigate: (page: GlobalPage) => void;
  onSection: (section: DetailSubTab) => void;
  theme: "light" | "dark";
  onTheme: () => void;
  onLogout: () => void;
  connection: ReactNode;
  storage: ReactNode;
  children: ReactNode;
};

const mobileQuery = window.matchMedia("(max-width: 767px)");

export function ConsoleLayout({
  page, nodeId, section, onNavigate, onSection, theme, onTheme, onLogout,
  connection, storage, children,
}: Props) {
  const [mobile, setMobile] = useState(mobileQuery.matches);
  const [open, setOpen] = useState(false);
  const detail = page === "detail";
  const current = detail ? section : page;
  const location = detailLocation(section);
  const title = detail ? location.title : pages.find(({ id }) => id === page)?.title;

  useEffect(() => {
    const resize = () => {
      setMobile(mobileQuery.matches);
      setOpen(false);
    };
    mobileQuery.addEventListener("change", resize);
    return () => mobileQuery.removeEventListener("change", resize);
  }, []);

  useLayoutEffect(() => {
    document.getElementById("console-content")?.scrollTo(0, 0);
  }, [current, nodeId]);

  const navigation = (
    <nav aria-label="主导航">
      <NavGroup>
        {pages.map(({ id, title, icon: Icon }) => (
          <NavItem key={id} icon={<Icon size={16} />} active={page === id}
            onClick={() => { setOpen(false); onNavigate(id); }}>{title}</NavItem>
        ))}
      </NavGroup>
      {detail && groups.map(({ title, items }) => (
        <NavGroup label={title} key={title}>
          {items.map(({ id, title, icon: Icon }) => (
            <NavItem key={id} icon={<Icon size={16} />} active={section === id}
              onClick={() => { setOpen(false); onSection(id); }}>{title}</NavItem>
          ))}
        </NavGroup>
      ))}
    </nav>
  );
  const logo = <span className="console-brand"><Activity size={20} />pilotd</span>;
  const themeLabel = theme === "light" ? "深色" : "浅色";
  return (
    <AdminLayout fullHeight hasSider={!mobile}>
      {!mobile && (
        <AdminLayout.Sider logo={logo} collapsedLogo={<Activity size={20} aria-label="pilotd" />}
          width={220} collapsible breakpoint={1200} storageKey="pilotd.sidebar">
          {navigation}
        </AdminLayout.Sider>
      )}
      <AdminLayout>
        <AdminLayout.Header
          breadcrumb={mobile ? (
            <Drawer placement="left" size="sm" title={logo} open={open} onOpenChange={setOpen}
              trigger={<Button iconOnly aria-label="打开导航"><Menu size={18} /></Button>}>
              {navigation}
              <div className="drawer-storage tabular">{storage}</div>
            </Drawer>
          ) : (
            <Breadcrumb items={detail ? [
              { label: "多节点总览", onClick: () => onNavigate("overview"), "aria-label": "返回总览" },
              { label: <span className="breadcrumb-node" title={nodeId ?? ""}>{nodeId}</span> },
              { label: location.group },
              { label: title },
            ] : [{ label: title }]} />
          )}
          status={<div className="topbar-group tabular">{connection}{!mobile && storage}</div>}
          extra={<>
            <Button size="small" iconOnly aria-label={themeLabel} title={themeLabel} onClick={onTheme}>
              {theme === "light" ? <Moon size={15} /> : <Sun size={15} />}
            </Button>
            <Button size="small" iconOnly={mobile} aria-label="登出" onClick={onLogout}>
              <LogOut size={15} />{!mobile && "登出"}
            </Button>
          </>}
        />
        <AdminLayout.Content id="console-content">{children}</AdminLayout.Content>
      </AdminLayout>
    </AdminLayout>
  );
}
