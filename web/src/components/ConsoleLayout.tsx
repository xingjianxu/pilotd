import { useEffect, useLayoutEffect, useState, type MouseEvent, type ReactNode } from "react";
import { AdminLayout, Breadcrumb, BreadcrumbProvider, Button, Drawer, NavGroup, NavItem, NavSubmenu, Select, Topbar, useBreadcrumbs, type BreadcrumbItem } from "@bixlab/mtone";
import { ChevronDown, LayoutDashboard, LogOut, Menu, Moon, Server, Sun } from "lucide-react";
import { detailLocation, groups, managementPages, routePath, type ActiveTab, type DetailSubTab, type GlobalPage } from "../navigation";
import "./console-layout.css";

const overviewTitle = "多节点总览";

type Props = {
  page: ActiveTab;
  nodeId: string | null;
  nodes: { id: string; online: boolean; cached: boolean }[];
  onSelectNode: (id: string) => void;
  section: DetailSubTab;
  onNavigate: (page: GlobalPage) => void;
  onSection: (section: DetailSubTab) => void;
  lanDeviceLabel?: string;
  onLanRanking: () => void;
  theme: "light" | "dark";
  onTheme: () => void;
  onLogout: () => void;
  connection: ReactNode;
  storage: ReactNode;
  children: ReactNode;
};

const mobileQuery = window.matchMedia("(max-width: 767px)");

function navigateFromLink(action: () => void) {
  return (event: MouseEvent) => {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
    event.preventDefault();
    action();
  };
}

function currentBreadcrumb(label: string, menu: NonNullable<BreadcrumbItem["menu"]>): BreadcrumbItem {
  return { label, "aria-label": `${label}，切换页面`, menu };
}

function MobileBreadcrumb() {
  const items = useBreadcrumbs();
  return <Breadcrumb items={items} aria-label="面包屑导航" />;
}

