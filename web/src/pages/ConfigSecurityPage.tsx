import { useCallback, useEffect, useMemo, useState } from "react";
import { Alert, Button, Card, DataTable, PageLayout, Input, Switch, Tag, type DataTableColumn } from "@bixlab/mtone";
import { fetchNodeConfigs, updateNodeConfig } from "../api/client";
import type {
  ModuleConfigDto,
  NodeConfigDetailDto,
  NodeStorageCapacityDto,
  SequenceGapDto,
  StorageCapacityDto,
  StorageObjectSizeDto,
  StorageSummaryDto,
} from "../generated";
import { formatBytes } from "../stores/overviewStore";

const KNOWN_MODULES = ["sys", "net_if", "conntrack", "probe", "ebpf_net", "lan_clients", "domain_attr"];

type Props = {
  csrfToken: string;
};

function measuredBytes(value: number | null | undefined): string {
  return value == null ? "数据不足" : formatBytes(value);
}

function netGrowth(value: number | null): string {
  if (value === null) return "数据不足";
  const sign = value < 0 ? "−" : value > 0 ? "+" : "";
  return sign + formatBytes(Math.abs(value));
}

const storageObjectColumns: DataTableColumn<StorageObjectSizeDto>[] = [
  { key: "name", title: "对象", dataIndex: "name" },
  { key: "table", title: "表占用", render: (_value, row) => formatBytes(row.table_bytes) },
  { key: "index", title: "索引占用", render: (_value, row) => formatBytes(row.index_bytes) },
];

const nodeCapacityColumns: DataTableColumn<NodeStorageCapacityDto>[] = [
  { key: "node", title: "节点", dataIndex: "node_id" },
  { key: "series", title: "近 24 小时活跃序列", dataIndex: "active_series" },
  { key: "steady", title: "预计稳态容量", render: (_value, row) => measuredBytes(row.estimated_steady_bytes) },
];

function defaultModuleDraft(node: NodeConfigDetailDto): ModuleConfigDto[] {
  const byId = new Map<string, ModuleConfigDto>();
  for (const m of node.desired_modules) {
    byId.set(m.module_id, { ...m });
  }
  for (const m of node.effective_modules) {
    if (!byId.has(m.module_id)) {
      byId.set(m.module_id, { ...m });
    }
  }
  return KNOWN_MODULES.map((id) => {
    const existing = byId.get(id);
    if (existing) return existing;
    return {
      module_id: id,
      enabled: node.modules.some((m) => m.module_id === id && ["ok", "degraded"].includes(m.state))
        || id === "sys" || id === "net_if",
      interval_ms: 30000,
      realtime_interval_ms: 1000,
      topology_every_n: 10,
      details_allowed: false,
      probe_targets: [],
    };
  });
}

function statusLabel(status: string): string {
  switch (status) {
    case "applied":
      return "已应用";
    case "clamped":
      return "已钳制生效";
    case "rejected_policy":
      return "本地策略拒绝";
    case "rejected_stale":
      return "旧版本已拒绝";
    case "rejected_invalid":
      return "校验或保存失败";
    case "pending":
      return "待回执";
    default:
      return "默认配置";
  }
}

