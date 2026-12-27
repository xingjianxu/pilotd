import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Alert, Button, Drawer, Input, Tag } from "@bixlab/mtone";
import { fetchSystemdLogs, fetchSystemLogs, systemdErrorLabel, type SystemLogFilter } from "../api/client";
import type { FollowJournal, WsConnectionState } from "../api/ws";
import type { JournalEntryDto } from "../generated";
import "./systemd-journal.css";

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
  hourCycle: "h23",
});

type JournalPage = {
  entries: JournalEntryDto[];
  olderCursor?: string;
  newestCursor?: string;
  hasOlder: boolean;
  containsNewest: boolean;
};

type CommonProps = {
  nodeId: string;
  online: boolean;
  pageHidden: boolean;
  wsState: WsConnectionState;
  followJournal: FollowJournal;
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

const CATEGORIES: Record<string, string> = {
  alert: "系统告警", host: "主机启停", login: "登录认证", oom: "内存异常", service: "服务变更",
};

export function SystemdJournal({ unit, onClose, ...props }: CommonProps & { unit: string; onClose: () => void }) {
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
      title="服务日志"
      description={<span className="systemd-wrap">节点 {props.nodeId} · {unit}</span>}
      placement="right"
      size="lg"
      closeButton={{ label: "关闭服务日志" }}
      styles={{ body: { display: "flex", flexDirection: "column", minHeight: 0, overflow: "hidden" } }}
    >
      <JournalView {...props} unit={unit} />
    </Drawer>
  );
}

export function SystemLogs(props: CommonProps) {
  const [filter, setFilter] = useState<SystemLogFilter>({ category: "", max_priority: null });
  const [search, setSearch] = useState("");
  return (
    <section className="systemd-stack system-logs" aria-label="节点系统日志">
      <div className="topbar">
        <div className="topbar-group">
          <select
            aria-label="筛选事件分类"
            className="detail-select"
            value={filter.category}
            onChange={(event) => setFilter({ ...filter, category: event.target.value })}
          >
            <option value="">全部精选事件</option>
            {Object.entries(CATEGORIES).map(([key, name]) => <option key={key} value={key}>{name}</option>)}
          </select>
          <select
            aria-label="筛选日志级别"
            className="detail-select"
            value={filter.max_priority ?? ""}
            onChange={(event) => setFilter({ ...filter, max_priority: event.target.value ? Number(event.target.value) : null })}
          >
            <option value="">全部级别</option>
            {LEVELS.slice(0, 7).map((name, index) => (
              <option key={index} value={index}>{name}{index > 0 ? "及以上" : ""}</option>
            ))}
          </select>
          <Input
            aria-label="搜索已加载日志"
            placeholder="搜索已加载的来源或正文"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
        <span className="muted">警告及以上，以及主机启停、登录、内存异常和服务变更</span>
      </div>
      <JournalView key={`${filter.category}:${filter.max_priority}`} {...props} filter={filter} search={search} />
    </section>
  );
}

type ViewProps = CommonProps & (
  | { unit: string; filter?: never; search?: never }
  | { unit?: never; filter: SystemLogFilter; search: string }
);