export function ConsoleLayout({
  page, nodeId, nodes, onSelectNode, section, onNavigate, onSection, theme, onTheme, onLogout,
  lanDeviceLabel, onLanRanking, connection, storage, children,
}: Props) {
  const [mobile, setMobile] = useState(mobileQuery.matches);
  const [open, setOpen] = useState(false);
  const detail = page === "detail";
  const current = detail ? section : page;
  const location = detailLocation(section);
  const [expanded, setExpanded] = useState<string | undefined>(location.parent?.title);
  const scopeTitle = nodeId ?? overviewTitle;
  const ScopeIcon = detail ? Server : LayoutDashboard;
  const overviewCrumb = {
    label: overviewTitle,
    href: routePath({ page: "overview" }),
    onClick: navigateFromLink(() => onNavigate("overview")),
    "aria-label": "返回总览",
  };
  const sectionOption = ({ id, title }: { id: DetailSubTab; title: string }) => ({
    key: id, label: title, onSelect: () => onSection(id),
  });
  const groupMenu = {
    items: location.group.items.map(item => "children" in item
      ? { key: item.title, label: item.title, children: item.children.map(sectionOption) }
      : sectionOption(item)),
  };
  const parentMenu = location.parent && { items: location.parent.children.map(sectionOption) };
  const globalOptions = [{ id: "overview", title: overviewTitle }, ...managementPages] as const;
  const currentGlobal = currentBreadcrumb(
    globalOptions.find(({ id }) => id === page)?.title ?? overviewTitle,
    {
      items: globalOptions.filter(({ id }) => id !== page)
        .map(({ id, title }) => ({ key: id, label: title, onSelect: () => onNavigate(id) })),
    },
  );
  const breadcrumbItems: BreadcrumbItem[] = detail && nodeId ? [
    overviewCrumb,
    { label: nodeId, href: routePath({ page: "detail", nodeId, section: "metrics" }),
      onClick: navigateFromLink(() => onSelectNode(nodeId)) },
    { label: location.group.title, "aria-label": `浏览${location.group.title}`, menu: groupMenu },
    ...(location.parent ? [{ label: location.parent.title, "aria-label": `浏览${location.parent.title}`, menu: parentMenu }] : []),
    ...(lanDeviceLabel ? [
      { label: location.title, href: routePath({ page: "detail", nodeId, section: "clients" }),
        onClick: navigateFromLink(onLanRanking) },
      currentBreadcrumb(lanDeviceLabel, {
        items: [{ key: "clients", label: location.title, onSelect: onLanRanking }],
      }),
    ] : [currentBreadcrumb(location.title, parentMenu ?? groupMenu)]),
  ] : page === "overview" ? [currentGlobal] : [overviewCrumb, currentGlobal];

  useEffect(() => {
    const resize = () => {
      setMobile(mobileQuery.matches);
      setOpen(false);
    };
    mobileQuery.addEventListener("change", resize);
    return () => mobileQuery.removeEventListener("change", resize);
  }, []);

  useLayoutEffect(() => {
    setOpen(false);
    setExpanded(location.parent?.title);
    document.getElementById("console-content")?.scrollTo(0, 0);
  }, [current, nodeId, location.parent]);

  const sectionItem = ({ id, title }: { id: DetailSubTab; title: string }, icon?: ReactNode) => (
    <NavItem key={id} icon={icon} active={section === id}
      onClick={() => { setOpen(false); onSection(id); }}>{title}</NavItem>
  );

  const navigation = (
    <nav className="console-nav" aria-label="主导航">
      <NavGroup>
        <div className="node-switcher">
          <Select
            label="切换节点"
            searchable="popup"
            searchPlaceholder="搜索节点 ID"
            trigger={
              <Button className="node-switcher-button" variant="outline" title={scopeTitle}>
                <ScopeIcon size={16} />
                <span className="node-switcher-label">{scopeTitle}</span>
                <ChevronDown className="node-switcher-arrow" size={14} />
              </Button>
            }
            options={[
              { value: "overview", label: overviewTitle },
              ...nodes.map(({ id, online, cached }) => ({
                value: `node:${id}`,
                label: `${id} (${cached ? "上次" : ""}${online ? "在线" : "离线"})`,
                searchText: id,
              })),
            ]}
            // The overview option must remain actionable on either management page.
            value={nodeId ? `node:${nodeId}` : page === "overview" ? "overview" : null}
            onValueChange={(value) => {
              if (value === null) return;
              setOpen(false);
              if (value === "overview") onNavigate("overview");
              else onSelectNode(value.slice("node:".length));
            }}
          />
        </div>
      </NavGroup>
      {detail ? groups.map(({ title, items }) => (
        <NavGroup label={title} key={title}>
          {items.map(item => "children" in item ? (
            <NavSubmenu key={item.title} label={item.title} icon={<item.icon size={16} />} boldWhenChildActive
              expanded={expanded === item.title} onExpandedChange={value => setExpanded(value ? item.title : undefined)}>
              {item.children.map(child => sectionItem(child))}
            </NavSubmenu>
          ) : sectionItem(item, <item.icon size={16} />))}
        </NavGroup>
      )) : (
        <NavGroup>
          {managementPages.map(({ id, title, icon: Icon }) => (
            <NavItem key={id} icon={<Icon size={16} />} active={page === id}
              onClick={() => { setOpen(false); onNavigate(id); }}>{title}</NavItem>
          ))}
        </NavGroup>
      )}
    </nav>
  );
  const logo = (
    <span className="console-brand">
      <img src="/logo.svg" width={28} height={28} alt="" />
      pilotd
    </span>
  );
  const themeLabel = theme === "light" ? "深色" : "浅色";
  const mobileNavigation = (
    <Drawer placement="left" size="sm" title={logo} open={open} onOpenChange={setOpen}
      // The nested Select popup inherits pointer-events from the drawer portal.
      styles={{ root: { pointerEvents: open ? "auto" : undefined } }}
      trigger={<Button size="small" iconOnly aria-label="打开导航"><Menu size={18} /></Button>}>
      {navigation}
      {storage && <div className="drawer-storage tabular">{storage}</div>}
    </Drawer>
  );
  const status = (
    <div className="console-header-status tabular">
      {connection}
      {!mobile && storage && <span className="console-header-storage">{storage}</span>}
    </div>
  );
  const actions = (
    <>
      <Button size="small" iconOnly aria-label={themeLabel} title={themeLabel} onClick={onTheme}>
        {theme === "light" ? <Moon size={15} /> : <Sun size={15} />}
      </Button>
      <Button size="small" iconOnly={mobile} aria-label="登出" onClick={onLogout}>
        <LogOut size={15} />{!mobile && "登出"}
      </Button>
    </>
  );
  return (
    <AdminLayout fullHeight hasSider={!mobile}>
      {!mobile && (
        <AdminLayout.Sider logo={logo} collapsedLogo={<img src="/logo.svg" width={26} height={26} alt="pilotd" />}
          width={220} collapsible breakpoint={1200} storageKey="pilotd.sidebar">
          {navigation}
        </AdminLayout.Sider>
      )}
      <AdminLayout>
        <BreadcrumbProvider items={breadcrumbItems}>
          {mobile ? (
            <header>
              <div className="console-header"><MobileBreadcrumb /></div>
              <Topbar as="div" className="console-header" breadcrumb={mobileNavigation} status={status} extra={actions} />
            </header>
          ) : (
            <AdminLayout.Header className="console-header" status={status} extra={actions} />
          )}
        </BreadcrumbProvider>
        <AdminLayout.Content id="console-content">
          {children}
        </AdminLayout.Content>
      </AdminLayout>
    </AdminLayout>
  );
}
