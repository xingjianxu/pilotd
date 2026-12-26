import { useEffect, useRef, useState } from "react";
import { Alert, Button, Dialog, Input } from "@bixlab/mtone";
import { ApiError } from "../api/client";
import { processErrorLabel, processQuery, type ProcessRow } from "../api/process";

const ACTIONS = {
  TERM: { label: "终止", effect: "请求进程正常退出。进程可以处理该信号，退出可能需要一些时间。" },
  KILL: { label: "强制终止", effect: "进程将被强制终止，尚未保存的数据可能丢失。" },
  STOP: { label: "挂起", effect: "进程会暂停运行并继续持有原有锁和资源。关闭页面后依然挂起。" },
  CONT: { label: "恢复运行", effect: "继续运行已挂起的进程。" },
} as const;

type Signal = keyof typeof ACTIONS;
type Props = { nodeId: string; session: string; row: ProcessRow; present: boolean; active: boolean; csrfToken: string };
type Prepared = {
  ticket: string;
  expires_in_ms: number;
  pid: number;
  start_ticks: string;
  name: string;
  uid: number;
  signal: Signal;
};
type Confirmation = Prepared & { expiresAt: number };
type Outcome = "sent" | "exited" | "stopped" | "continued";
type Notice = { title: string; tone: "success" | "warning" | "error" };

const outcomeLabel: Readonly<Record<Outcome, string>> = {
  sent: "信号已发送，等待进程状态变化。",
  exited: "已观察到目标退出。",
  stopped: "已观察到目标挂起。",
  continued: "已观察到目标恢复运行。",
};

function actionErrorLabel(error: unknown): string {
  const code = error instanceof ApiError ? error.message : "";
  switch (code) {
    case "protected": return "该进程受保护，无法在此发送信号。";
    case "managed": return "此进程由 systemd 管理，请在系统服务中操作。";
    case "target_changed": return "目标已退出或身份已变化，请刷新后重新选择。";
    case "ticket_expired": return "确认已失效，请重新核对目标。";
    case "invalid_request": return "进程操作请求无效。";
    default: return processErrorLabel(error);
  }
}

function unknownResult(error: unknown): boolean {
  return !(error instanceof ApiError)
    || error.status === 401
    || error.status >= 500
    || ["offline", "timeout", "unavailable", "result_unknown"].includes(error.message);
}

export function ProcessActions(props: Props) {
  const { active, nodeId, session, row } = props;
  if (!active) return <small className="muted">恢复实时查看后可执行进程操作。</small>;
  if (row.is_agent || row.pid <= 1) {
    return <small className="muted">该进程受保护，无法在此发送信号。</small>;
  }
  if (row.unit) return <small className="muted">此进程由 systemd 管理，请在系统服务中操作。</small>;
  return <ActiveProcessActions key={JSON.stringify([nodeId, session, row.pid, row.start_ticks])} {...props} />;
}

