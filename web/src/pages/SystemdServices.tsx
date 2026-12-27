import { useEffect, useRef, useState } from "react";
import { Alert, Button, DataTable, Dialog, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { ApiError, fetchSystemdServices, sendSystemdAction, systemdErrorLabel } from "../api/client";
import type { FollowJournal, WsConnectionState } from "../api/ws";
import { CompactDetails, CompactList, CompactRow, useCompactLayout } from "../components/CompactList";
import { SystemdJournal } from "../components/SystemdJournal";
import type { SystemdActionRequestDto, SystemdServiceDto } from "../generated";

const REFRESH_MS = 10_000;
const PAGE_SIZE = 40;
const RUN_STATES: Record<string, string> = {
  active: "已启动",
  reloading: "重载中",
  refreshing: "刷新中",
  inactive: "已停止",
  failed: "失败",
  activating: "启动中",
  deactivating: "停止中",
  maintenance: "维护中",
};

const ACTION_TEXT = { start: "启动", stop: "停止" };

type Props = {
  nodeId: string;
  online: boolean;
  csrfToken: string;
  pageHidden: boolean;
  wsState: WsConnectionState;
  followJournal: FollowJournal;
  initialTarget?: { unit: string; showLogs: boolean };
};

function canRunAction(service: SystemdServiceDto, action: SystemdActionRequestDto["action"]) {
  if (!service.can_control) return false;
  if (action === "start") {
    return (service.active_state === "inactive" || service.active_state === "failed")
      && service.unit_file_state !== "masked" && service.unit_file_state !== "masked-runtime";
  }
  return ["active", "activating", "reloading", "refreshing"].includes(service.active_state);
}

function serviceStatus(service: SystemdServiceDto) {
  const state = service.active_state;
  return (
    <Tag tone={state === "active" ? "success" : state === "failed" ? "error" : undefined}>
      {RUN_STATES[state] ?? (state || "未知")}
    </Tag>
  );
}

export function SystemdServices({
  nodeId, online, csrfToken, pageHidden, wsState, followJournal, initialTarget,
}: Props) {
  const compact = useCompactLayout();
  const [services, setServices] = useState<SystemdServiceDto[]>([]);
  const [hasList, setHasList] = useState(false);
  const [loading, setLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const [nameFilter, setNameFilter] = useState(initialTarget?.unit ?? "");
  const [exactTarget, setExactTarget] = useState(initialTarget?.unit);
  const requestedJournal = useRef(initialTarget?.showLogs ? initialTarget.unit : undefined);
  const [stateFilter, setStateFilter] = useState("");
  const [tablePage, setTablePage] = useState(1);
  const [journalUnit, setJournalUnit] = useState<string | null>(null);
  const [pending, setPending] = useState<SystemdActionRequestDto | null>(null);
  const [running, setRunning] = useState(false);
  const [notice, setNotice] = useState<{ text: string; tone: "success" | "warning" | "error" } | null>(null);
  const actionRequest = useRef<AbortController | null>(null);

  useEffect(() => {
    if (!online || pageHidden || running) {
      setLoading(false);
      return;
    }
    const request = new AbortController();
    let timer: number | undefined;
    async function load() {
      setLoading(true);
      try {
        const result = await fetchSystemdServices(nodeId, request.signal);
        if (request.signal.aborted) return;
        setServices(result.services.sort((a, b) => a.name.localeCompare(b.name)));
        setHasList(true);
        setListError(null);
        const requested = requestedJournal.current;
        if (requested) {
          requestedJournal.current = undefined;
          const service = result.services.find((item) => item.name === requested);
          if (service?.can_log) {
            setJournalUnit(service.name);
          } else {
            setNotice({ tone: "warning", text: "无法打开该服务的日志，请核对服务状态和本机授权。" });
          }
        }
      } catch (error) {
        if (!request.signal.aborted) setListError(systemdErrorLabel(error));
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
  }, [nodeId, online, pageHidden, running, refresh]);

  useEffect(() => () => actionRequest.current?.abort(), []);

  const available = online && hasList && !loading && listError === null;
  const pendingService = pending && services.find((service) => service.name === pending.unit);
  const canConfirm = !!(available && pending && pendingService && canRunAction(pendingService, pending.action));

  async function confirmAction() {
    if (!canConfirm || !pending || actionRequest.current) return;
    const request = new AbortController();
    actionRequest.current = request;
    setRunning(true);
    setNotice(null);
    try {
      const result = await sendSystemdAction(nodeId, csrfToken, pending, request.signal);
      if (request.signal.aborted) return;
      const current = result.services.find((service) => service.name === pending.unit);
      if (current) setServices((prev) => prev.map((service) => service.name === pending.unit ? current : service));
      setNotice({ text: `${pending.unit} 的${ACTION_TEXT[pending.action]}任务已完成。`, tone: "success" });
    } catch (error) {
      if (request.signal.aborted) return;
      const unknown = !(error instanceof ApiError) || error.status === 504 || error.message === "result_unknown";
      setNotice({
        text: `${pending.unit} · ${systemdErrorLabel(unknown ? "result_unknown" : error)}`,
        tone: unknown ? "warning" : "error",
      });
    } finally {
      actionRequest.current = null;
      if (!request.signal.aborted) {
        setPending(null);
        setRunning(false);
        setLoading(true);
        setRefresh((previous) => previous + 1);
      }
    }
  }

  const search = nameFilter.trim().toLowerCase();
  const visible = services.filter((service) =>
    (exactTarget ? service.name === exactTarget : service.name.toLowerCase().includes(search)) &&
    (!stateFilter || service.active_state === stateFilter),
  );
  const states = [...new Set([stateFilter, ...services.map((service) => service.active_state)])]
    .filter(Boolean).sort();
  const emptyText = !hasList && loading ? "正在查询系统服务…" :
    nameFilter || stateFilter ? "没有符合筛选条件的服务" : "没有系统服务";

  function actionButtons(service: SystemdServiceDto) {
    return (["start", "stop"] as const).map((action) => (
      <Button key={action} size="small" aria-label={`${ACTION_TEXT[action]} ${service.name}`}
        disabled={!available || running || !canRunAction(service, action)}
        onClick={() => setPending({ unit: service.name, action })}>
        {ACTION_TEXT[action]}
      </Button>
    ));
  }

  function logButton(service: SystemdServiceDto) {
    return (
      <Button size="small" aria-label={`查看日志 ${service.name}`} disabled={!available || !service.can_log}
        onClick={() => setJournalUnit(service.name)}>
        查看日志
      </Button>
    );
  }

  const columns: DataTableColumn<SystemdServiceDto>[] = [
    {
      title: "服务名称",
      dataIndex: "name",
      width: 230,
      render: (name: string) => <code className="mono-code">{name}</code>,
    },
    {
      title: "描述",
      dataIndex: "description",
      render: (description: string) => <span className="systemd-wrap">{description || "—"}</span>,
    },
    {
      title: "运行状态",
      dataIndex: "active_state",
      width: 140,
      render: (_state, service) => (
        <div className="cell-stack">
          <span>{serviceStatus(service)}</span>
          {service.sub_state && <span className="muted systemd-wrap">{service.sub_state}</span>}
        </div>
      ),
    },
    { title: "开机启动", dataIndex: "unit_file_state", width: 125, render: (state: string) => state || "—" },
    {
      title: "操作",
      key: "actions",
      width: 230,
      render: (_value, service) => (
        <div className="cell-stack">
          <div className="form-row">
            {actionButtons(service)}
            {logButton(service)}
          </div>
          {(!service.can_control || !service.can_log) && (
            <span className="muted">
              {[
                !service.can_control && "启停未授权",
                !service.can_log && "日志未授权",
              ].filter(Boolean).join(" · ")}
            </span>
          )}
        </div>
      ),
    },
  ];

  return (
    <section className="systemd-stack" aria-label="节点系统服务">
      <div className="topbar ops-lookup">
        <div className="topbar-group">
          <Input
            className="ops-search"
            aria-label="搜索服务名称"
            placeholder="搜索服务名称"
            value={nameFilter}
            onChange={(event) => {
              requestedJournal.current = undefined;
              setExactTarget(undefined);
              setNameFilter(event.target.value);
              setTablePage(1);
            }}
          />
          <select
            aria-label="筛选服务运行状态"
            className="detail-select"
            value={stateFilter}
            onChange={(event) => {
              setStateFilter(event.target.value);
              setTablePage(1);
            }}
          >
            <option value="">全部状态</option>
            {states.map((state) => <option key={state} value={state}>{RUN_STATES[state] ?? state}</option>)}
          </select>
        </div>
        <div className="topbar-group">
          {hasList && <span className="muted tabular">{visible.length} / {services.length} 项服务</span>}
          <Button
            size="small"
            loading={loading}
            disabled={!online || running}
            onClick={() => setRefresh((previous) => previous + 1)}
          >
            刷新服务
          </Button>
        </div>
      </div>
      {!online && <Alert tone="info" title="节点离线，暂时无法获取系统服务。" />}
      {online && listError && <Alert tone="warning" title={listError} />}
      {notice && <Alert tone={notice.tone} title={notice.text} />}
      {(hasList || loading) && (
        compact ? (
          <CompactList rows={visible} rowKey={(service) => service.name} page={tablePage} onPageChange={setTablePage}
            pageSize={PAGE_SIZE} emptyText={emptyText}
            render={(service) => (
              <CompactRow label={<code>{service.name}</code>} badge={serviceStatus(service)}
                details={
                  <CompactDetails fields={[
                    ["描述", service.description],
                    ["运行子状态", service.sub_state],
                    ["开机启动", service.unit_file_state],
                  ]}>
                    {service.can_control
                      ? <div className="form-row">{actionButtons(service)}</div>
                      : <p className="muted">启停未授权</p>}
                  </CompactDetails>
                }>
                <div className="form-row">
                  {logButton(service)}
                  {!service.can_log && <span className="muted">日志未授权</span>}
                </div>
              </CompactRow>
            )} />
        ) : <DataTable<SystemdServiceDto>
          rowKey="name"
          size="small"
          columns={columns}
          dataSource={visible}
          loading={loading && !hasList}
          locale={{ emptyText }}
          pagination={{
            current: tablePage,
            onPageChange: setTablePage,
            pageSize: PAGE_SIZE,
            hideOnSinglePage: true,
            showSizeChanger: false,
            size: "sm",
          }}
          scroll={{ x: 920 }}
        />
      )}
      <Dialog
        open={pending !== null}
        onOpenChange={(open) => {
          if (!open && !actionRequest.current) setPending(null);
        }}
        title={pending ? `确认${ACTION_TEXT[pending.action]}服务` : "确认服务操作"}
        description={pending && (
          <span className="systemd-wrap">节点 {nodeId} · {pending.unit}</span>
        )}
        footer={
          <div className="form-row">
            <Button disabled={running} onClick={() => setPending(null)}>取消</Button>
            <Button
              tone={pending?.action === "stop" ? "danger" : "accent"}
              loading={running}
              disabled={!canConfirm || running}
              onClick={() => void confirmAction()}
            >
              {pending ? `确认${ACTION_TEXT[pending.action]}` : "确认"}
            </Button>
          </div>
        }
      />
      {journalUnit && (
        <SystemdJournal
          key={journalUnit}
          nodeId={nodeId}
          unit={journalUnit}
          online={online}
          pageHidden={pageHidden}
          wsState={wsState}
          followJournal={followJournal}
          onClose={() => setJournalUnit(null)}
        />
      )}
    </section>
  );
}
