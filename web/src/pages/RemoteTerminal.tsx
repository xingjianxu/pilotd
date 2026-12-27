import { useEffect, useRef, useState, type FormEvent } from "react";
import { Alert, Button, Dialog, Input, Tag } from "@bixlab/mtone";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import "../fonts/terminal.css";
import { ApiError, requestJson } from "../api/client";
import type { ShellLoginDto, TerminalInfoDto, TerminalLoginDto, TerminalResizeDto } from "../generated";

const fallbackFont = "ui-monospace, monospace";
const mapleFont = '"Maple Mono NF CN"';
const terminalFont = `${mapleFont}, ${fallbackFont}`;

const messages: Record<string, string> = {
  auth: "SSH 认证失败，请检查账号口令和节点的登录策略。",
  host_key: "SSH 主机密钥不匹配，已阻止登录。请联系管理员核实指纹。",
  ssh: "无法建立 SSH 连接，请检查节点本机 SSH 服务。",
  busy: "节点已有终端会话，请稍后重试。",
  limited: "连接次数过多，请一分钟后重试。",
  unavailable: "终端通道暂不可用，请稍后重新连接。",
  denied: "会话校验失败，请重新登录。",
  expired: "监控会话已结束。",
  pty: "SSH 服务拒绝分配交互终端。",
  idle: "15 分钟未输入，终端已断开。",
  slow: "数据处理超时，终端已断开。",
  timeout: "连接超时，请检查节点状态。",
  closed: "终端已断开。",
};

const shellMessages: Record<string, string> = {
  missing: "节点没有安装 Zellij。请安装后重新连接。",
  account: "Shell 服务未配置可登录的普通用户，请检查本机服务配置。",
  pty: "无法启动 Zellij，请检查节点的 Shell 服务和用户配置。",
  unavailable: "无法连接节点的 Shell 服务，请检查 pilotd-shell.socket 和 Agent 状态。",
  closed: "已断开连接，Zellij 会话仍在节点上运行。",
  ended: "已结束 Zellij 会话。重新连接将创建新会话。",
  end_failed: "未能确认会话已结束，请重新连接检查。",
  exited: "Zellij 客户端已退出。",
};

interface Props {
  nodeId: string;
  csrfToken: string;
  shell: boolean;
  online: boolean;
}

