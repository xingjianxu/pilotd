import { DeviceAddress } from "../components/DeviceAddress";
import { useEffect, useMemo, useState } from "react";
import { Alert, Button, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { CompactDetails, CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import { ApiError, fetchDhcpLeases } from "../api/client";
import type { DhcpLeaseDto, DhcpResponseDto } from "../generated";
import { formatDurationSecs } from "../stores/overviewStore";

const REFRESH_MS = 10_000;
const PAGE_SIZE = 40;
const IP_SORT = new Intl.Collator(undefined, { numeric: true });

type Props = {
  nodeId: string;
  online: boolean;
  pageHidden: boolean;
};

function dhcpErrorLabel(error: unknown): string | null {
  if (error instanceof ApiError && error.status === 401) return "会话已失效，请重新登录。";
  const code = error instanceof ApiError ? error.message : undefined;
  switch (code) {
    case "denied":
      return "Agent 本机未授权查询 DHCP 租约。";
    case "unconfigured":
    case "not_found":
      return null; // Older Agents and missing local files have no lease data.
    case "permission_denied":
      return "Agent 缺少 dnsmasq 租约文件的读取权限。";
    case "failed":
      return "读取 dnsmasq 租约失败，请检查节点上的租约文件。";
    case "busy":
      return "DHCP 查询繁忙，请稍后重试。";
    case "offline":
      return "节点离线，暂时无法查询 DHCP 租约。";
    case "unsupported":
      return "该节点的 Agent 不支持 DHCP 租约查询。";
    case "unavailable":
      return "节点的 DHCP 查询连接暂不可用。";
    case "timeout":
      return "DHCP 查询超时，请稍后刷新。";
    default:
      return "暂时无法获取 DHCP 租约，请稍后刷新。";
  }
}

function formatLeaseTime(seconds: number) {
  const time = new Date(seconds * 1000);
  return Number.isNaN(time.getTime()) ? "—" : time.toLocaleString();
}

function leaseStatus(lease: DhcpLeaseDto, collectedAt: number) {
  if (!lease.expires_at_secs) return <Tag>永久租约</Tag>;
  const remain = lease.expires_at_secs - collectedAt;
  if (remain <= 0) return <Tag tone="warning">已到期</Tag>;
  return <span className="tabular" title="按 Agent 采集时间计算">剩余 {formatDurationSecs(remain)}</span>;
}

const leaseKey = ({ ip, mac, client_id }: DhcpLeaseDto) => `${ip}/${mac}/${client_id}`;

export function DhcpLeases({ nodeId, online, pageHidden }: Props) {
  const compact = useCompactLayout();
  const [snapshot, setSnapshot] = useState<DhcpResponseDto | null>(null);
  const [searchValue, setSearchValue] = useState("");
  const [tablePage, setTablePage] = useState(1);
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
        const result = await fetchDhcpLeases(nodeId, request.signal);
        if (request.signal.aborted) return;
        setSnapshot(result);
        setError(null);
      } catch (cause) {
        if (request.signal.aborted) return;
        setSnapshot(null);
        setError(dhcpErrorLabel(cause));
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

  const search = searchValue.trim().toLowerCase();
  const visible = useMemo(() => {
    const leases = snapshot?.leases ?? [];
    return leases.filter(({ ip, mac, hostname, client_id }) =>
      [ip, mac, hostname, client_id].some((value) => value.toLowerCase().includes(search)),
    ).sort((a, b) => IP_SORT.compare(a.ip, b.ip) || a.mac.localeCompare(b.mac));
  }, [snapshot, search]);

  const emptyText = !snapshot && loading ? "正在查询 DHCP 租约…" :
    search && snapshot?.leases.length ? "没有符合搜索条件的租约" : "暂无 DHCP 租约数据";

  const columns: DataTableColumn<DhcpLeaseDto>[] = [
    {
      title: "设备 / IPv4 地址",
      dataIndex: "ip",
      width: 200,
      render: (_, lease) => <DeviceAddress {...lease} detail={<><span>租约到期</span><b>{lease.expires_at_secs ? formatLeaseTime(lease.expires_at_secs) : "永久"}</b></>} />,
    },
    {
      title: "MAC 地址",
      dataIndex: "mac",
      width: 160,
      render: (mac: string) => <code className="mono-code">{mac}</code>,
    },
    {
      title: "客户端 ID",
      dataIndex: "client_id",
      width: 200,
      render: (clientId: string) => clientId ? <code className="mono-code">{clientId}</code> : "—",
    },
    {
      title: "到期时间",
      dataIndex: "expires_at_secs",
      width: 175,
      render: (expiresAt: number) => (
        <span className="tabular">{expiresAt === 0 ? "永久" : formatLeaseTime(expiresAt)}</span>
      ),
    },
    {
      title: "剩余租期",
      key: "remaining",
      width: 120,
      render: (_value, lease) => leaseStatus(lease, snapshot?.collected_at_secs ?? 0),
    },
  ];

  return (
    <section className="dhcp-stack" aria-label="节点 DHCP 租约">
      <div className="topbar ops-lookup">
        <div className="topbar-group">
          <Input
            className="ops-search"
            aria-label="搜索 DHCP 租约"
            placeholder="搜索设备名、IP 或 MAC"
            value={searchValue}
            onChange={(event) => {
              setSearchValue(event.target.value);
              setTablePage(1);
            }}
          />
        </div>
        <div className="topbar-group">
          {online && snapshot && (
            <>
              <span className="muted tabular">{visible.length} / {snapshot.leases.length} 条租约</span>
              <span className="muted tabular">采集于 {formatLeaseTime(snapshot.collected_at_secs)}</span>
            </>
          )}
          <Button
            size="small"
            loading={loading}
            disabled={!online || pageHidden || loading}
            onClick={() => setRefresh((previous) => previous + 1)}
          >
            刷新租约
          </Button>
        </div>
      </div>
      {!online && <Alert tone="info" title="节点离线，暂时无法查询 DHCP 租约。" />}
      {online && error && <Alert tone="warning" title={error} />}
      {online && snapshot?.truncated && (
        <Alert tone="warning" title="租约结果已截断，总数和搜索仅覆盖已返回的租约。" />
      )}
      {online && !!snapshot?.malformed_lines && (
        <Alert tone="warning" title={`跳过了 ${snapshot.malformed_lines} 行无法解析的租约数据。`} />
      )}
      {online && !error && (
        compact ? (
          <CompactList rows={visible} rowKey={leaseKey} page={tablePage} onPageChange={setTablePage}
            pageSize={PAGE_SIZE} emptyText={emptyText}
            render={(lease) => (
              <CompactRow label={lease.hostname || lease.ip} badge={leaseStatus(lease, snapshot?.collected_at_secs ?? 0)}
                details={<CompactDetails fields={[
                  ["MAC 地址", <code>{lease.mac}</code>],
                  ["客户端 ID", <code>{lease.client_id || "—"}</code>],
                  ["到期时间", lease.expires_at_secs ? formatLeaseTime(lease.expires_at_secs) : "永久"],
                ]} />}>
                {lease.hostname && <code className="muted">{lease.ip}</code>}
              </CompactRow>
            )} />
        ) : <DataTable<DhcpLeaseDto>
          rowKey={leaseKey}
          size="small"
          columns={columns}
          dataSource={visible}
          loading={loading && !snapshot}
          locale={{ emptyText }}
          pagination={{
            current: Math.min(tablePage, Math.max(1, Math.ceil(visible.length / PAGE_SIZE))),
            onPageChange: setTablePage,
            pageSize: PAGE_SIZE,
            hideOnSinglePage: true,
            showSizeChanger: false,
            size: "sm",
          }}
          scroll={{ x: 955 }}
        />
      )}
    </section>
  );
}
