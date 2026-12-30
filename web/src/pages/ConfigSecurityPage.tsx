import { useCallback, useEffect, useId, useRef, useState } from "react";
import { Alert, Button, Card, DataTable, Dialog, PageLayout, Input, Switch, Tag, type DataTableColumn } from "@bixlab/mtone";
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
import "./admin.css";

const KNOWN_MODULES = ["sys", "net_if", "conntrack", "probe", "ebpf_net", "lan_clients", "domain_attr"];

type Props = {
  csrfToken: string;
  active: boolean;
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
  { key: "name", title: "对象", render: (_v, row) => <span className="admin-wrap">{row.name}</span> },
  { key: "table", title: "表占用", render: (_value, row) => formatBytes(row.table_bytes) },
  { key: "index", title: "索引占用", render: (_value, row) => formatBytes(row.index_bytes) },
];

const nodeCapacityColumns: DataTableColumn<NodeStorageCapacityDto>[] = [
  { key: "node", title: "节点", render: (_v, row) => <span className="admin-wrap">{row.node_id}</span> },
  { key: "series", title: "近 24 小时活跃序列", dataIndex: "active_series" },
  { key: "steady", title: "预计稳态容量", render: (_value, row) => measuredBytes(row.estimated_steady_bytes) },
];

function editableModules(node: NodeConfigDetailDto): ModuleConfigDto[] {
  const byId = new Map<string, ModuleConfigDto>();
  for (const m of node.desired_modules) {
    byId.set(m.module_id, { ...m });
  }
  for (const m of node.effective_modules) {
    if (!byId.has(m.module_id)) {
      byId.set(m.module_id, { ...m });
    }
  }
  // Keep a previous override editable after local access has been withdrawn.
  const hasDae = byId.has("dae") || node.capabilities.some((m) => m.module_id === "dae");
  const moduleIds = hasDae ? [...KNOWN_MODULES, "dae"] : KNOWN_MODULES;
  return moduleIds.map((id) => {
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

const gapColumns: DataTableColumn<SequenceGapDto>[] = [
  { key: "first_seq", title: "起始序号", dataIndex: "first_seq" },
  { key: "last_seq", title: "结束序号", dataIndex: "last_seq" },
  {
    key: "reason",
    title: "原因",
    render: (_v, row) => <span className="admin-wrap">{row.reason}</span>,
  },
  {
    key: "recorded_at_ms",
    title: "记录时间",
    render: (_v, row) => <span className="tabular">{new Date(row.recorded_at_ms).toLocaleString()}</span>,
  },
];

const CONFIG_LIMIT = 0xffff_ffff;

const NUMBER_SETTINGS = [
  { key: "interval_ms", label: "常规周期（ms）", min: 100 },
  { key: "realtime_interval_ms", label: "实时周期（ms）", min: 0 },
  { key: "topology_every_n", label: "拓扑间隔 N", min: 0 },
] as const;

type NumberSetting = (typeof NUMBER_SETTINGS)[number];
type DraftValues = Record<NumberSetting["key"], string> & {
  enabled: boolean;
  details_allowed: boolean;
};
type DraftPatch = Partial<DraftValues>;
type NodeDraft = Map<string, DraftPatch>;

function moduleValues(module: ModuleConfigDto): DraftValues {
  return {
    enabled: module.enabled,
    interval_ms: String(module.interval_ms),
    realtime_interval_ms: module.realtime_interval_ms ? String(module.realtime_interval_ms) : "",
    topology_every_n: String(module.topology_every_n),
    details_allowed: module.details_allowed,
  };
}

function fieldError(setting: NumberSetting, value: string): string | null {
  if (setting.key === "realtime_interval_ms" && !value) return null;
  const n = Number(value);
  if (!/^\d+$/.test(value) || n < setting.min || n > CONFIG_LIMIT) {
    return `请输入 ${setting.min} 到 ${CONFIG_LIMIT} 之间的整数。`;
  }
  return null;
}

function buildConfigRow(base: ModuleConfigDto, patch: DraftPatch | undefined) {
  const previous = moduleValues(base);
  const values = { ...previous, ...patch };
  const changed = (field: keyof DraftValues) => values[field] !== previous[field];
  const dirty = Object.keys(patch ?? {}).some((field) => changed(field as keyof DraftValues));
  const invalid = dirty && NUMBER_SETTINGS.some((setting) => fieldError(setting, values[setting.key]));
  return { base, previous, values, changed, dirty, invalid };
}

type ConfigRow = ReturnType<typeof buildConfigRow>;

function ConfigModuleRow({
  row,
  effective,
  saving,
  onEdit,
}: {
  row: ConfigRow;
  effective: ModuleConfigDto | undefined;
  saving: boolean;
  onEdit: (patch: DraftPatch) => void;
}) {
  const id = useId();
  const { base, values, changed, previous, dirty } = row;
  const historyOnly = base.module_id === "dae";
  const renderSwitch = (field: "enabled" | "details_allowed", label: string) => (
    <div className={`admin-config-switch admin-config-${field}`}>
      <span className="admin-cell-label">{label}</span>
      <Switch
        aria-label={`${base.module_id} ${field}`}
        checked={values[field]}
        disabled={saving}
        onCheckedChange={(checked) => onEdit({ [field]: checked })}
      />
      {changed(field) && <span className="admin-change">原为{previous[field] ? "开启" : "关闭"}</span>}
    </div>
  );

  return (
    <li className="admin-config-row" data-dirty={dirty || undefined}>
      <div className="admin-config-module">
        <strong className="mono-code">{base.module_id}</strong>
        {dirty && <Tag tone="warning">已修改</Tag>}
      </div>
      {renderSwitch("enabled", "期望启用")}
      {NUMBER_SETTINGS.map((setting) => {
        if (historyOnly && setting.key !== "interval_ms") {
          return (
            <div key={setting.key} className="admin-config-number muted">
              <span className="admin-cell-label">{setting.label}</span>不适用
            </div>
          );
        }
        const inputId = `${id}-${setting.key}`;
        const error = dirty ? fieldError(setting, values[setting.key]) : null;
        return (
          <div className="admin-field admin-config-number" key={setting.key}>
            <label className="admin-cell-label" htmlFor={inputId}>{setting.label}</label>
            <Input
              id={inputId}
              aria-label={`${base.module_id} ${setting.key}`}
              aria-describedby={error ? `${inputId}-error` : undefined}
              aria-invalid={!!error}
              inputMode="numeric"
              placeholder={setting.key === "realtime_interval_ms" ? "沿用本机" : undefined}
              value={values[setting.key]}
              disabled={saving}
              onChange={(event) => onEdit({ [setting.key]: event.target.value })}
            />
            {changed(setting.key) && <span className="admin-change">原为 {previous[setting.key] || "沿用本机"}</span>}
            {error && <span className="admin-field-error" id={`${inputId}-error`}>{error}</span>}
          </div>
        );
      })}
      {historyOnly ? (
        <div className="admin-config-switch admin-config-details_allowed muted">
          <span className="admin-cell-label">允许明细</span>本机授权
        </div>
      ) : renderSwitch("details_allowed", "允许明细")}
      <div className="admin-config-effective">
        <span className="admin-cell-label">当前实际生效值</span>
        {historyOnly ? (
          <span className="muted tabular">
            {effective ? (effective.enabled ? `历史采集 ${effective.interval_ms} ms` : "历史采集已关闭") : "暂无节点回执"}
            <br />默认自动发现，明细由本机单独授权
          </span>
        ) : effective ? (
          <span className="muted tabular">
            {`${effective.enabled ? "启用" : "禁用"} · 常规 ${effective.interval_ms} ms · 实时 ${effective.realtime_interval_ms ? effective.realtime_interval_ms + " ms" : "未上报"} · N=${effective.topology_every_n}${effective.details_allowed ? " · 明细" : ""}`}
          </span>
        ) : <span className="muted">暂无节点回执</span>}
      </div>
    </li>
  );
}

// Scope edits to the logged-in tab. No configuration is written to browser storage.
function useConfigDrafts() {
  const [drafts, setDrafts] = useState<Map<string, NodeDraft>>(() => new Map());
  const dirty = drafts.size > 0;
  useEffect(() => {
    if (!dirty) return;
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = true;
    };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty]);
  return [drafts, setDrafts] as const;
}

export function ConfigSecurityPage({ csrfToken, active }: Props) {
  const [nodes, setNodes] = useState<NodeConfigDetailDto[]>([]);
  const [storage, setStorage] = useState<StorageSummaryDto | null>(null);
  const [capacity, setCapacity] = useState<StorageCapacityDto | null>(null);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [drafts, setDrafts] = useConfigDrafts();
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [discardNodeId, setDiscardNodeId] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const loadVersion = useRef(0);
  const activeSave = useRef(false);

  const loadAll = useCallback(async () => {
    if (activeSave.current) return;
    const version = ++loadVersion.current;
    setLoadError(null);
    setLoading(true);
    try {
      const res = await fetchNodeConfigs();
      if (version !== loadVersion.current) return;
      setNodes(res.nodes);
      setStorage(res.storage);
      setCapacity(res.capacity);
      setSelectedNodeId((previous) => res.nodes.some((n) => n.node_id === previous)
        ? previous
        : res.nodes[0]?.node_id ?? null);
    } catch (err) {
      if (version === loadVersion.current) {
        setLoadError(err instanceof Error ? err.message : "加载节点配置失败");
      }
    } finally {
      if (version === loadVersion.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!active) {
      setDiscardNodeId(null);
      return;
    }
    void loadAll();
    const refresh = window.setInterval(() => {
      if (!document.hidden) void loadAll();
    }, 60_000);
    return () => {
      window.clearInterval(refresh);
      loadVersion.current += 1;
    };
  }, [active, loadAll]);

  if (!active) return null;

  const files = capacity?.files;
  const tables = capacity?.tables;
  const checkpoint = tables?.checkpoint;
  const selectedNode = nodes.find((node) => node.node_id === selectedNodeId);
  const nodeDraft = selectedNode && drafts.get(selectedNode.node_id);
  const rows = selectedNode ? editableModules(selectedNode).map(
    (module) => buildConfigRow(module, nodeDraft?.get(module.module_id)),
  ) : [];
  const changedRows = rows.filter((row) => row.dirty);
  const effective = new Map(selectedNode?.effective_modules.map((module) => [module.module_id, module]));

  const editModule = (module: ModuleConfigDto, patch: DraftPatch) => {
    if (!selectedNode || activeSave.current) return;
    const id = selectedNode.node_id;
    setSaved(false);
    setSaveError(null);
    setDrafts((previous) => {
      const next = new Map(previous);
      const node = new Map(previous.get(id));
      const edited = { ...node.get(module.module_id), ...patch };
      const original = moduleValues(module);
      for (const field of Object.keys(edited) as (keyof DraftValues)[]) {
        if (edited[field] === original[field]) delete edited[field];
      }
      if (Object.keys(edited).length) node.set(module.module_id, edited);
      else node.delete(module.module_id);
      if (node.size) next.set(id, node);
      else next.delete(id);
      return next;
    });
  };

  const clearDraft = (nodeId: string) => {
    setDrafts((previous) => {
      const next = new Map(previous);
      next.delete(nodeId);
      return next;
    });
  };

  const handleSubmit = async () => {
    if (!selectedNode || activeSave.current || !changedRows.length || changedRows.some((row) => row.invalid)) return;
    const id = selectedNode.node_id;
    activeSave.current = true;
    loadVersion.current += 1;
    setLoading(false);
    setSaving(true);
    setSaveError(null);
    setSaved(false);
    try {
      // Start from persisted overrides, then add only edited modules. Each
      // edited row uses fresh Hub values for fields outside the local draft.
      const modules = new Map(selectedNode.desired_modules.map((module) => [module.module_id, module]));
      for (const { base, values } of changedRows) {
        modules.set(base.module_id, {
          ...base,
          ...values,
          interval_ms: Number(values.interval_ms),
          realtime_interval_ms: Number(values.realtime_interval_ms),
          topology_every_n: Number(values.topology_every_n),
        });
      }
      const updated = await updateNodeConfig(csrfToken, id, { modules: [...modules.values()] });
      clearDraft(id);
      setNodes((previous) => previous.map((node) => node.node_id === id ? updated : node));
      setSaved(true);
    } catch (err) {
      setSaveError(err instanceof Error ? err.message : "下发配置失败");
    } finally {
      activeSave.current = false;
      setSaving(false);
    }
  };

  const rejected = selectedNode?.last_ack_status.startsWith("rejected_");
  const ackTone = rejected ? "error" : selectedNode?.last_ack_status === "clamped" ? "warning" : "info";

  return (
    <PageLayout title="节点配置与安全诊断" actions={
      <Button size="small" disabled={loading || saving} onClick={() => void loadAll()}>刷新</Button>
    }>
      <div className="page-stack admin-page">
        {loadError && <Alert tone="error" title={loadError} className="admin-wrap" />}
        {nodes.length > 0 && (
          <div className="admin-node-picker form-row" role="group" aria-label="配置节点">
            {nodes.map((node) => (
              <Button
                key={node.node_id}
                size="small"
                tone={node.node_id === selectedNodeId ? "accent" : "neutral"}
                aria-pressed={node.node_id === selectedNodeId}
                aria-label={node.node_id}
                disabled={saving}
                onClick={() => {
                  setSelectedNodeId(node.node_id);
                  setSaved(false);
                  setSaveError(null);
                }}
              >
                <span className="admin-wrap">{node.node_id}</span>
                {!node.online && <span className="muted">离线</span>}
                {drafts.has(node.node_id) && <Tag tone="warning">草稿</Tag>}
              </Button>
            ))}
          </div>
        )}
        {!selectedNode ? (
          !loadError && <div className="muted" role="status">{loading ? "正在加载节点配置" : "暂无已接入或已配置节点。"}</div>
        ) : (
          <Card>
            <div className="section-header">
              <h2 className="section-title">采集配置</h2>
              <div className="form-row tabular" data-testid="config-version-bar">
                <Tag tone={selectedNode.online ? "success" : undefined}>{selectedNode.online ? "在线" : "离线"}</Tag>
                <Tag data-testid="config-desired-version">{`期望 v${selectedNode.desired_version}`}</Tag>
                <Tag data-testid="config-effective-version">{`生效 v${selectedNode.effective_version}`}</Tag>
                <Tag tone={rejected ? "error" : selectedNode.last_ack_status === "applied" ? "success" : undefined} data-testid="config-ack-status">
                  {statusLabel(selectedNode.last_ack_status)}
                </Tag>
              </div>
            </div>
            {selectedNode.last_ack_reason && (
              <Alert tone={ackTone} title={`回执说明：${selectedNode.last_ack_reason}`} data-testid="config-ack-reason" className="admin-wrap" />
            )}
            <p className="muted admin-config-note">常规监控默认每 30 秒采集，用于历史记录。实时周期默认每秒更新，样本仅保存在内存中。实时周期留空时沿用本机配置。</p>
            <div className="admin-action-bar admin-config-actions">
              <span role="status" className={changedRows.length ? "admin-change" : "muted"}>
                {changedRows.length ? `${changedRows.length} 个模块有未下发修改` : saved ? "Hub 已保存期望配置" : "暂无未下发修改"}
              </span>
              <div className="form-row">
                {nodeDraft?.size && <Button size="small" disabled={saving} onClick={() => setDiscardNodeId(selectedNode.node_id)}>放弃草稿</Button>}
                <Button
                  size="small"
                  tone="accent"
                  loading={saving}
                  disabled={saving || !changedRows.length || changedRows.some((row) => row.invalid)}
                  onClick={() => void handleSubmit()}
                >
                  下发采集配置
                </Button>
              </div>
            </div>
            {saveError && <Alert tone="error" title={saveError} className="admin-result admin-wrap" />}
            <div className="admin-config-header" aria-hidden="true">
              <span>模块</span>
              <span>期望启用</span>
              {NUMBER_SETTINGS.map((setting) => <span key={setting.key}>{setting.label}</span>)}
              <span>允许明细</span>
              <span>当前实际生效值</span>
            </div>
            <ul className="admin-config-list" role="list" aria-label="采集模块">
              {rows.map((row) => (
                <ConfigModuleRow
                  key={row.base.module_id}
                  row={row}
                  effective={effective.get(row.base.module_id)}
                  saving={saving}
                  onEdit={(patch) => editModule(row.base, patch)}
                />
              ))}
            </ul>
          </Card>
        )}

        <div className="admin-diagnostics">
          <details className="admin-disclosure">
            <summary>
              <strong>Hub 存储与接收状态</strong>
              {storage && <span className="muted tabular">{`SQLite ${formatBytes(storage.db_size_bytes)} · 待提交 ${storage.pending_batches} 批`}</span>}
              {!!storage?.write_errors && <Tag tone="error">{`写错误 ${storage.write_errors}`}</Tag>}
            </summary>
            <div className="admin-disclosure-body">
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
            </div>
          </details>

          <details className="admin-disclosure">
            <summary>
              <strong>Agent 缓冲与丢弃统计</strong>
              <span className="muted tabular">
                {selectedNode?.buffer ? `缓冲 ${selectedNode.buffer.buffered_batches} 批` : "暂无缓冲上报"}
              </span>
            </summary>
            <div className="admin-disclosure-body">
              {selectedNode?.buffer ? (
                <div className="cell-stack tabular">
                  <span>{`缓冲积压：${selectedNode.buffer.buffered_batches} 批 / ${formatBytes(selectedNode.buffer.buffered_bytes)}`}</span>
                  <span>{`在途：${selectedNode.buffer.in_flight_batches} 批 · 最老批次年龄：${selectedNode.buffer.oldest_batch_age_ms} ms`}</span>
                  <span>{`淘汰批数：${selectedNode.buffer.evicted_batches} · 超限丢弃样本：${selectedNode.buffer.dropped_oversize_samples}`}</span>
                </div>
              ) : (
                <span className="muted">暂无缓冲上报</span>
              )}
            </div>
          </details>

          <details className="admin-disclosure">
            <summary>
              <strong>SQLite 表、索引与节点容量</strong>
              {tables && <time className="muted" dateTime={new Date(tables.sampled_at_ms).toISOString()}>
                {new Date(tables.sampled_at_ms).toLocaleTimeString()}
              </time>}
            </summary>
            <div className="admin-disclosure-body charts-grid">
              <section aria-label="SQLite 表与索引">
                <h3 className="section-title">表与索引</h3>
                {tables ? (
                  <DataTable<StorageObjectSizeDto>
                    rowKey={(row) => row.name} size="small" pagination={false}
                    columns={storageObjectColumns} dataSource={tables.objects}
                  />
                ) : <span className="muted">等待后台空间采样</span>}
              </section>
              <section aria-label="每节点容量">
                <h3 className="section-title">每节点容量</h3>
                {tables && tables.nodes.length > 0 ? (
                  <DataTable<NodeStorageCapacityDto>
                    rowKey={(row) => row.node_id} size="small" pagination={false}
                    columns={nodeCapacityColumns} dataSource={tables.nodes}
                  />
                ) : <span className="muted">{tables ? "暂无活跃序列" : "等待后台空间采样"}</span>}
              </section>
            </div>
          </details>

          {selectedNode && (
            <details className="admin-disclosure">
              <summary>
                <strong>序列缺口记录</strong>
                <span className="muted tabular">{`最近 ${selectedNode.gaps.length} 条`}</span>
              </summary>
              <div className="admin-disclosure-body">
                <DataTable<SequenceGapDto>
                  rowKey={(r) => `${r.first_seq}-${r.last_seq}-${r.recorded_at_ms}`}
                  size="small"
                  pagination={false}
                  columns={gapColumns}
                  dataSource={selectedNode.gaps}
                />
              </div>
            </details>
          )}
        </div>
      </div>
      <Dialog
        open={discardNodeId !== null}
        onOpenChange={(open) => { if (!open) setDiscardNodeId(null); }}
        title="放弃节点草稿"
        description={<span className="admin-wrap">清除节点 {discardNodeId} 的未下发修改，恢复为当前期望配置。</span>}
        footer={
          <div className="form-row">
            <Button onClick={() => setDiscardNodeId(null)}>继续编辑</Button>
            <Button tone="danger" onClick={() => {
              if (discardNodeId !== null) clearDraft(discardNodeId);
              setSaveError(null);
              setDiscardNodeId(null);
            }}>确认放弃</Button>
          </div>
        }
      />
    </PageLayout>
  );
}