function ActiveProcessActions({ nodeId, session, row, csrfToken, present: listed }: Props) {
  const present = listed && row.state !== "Z";
  const { pid, start_ticks } = row;
  const [available, setAvailable] = useState<Signal[]>([]);
  const [permissionNotice, setPermissionNotice] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [confirmation, setConfirmation] = useState<Confirmation | null>(null);
  const [typedPid, setTypedPid] = useState("");
  const [remainingMs, setRemainingMs] = useState(0);
  const [running, setRunning] = useState(false);
  const flight = useRef<AbortController | null>(null);
  const ticket = useRef<Confirmation | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    const target = { pid, start_ticks, session };
    function checkPermissions() {
      void processQuery<{ signals: Signal[] }>(
        nodeId, { ...target, scope: "permissions" }, csrfToken, controller.signal,
      ).then(result => {
        if (controller.signal.aborted) return;
        setAvailable(result.signals.filter(signal => Object.hasOwn(ACTIONS, signal)));
        setPermissionNotice(result.signals.length ? null : "Agent 未授权适用于当前状态的信号。");
      }).catch(error => {
        if (controller.signal.aborted) return;
        setAvailable([]);
        setPermissionNotice(actionErrorLabel(error));
      });
    }
    checkPermissions();
    return () => {
      controller.abort();
      flight.current?.abort();
      const current = ticket.current;
      ticket.current = null;
      if (current) {
        void processQuery(nodeId, {
          ...target, scope: "cancel", signal: current.signal, ticket: current.ticket,
        }, csrfToken).catch(() => undefined);
      }
    };
  }, [nodeId, pid, start_ticks, session, csrfToken]);

  useEffect(() => {
    if (!confirmation) return;
    const update = () => setRemainingMs(Math.max(0, confirmation.expiresAt - performance.now()));
    update();
    const interval = window.setInterval(update, 200);
    return () => window.clearInterval(interval);
  }, [confirmation]);

  const target = { pid, start_ticks, session };

  function beginRequest() {
    if (flight.current || document.hidden) return null;
    const controller = new AbortController();
    flight.current = controller;
    setRunning(true);
    return controller;
  }

  async function prepare(signal: Signal) {
    if (!present || ticket.current || !available.includes(signal)) return;
    const controller = beginRequest();
    if (!controller) return;
    setTypedPid("");
    setNotice(null);
    const started = performance.now();
    try {
      const result = await processQuery<Prepared>(
        nodeId, { ...target, scope: "prepare", signal }, csrfToken, controller.signal,
      );
      if (controller.signal.aborted) return;
      if (result.pid !== pid || result.start_ticks !== start_ticks || result.signal !== signal) {
        setNotice({ tone: "error", title: "Agent 返回的目标与当前选择不一致。" });
        return;
      }
      const frozen = { ...result, expiresAt: started + result.expires_in_ms };
      ticket.current = frozen;
      setConfirmation(frozen);
    } catch (error) {
      if (!controller.signal.aborted) setNotice({ tone: "error", title: actionErrorLabel(error) });
    } finally {
      flight.current = null;
      if (!controller.signal.aborted) setRunning(false);
    }
  }

  function release(current: Confirmation) {
    return processQuery(nodeId, {
      ...target, scope: "cancel", signal: current.signal, ticket: current.ticket,
    }, csrfToken).catch(() => undefined);
  }

  function dismiss() {
    if (flight.current) return;
    const current = ticket.current;
    ticket.current = null;
    setConfirmation(null);
    if (current) void release(current);
  }

  // A disappearing target cancels uncommitted tickets. An operation already
  // sent keeps observing its original pidfd even after the row disappears.
  useEffect(() => {
    if (!present && confirmation) dismiss();
  }, [present, confirmation]);

  async function commit() {
    const current = ticket.current;
    if (!present || !current || performance.now() >= current.expiresAt
      || (current.signal === "KILL" && typedPid.trim() !== String(current.pid))) return;
    const controller = beginRequest();
    if (!controller) return;
    setConfirmation(null);
    const request = { ...target, signal: current.signal, ticket: current.ticket };
    try {
      await processQuery(nodeId, { ...request, scope: "commit" }, csrfToken, controller.signal);
      if (controller.signal.aborted) return;
      setNotice({ tone: "success", title: outcomeLabel.sent });
      const stopAt = performance.now() + 5_000;
      while (!controller.signal.aborted && performance.now() < stopAt) {
        try {
          const result = await processQuery<{ status: Outcome }>(
            nodeId, { ...request, scope: "observe" }, csrfToken, controller.signal,
          );
          if (controller.signal.aborted) return;
          if (result.status !== "sent") {
            const label = outcomeLabel[result.status];
            setNotice({ tone: "success", title: label });
            if (result.status === "exited") setAvailable([]);
            if (result.status === "stopped" || result.status === "continued") {
              const permissions = await processQuery<{ signals: Signal[] }>(
                nodeId, { ...target, scope: "permissions" }, csrfToken, controller.signal,
              ).catch(() => null);
              if (!controller.signal.aborted && permissions) {
                setAvailable(permissions.signals.filter(signal => Object.hasOwn(ACTIONS, signal)));
              }
            }
            return;
          }
        } catch {
          break;
        }
        await new Promise(resolve => window.setTimeout(resolve, 500));
      }
      if (!controller.signal.aborted) {
        setNotice({ tone: "warning", title: "信号已发送，尚未确认进程状态，请查看当前进程。" });
      }
    } catch (error) {
      if (!controller.signal.aborted) {
        const unknown = unknownResult(error);
        setNotice({
          tone: unknown ? "warning" : "error",
          title: unknown ? "操作结果未知，请刷新并核对目标状态。" : actionErrorLabel(error),
        });
      }
    } finally {
      flight.current = null;
      ticket.current = null;
      if (!controller.signal.aborted) {
        setRunning(false);
        void release(current);
      }
    }
  }

  return (
    <section aria-label="进程操作">
      {listed && row.state === "Z" && <p className="muted">进程已退出，等待父进程回收。</p>}
      {present && permissionNotice && <p className="muted">{permissionNotice}</p>}
      <div className="form-row">
        {present && available.map(signal => (
          <Button key={signal} disabled={running || confirmation !== null}
            tone={signal === "TERM" || signal === "KILL" ? "danger" : "neutral"}
            onClick={() => void prepare(signal)}>
            {ACTIONS[signal].label}
          </Button>
        ))}
      </div>
      {notice && <Alert tone={notice.tone} title={notice.title} />}
      <Dialog
        open={present && confirmation !== null}
        onOpenChange={open => { if (!open) dismiss(); }}
        title={confirmation ? `确认${ACTIONS[confirmation.signal].label}进程` : "确认进程操作"}
        description={confirmation && (
          <span className="systemd-wrap">
            节点 {nodeId} · {confirmation.name} · PID {confirmation.pid} · UID {confirmation.uid}
            <br />
            启动标识 {confirmation.start_ticks} · SIG{confirmation.signal}
          </span>
        )}
        footer={confirmation && (
          <div className="form-row">
            <Button onClick={dismiss}>取消</Button>
            <Button
              tone={confirmation.signal === "TERM" || confirmation.signal === "KILL" ? "danger" : "accent"}
              disabled={!present || running || remainingMs <= 0 ||
                (confirmation.signal === "KILL" && typedPid.trim() !== String(confirmation.pid))}
              onClick={() => void commit()}
            >
              确认{ACTIONS[confirmation.signal].label}
            </Button>
          </div>
        )}
      >
        {confirmation && (
          <>
            <p>{ACTIONS[confirmation.signal].effect}</p>
            <p className="muted">{remainingMs > 0 ? `${Math.ceil(remainingMs / 1000)} 秒内确认` : "确认已失效"}</p>
            {confirmation.signal === "KILL" && (
              <label>
                输入目标 PID 确认
                <Input value={typedPid} inputMode="numeric" onChange={event => setTypedPid(event.target.value)} />
              </label>
            )}
          </>
        )}
      </Dialog>
    </section>
  );
}
