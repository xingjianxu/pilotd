import { useCallback, useEffect, useRef, useState } from "react";
import { Button, Card, MtoneProvider, Tag } from "@bixlab/mtone";
import { fetchOverview, fetchSession, logout } from "./api/client";
import { PilotdWsClient, type WsConnectionState } from "./api/ws";
import type { SessionResponseDto, WsServerMessage } from "./generated";
import { ConfigSecurityPage } from "./pages/ConfigSecurityPage";
import { LoginPage } from "./pages/LoginPage";
import { OverviewPage } from "./pages/OverviewPage";
import { TokensPage } from "./pages/TokensPage";
import {
  applyDelta,
  applySnapshot,
  formatBytes,
  initialOverviewState,
  type OverviewState,
} from "./stores/overviewStore";

type ActiveTab = "overview" | "config" | "tokens";

declare global {
  interface Window {
    __PILOTD_APP__?: {
      reconnectWs: () => void;
      getOverviewState: () => OverviewState;
      getWsState: () => WsConnectionState;
    };
  }
}

export default function App() {
  const [theme, setTheme] = useState<"light" | "dark">("light");
  const [checkingAuth, setCheckingAuth] = useState(true);
  const [session, setSession] = useState<SessionResponseDto | null>(null);
  const [activeTab, setActiveTab] = useState<ActiveTab>("overview");
  const [wsState, setWsState] = useState<WsConnectionState>("closed");
  const [overview, setOverview] = useState<OverviewState>(() => initialOverviewState());

  const wsRef = useRef<PilotdWsClient | null>(null);
  const overviewRef = useRef(overview);
  overviewRef.current = overview;
  const wsStateRef = useRef(wsState);
  wsStateRef.current = wsState;

  useEffect(() => {
    let alive = true;
    fetchSession()
      .then((s) => {
        if (alive) setSession(s);
      })
      .catch(() => {
        if (alive) setSession(null);
      })
      .finally(() => {
        if (alive) setCheckingAuth(false);
      });
    return () => {
      alive = false;
    };
  }, []);

  const handleWsMessage = useCallback((msg: WsServerMessage) => {
    if (msg.type === "snapshot") {
      setOverview((prev) => applySnapshot(prev, msg.snapshot));
    } else if (msg.type === "delta") {
      setOverview((prev) =>
        applyDelta(prev, msg.server_time_ms, msg.node, msg.points, msg.storage),
      );
    }
  }, []);

  useEffect(() => {
    if (!session) {
      wsRef.current?.close();
      wsRef.current = null;
      return;
    }

    // Fetch initial REST overview immediately while WebSocket connects.
    fetchOverview()
      .then((snap) => setOverview((prev) => applySnapshot(prev, snap)))
      .catch(() => {});

    const client = new PilotdWsClient({
      onState: setWsState,
      onMessage: handleWsMessage,
    });
    wsRef.current = client;
    client.connect();

    return () => {
      client.close();
      if (wsRef.current === client) {
        wsRef.current = null;
      }
    };
  }, [session, handleWsMessage]);

  useEffect(() => {
    window.__PILOTD_APP__ = {
      reconnectWs: () => wsRef.current?.reconnectNow(),
      getOverviewState: () => overviewRef.current,
      getWsState: () => wsStateRef.current,
    };
  }, []);

  const handleLogout = async () => {
    if (session) {
      try {
        await logout(session.csrf_token);
      } catch {
        // clear local session regardless
      }
    }
    wsRef.current?.close();
    setSession(null);
    setOverview(initialOverviewState());
  };

  if (checkingAuth) {
    return (
      <MtoneProvider theme={theme}>
        <div className="login-shell">
          <span className="muted">正在检查会话...</span>
        </div>
      </MtoneProvider>
    );
  }

  if (!session) {
    return (
      <MtoneProvider theme={theme}>
        <LoginPage onLoggedIn={setSession} />
      </MtoneProvider>
    );
  }

  const wsLabel =
    wsState === "connected"
      ? "WS 已连接"
      : wsState === "reconnecting"
        ? "WS 重连中"
        : wsState === "connecting"
          ? "WS 连接中"
          : "WS 离线";

  return (
    <MtoneProvider theme={theme}>
      <div className="app-shell">
        <Card>
          <div className="topbar">
            <div className="topbar-group">
              <h1 className="brand-title">pilotd</h1>
              <Button
                size="small"
                onClick={() => setActiveTab("overview")}
                aria-pressed={activeTab === "overview"}
              >
                多节点总览
              </Button>
              <Button
                size="small"
                onClick={() => setActiveTab("config")}
                aria-pressed={activeTab === "config"}
              >
                节点配置
              </Button>
              <Button
                size="small"
                onClick={() => setActiveTab("tokens")}
                aria-pressed={activeTab === "tokens"}
              >
                节点 Token
              </Button>
            </div>
            <div className="topbar-group tabular">
              <Tag data-testid="ws-state-tag">{wsLabel}</Tag>
              {overview.storage && (
                <Tag>
                  {overview.storage.storage_ok
                    ? `SQLite ${formatBytes(overview.storage.db_size_bytes)} · ${overview.storage.committed_batches} 批`
                    : `存储异常 (${overview.storage.write_errors})`}
                </Tag>
              )}
              <Button
                size="small"
                onClick={() => setTheme((t) => (t === "light" ? "dark" : "light"))}
              >
                {theme === "light" ? "深色" : "浅色"}
              </Button>
              <Button size="small" onClick={() => void handleLogout()}>
                登出
              </Button>
            </div>
          </div>
        </Card>

        {activeTab === "overview" ? (
          <OverviewPage overview={overview} theme={theme} />
        ) : activeTab === "config" ? (
          <ConfigSecurityPage csrfToken={session.csrf_token} />
        ) : (
          <TokensPage csrfToken={session.csrf_token} />
        )}
      </div>
    </MtoneProvider>
  );
}
