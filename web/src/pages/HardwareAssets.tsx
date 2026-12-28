import { useEffect, useMemo, useRef, useState } from "react";
import { Alert, Button, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { CircuitBoard, Cpu, HardDrive, RefreshCw } from "lucide-react";
import { ApiError, fetchHardwareAssets } from "../api/client";
import { formatBytes } from "../bytes";
import { CompactFields, CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import type { HardwareAssetsResponseDto as Assets } from "../generated";
import "./hardware-assets.css";

type Props = { nodeId: string; online: boolean; connected: boolean; pageHidden: boolean };
type Cell = { value: string; sort?: number };
type Row = { id: number; cells: Cell[] };
type Group = { name: string; headings: string[]; rows: Row[] };
const collator = new Intl.Collator("zh-CN", { numeric: true });
const pageSize = 20;
const join = (...values: string[]) => values.filter(Boolean).join(" · ");
const rate = (value: number | null) => value ? value + " MT/s" : "";
const errors: Record<string, string> = {
  denied: "Agent 本机已关闭硬件查询。请检查 policy.allow_hardware_query。",
  unsupported: "该节点的 Agent 不支持硬件资产查询。",
  permission_denied: "Agent 无权读取硬件信息。",
  offline: "节点离线，暂时无法查看硬件资产。",
  unavailable: "节点的硬件查询连接尚未就绪，请稍后刷新。",
  busy: "硬件查询繁忙，请稍后刷新。",
  timeout: "读取硬件信息超时，请刷新重试。",
};
const sources: Record<string, string> = {
  board: "主板", cpu: "CPU", memory: "内存条", pci: "PCI", usb: "USB", nics: "网卡", bios: "BIOS",
};
const reasons: Record<string, string> = {
  permission: "读取权限不足", partial: "数据不完整", unavailable: "数据源不可用", truncated: "已达采集上限",
};

function groups(data: Assets): Group[] {
  const sys = data.system;
  const id = (s: string) => data.identifiers_allowed ? [s] : [];
  function group(name: string, headings: string[], records: (string | Cell)[][]): Group {
    return { name, headings, rows: records.map((columns, index) => ({
      id: index, cells: columns.map((v) => typeof v === "string" ? { value: v } : v),
    })) };
  }
  return [
    group("内存条", ["插槽", "状态", "容量", "类型", "标称速率", "配置速率", "厂商", "型号", ...id("序列号")],
      data.memory.map((m) => [
        join(m.locator, m.bank) || "插槽 " + (m.slot + 1),
        m.present == null ? "未知" : m.present ? "已安装" : "空插槽",
        { value: m.size_bytes == null ? "" : formatBytes(m.size_bytes), sort: m.size_bytes ?? -1 },
        join(m.kind, m.form_factor), rate(m.speed_mts), rate(m.configured_mts), m.manufacturer, m.part_number, ...id(m.serial),
      ])),
    group("PCI", ["总线地址", "类别", "厂商", "设备型号", "厂商与设备 ID", "驱动", ...id("序列号")],
      data.pci.map((p) => [p.address, join(p.class_name, p.class_code), p.vendor, p.model,
        p.vendor_id + ":" + p.device_id, p.driver, ...id(p.serial)])),
    group("USB", ["总线与端口", "厂商", "产品", "VID:PID", "连接速率", "驱动", ...id("序列号")],
      data.usb.map((u) => [u.port, u.manufacturer, u.product, u.vendor_id + ":" + u.product_id,
        u.speed_mbps ? u.speed_mbps + " Mb/s" : "", u.drivers, ...id(u.serial)])),
    group("网卡", ["接口", "硬件型号", "总线地址", ...id("MAC"), "驱动", "驱动版本", "固件版本"],
      data.nics.map((n) => [n.name, n.model, n.bus, ...id(n.mac), n.driver, n.driver_version, n.firmware])),
    group("固件", ["设备", "类型", "版本", "发布日期"], [
      [sys.board_model || sys.product, "BIOS / UEFI", sys.bios_version, sys.bios_date],
      [sys.cpu_model, "CPU 微码", sys.microcode, ""],
      ...data.nics.map((n) => [n.name, "网卡固件", n.firmware, ""]),
    ]),
  ];
}

function DeviceTable({ group, filtered }: { group: Group; filtered: boolean }) {
  const compact = useCompactLayout(860);
  const [page, setPage] = useState(1);
  const [order, setOrder] = useState(0);
  const [descending, setDescending] = useState(false);
  const compare = (index: number) => (a: Row, b: Row) => {
    const left = a.cells[index], right = b.cells[index];
    return left.sort != null && right.sort != null
      ? left.sort - right.sort : collator.compare(left.value, right.value);
  };
  const emptyText = filtered ? "没有匹配的设备" : "未发现可显示的设备";
  const pageNumber = Math.min(page, Math.max(1, Math.ceil(group.rows.length / pageSize)));
  if (compact) return <div className="disk-table-section">
    <div className="topbar-group">
      <select aria-label="硬件排序字段" className="detail-select" value={order}
        onChange={(e) => { setOrder(Number(e.target.value)); setPage(1); }}>
        {group.headings.map((name, i) => <option key={name} value={i}>{name}</option>)}
      </select>
      <Button size="small" onClick={() => { setDescending(!descending); setPage(1); }}>{descending ? "降序" : "升序"}</Button>
    </div>
    <CompactList rows={[...group.rows].sort((a, b) => compare(order)(a, b) * (descending ? -1 : 1))}
      rowKey={(r) => r.id} page={pageNumber} onPageChange={setPage} pageSize={pageSize} emptyText={emptyText}
      render={(r) => <CompactRow label={r.cells[0].value || "—"}>
        <CompactFields fields={group.headings.slice(1).map((name, i) => [name, r.cells[i + 1].value])} />
      </CompactRow>} />
  </div>;

  const columns: DataTableColumn<Row>[] = group.headings.map((title, i) => ({
    key: title, title, sorter: compare(i),
    width: ["设备型号", "硬件型号", "产品", "设备"].includes(title) ? 208
      : ["序列号", "MAC", "型号", "类别"].includes(title) ? 156 : 118,
    render: (_, row) => <span className="asset-value">{row.cells[i].value || "—"}</span>,
  }));
  return <DataTable<Row> size="small" columns={columns} dataSource={group.rows} rowKey="id"
    locale={{ emptyText }} scroll={{ x: columns.reduce((sum, c) => sum + Number(c.width), 0) }}
    pagination={{ current: pageNumber, pageSize, onPageChange: setPage, hideOnSinglePage: true, showSizeChanger: false, size: "sm" }} />;
}

function Inventory({ data }: { data: Assets }) {
  const [search, setSearch] = useState("");
  const [selected, setSelected] = useState("内存条");
  const s = data.system;
  const ids = data.identifiers_allowed;
  const all = useMemo(() => groups(data), [data]);
  const query = search.trim().toLowerCase();
  const shown = all.map((g) => ({ ...g, rows: query
    ? g.rows.filter((r) => r.cells.some((c) => c.value.toLowerCase().includes(query))) : g.rows }));
  const active = shown.find((g) => g.name === selected && (!query || g.rows.length))
    ?? shown.find((g) => g.rows.length) ?? shown[0];
  const installed = data.memory.filter((m) => m.present === true);
  const size = installed.reduce((sum, m) => sum + (m.size_bytes ?? 0), 0);
  const complete = !data.warnings.some((w) => w.startsWith("memory:"))
    && data.memory.every((m) => m.present === false || m.size_bytes != null);
  const summary = [
    { title: "处理器", icon: Cpu, rows: [
      ["型号", s.cpu_model], ["厂商 / 架构", join(s.cpu_vendor, s.arch)],
      ["拓扑", (s.sockets ?? "—") + " 路 · " + (s.cores ?? "—") + " 核 · " + (s.threads ?? "—") + " 线程"],
      ["微码", s.microcode],
    ] },
    { title: "整机与主板", icon: CircuitBoard, rows: [
      ["整机", join(s.vendor, s.product)], ["主板", join(s.board_vendor, s.board_model)],
      ["板卡版本", s.board_version],
      ...(ids ? [["整机序列号", s.serial], ["主板序列号", s.board_serial], ["系统 UUID", s.uuid]] : []),
    ] },
    { title: "内存与固件", icon: HardDrive, rows: [
      ["内存条", data.memory.length ? join(complete && size ? formatBytes(size) : "",
        "已识别 " + installed.length + " 条 / " + data.memory.length + " 槽") : ""],
      ["启动模式", s.boot_mode], ["BIOS / UEFI", join(s.bios_vendor, s.bios_version)], ["发布日期", s.bios_date],
    ] },
  ];
  const matches = (v: string) => query && v.toLowerCase().includes(query);
  const summaryHit = summary.some((card) => card.rows.some(([, value]) => matches(value)));
  return <>
    <div className="asset-summary">
      {summary.map(({ title, icon: Icon, rows }) => <section key={title} aria-label={title}>
        <h3 className="section-title"><Icon size={16} aria-hidden />{title}</h3>
        <dl>{rows.map(([label, value]) => <div key={label}>
          <dt className="muted">{label}</dt><dd>{matches(value) ? <mark>{value}</mark> : value || "—"}</dd>
        </div>)}</dl>
      </section>)}
    </div>
    {data.warnings.length > 0 && <div className="module-badges" role="status">
      {data.warnings.map((w) => {
        const [source, reason] = w.split(":");
        return <Tag key={w} tone="warning">{sources[source]}{reasons[reason]}</Tag>;
      })}
    </div>}
    <div className="topbar">
      <div className="topbar-group" role="group" aria-label="资产分类">
        {shown.map((g) => <Button key={g.name} size="small" aria-pressed={active.name === g.name}
          disabled={!!query && g.rows.length === 0} tone={active.name === g.name ? "accent" : "neutral"}
          onClick={() => setSelected(g.name)}>{g.name} {g.rows.length}</Button>)}
      </div>
      <div className="asset-search"><Input className="disk-search ops-search" aria-label="搜索硬件资产" autoComplete="off"
        placeholder={ids ? "搜索型号、驱动、序列号、UUID、MAC" : "搜索型号、厂商、设备 ID 或驱动"}
        value={search} onChange={(e) => setSearch(e.target.value)} /></div>
    </div>
    {query && summaryHit && <span className="muted" role="status">整机摘要中已标出匹配项</span>}
    {(!query || active.rows.length > 0 || !summaryHit) &&
      <DeviceTable key={JSON.stringify([active.name, query, ids])} group={active} filtered={!!query} />}
  </>;
}

export function HardwareAssets({ nodeId, online, connected, pageHidden }: Props) {
  const [data, setData] = useState<Assets | null>(null);
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [loading, setLoading] = useState(false);
  const nextRead = useRef(0);
  const available = online && connected && !pageHidden;
  useEffect(() => {
    setError("");
    if (!available) { setData(null); setLoading(false); return; }
    const request = new AbortController();
    setLoading(true);
    // Defer until mount settles so a cancelled mount never starts a physical scan.
    let timer: number;
    const load = async (retry: boolean) => {
      if (request.signal.aborted || document.hidden) return;
      nextRead.current = performance.now() + 1050;
      let waiting = false;
      try {
        const result = await fetchHardwareAssets(nodeId, request.signal);
        if (!request.signal.aborted && !document.hidden) setData(result);
      } catch (cause) {
        if (request.signal.aborted) return;
        if (retry && cause instanceof ApiError && ["busy", "unavailable"].includes(cause.message)) {
          // A second tab may have just scanned, or the Agent may still be opening its stream.
          waiting = true;
          timer = window.setTimeout(() => void load(false), 1100);
          return;
        }
        setData(null);
        setError(cause instanceof ApiError && cause.status === 401 ? "会话已失效，请重新登录。" :
          (cause instanceof ApiError && errors[cause.message]) || "硬件信息读取失败，请刷新重试。");
      } finally {
        if (!request.signal.aborted && !waiting) setLoading(false);
      }
    };
    timer = window.setTimeout(() => void load(true), Math.max(0, nextRead.current - performance.now()));
    return () => { window.clearTimeout(timer); request.abort(); };
  }, [available, nodeId, refresh]);

  if (!available) return pageHidden ? null : <Alert tone="info"
    title={online ? "与 Hub 的连接已中断，等待恢复。" : errors.offline} />;
  return <section className="disk-stack" aria-label="节点硬件资产">
    <div className="topbar">
      <div className="topbar-group">
        {data && <span className="muted tabular">采集于 {new Date(data.collected_at_secs * 1000).toLocaleString()}</span>}
        {data && (data.identifiers_allowed ? <Tag>设备标识已授权</Tag> :
          <span className="muted" title="Agent 本机可通过 policy.allow_hardware_identifiers 授权">本机未授权显示序列号、UUID 和 MAC</span>)}
      </div>
      <Button size="small" loading={loading} disabled={loading} onClick={() => setRefresh((v) => v + 1)}>
        <RefreshCw size={14} aria-hidden />刷新硬件资产
      </Button>
    </div>
    {error && <Alert tone="warning" title={error} />}
    {data && <Inventory key={String(data.identifiers_allowed)} data={data} />}
  </section>;
}
