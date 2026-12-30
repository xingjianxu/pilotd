import { useEffect, useRef, useState } from "react";
import { Alert, Button, Dialog, Tag } from "@bixlab/mtone";
import { ApiError, requestJson } from "../api/client";
import {
  candidate, FirewallChanges, FirewallEditorFields, invalidConfig, makeDraft,
  type Draft, type FirewallConfig,
} from "./FirewallEditorFields";
import "./FirewallEditor.css";

type Pending = { confirm_by: number; seconds_remaining?: number };
type AuditCounts = { [K in keyof FirewallConfig]: number };
type AuditEvent = { action: string; at: number; source?: string; before?: AuditCounts; after?: AuditCounts };
export type FirewallManagementStatus = {
  enabled: true;
  config: FirewallConfig;
  pending: Pending | null;
  backup_available: boolean;
  missing?: boolean;
  audit: AuditEvent[];
  error?: string;
} | { enabled: false; error: string };

type Props = {
  nodeId: string;
  csrfToken: string;
  status: FirewallManagementStatus | null;
  active: boolean;
  onRefresh: () => void;
};

type Request =
  | { action: "preview"; config: FirewallConfig; recreate?: boolean }
  | { action: "restore" }
  | { action: "apply" | "confirm" | "rollback"; ticket: string };
type PreviewReply = {
  ticket: string;
  expires_at: number;
  seconds_remaining?: number;
  ruleset: string;
  config: FirewallConfig;
};
type Preview = PreviewReply & { deadline: number; baseline: string; restore: boolean };
type ApplyReply = Pending & { ticket: string; management: FirewallManagementStatus };
type Trial = Pending & { ticket: string; deadline: number };
type Notice = { tone: "success" | "error"; message: string };

const errorText: Record<string, string> = {
  denied: "此节点未授权规则管理，或当前会话不能执行此操作。",
  permission_denied: "Agent 缺少访问 nftables 的内核权限。",
  unsupported: "节点缺少规则管理所需的 nftables 支持。",
  unavailable: "托管规则服务未能启动。请检查节点的 Agent 状态。",
  invalid_request: "配置未通过校验。请检查地址与协议、接口名称、端口和重复项目。",
  stale: "节点规则或会话已变化，请重新读取配置并预览。",
  expired: "确认凭据已过期，请刷新节点状态。",
  conflict: "规则或事务状态发生冲突。请刷新状态并检查本机规则。",
  busy: "Agent 正在处理其他请求，请稍后再试。",
  offline: "节点离线。重新连接后请刷新节点状态。",
  stale_connection: "节点连接已变化，请刷新状态。",
};

const auditText: Record<string, string> = {
  apply_started: "准备试应用",
  applied: "试应用",
  apply_failed: "试应用未确认成功",
  confirmed: "确认保留",
  rolled_back: "恢复上一版",
  recovered: "启动恢复",
  rollback_failed: "回滚失败",
};

function deadline(started: number, secondsRemaining: number | undefined, end: number) {
  return started + 1000 * (secondsRemaining ?? Math.max(0, end - Date.now() / 1000));
}

const auditCountLabels: Record<keyof AuditCounts, string> = {
  rules: "规则", forwards: "转发", allowlist: "白名单", denylist: "黑名单",
};

function auditChanges(before: AuditCounts, after: AuditCounts) {
  return (Object.keys(auditCountLabels) as (keyof AuditCounts)[])
    .filter(key => before[key] !== after[key])
    .map(key => `${auditCountLabels[key]} ${before[key]} → ${after[key]}`).join(" · ");
}

