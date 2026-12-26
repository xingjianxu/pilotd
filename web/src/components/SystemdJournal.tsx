import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Alert, Button, Drawer } from "@bixlab/mtone";
import { fetchSystemdLogs, systemdErrorLabel } from "../api/client";
import type { FollowJournal, WsConnectionState } from "../api/ws";
import type { JournalEntryDto } from "../generated";

const MAX_ENTRIES = 2000;
const LEVELS = ["紧急", "警报", "严重", "错误", "警告", "通知", "信息", "调试"];
const timeFormat = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  fractionalSecondDigits: 3,
  hour12: false,
});

type JournalPage = {
  entries: JournalEntryDto[];
  hasOlder: boolean;
  containsNewest: boolean;
};

type Props = {
  nodeId: string;
  unit: string;
  online: boolean;
  pageHidden: boolean;
  wsState: WsConnectionState;
  followJournal: FollowJournal;
  onClose: () => void;
};

function joinEntries(first: JournalEntryDto[], next: JournalEntryDto[]) {
  const seen = new Set<string>();
  return [...first, ...next].filter((entry) => {
    if (seen.has(entry.cursor)) return false;
    seen.add(entry.cursor);
    return true;
  });
}

function formatTimestamp(timestampMs: number) {
  const time = new Date(timestampMs);
  return Number.isFinite(time.getTime()) ? timeFormat.format(time) : "时间未知";
}

export function SystemdJournal({ nodeId, unit, online, pageHidden, wsState, followJournal, onClose }: Props) {
  const [page, setPage] = useState<JournalPage>({ entries: [], hasOlder: false, containsNewest: true });
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [followState, setFollowState] = useState<"off" | "following" | "paused">("off");
  const logRequest = useRef<AbortController | null>(null);
  const unsubscribe = useRef<(() => void) | null>(null);
  const scrollBox = useRef<HTMLDivElement | null>(null);
  const nextScroll = useRef<"top" | "bottom" | null>(null);

  const pause = useCallback(() => {
    unsubscribe.current?.();
    unsubscribe.current = null;
    setFollowState((state) => state === "following" ? "paused" : state);
  }, []);

  const load = useCallback(async (before?: string) => {
    if (logRequest.current) return;
    const request = new AbortController();
    logRequest.current = request;
    pause();
    setLoading(true);
    setError(null);
    try {
      const result = await fetchSystemdLogs(nodeId, unit, before, request.signal);
      if (request.signal.aborted) return;
      nextScroll.current = before ? "top" : "bottom";
      setPage((previous) => {
        if (!before) {
          return {
            entries: result.entries.slice(-MAX_ENTRIES),
            hasOlder: result.has_more || result.entries.length > MAX_ENTRIES,
            containsNewest: true,
          };
        }
        const entries = joinEntries(result.entries, previous.entries);
        return {
          entries: entries.slice(0, MAX_ENTRIES),
          hasOlder: result.has_more,
          containsNewest: previous.containsNewest && entries.length <= MAX_ENTRIES,
        };
      });
      setLoaded(true);
    } catch (cause) {
      if (!request.signal.aborted) setError(systemdErrorLabel(cause));
    } finally {
      if (logRequest.current === request) {
        logRequest.current = null;
        setLoading(false);
      }
    }
  }, [nodeId, unit, pause]);

  useEffect(() => {
    void load();
    return () => {
      logRequest.current?.abort();
      logRequest.current = null;
      unsubscribe.current?.();
      unsubscribe.current = null;
    };
  }, [load]);

  useEffect(() => {
    if (!online || pageHidden || wsState !== "connected") pause();
  }, [online, pageHidden, wsState, pause]);

  useLayoutEffect(() => {
    if (nextScroll.current && scrollBox.current) {
      scrollBox.current.scrollTop = nextScroll.current === "top" ? 0 : scrollBox.current.scrollHeight;
      nextScroll.current = null;
    }
  }, [page.entries]);

  function startFollowing() {
    if (unsubscribe.current || !page.containsNewest || !online || document.hidden) return;
    setError(null);
    const cancel = followJournal(
      { node_id: nodeId, unit, cursor: page.entries.at(-1)?.cursor ?? "" },
      (message) => {
        if (document.hidden) {
          pause();
          return;
        }
        if (message.error) {
          pause();
          setError(systemdErrorLabel(message.error));
          return;
        }
        if (!message.entries.length) return;
        const box = scrollBox.current;
        if (box && box.scrollHeight - box.scrollTop - box.clientHeight < 24) nextScroll.current = "bottom";
        setPage((previous) => {
          const entries = joinEntries(previous.entries, message.entries);
          return {
            entries: entries.slice(-MAX_ENTRIES),
            hasOlder: previous.hasOlder || entries.length > MAX_ENTRIES,
            containsNewest: true,
          };
        });
      },
    );
    if (!cancel) {
      setError("实时连接暂不可用，请稍后恢复跟随。");
      return;
    }
    unsubscribe.current = cancel;
    setFollowState("following");
  }

  const oldest = page.entries[0]?.cursor;
  const canRead = online && !pageHidden && !loading;

  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) {
          pause();
          onClose();
        }
      }}
      title="服务日志"
      description={<span className="systemd-wrap">节点 {nodeId} · {unit}</span>}
      placement="right"
      size="lg"
      closeButton={{ label: "关闭服务日志" }}
      styles={{ body: { display: "flex", flexDirection: "column", minHeight: 0, overflow: "hidden" } }}
    >
      <div className="journal-view">
        <div className="form-row">
          <Button
            size="small"
            disabled={!canRead || !page.hasOlder || !oldest}
            onClick={() => void load(oldest)}
          >
            加载更早日志
          </Button>
          <Button size="small" disabled={!canRead} onClick={() => void load()}>
            查看最新
          </Button>
          {followState === "following" ? (
            <Button size="small" onClick={pause}>暂停跟随</Button>
          ) : (
            <Button
              size="small"
              disabled={!canRead || !loaded || !page.containsNewest || wsState !== "connected"}
              onClick={startFollowing}
            >
              {followState === "paused" ? "恢复跟随" : "实时跟随"}
            </Button>
          )}
          <Button
            size="small"
            disabled={!page.entries.length}
            onClick={() => {
              if (scrollBox.current) scrollBox.current.scrollTop = scrollBox.current.scrollHeight;
            }}
          >
            滚动到底部
          </Button>
        </div>
        <div className="topbar-group muted tabular" role="status">
          <span>{loading ? "读取日志中…" : `当前 ${page.entries.length} 条`}</span>
          {followState === "following" && <span>正在实时跟随</span>}
          {followState === "paused" && <span>跟随已暂停</span>}
          {!page.containsNewest && <span>正在查看较早的日志</span>}
          {!online && <span>节点离线</span>}
          {online && wsState !== "connected" && <span>实时连接未就绪</span>}
        </div>
        {error && <Alert tone="warning" title={error} />}
        <div ref={scrollBox} className="journal-entries" role="region" aria-label="服务日志记录" tabIndex={0}>
          {loaded && !loading && !page.entries.length && <p className="journal-empty muted">暂无服务日志。</p>}
          {page.entries.map((entry) => (
            <div className="journal-entry" key={entry.cursor}>
              <div className="journal-entry-meta muted tabular">
                <span>{formatTimestamp(entry.timestamp_ms)}</span>
                <span>{LEVELS[entry.priority] ?? "未知级别"}</span>
              </div>
              <div className="journal-message">{entry.message}</div>
            </div>
          ))}
        </div>
      </div>
    </Drawer>
  );
}
