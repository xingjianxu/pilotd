import { useEffect, useRef, useState, type FormEvent } from "react";
import { Alert, Button, Input, Tag } from "@bixlab/mtone";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { ApiError, requestJson } from "../api/client";
import type { TerminalInfoDto, TerminalLoginDto, TerminalResizeDto } from "../generated";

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

export default function RemoteTerminal({ nodeId, csrfToken }: { nodeId: string; csrfToken: string }) {
  const path = `/api/v1/nodes/${encodeURIComponent(nodeId)}/terminal`;
  const [user, setUser] = useState("");
  const [notice, setNotice] = useState("正在检查终端权限…");
  const [phase, setPhase] = useState<"idle" | "connecting" | "ready" | "exited">("idle");
  const host = useRef<HTMLDivElement>(null);
  const session = useRef<{ close: (code: string) => void } | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    requestJson<TerminalInfoDto>(path, { signal: controller.signal }).then((info) => {
      setUser(info.user);
      setNotice("");
    }).catch((error) => {
      if (controller.signal.aborted) return;
      setNotice(error instanceof ApiError && error.status === 403
        ? "Hub 未为此节点配置远程终端。请先配置 SSH 账号和主机指纹。"
        : "节点未启用远程终端或暂不支持。请检查 Agent 版本和本机 SSH 配置。");
    });
    return () => {
      controller.abort();
      session.current?.close("");
    };
  }, [path]);

  function connect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!host.current || session.current) return;
    const input = event.currentTarget.elements.namedItem("password") as HTMLInputElement;
    let password = input.value;
    if (!password) return;
    input.value = "";
    setPhase("connecting");
    setNotice("");
    const socket = new WebSocket(`wss://${location.host}${path}/ws`);
    socket.binaryType = "arraybuffer";
    const terminal = new Terminal({
      fontSize: 14, fontFamily: "ui-monospace, monospace", scrollback: 1500, cursorBlink: true,
      theme: { background: "#101720", foreground: "#ebf1f7", cursor: "#90e1ce" },
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    let ready = false;
    const observer = new ResizeObserver(() => fit.fit());
    function close(code: string) {
      if (session.current?.close !== close) return;
      session.current = null;
      password = "";
      observer.disconnect();
      terminal.dispose();
      socket.close();
      if (code) {
        setPhase("idle");
        setNotice(messages[code] ?? "连接中断，请检查节点状态后重新连接。");
      }
    }
    session.current = { close };
    socket.onopen = () => {
      if (!host.current || session.current?.close !== close) return;
      terminal.open(host.current);
      fit.fit();
      const login: TerminalLoginDto = { csrf_token: csrfToken, password, cols: terminal.cols, rows: terminal.rows };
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
      if (data === "ready" && host.current) {
        ready = true;
        setPhase("ready");
        observer.observe(host.current);
        terminal.focus();
      } else if (data instanceof ArrayBuffer) {
        terminal.write(new Uint8Array(data), () => {
          if (socket.readyState === WebSocket.OPEN) socket.send("ack");
        });
      } else if (data === "exited") {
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
    <section aria-label="远程终端">
      {user && <div className="section-header">
        <div className="topbar-group">
          <h3 className="section-title">{user}@{nodeId}</h3>
          <Tag>{({ ready: "已连接", connecting: "连接中…", idle: "SSH", exited: "已退出 · 只读" })[phase]}</Tag>
          <span className="muted">切换节点、离开终端页或 15 分钟无输入将断开</span>
        </div>
        {phase === "idle" ? (
          <form className="topbar-group" onSubmit={connect} autoComplete="off">
            <Input name="password" type="password" aria-label="SSH 口令" placeholder="SSH 口令" autoComplete="off" required />
            <Button type="submit">连接终端</Button>
          </form>
        ) : <Button onClick={() => session.current?.close("closed")}>{phase === "exited" ? "清除屏幕" : "断开连接"}</Button>}
      </div>}
      {notice && <Alert tone="info" title={notice} />}
      <div ref={host} hidden={phase === "idle"} style={{ height: "clamp(320px, 60vh, 960px)", padding: 12, background: "#101720", borderRadius: 6 }} />
    </section>
  );
}