export function ConfigSecurityPage({ csrfToken }: Props) {
  const [nodes, setNodes] = useState<NodeConfigDetailDto[]>([]);
  const [storage, setStorage] = useState<StorageSummaryDto | null>(null);
  const [capacity, setCapacity] = useState<StorageCapacityDto | null>(null);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [draft, setDraft] = useState<ModuleConfigDto[]>([]);
  const [edited, setEdited] = useState<Set<string>>(new Set());
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadAll = useCallback(async (keepDraft = false) => {
    setError(null);
    try {
      const res = await fetchNodeConfigs();
      setNodes(res.nodes);
      if (!keepDraft) setEdited(new Set());
      setStorage(res.storage);
      setCapacity(res.capacity);
      setSelectedNodeId((prev) => {
        const nextId =
          prev && res.nodes.some((n) => n.node_id === prev)
            ? prev
            : (res.nodes[0]?.node_id ?? null);
        if (nextId && !keepDraft) {
          const target = res.nodes.find((n) => n.node_id === nextId);
          if (target) setDraft(defaultModuleDraft(target));
        }
        return nextId;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "加载节点配置失败");
    }
  }, []);

  useEffect(() => {
    void loadAll(false);
    const refresh = window.setInterval(() => {
      if (!document.hidden) void loadAll(true);
    }, 60_000);
    return () => window.clearInterval(refresh);
  }, [loadAll]);

  const files = capacity?.files;
  const tables = capacity?.tables;
  const checkpoint = tables?.checkpoint;

  const selectedNode = useMemo(
    () => nodes.find((n) => n.node_id === selectedNodeId) ?? null,
    [nodes, selectedNodeId],
  );

  const handleSelectNode = (node: NodeConfigDetailDto) => {
    setSelectedNodeId(node.node_id);
    setDraft(defaultModuleDraft(node));
    setEdited(new Set());
    setError(null);
  };

  const patchModule = useCallback((moduleId: string, patch: Partial<ModuleConfigDto>) => {
    setEdited((prev) => new Set(prev).add(moduleId));
    setDraft((prev) => prev.map((m) => (m.module_id === moduleId ? { ...m, ...patch } : m)));
  }, []);

  const handleSubmit = async () => {
    if (!selectedNode) return;
    setSaving(true);
    setError(null);
    try {
      // Keep existing Hub overrides without turning local defaults on other
      // modules into permanent remote overrides.
      const modules = new Map(selectedNode.desired_modules.map((m) => [m.module_id, m]));
      for (const row of draft) if (edited.has(row.module_id)) modules.set(row.module_id, row);
      const updated = await updateNodeConfig(csrfToken, selectedNode.node_id, { modules: [...modules.values()] });
      setEdited(new Set());
      setNodes((prev) => prev.map((n) => (n.node_id === updated.node_id ? updated : n)));
      setDraft(defaultModuleDraft(updated));
      await loadAll(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "下发配置失败");
    } finally {
      setSaving(false);
    }
  };

  const effectiveByModule = useMemo(() => {
    const map = new Map<string, ModuleConfigDto>();
    if (selectedNode) {
      for (const m of selectedNode.effective_modules) {
        map.set(m.module_id, m);
      }
    }
    return map;
  }, [selectedNode]);

  const columns: DataTableColumn<ModuleConfigDto>[] = useMemo(
    () => [
      { key: "module_id", title: "模块", dataIndex: "module_id", width: 130 },
      {
        key: "enabled",
        title: "期望启用",
        dataIndex: "enabled",
        width: 96,
        render: (_v, row) => (
          <Switch
            aria-label={`${row.module_id} enabled`}
            checked={row.enabled}
            onCheckedChange={(checked) => patchModule(row.module_id, { enabled: checked })}
          />
        ),
      },
      {
        key: "interval_ms",
        title: "常规监控 (ms)",
        dataIndex: "interval_ms",
        width: 150,
        render: (_v, row) => (
          <Input
            aria-label={`${row.module_id} interval_ms`}
            value={String(row.interval_ms)}
            onChange={(e) => {
              const n = Number(e.target.value);
              if (Number.isFinite(n) && n >= 0) {
                patchModule(row.module_id, { interval_ms: Math.floor(n) });
              }
            }}
            style={{ width: 120 }}
          />
        ),
      },
      {
        key: "realtime_interval_ms",
        title: "实时监控 (ms)",
        dataIndex: "realtime_interval_ms",
        width: 150,
        render: (_v, row) => (
          <Input
            aria-label={`${row.module_id} realtime_interval_ms`}
            placeholder="沿用本机配置"
            value={row.realtime_interval_ms ? String(row.realtime_interval_ms) : ""}
            onChange={(e) => {
              const n = Number(e.target.value);
              if (Number.isFinite(n) && n >= 0) {
                patchModule(row.module_id, { realtime_interval_ms: Math.floor(n) });
              }
            }}
            style={{ width: 120 }}
          />
        ),
      },
      {
        key: "topology_every_n",
        title: "拓扑间隔 N",
        dataIndex: "topology_every_n",
        width: 120,
        render: (_v, row) => (
          <Input
            aria-label={`${row.module_id} topology_every_n`}
            value={String(row.topology_every_n)}
            onChange={(e) => {
              const n = Number(e.target.value);
              if (Number.isFinite(n) && n >= 0) {
                patchModule(row.module_id, { topology_every_n: Math.floor(n) });
              }
            }}
            style={{ width: 90 }}
          />
        ),
      },
      {
        key: "details_allowed",
        title: "允许明细",
        dataIndex: "details_allowed",
        width: 96,
        render: (_v, row) => (
          <Switch
            aria-label={`${row.module_id} details_allowed`}
            checked={row.details_allowed}
            onCheckedChange={(checked) => patchModule(row.module_id, { details_allowed: checked })}
          />
        ),
      },
      {
        key: "effective",
        title: "当前实际生效值",
        dataIndex: "module_id",
        width: 220,
        render: (_v, row) => {
          const eff = effectiveByModule.get(row.module_id);
          if (!eff) return <span className="muted">默认 / 未回执</span>;
          return (
            <span className="tabular muted">
              {`${eff.enabled ? "启用" : "禁用"} · 常规监控 ${eff.interval_ms} ms · 实时监控 ${eff.realtime_interval_ms ? eff.realtime_interval_ms + " ms" : "未上报"} · N=${eff.topology_every_n}${eff.details_allowed ? " · 明细" : ""}`}
            </span>
          );
        },
      },
    ],
    [effectiveByModule, patchModule],
  );

  const gapColumns: DataTableColumn<SequenceGapDto>[] = useMemo(
    () => [
      { key: "first_seq", title: "起始序号", dataIndex: "first_seq", width: 110 },
      { key: "last_seq", title: "结束序号", dataIndex: "last_seq", width: 110 },
      { key: "reason", title: "原因", dataIndex: "reason", width: 220 },
      {
        key: "recorded_at_ms",
        title: "记录时间",
        dataIndex: "recorded_at_ms",
        width: 180,
        render: (v) => <span className="tabular">{new Date(Number(v)).toLocaleString()}</span>,
      },
    ],
    [],
  );

  const ackTone =
    selectedNode?.last_ack_status === "rejected_policy" ||
    selectedNode?.last_ack_status === "rejected_invalid" ||
    selectedNode?.last_ack_status === "rejected_stale"
      ? "error"
      : selectedNode?.last_ack_status === "clamped"
        ? "warning"
        : "info";

  return (
    <PageLayout title="节点配置与安全诊断" actions={
      <Button size="small" onClick={() => void loadAll(false)}>刷新</Button>
    }>
      <div className="page-stack">
        <div className="topbar-group">
          {nodes.map((n) => (
            <Button
              key={n.node_id}
              size="small"
              tone={n.node_id === selectedNodeId ? "accent" : "neutral"}
              aria-pressed={n.node_id === selectedNodeId}
              onClick={() => handleSelectNode(n)}
            >
              {`${n.node_id}${n.online ? "" : " (离线)"}`}
            </Button>
          ))}
        </div>
        {error && (
          <Alert tone="error" title={error} style={{ marginBottom: 10 }} />
        )}
        {!selectedNode ? (
          <div className="muted">暂无已接入或已配置节点。</div>
        ) : (
          <div className="page-stack">
            <div className="topbar-group tabular" data-testid="config-version-bar">
              <Tag>{selectedNode.online ? "在线" : "离线"}</Tag>
              <Tag data-testid="config-desired-version">{`期望 v${selectedNode.desired_version}`}</Tag>
              <Tag data-testid="config-effective-version">{`生效 v${selectedNode.effective_version}`}</Tag>
              <Tag data-testid="config-ack-status">{statusLabel(selectedNode.last_ack_status)}</Tag>
              <Button size="small" disabled={saving || !edited.size} onClick={() => void handleSubmit()}>
                {saving ? "下发中..." : "下发采集配置"}
              </Button>
            </div>
            {selectedNode.last_ack_reason && (
              <Alert
                tone={ackTone}
                title={`回执说明：${selectedNode.last_ack_reason}`}
                data-testid="config-ack-reason"
              />
            )}
            <span className="muted">常规监控默认每 30 秒采集一次，用于历史记录。实时监控默认每秒更新，额外样本仅保存在内存中。实时周期留空时沿用本机配置。</span>
            <DataTable<ModuleConfigDto>
              rowKey="module_id"
              size="small"
              pagination={false}
              columns={columns}
              dataSource={draft}
              scroll={{ x: 1060 }}
            />
          </div>
        )}

        <div className="charts-grid">
          <Card>
            <div className="section-header">
              <h2 className="section-title">Hub 存储与接收状态</h2>
            </div>
            {storage ? (
              <div className="cell-stack tabular">
                <span>{`SQLite 体积：${formatBytes(storage.db_size_bytes)}`}</span>
                {capacity?.retention && (
                  <span>{`生效保留期：30 秒层 ${capacity.retention.retention_10s_hours} 小时 · 5 分钟层 ${capacity.retention.retention_5m_days} 天 · 1 小时层 ${capacity.retention.retention_1h_days} 天`}</span>
                )}
                {files && (
                  <>
                    <span>{`主库 ${formatBytes(files.database_bytes)} · WAL ${formatBytes(files.wal_bytes)} · 磁盘剩余 ${measuredBytes(files.disk_available_bytes)}`}</span>
                    <span>{`净增长近 1 小时 ${netGrowth(files.growth_1h_bytes)} · 近 24 小时 ${netGrowth(files.growth_24h_bytes)}`}</span>
                    <span title="从 Linux /proc/self/io 的 write_bytes 按实际采样间隔换算">
                      {`Hub 进程写入：${files.write_bytes_per_sec === null ? "数据不足" : formatBytes(files.write_bytes_per_sec) + "/s"}`}
                    </span>
                    <span>{`空闲页面：${files.free_pages ?? "数据不足"} · WAL checkpoint：${checkpoint && checkpoint.wal_frames >= 0
                      ? `${checkpoint.busy ? "繁忙 · " : ""}${checkpoint.checkpointed_frames}/${checkpoint.wal_frames} 页`
                      : "数据不足"}`}</span>
                    <span>{`待重算：${files.pending_rollups ?? "数据不足"} · 最老积压：${files.oldest_rollup_age_ms === null
                      ? (files.pending_rollups === null ? "数据不足" : "无")
                      : `${Math.round(files.oldest_rollup_age_ms / 1000)} 秒`} · 已清理：${storage.retention_deleted_rows} 行`}</span>
                    <time className="muted" dateTime={new Date(files.sampled_at_ms).toISOString()}>
                      {new Date(files.sampled_at_ms).toLocaleTimeString()}
                    </time>
                  </>
                )}
                <span>{`已提交批次：${storage.committed_batches} · 缺口事件：${storage.committed_gaps}`}</span>
                <span>{`待提交：${storage.pending_batches} 批 / ${formatBytes(storage.pending_bytes)} · 写错误：${storage.write_errors}`}</span>
                {selectedNode && (
                  <span>
                    {`本节点丢弃：过期 ${selectedNode.ingest_stats.dropped_expired_samples} · 异常 ${selectedNode.ingest_stats.dropped_anomaly_samples} · 缺口记录 ${selectedNode.ingest_stats.gap_count}`}
                  </span>
                )}
                {storage.last_write_error && (
                  <Alert tone="error" title={storage.last_write_error} />
                )}
              </div>
            ) : (
              <span className="muted">无数据</span>
            )}
          </Card>

          <Card>
            <div className="section-header">
              <h2 className="section-title">Agent 缓冲与丢弃统计</h2>
            </div>
            {selectedNode?.buffer ? (
              <div className="cell-stack tabular">
                <span>{`缓冲积压：${selectedNode.buffer.buffered_batches} 批 / ${formatBytes(selectedNode.buffer.buffered_bytes)}`}</span>
                <span>{`在途：${selectedNode.buffer.in_flight_batches} 批 · 最老批次年龄：${selectedNode.buffer.oldest_batch_age_ms} ms`}</span>
                <span>{`淘汰批数：${selectedNode.buffer.evicted_batches} · 超限丢弃样本：${selectedNode.buffer.dropped_oversize_samples}`}</span>
              </div>
            ) : (
              <span className="muted">暂无缓冲上报</span>
            )}
          </Card>
        </div>

        <div className="charts-grid">
          <Card>
            <div className="section-header">
              <h2 className="section-title">SQLite 表与索引</h2>
              {tables && <time className="muted" dateTime={new Date(tables.sampled_at_ms).toISOString()}>
                {new Date(tables.sampled_at_ms).toLocaleTimeString()}
              </time>}
            </div>
            {tables ? (
              <DataTable<StorageObjectSizeDto>
                rowKey={(row) => row.name} size="small" pagination={false}
                columns={storageObjectColumns} dataSource={tables.objects}
              />
            ) : <span className="muted">等待后台空间采样</span>}
          </Card>
          <Card>
            <div className="section-header">
              <h2 className="section-title">每节点容量</h2>
            </div>
            {tables && tables.nodes.length > 0 ? (
              <DataTable<NodeStorageCapacityDto>
                rowKey={(row) => row.node_id} size="small" pagination={false}
                columns={nodeCapacityColumns} dataSource={tables.nodes}
              />
            ) : <span className="muted">{tables ? "暂无活跃序列" : "等待后台空间采样"}</span>}
          </Card>
        </div>

        {selectedNode && (
          <Card>
            <div className="section-header">
              <h2 className="section-title">序列缺口记录</h2>
              <span className="muted tabular">{`最近 ${selectedNode.gaps.length} 条`}</span>
            </div>
            <DataTable<SequenceGapDto>
              rowKey={(r) => `${r.first_seq}-${r.last_seq}-${r.recorded_at_ms}`}
              size="small"
              pagination={false}
              columns={gapColumns}
              dataSource={selectedNode.gaps}
              scroll={{ x: 640 }}
            />
          </Card>
        )}
      </div>
    </PageLayout>
  );
}
