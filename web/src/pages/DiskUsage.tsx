import { useEffect, useMemo, useState } from "react";
import { Alert, Button, DataTable, Input, Progress, Tag, type DataTableColumn } from "@bixlab/mtone";
import { CompactDetails, CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import { ApiError, fetchDiskSnapshot } from "../api/client";
import type { DiskDeviceDto, DiskFilesystemDto, DiskResponseDto, DiskSubvolumeDto } from "../generated";
import { formatBytes } from "../stores/overviewStore";

const REFRESH_MS = 10_000;
const PAGE_SIZE = 20;
const NATURAL_ORDER = new Intl.Collator(undefined, { numeric: true });
const FIRST_PAGES = { devices: 1, filesystems: 1, subvolumes: 1 };

const DEVICE_KINDS = new Map([
  ["disk", "硬盘"],
  ["part", "分区"],
  ["lvm", "LVM"],
  ["crypt", "加密设备"],
  ["dm", "设备映射"],
  ["raid", "软件 RAID"],
]);

const QUOTA_LABELS = new Map([
  ["ok", "完整配额"],
  ["disabled", "配额未开启"],
  ["simple", "简单配额"],
  ["inconsistent", "配额统计不一致"],
  ["unavailable", "配额统计不可用"],
  ["permission_denied", "配额读取权限不足"],
]);

const MOUNT_LABELS = {
  mounted: "已挂载",
  descendant: "下级设备已挂载",
  unmounted: "未挂载",
  unknown: "挂载状态未知",
};

type DeviceRow = DiskDeviceDto & {
  depth: number;
  mountState: keyof typeof MOUNT_LABELS;
};

type SubvolumeRow = DiskSubvolumeDto & {
  devices: string[];
};

type Props = {
  nodeId: string;
  online: boolean;
  pageHidden: boolean;
};

function diskErrorLabel(error: unknown): string {
  if (error instanceof ApiError && error.status === 401) return "会话已失效，请重新登录。";
  switch (error instanceof ApiError ? error.message : undefined) {
    case "denied":
      return "Agent 本机已关闭磁盘查询。";
    case "not_found":
      return "未找到节点。";
    case "permission_denied":
      return "Agent 缺少读取磁盘信息的权限。";
    case "offline":
      return "节点离线，暂时无法查询磁盘。";
    case "unsupported":
      return "该节点的 Agent 不支持磁盘查询。";
    case "unavailable":
      return "节点的磁盘查询连接暂不可用。";
    case "busy":
      return "磁盘查询繁忙，请稍后重试。";
    case "timeout":
      return "磁盘查询超时，请稍后刷新。";
    case "failed":
      return "Agent 读取磁盘信息失败。";
    default:
      return "暂时无法获取磁盘信息，请稍后刷新。";
  }
}

function collectDeviceRows(snapshot: DiskResponseDto): DeviceRow[] {
  const devices = [...snapshot.devices].sort((a, b) => NATURAL_ORDER.compare(a.name, b.name));
  const byName = new Map(devices.map((device) => [device.name, device]));
  const mounted = new Set(snapshot.filesystems.flatMap((filesystem) => filesystem.devices));
  const ancestors = new Set<string>();
  const pending = [...mounted];
  while (pending.length > 0) {
    const name = pending.pop()!;
    for (const parent of byName.get(name)?.parents ?? []) {
      if (ancestors.has(parent)) continue;
      ancestors.add(parent);
      pending.push(parent);
    }
  }

  const children = new Map<string | undefined, DiskDeviceDto[]>();
  for (const device of devices) {
    const parent = device.parents.find((name) => name !== device.name && byName.has(name));
    const siblings = children.get(parent) ?? [];
    siblings.push(device);
    children.set(parent, siblings);
  }

  const rows: DeviceRow[] = [];
  const seen = new Set<string>();
  const add = (device: DiskDeviceDto, depth: number) => {
    if (seen.has(device.name)) return;
    seen.add(device.name);
    const mountState = mounted.has(device.name) ? "mounted"
      : ancestors.has(device.name) ? "descendant"
        : snapshot.partial || snapshot.truncated ? "unknown" : "unmounted";
    rows.push({ ...device, depth, mountState });
    for (const child of children.get(device.name) ?? []) add(child, depth + 1);
  };

  for (const device of children.get(undefined) ?? []) add(device, 0);
  // Also show entries whose parent chain could not be resolved.
  for (const device of devices) add(device, 0);
  return rows;
}

function capacity(bytes: number | null) {
  if (bytes === null) return "—";
  return formatBytes(bytes);
}

function usagePercent({ used_bytes, available_bytes }: DiskFilesystemDto): number | null {
  if (used_bytes === null || available_bytes === null || used_bytes + available_bytes === 0) return null;
  return Math.ceil(100 * used_bytes / (used_bytes + available_bytes));
}

function paths(values: string[]) {
  if (values.length === 0) return "—";
  return <div className="disk-paths">{values.map((value, index) => <code key={index}>{value}</code>)}</div>;
}

function devicePaths(names: string[]) {
  return paths(names.map((name) => `/dev/${name}`));
}

function mountStatus(state: DeviceRow["mountState"]) {
  return (
    <Tag tone={state === "mounted" ? "success" : state === "unknown" ? "warning" : undefined}>
      {MOUNT_LABELS[state]}
    </Tag>
  );
}

function usageBar(filesystem: DiskFilesystemDto) {
  const percent = usagePercent(filesystem);
  if (percent === null) return <span className="muted">使用率不可用</span>;
  const level = percent >= 90 ? "danger" : percent >= 80 ? "warning" : "normal";
  return (
    <Progress data-level={level}
      color={level === "danger" ? "var(--mt-accent-red)" : level === "warning" ? "var(--mt-accent-orange)" : undefined}
      label="文件系统使用率"
      aria-valuetext={`${percent}%${level === "danger" ? "，空间紧张" : level === "warning" ? "，空间告警" : ""}`}
      value={percent} showInfo />
  );
}

function quotaStatus(status: string) {
  return (
    <Tag tone={status === "inconsistent" || status === "permission_denied" ? "warning" : undefined}
      title={status === "simple" ? "简单配额按最初分配空间的子卷记账" : undefined}>
      {QUOTA_LABELS.get(status) ?? "配额统计不可用"}
    </Tag>
  );
}

const DEVICE_COLUMNS: DataTableColumn<DeviceRow>[] = [
  {
    title: "设备",
    dataIndex: "name",
    width: 180,
    sorter: (a, b) => NATURAL_ORDER.compare(a.name, b.name),
    render: (_value, { name, depth }) => (
      <code className="disk-code" style={{ paddingInlineStart: Math.min(depth, 4) * 12 }}>/dev/{name}</code>
    ),
  },
  { title: "类型", dataIndex: "kind", width: 112, render: (kind: string) => DEVICE_KINDS.get(kind) ?? kind },
  { title: "型号", dataIndex: "model", render: (model: string) => model || "—" },
  { title: "上级设备", dataIndex: "parents", width: 160, render: devicePaths },
  {
    title: "设备容量",
    dataIndex: "size_bytes",
    width: 122,
    align: "right",
    sorter: (a, b) => a.size_bytes - b.size_bytes,
    render: capacity,
  },
  {
    title: "挂载状态",
    dataIndex: "mountState",
    width: 140,
    render: mountStatus,
  },
];

const FILESYSTEM_COLUMNS: DataTableColumn<DiskFilesystemDto>[] = [
  { title: "设备", dataIndex: "devices", width: 160, render: devicePaths },
  {
    title: "类型",
    dataIndex: "fs_type",
    width: 94,
    sorter: (a, b) => NATURAL_ORDER.compare(a.fs_type, b.fs_type),
    render: (type: string) => <Tag>{type}</Tag>,
  },
  {
    title: "挂载点",
    dataIndex: "mount_points",
    sorter: (a, b) => NATURAL_ORDER.compare(a.mount_points[0] ?? "", b.mount_points[0] ?? ""),
    render: paths,
  },
  {
    title: "总容量",
    dataIndex: "total_bytes",
    width: 112,
    align: "right",
    sorter: (a, b) => (a.total_bytes ?? -1) - (b.total_bytes ?? -1),
    render: capacity,
  },
  { title: "已用", dataIndex: "used_bytes", width: 112, align: "right", render: capacity },
  { title: "可用", dataIndex: "available_bytes", width: 112, align: "right", render: capacity },
  {
    title: "使用率",
    key: "usage",
    width: 165,
    sorter: (a, b) => (usagePercent(a) ?? -1) - (usagePercent(b) ?? -1),
    render: (_value, filesystem) => usageBar(filesystem),
  },
];

const SUBVOLUME_COLUMNS: DataTableColumn<SubvolumeRow>[] = [
  {
    title: "所属文件系统",
    dataIndex: "filesystem_id",
    width: 175,
    render: (id: string, { devices }) => (
      <div title={id}>{devices.length > 0 ? devicePaths(devices) : <code className="disk-code">{id}</code>}</div>
    ),
  },
  {
    title: "子卷 ID",
    dataIndex: "subvol_id",
    width: 108,
    align: "right",
    sorter: (a, b) => a.subvol_id - b.subvol_id,
  },
  {
    title: "子卷路径",
    dataIndex: "path",
    width: 160,
    sorter: (a, b) => NATURAL_ORDER.compare(a.path, b.path),
    render: (path: string) => <code className="disk-code">{path}</code>,
  },
  { title: "挂载点", dataIndex: "mount_points", render: paths },
  {
    title: "引用空间",
    dataIndex: "referenced_bytes",
    width: 112,
    align: "right",
    sorter: (a, b) => (a.referenced_bytes ?? -1) - (b.referenced_bytes ?? -1),
    render: capacity,
  },
  {
    title: "独占空间",
    dataIndex: "exclusive_bytes",
    width: 112,
    align: "right",
    sorter: (a, b) => (a.exclusive_bytes ?? -1) - (b.exclusive_bytes ?? -1),
    render: capacity,
  },
  {
    title: "配额状态",
    dataIndex: "quota_status",
    width: 155,
    render: quotaStatus,
  },
];

export function DiskUsage({ nodeId, online, pageHidden }: Props) {
  const compact = useCompactLayout();
  const [snapshot, setSnapshot] = useState<DiskResponseDto | null>(null);
  const [search, setSearch] = useState("");
  const [pages, setPages] = useState(FIRST_PAGES);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(online && !pageHidden);
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    if (!online) {
      setSnapshot(null);
      setError(null);
    }
    if (!online || pageHidden) {
      setLoading(false);
      return;
    }

    const request = new AbortController();
    let timer: number | undefined;

    async function load() {
      setLoading(true);
      try {
        const result = await fetchDiskSnapshot(nodeId, request.signal);
        if (request.signal.aborted) return;
        setSnapshot(result);
        setError(null);
      } catch (cause) {
        if (request.signal.aborted) return;
        setSnapshot(null);
        setError(diskErrorLabel(cause));
      } finally {
        if (!request.signal.aborted) {
          setLoading(false);
          timer = window.setTimeout(load, REFRESH_MS);
        }
      }
    }

    void load();
    return () => {
      request.abort();
      window.clearTimeout(timer);
    };
  }, [nodeId, online, pageHidden, refresh]);

  const collectedAt = snapshot ? new Date(snapshot.collected_at_secs * 1000) : null;
  const query = search.trim().toLowerCase();
  const allDevices = useMemo(() => snapshot ? collectDeviceRows(snapshot) : [], [snapshot]);
  const { devices, filesystems, subvolumes } = useMemo(() => {
    const matches = (values: string[]) => !query || values.some((value) => value.toLowerCase().includes(query));
    const allFilesystems = snapshot?.filesystems ?? [];
    const byId = new Map(allFilesystems.map((filesystem) => [filesystem.id, filesystem.devices]));
    return {
      devices: allDevices.filter((row) => matches([
        row.name, `/dev/${row.name}`, row.model, DEVICE_KINDS.get(row.kind) ?? row.kind, MOUNT_LABELS[row.mountState],
        ...row.parents.map((name) => `/dev/${name}`),
      ])),
      filesystems: allFilesystems.filter((row) => matches([
        row.id, row.fs_type, ...row.devices.map((name) => `/dev/${name}`), ...row.mount_points,
      ])),
      subvolumes: (snapshot?.subvolumes ?? [])
        .map((row) => ({ ...row, devices: byId.get(row.filesystem_id) ?? [] }))
        .filter((row) => matches([
          row.path, String(row.subvol_id), row.filesystem_id, ...row.mount_points,
          ...row.devices.map((name) => `/dev/${name}`),
        ])),
    };
  }, [allDevices, query, snapshot]);

  const pagination = (section: keyof typeof FIRST_PAGES, count: number) => ({
    current: Math.min(pages[section], Math.max(1, Math.ceil(count / PAGE_SIZE))),
    onPageChange: (page: number) => setPages((current) => ({ ...current, [section]: page })),
    pageSize: PAGE_SIZE,
    hideOnSinglePage: true,
    showSizeChanger: false,
    size: "sm" as const,
  });

  const emptyText = (label: string) => query ? "没有匹配的结果" : label;
  const emptyDevices = emptyText("没有可显示的本地设备");
  const emptyFilesystems = emptyText("没有可显示的本地文件系统");
  const busiestFilesystems = useMemo(
    () => [...filesystems].sort((a, b) => (usagePercent(b) ?? -1) - (usagePercent(a) ?? -1)),
    [filesystems],
  );
  const emptySubvolumes = emptyText("没有可显示的已挂载 Btrfs 子卷");
  const subvolumeKey = (row: SubvolumeRow) => `${row.filesystem_id}/${row.subvol_id}`;

  return (
    <section className="disk-stack" aria-label="节点磁盘">
      <div className="topbar ops-lookup">
        <Input
          className="disk-search ops-search"
          aria-label="搜索磁盘"
          placeholder="搜索设备、文件系统、挂载点或子卷"
          value={search}
          onChange={(event) => {
            setSearch(event.target.value);
            setPages(FIRST_PAGES);
          }}
        />
        <div className="topbar-group">
          {online && collectedAt && Number.isFinite(collectedAt.getTime()) && (
            <span className="muted tabular">采集于 <time dateTime={collectedAt.toISOString()}>{collectedAt.toLocaleString()}</time></span>
          )}
          <Button
            size="small"
            loading={loading}
            disabled={!online || pageHidden || loading}
            onClick={() => setRefresh((previous) => previous + 1)}
          >
            刷新磁盘
          </Button>
        </div>
      </div>
      {!online && <Alert tone="info" title="节点离线，暂时无法查询磁盘。" />}
      {online && error && <Alert tone="warning" title={error} />}
      {online && loading && !snapshot && !error && <p className="muted" role="status">正在读取磁盘信息…</p>}
      {online && snapshot && (
        <>
          {snapshot.partial && <Alert tone="warning" title="部分磁盘信息无法获取，结果可能不完整。" />}
          {snapshot.truncated && <Alert tone="warning" title="磁盘快照达到查询上限，表格仅显示已返回的数据。" />}
          <section className="disk-table-section" aria-labelledby="disk-filesystems-title">
            <h3 id="disk-filesystems-title" className="section-title">文件系统</h3>
            {compact ? (
              <CompactList rows={busiestFilesystems} rowKey={(row) => row.id} page={pages.filesystems}
                onPageChange={(page) => setPages((current) => ({ ...current, filesystems: page }))}
                pageSize={PAGE_SIZE} emptyText={emptyFilesystems}
                render={(row) => (
                  <CompactRow label={paths(row.mount_points)} badge={<Tag>{row.fs_type}</Tag>}
                    details={<CompactDetails fields={[
                      ["设备", devicePaths(row.devices)], ["已用", capacity(row.used_bytes)],
                    ]} />}>
                    {usageBar(row)}
                    <span className="muted tabular">可用 {capacity(row.available_bytes)} · 总容量 {capacity(row.total_bytes)}</span>
                  </CompactRow>
                )} />
            ) : <DataTable<DiskFilesystemDto>
              rowKey="id"
              size="small"
              className="tabular"
              columns={FILESYSTEM_COLUMNS}
              dataSource={filesystems}
              pagination={pagination("filesystems", filesystems.length)}
              locale={{ emptyText: emptyFilesystems }}
              scroll={{ x: 925 }}
            />}
          </section>
          <section className="disk-table-section" aria-labelledby="disk-devices-title">
            <h3 id="disk-devices-title" className="section-title">硬盘与分区</h3>
            {compact ? (
              <CompactList rows={devices} rowKey={(row) => row.name} page={pages.devices}
                onPageChange={(page) => setPages((current) => ({ ...current, devices: page }))}
                pageSize={PAGE_SIZE} emptyText={emptyDevices}
                render={(row) => (
                  <CompactRow label={<code>/dev/{row.name}</code>} badge={mountStatus(row.mountState)}
                    details={<CompactDetails fields={[
                      ["类型", DEVICE_KINDS.get(row.kind) ?? row.kind], ["型号", row.model], ["上级设备", devicePaths(row.parents)],
                    ]} />}>
                    <span className="muted tabular">容量 {capacity(row.size_bytes)}</span>
                  </CompactRow>
                )} />
            ) : <DataTable<DeviceRow>
              rowKey="name"
              size="small"
              className="tabular"
              columns={DEVICE_COLUMNS}
              dataSource={devices}
              pagination={pagination("devices", devices.length)}
              locale={{ emptyText: emptyDevices }}
              scroll={{ x: 840 }}
            />}
          </section>
          <section className="disk-table-section" aria-labelledby="disk-subvolumes-title">
            <div className="disk-section-heading">
              <h3 id="disk-subvolumes-title" className="section-title">Btrfs 子卷</h3>
              {snapshot.subvolumes.length > 0 && <span className="muted">同一文件系统的子卷共享容量</span>}
            </div>
            {compact ? (
              <CompactList rows={subvolumes} rowKey={subvolumeKey} page={pages.subvolumes}
                onPageChange={(page) => setPages((current) => ({ ...current, subvolumes: page }))}
                pageSize={PAGE_SIZE} emptyText={emptySubvolumes}
                render={(row) => (
                  <CompactRow label={<code>{row.path}</code>}
                    details={<CompactDetails fields={[
                      ["子卷 ID", row.subvol_id], ["配额状态", quotaStatus(row.quota_status)],
                      ["所属文件系统", row.devices.length ? devicePaths(row.devices) : row.filesystem_id],
                      ["引用空间", capacity(row.referenced_bytes)], ["独占空间", capacity(row.exclusive_bytes)],
                    ]} />}>
                    <span className="muted">挂载点</span>
                    {paths(row.mount_points)}
                  </CompactRow>
                )} />
            ) : <DataTable<SubvolumeRow>
              rowKey={subvolumeKey}
              size="small"
              className="tabular"
              columns={SUBVOLUME_COLUMNS}
              dataSource={subvolumes}
              pagination={pagination("subvolumes", subvolumes.length)}
              locale={{ emptyText: emptySubvolumes }}
              scroll={{ x: 1060 }}
            />}
          </section>
        </>
      )}
    </section>
  );
}