function Audit({ audit }: { audit: AuditEvent[] }) {
  return <details className="firewall-editor-audit">
    <summary>变更审计 · {audit.length} 条</summary>
    {audit.length === 0 ? <p className="muted">暂无变更记录。</p> : <ol>
      {[...audit].reverse().map(({ action, at, source, before, after }, index) => {
        const time = new Date(at * 1000);
        const changes = before && after && auditChanges(before, after);
        const origin = source === "backup" ? "备份" : source === "editor" ? "规则编辑" : undefined;
        return <li key={index}>
          <time dateTime={time.toISOString()}>{time.toLocaleString()}</time>
          {auditText[action] ?? action}{origin && <span className="muted"> · {origin}</span>}
          {changes && <div className="muted">{changes}</div>}
        </li>;
      })}
    </ol>}
  </details>;
}

export function FirewallEditor(props: Props) {
  return <Editor key={props.nodeId} {...props} />;
}

function Editor({ nodeId, csrfToken, status, active, onRefresh }: Props) {
  const [draft, setDraft] = useState<{ baseline: string; value: Draft } | null>(null);
  const [localStatus, setLocalStatus] = useState<{ forSnapshot: Props["status"]; value: FirewallManagementStatus }>();
  const [preview, setPreview] = useState<Preview>();
  const [trial, setTrial] = useState<Trial>();
  const [confirmation, setConfirmation] = useState<"confirm" | "rollback">();
  const [running, setRunning] = useState<Request["action"]>();
  const [notice, setNotice] = useState<Notice>();
  const [needsRefresh, setNeedsRefresh] = useState<{ before: Props["status"] }>();
  const [now, setNow] = useState(() => performance.now());

  const rowId = useRef(0);
  const flight = useRef<AbortController>(null);
  const latestStatus = useRef(status);
  const refresh = useRef(onRefresh);
  useEffect(() => {
    latestStatus.current = status;
    refresh.current = onRefresh;
  }, [status, onRefresh]);
  useEffect(() => () => flight.current?.abort(), []);
  useEffect(() => {
    if (!active) {
      setPreview(undefined);
      setConfirmation(undefined);
    }
  }, [active]);

  const current = localStatus?.forSnapshot === status ? localStatus.value : status;
  const pending = current?.enabled ? current.pending : undefined;
  const ownTrial = pending && trial?.confirm_by === pending.confirm_by ? trial : undefined;
  const ticking = active && (preview != null || ownTrial != null);
  useEffect(() => {
    if (!ticking) return;
    setNow(performance.now());
    const id = window.setInterval(() => setNow(performance.now()), 250);
    return () => window.clearInterval(id);
  }, [ticking]);
  // Read back the node after the trial expires, even if the last visible snapshot
  // was taken before the watchdog ran.
  const remaining = ownTrial ? Math.max(0, Math.ceil((ownTrial.deadline - now) / 1000)) : undefined;
  useEffect(() => {
    if (active && ownTrial && remaining === 0) refresh.current();
  }, [active, ownTrial, remaining]);

  const baseline = JSON.stringify(current?.enabled ? [!!current.missing, current.config] : undefined);
  const draftStale = !!draft && draft.baseline !== baseline;
  const ready = active && !!current?.enabled && !current.error && needsRefresh?.before !== status;
  const disabled = !ready || running != null;
  const reviewed = preview && preview.baseline === baseline ? preview : undefined;
  const previewRemaining = reviewed ? Math.max(0, Math.ceil((reviewed.deadline - now) / 1000)) : 0;

  async function send<T>(request: Request, received: (reply: T, started: number) => void) {
    if (disabled || flight.current) return;
    const ctrl = new AbortController();
    flight.current = ctrl;
    setRunning(request.action);
    setNotice(undefined);
    const started = performance.now();
    try {
      const reply = await requestJson<T>(`/api/v1/nodes/${encodeURIComponent(nodeId)}/firewall`, {
        method: "POST",
        headers: { "X-CSRF-Token": csrfToken },
        body: JSON.stringify(request),
        signal: ctrl.signal,
        cache: "no-store",
      });
      if (!ctrl.signal.aborted) {
        setNow(performance.now());
        received(reply, started);
        if (request.action !== "preview" && request.action !== "restore") refresh.current();
      }
    } catch (error) {
      if (ctrl.signal.aborted) return;
      const code = error instanceof ApiError ? error.message : "";
      const mayHaveChanged = ["apply", "confirm", "rollback"].includes(request.action);
      setNotice({
        tone: "error",
        message: errorText[code] ?? (mayHaveChanged
          ? "无法确认操作结果。请先刷新并核对节点状态，未确认的变更将由 Agent 回滚。"
          : "暂时无法校验配置，请刷新并检查节点状态。"),
      });
      if (mayHaveChanged || code === "stale" || code === "conflict") {
        setNeedsRefresh({ before: latestStatus.current });
        refresh.current();
      }
      setPreview(undefined);
      setConfirmation(undefined);
    } finally {
      if (flight.current === ctrl) flight.current = null;
      if (!ctrl.signal.aborted) setRunning(undefined);
    }
  }

  function showPreview(request: Extract<Request, { action: "preview" | "restore" }>) {
    void send<PreviewReply>(request, (reply, started) => setPreview({
      ...reply,
      deadline: deadline(started, reply.seconds_remaining, reply.expires_at),
      baseline,
      restore: request.action === "restore",
    }));
  }

  function review() {
    if (!current?.enabled || (!draft && !current.missing) || draftStale || pending) return;
    const config = draft ? candidate(draft.value) : current.config;
    const error = invalidConfig(config);
    if (error) {
      setNotice({ tone: "error", message: error });
      return;
    }
    showPreview({ action: "preview", config, recreate: current.missing });
  }

  function apply() {
    if (!reviewed || pending || reviewed.deadline <= performance.now()) return;
    void send<ApplyReply>({ action: "apply", ticket: reviewed.ticket }, (reply, started) => {
      setPreview(undefined);
      setDraft(null);
      setTrial({
        ticket: reply.ticket,
        confirm_by: reply.confirm_by,
        deadline: deadline(started, reply.seconds_remaining, reply.confirm_by),
      });
      setLocalStatus({ forSnapshot: latestStatus.current, value: reply.management });
    });
  }

  function finish(action: "confirm" | "rollback") {
    if (!ownTrial || (action === "confirm" && ownTrial.deadline <= performance.now())) return;
    void send<{ management: FirewallManagementStatus }>({ action, ticket: ownTrial.ticket }, reply => {
      setConfirmation(undefined);
      setTrial(undefined);
      setLocalStatus({ forSnapshot: latestStatus.current, value: reply.management });
      setNotice({ tone: "success", message: action === "confirm" ? "已确认保留变更。" : "已恢复上一版。" });
    });
  }

  if (!current?.enabled) return current
    ? <Alert tone="error" title={errorText[current.error] ?? "托管规则服务暂不可用。请检查节点状态。"} />
    : <Alert tone="info" title={active ? "节点未授权防火墙管理。请由本机管理员启用。" : "等待节点提供最新的管理状态。"} />;

  return <section className="firewall-editor" aria-label="托管规则管理">
    <div className="firewall-editor-title">
      <h4>托管规则 · <code>inet pilotd</code></h4>
      {pending && <Tag tone="warning">待确认</Tag>}
    </div>
    {current.error && <Alert tone="error"
      title={errorText[current.error] ?? "托管配置暂不可用。请检查 Agent 的本机状态并刷新。"} />}
    {notice && <Alert tone={notice.tone} title={notice.message} />}
    {needsRefresh?.before === status && <div className="topbar-group firewall-editor-buttons">
      <Button onClick={onRefresh}>刷新管理状态</Button>
    </div>}
    {pending ? <>
      <Alert tone="warning" title="节点正在试运行变更，确认前请检查实际连通性。" />
      <p className="muted">{
        ownTrial ? remaining
          ? `还可确认 ${remaining} 秒，逾时由 Agent 恢复上一版。`
          : "确认期限已过，正在等待节点报告回滚结果。"
        : `确认截止 ${new Date(pending.confirm_by * 1000).toLocaleString()}，只有发起试应用的界面能保留变更，否则由 Agent 自动回滚。`
      }</p>
      {ownTrial && <div className="topbar-group firewall-editor-buttons">
        <Button tone="accent" disabled={disabled || !remaining}
          onClick={() => setConfirmation("confirm")}>保留变更</Button>
        <Button disabled={disabled}
          onClick={() => setConfirmation("rollback")}>恢复上一版</Button>
      </div>}
    </> : <>
      <p className="muted">变更仅作用于此节点的托管表。试应用后需要确认，未确认变更会自动回滚。</p>
      {current.missing && <Alert tone="warning" title="内核中缺少托管表。下方显示上次保留的配置，当前未生效。可预览后重建，超时将移除试建的表。" />}
      {draftStale && <Alert tone="warning" title="节点配置在编辑期间发生变化。请载入当前配置后重新编辑。" />}
      <FirewallEditorFields draft={draft?.value ?? makeDraft(current.config)}
        disabled={disabled || draftStale}
        nextId={() => ++rowId.current}
        change={value => {
          setDraft({ baseline, value });
          setPreview(undefined);
          setNotice(undefined);
        }} />
      <div className="topbar-group firewall-editor-buttons">
        <Button tone="accent" disabled={disabled || draftStale || (!draft && !current.missing)} onClick={review}>
          {running === "preview" ? "正在校验…" : current.missing ? "预览重建" : "校验并预览"}
        </Button>
        {draft && <Button disabled={running != null} onClick={() => {
          setDraft(null);
          setPreview(undefined);
          setNotice(undefined);
        }}>{draftStale ? "载入当前配置" : "放弃草稿"}</Button>}
        <Button disabled={disabled || current.missing || !current.backup_available} onClick={() => showPreview({ action: "restore" })}>
          预览备份
        </Button>
      </div>
    </>}
    <Audit audit={current.audit} />

    <Dialog open={active && !!reviewed && !pending}
      title={reviewed?.restore ? "预览防火墙备份" : "预览防火墙变更"}
      description={`节点 ${nodeId} · inet pilotd`}
      onOpenChange={open => { if (!open && !flight.current) setPreview(undefined); }}
      footer={<div className="topbar-group firewall-editor-buttons">
        <Button disabled={running != null} onClick={() => setPreview(undefined)}>取消</Button>
        <Button tone="danger" disabled={disabled || previewRemaining === 0} onClick={apply}>
          {running === "apply" ? "正在应用…" : "试应用"}
        </Button>
      </div>}>
      {reviewed && <div className="firewall-editor-preview firewall-editor-section">
        <Alert tone="warning" title="试应用会立即切换规则，可能影响正在使用的连接。" />
        <p className="muted">{previewRemaining > 0 ? `预览剩余 ${previewRemaining} 秒` : "预览已过期，请重新校验。"}</p>
        <FirewallChanges before={current.config} after={reviewed.config} />
        <details>
          <summary>查看生成的 nftables 配置</summary>
          <pre>{reviewed.ruleset}</pre>
        </details>
      </div>}
    </Dialog>

    <Dialog open={active && !!confirmation && !!ownTrial}
      title={confirmation === "rollback" ? "恢复防火墙配置？" : "保留防火墙变更？"}
      description={`节点 ${nodeId} · inet pilotd`}
      onOpenChange={open => { if (!open && !flight.current) setConfirmation(undefined); }}
      footer={<div className="topbar-group firewall-editor-buttons">
        <Button disabled={running != null} onClick={() => setConfirmation(undefined)}>取消</Button>
        <Button tone="danger" disabled={disabled || (confirmation === "confirm" && !remaining)}
          onClick={() => confirmation && finish(confirmation)}>
          {confirmation === "rollback" ? "确认恢复" : "确认保留"}
        </Button>
      </div>}>
      <p>{confirmation === "rollback" ? "结束试运行并恢复上一版托管配置。"
        : "请先验证管理入口与受影响业务。确认后，本次变更将持续生效，自动回滚计时结束。"}</p>
    </Dialog>
  </section>;
}