export default function RemoteTerminal({ nodeId, csrfToken, shell, online }: Props) {
  const path = `/api/v1/nodes/${encodeURIComponent(nodeId)}/${shell ? "shell" : "terminal"}`;
  const [user, setUser] = useState("");
  const [notice, setNotice] = useState("正在检查终端权限…");
  const [phase, setPhase] = useState<"idle" | "connecting" | "ready" | "exited" | "ending">("idle");
  const [confirmEnd, setConfirmEnd] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [checking, setChecking] = useState(true);
  const host = useRef<HTMLDivElement>(null);
  const session = useRef<{ close: (code: string) => void; end: () => void } | null>(null);
  const attach = useRef(online);

  useEffect(() => {
    if (!online) {
      attach.current = false;
      setPhase("idle");
      setUser("");
      setConfirmEnd(false);
      setChecking(false);
      setNotice("节点离线，无法连接终端。");
      return;
    }
    const controller = new AbortController();
    setChecking(true);
    requestJson<TerminalInfoDto | { session: string }>(path, { signal: controller.signal }).then((info) => {
      if (controller.signal.aborted) return;
      setChecking(false);
      setNotice("");
      if (shell && attach.current && "session" in info) {
        attach.current = false;
        connect("");
      } else if (!shell && "user" in info) {
        setUser(info.user);
      }
    }).catch((error) => {
      if (controller.signal.aborted) return;
      setChecking(false);
      const disabled = error instanceof ApiError && error.status === 403;
      if (shell) {
        setNotice(disabled ? "Hub 未授权此节点使用 Shell，请检查 auth.shell_nodes。"
          : "节点暂不支持 Shell，请检查本机 pilotd-shell.socket、Agent 版本和 allow_shell 策略。");
      } else {
        setNotice(disabled ? "Hub 未为此节点配置远程终端。请先配置 SSH 账号和主机指纹。"
          : "节点未启用远程终端或暂不支持。请检查 Agent 版本和本机 SSH 配置。");
      }
    });
    return () => {
      controller.abort();
      session.current?.close("");
    };
  }, [path, online, attempt]);

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const input = event.currentTarget.elements.namedItem("password") as HTMLInputElement;
    if (!input.value) return;
    connect(input.value);
    input.value = "";
  }

  function connect(password: string) {
    if (!online || !host.current || session.current) return;
    setPhase("connecting");
    setNotice("");
    const socket = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}${path}/ws`);
    socket.binaryType = "arraybuffer";
    const terminal = new Terminal({
      fontSize: 14, fontFamily: fallbackFont, scrollback: 1500, cursorBlink: true,
      theme: { background: "#101720", foreground: "#ebf1f7", cursor: "#90e1ce" },
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    let ready = false;
    const observer = new ResizeObserver(() => fit.fit());
    const font = `${terminal.options.fontSize}px ${mapleFont}`;
    function onFontsLoaded() {
      if (!document.fonts.check(font, "中")) return;
      document.fonts.removeEventListener("loadingdone", onFontsLoaded);
      // xterm caches fallback glyph widths. Changing the family invalidates that cache.
      terminal.options.fontFamily = fallbackFont;
      terminal.options.fontFamily = terminalFont;
    }
    function close(code: string) {
      if (session.current?.close !== close) return;
      session.current = null;
      password = "";
      document.fonts.removeEventListener("loadingdone", onFontsLoaded);
      observer.disconnect();
      terminal.dispose();
      socket.close();
      if (code) {
        setPhase("idle");
        setConfirmEnd(false);
        setNotice((shell ? shellMessages[code] : undefined) ?? messages[code] ?? "连接中断，请检查节点状态后重新连接。");
      }
    }
    session.current = { close, end: () => {
      if (!shell || !ready || socket.readyState !== WebSocket.OPEN) return;
      setConfirmEnd(false);
      ready = false;
      setPhase("ending");
      socket.send("end");
    } };
    socket.onopen = () => {
      if (!host.current || session.current?.close !== close) return;
      terminal.open(host.current);
      fit.fit();
      const size = { csrf_token: csrfToken, cols: terminal.cols, rows: terminal.rows };
      const login: ShellLoginDto | TerminalLoginDto = shell ? size : { ...size, password };
      socket.send(JSON.stringify(login));
      password = "";
    };
    terminal.onData((text) => {
      if (!ready || socket.readyState !== WebSocket.OPEN) return;
      const data = new TextEncoder().encode(text);
      if (socket.bufferedAmount + data.length > 256 * 1024) return close("slow");
      for (let i = 0; i < data.length; i += 16384) socket.send(data.subarray(i, i + 16384));
    });
    terminal.onResize(({ cols, rows }) => {
      if (ready && socket.readyState === WebSocket.OPEN) {
        socket.send(JSON.stringify({ cols, rows } satisfies TerminalResizeDto));
      }
    });
    socket.onmessage = ({ data }) => {
      if (session.current?.close !== close) return;
      if ((shell ? typeof data === "string" && data.startsWith("ready:") : data === "ready") && host.current) {
        if (shell) setUser(data.slice(6));
        ready = true;
        setPhase("ready");
        observer.observe(host.current);
        terminal.focus();
        // Switch only after loading so xterm measures the real cell size. Never delay the PTY.
        document.fonts.load(font, "M").then((faces) => {
          if (!faces.length || session.current?.close !== close || !ready) return;
          if (!document.fonts.check(font, "中")) document.fonts.addEventListener("loadingdone", onFontsLoaded);
          terminal.options.fontFamily = terminalFont;
          fit.fit();
        }, () => { /* Keep the system monospace font if the download fails. */ });
      } else if (data instanceof ArrayBuffer) {
        terminal.write(new Uint8Array(data), () => {
          if (socket.readyState === WebSocket.OPEN) socket.send("ack");
        });
      } else if (!shell && data === "exited") {
        ready = false;
        terminal.options.disableStdin = true;
        terminal.options.cursorBlink = false;
        socket.onclose = null;
        socket.close();
        setPhase("exited");
      } else {
        close(data);
      }
    };
    socket.onclose = () => close("lost");
  }

  return (
    <section aria-label={shell ? "Shell" : "远程终端"}>
      {(shell || user) && <div className="section-header">
        <div className="topbar-group">
          <h3 className="section-title">{user ? `${user}@${nodeId}` : nodeId}</h3>
          {shell && <Tag>Zellij · pilotd</Tag>}
          <Tag>{({ ready: "已连接", connecting: "连接中…", ending: "正在结束…",
            idle: shell ? (checking ? "检查中…" : "未连接") : "SSH", exited: "已退出 · 只读" })[phase]}</Tag>
          <span className="muted">{shell
            ? "离开页面或 15 分钟无输入将断开连接，后台会话保留"
            : "切换节点、离开终端页或 15 分钟无输入将断开"}</span>
        </div>
        {phase === "idle" ? shell ? (
          <Button disabled={!online || checking} onClick={() => {
            attach.current = true;
            setAttempt((value) => value + 1);
          }}>重新连接</Button>
        ) : (
          <form className="topbar-group" onSubmit={submit} autoComplete="off">
            <Input name="password" type="password" aria-label="SSH 口令" placeholder="SSH 口令" autoComplete="off" required />
            <Button type="submit">连接终端</Button>
          </form>
        ) : (
          <div className="topbar-group">
            <Button disabled={phase === "ending"} onClick={() => session.current?.close("closed")}>
              {phase === "exited" ? "清除屏幕" : "断开连接"}
            </Button>
            {shell && phase === "ready" && <Button tone="danger" onClick={() => setConfirmEnd(true)}>结束会话</Button>}
          </div>
        )}
      </div>}
      {notice && <Alert tone="info" title={notice} />}
      <div ref={host} hidden={phase === "idle"} style={{ height: "clamp(320px, 60vh, 960px)", padding: 12, background: "#101720", borderRadius: 6 }} />
      {shell && <Dialog open={confirmEnd} onOpenChange={setConfirmEnd} title="结束 Zellij 会话？"
        description={`将关闭 ${user}@${nodeId} 的 pilotd 会话和所有窗格，正在运行的程序可能中止。只想离开时请选择断开连接。`}
        footer={<div className="form-row">
          <Button onClick={() => setConfirmEnd(false)}>取消</Button>
          <Button tone="danger" onClick={() => session.current?.end()}>确认结束</Button>
        </div>}
      />}
    </section>
  );
}