function JournalView({ nodeId, unit, online, pageHidden, wsState, followJournal, filter, search }: ViewProps) {
  const [page, setPage] = useState<JournalPage>({ entries: [], hasOlder: false, containsNewest: true });
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [awayFromBottom, setAwayFromBottom] = useState(false);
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
      const result = filter
        ? await fetchSystemLogs(nodeId, filter, before, request.signal)
        : await fetchSystemdLogs(nodeId, unit, before, request.signal);
      if (request.signal.aborted) return;
      nextScroll.current = before ? "top" : "bottom";
      setPage((previous) => {
        if (!before) {
          return {
            olderCursor: result.scan_cursor,
            newestCursor: result.newest_cursor,
            entries: result.entries.slice(-MAX_ENTRIES),
            hasOlder: result.has_more || result.entries.length > MAX_ENTRIES,
            containsNewest: true,
          };
        }
        const entries = joinEntries(result.entries, previous.entries);
        return {
          olderCursor: result.scan_cursor,
          newestCursor: previous.newestCursor,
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
  }, [nodeId, unit, filter, pause]);

  useEffect(() => {
    if (online && !pageHidden && !loaded) void load();
    if (!online || pageHidden) setLoading(false);
    return () => {
      logRequest.current?.abort();
      logRequest.current = null;
      unsubscribe.current?.();
      unsubscribe.current = null;
    };
  }, [load, online, pageHidden, loaded]);

  useEffect(() => {
    if (!online || pageHidden || wsState !== "connected") pause();
  }, [online, pageHidden, wsState, pause]);

  function updateScrollPosition() {
    const box = scrollBox.current;
    if (box) setAwayFromBottom(box.scrollHeight - box.scrollTop - box.clientHeight >= 24);
  }

  useLayoutEffect(() => {
    const box = scrollBox.current;
    if (!box) return;
    if (nextScroll.current) {
      box.scrollTop = nextScroll.current === "top" ? 0 : box.scrollHeight;
      nextScroll.current = null;
    }
    updateScrollPosition();
  }, [page.entries, search]);

  useEffect(() => {
    const box = scrollBox.current;
    if (!box) return;
    const observer = new ResizeObserver(updateScrollPosition);
    observer.observe(box);
    return () => observer.disconnect();
  }, []);

  function startFollowing() {
    if (unsubscribe.current || !page.containsNewest || !online || document.hidden) return;
    setError(null);
    const cursor = page.newestCursor || page.entries.at(-1)?.cursor || "";
    const cancel = followJournal(
      filter ? { node_id: nodeId, ...filter, cursor } : { node_id: nodeId, unit, cursor },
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
            olderCursor: entries.length > MAX_ENTRIES ? undefined : previous.olderCursor,
            newestCursor: message.entries.at(-1)?.cursor,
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

  const oldest = page.olderCursor || page.entries[0]?.cursor;
  const keyword = search?.trim().toLowerCase();
  const visible = keyword
    ? page.entries.filter((entry) => entry.message.toLowerCase().includes(keyword) || entry.source.toLowerCase().includes(keyword))
    : page.entries;
  const canRead = online && !pageHidden && !loading;

  return (
    <div className="journal-view">
      <div className="journal-toolbar">
        <div className="form-row" aria-label="翻阅日志" role="group">
          <Button size="small" variant="outline" disabled={!canRead || !page.hasOlder || !oldest}
            onClick={() => void load(oldest)}>
            加载更早日志
          </Button>
          <Button size="small" variant="outline" disabled={!canRead} onClick={() => void load()}>
            查看最新
          </Button>
          <Button size="small" tone={awayFromBottom ? "accent" : undefined}
            disabled={!awayFromBottom || !visible.length}
            onClick={() => {
              if (scrollBox.current) scrollBox.current.scrollTop = scrollBox.current.scrollHeight;
            }}>
            滚动到底部
          </Button>
        </div>
        <div className="form-row" role="group" aria-label="实时跟随">
          {followState === "following" && <Tag tone="success">正在实时跟随</Tag>}
          {followState === "paused" && <Tag tone="warning">跟随已暂停</Tag>}
          {followState === "following" ? (
            <Button size="small" onClick={pause}>暂停跟随</Button>
          ) : (
            <Button size="small" tone="accent"
              disabled={!canRead || !loaded || !page.containsNewest || wsState !== "connected"}
              onClick={startFollowing}>
              {followState === "paused" ? "恢复跟随" : "实时跟随"}
            </Button>
          )}
        </div>
      </div>
      <div className="topbar-group muted tabular" role="status">
        <span>{loading ? "读取日志中…" : `当前 ${page.entries.length} 条`}</span>
        {keyword && <span>已加载的日志中匹配 {visible.length} 条</span>}
        {(!page.containsNewest || awayFromBottom) && <span>正在查看较早的日志</span>}
        {!online && <span>节点离线</span>}
        {online && wsState !== "connected" && <span>实时连接未就绪</span>}
      </div>
      {error && <Alert tone="warning" title={error} />}
      <div ref={scrollBox} className="journal-entries" onScroll={updateScrollPosition} role="region" aria-label={filter ? "系统日志记录" : "服务日志记录"} tabIndex={0}>
        {loaded && !loading && !visible.length && (
          <p className="journal-empty muted">
            {keyword ? "已加载的日志中没有匹配项。" : filter
              ? page.hasOlder ? "本页没有匹配项，可继续加载更早日志。" : "暂无符合条件的系统日志。"
              : "暂无服务日志。"}
          </p>
        )}
        {visible.map((entry) => (
          <div className="journal-entry" key={entry.cursor}>
            <div className="journal-entry-meta muted tabular">
              <Tag tone={entry.priority <= 3 ? "error" : entry.priority === 4 ? "warning" : undefined}>
                {LEVELS[entry.priority] ?? "未知"}
              </Tag>
              <span>{formatTimestamp(entry.timestamp_ms)}</span>
              {filter && <span className="journal-source systemd-wrap">{CATEGORIES[entry.category]} · {entry.source}</span>}
            </div>
            <div className="journal-message">{entry.message}</div>
          </div>
        ))}
      </div>
    </div>
  );
}
