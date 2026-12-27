import { useEffect, useMemo, useState } from "react";
import { Alert, Button, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { CompactDetails, CompactFields, CompactList, CompactRow, useCompactLayout, type CompactField } from "../components/CompactList";
import { ApiError } from "../api/client";
import { fetchUsers, type UsersSnapshot, type UserView } from "../api/users";
import { formatDurationSecs } from "../stores/overviewStore";

type Props = { nodeId: string; online: boolean; pageHidden: boolean };
type Row = { key: number; cells: string[]; status?: string };
const PAGE_SIZE = 40;
const ACCOUNT_COLUMNS = [0, 4, 5, 6];
const ACCOUNT_DETAILS = [1, 2, 3, 7, 8, 9];
const tabs: Record<UserView, string> = {
  accounts: "系统用户", sessions: "在线会话", history: "登录历史", failures: "认证失败",
};
const headings: Record<UserView, [string, number][]> = {
  accounts: [
    ["用户名", 126], ["UID", 74], ["主组 / GID", 134], ["附属组", 152], ["账户状态", 120],
    ["最后登录", 178], ["来源 / 终端", 164], ["记录来源", 100], ["主目录", 168], ["Shell", 156],
  ],
  sessions: [["用户", 140], ["TTY", 110], ["来源 IP / 主机", 190], ["登录时间", 180], ["在线时长", 150], ["空闲时长", 150]],
  history: [["用户", 140], ["TTY", 110], ["来源 IP / 主机", 190], ["登录时间", 180], ["退出时间", 180], ["会话时长", 150]],
  failures: [["失败时间", 180], ["用户名", 150], ["来源 IP / 主机", 190], ["原因", 160], ["同用户同来源次数", 160]],
};
const statuses: Record<string, string> = {
  nologin: "禁止交互登录", locked: "口令锁定", expired: "账户过期", empty: "空口令", set: "已设口令", unknown: "未知",
};
const reasons: Record<string, string> = {
  password: "口令认证失败", publickey: "公钥认证失败", invalid_user: "无效用户",
  ssh: "SSH 认证失败", pam: "PAM 认证失败", local: "本地登录失败",
};
const notes: Record<string, string> = {
  shadow_unavailable: "无法读取口令状态，仅根据本地账户条目判断，未知不代表可登录。",
  groups_unavailable: "无法读取用户组，仅显示主组 GID。",
  lastlog_unavailable: "无法读取最后登录记录。", lastlog_partial: "部分最后登录数据源不可用。",
  malformed: "已跳过无法解析的条目。",
  logind_unavailable: "logind 不可用，仅显示 utmp 记录。", sessions_partial: "部分会话读取失败。",
  journal_history: "仅显示 journal 中可识别的登录事件。未找到退出记录时，退出时间和时长留空。",
  journal_failures: "仅统计 journal 中可识别的失败事件，日志轮转或格式差异可能导致遗漏。",
  btmp_only: "仅显示 btmp 记录，该文件不包含具体原因。", wtmp_only: "仅显示当前 wtmp 文件的记录。",
};
const errors: Record<string, string> = {
  denied: "Agent 本机未授权。请在 Agent 的 [policy] 中设置 allow_users_query = true 并重启。", permission_denied: "Agent 无权读取相关数据源。",
  unsupported: "该节点或数据格式不支持此查询。", offline: "节点已离线。",
  not_found: "节点或数据源不存在。", unavailable: "节点查询连接暂不可用。",
  busy: "查询繁忙，请稍后刷新。", timeout: "查询超时，请刷新重试。",
};
const time = (seconds: number | null) => seconds == null ? "" : new Date(seconds * 1000).toLocaleString();

function rows(data: UsersSnapshot): Row[] {
  if (data.view === "accounts") {
    return data.accounts.map((r, key) => ({ key, status: r.status, cells: [
      r.user, String(r.uid), [r.primary_group, r.gid].filter((v) => v !== "").join(" / "),
      r.groups.join(", "), statuses[r.status] ?? "未知", time(r.last_login),
      [r.last_host, r.last_tty].filter(Boolean).join(" / "), r.last_source, r.home, r.shell,
    ] }));
  }
  if (data.view === "failures") {
    const counts = new Map<string, number>();
    const identity = (r: UsersSnapshot["failures"][number]) => JSON.stringify([r.user, r.host]);
    data.failures.forEach((r) => counts.set(identity(r), (counts.get(identity(r)) ?? 0) + 1));
    return data.failures.map((r, key) => ({ key, cells: [
      time(r.time), r.user, r.host, reasons[r.reason] ?? "未知", String(counts.get(identity(r))),
    ] }));
  }
  return data.sessions.map((r, key) => ({ key, cells: [
    r.user, r.tty, r.host, time(r.login),
    ...(data.view === "sessions"
      ? [formatDurationSecs(data.collected_at_secs >= r.login ? data.collected_at_secs - r.login : null), formatDurationSecs(r.idle_secs)]
      : [time(r.logout), formatDurationSecs(r.logout == null ? null : r.logout - r.login)]),
  ] }));
}

function renderValue(row: Row, index: number) {
  if (row.status && index === 4) {
    const tone = ["empty", "expired", "locked"].includes(row.status) ? "warning" : undefined;
    return <Tag tone={tone}>{row.cells[index]}</Tag>;
  }
  return <span className="disk-code tabular">{row.cells[index] || "—"}</span>;
}

function userFields(row: Row, view: UserView, indexes: number[]): CompactField[] {
  return indexes.map((index) => [headings[view][index][0], renderValue(row, index)]);
}

export function Users(props: Props) {
  const [view, setView] = useState<UserView>("accounts");
  return (
    <section className="disk-stack users-panel" aria-label="节点用户与登录">
      <div className="topbar-group">
        {(Object.keys(tabs) as UserView[]).map((id) => (
          <Button key={id} size="small" aria-pressed={id === view} onClick={() => setView(id)}>
            {tabs[id]}
          </Button>
        ))}
      </div>
      <UserTable key={view} {...props} view={view} />
    </section>
  );
}

function UserTable({ nodeId, online, pageHidden, view }: Props & { view: UserView }) {
  const compact = useCompactLayout();
  const [data, setData] = useState<UsersSnapshot | null>(null);
  const [error, setError] = useState("");
  const [search, setSearch] = useState("");
  const [page, setPage] = useState(1);
  const [refresh, setRefresh] = useState(0);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!online || pageHidden) {
      setData(null);
      setLoading(false);
      setError("");
      return;
    }
    const request = new AbortController();
    setLoading(true);
    setError("");
    fetchUsers(nodeId, view, request.signal).then((result) => {
      if (!request.signal.aborted) setData(result);
    }).catch((cause) => {
      if (request.signal.aborted) return;
      setData(null);
      setError(cause instanceof ApiError && cause.status === 401 ? "会话已失效，请重新登录。" :
        (cause instanceof ApiError && errors[cause.message]) || "读取失败，请稍后刷新。");
    }).finally(() => {
      if (!request.signal.aborted) setLoading(false);
    });
    return () => request.abort();
  }, [nodeId, view, online, pageHidden, refresh]);

  const all = useMemo(() => data ? rows(data) : [], [data]);
  const query = search.trim().toLowerCase();
  const visible = query ? all.filter((r) => r.cells.some((v) => v.toLowerCase().includes(query))) : all;
  const indexes = view === "accounts" ? ACCOUNT_COLUMNS : headings[view].map((_, index) => index);
  const columns: DataTableColumn<Row>[] = indexes.map((index) => {
    const [title, width] = headings[view][index];
    return { title, width, key: title, render: (_, row) => renderValue(row, index) };
  });
  if (view === "accounts") {
    columns.push({
      title: "明细", key: "details", width: 120,
      render: (_, row) => <CompactDetails fields={userFields(row, view, ACCOUNT_DETAILS)} />,
    });
  }
  const emptyText = query ? "没有符合搜索条件的记录" : "当前数据源暂无记录";

  return (
    <>
      <div className="topbar ops-lookup">
        <div className="topbar-group">
          <Input className="ops-search" aria-label="搜索用户与登录" placeholder="搜索当前表格" value={search}
            onChange={(e) => { setSearch(e.target.value); setPage(1); }} />
          {data && <span className="muted tabular">{visible.length} / {all.length} 条</span>}
        </div>
        <div className="topbar-group">
          {data && <span className="muted tabular">{data.source} · 采集于 {time(data.collected_at_secs)}</span>}
          <Button size="small" disabled={!online || pageHidden || loading} loading={loading}
            onClick={() => setRefresh((v) => v + 1)}>刷新{tabs[view]}</Button>
        </div>
      </div>
      {!online && <Alert tone="info" title="节点离线，暂时无法查询。" />}
      {online && error && <Alert tone="warning" title={error} />}
      {data?.truncated && <Alert tone="warning" title="已达到扫描或显示上限，仅统计返回的记录。" />}
      {data && (
        <>
          <div className="muted">
            {data.warnings.map((w) => notes[w] ?? "部分数据不可用。").join(" ")}
            {view === "accounts" && " 仅列本地账户。最后登录为空表示没有可用记录。"}
            {view === "sessions" && " 时长按采集时刻计算。未报告空闲时间时显示 —。"}
            {view === "failures" && " 次数按本次返回的全部记录统计。"}
          </div>
          {compact ? (
            <CompactList rows={visible} rowKey={(row) => row.key} page={page} onPageChange={setPage}
              pageSize={PAGE_SIZE} emptyText={emptyText}
              render={(row) => view === "accounts" ? (
                <CompactRow label={row.cells[0]} badge={renderValue(row, 4)}
                  details={<CompactDetails fields={userFields(row, view, ACCOUNT_DETAILS)} />}>
                  <CompactFields fields={userFields(row, view, [5, 6])} />
                </CompactRow>
              ) : (
                <CompactRow label={row.cells[view === "failures" ? 1 : 0] || "未知用户"}>
                  <CompactFields fields={userFields(row, view, view === "failures" ? [0, 2, 3, 4] : [3, 2, 1, 4, 5])} />
                </CompactRow>
              )} />
          ) : (
            <DataTable<Row> size="small" rowKey="key" columns={columns} dataSource={visible}
              className={view === "accounts" ? "users-accounts-table" : undefined}
              locale={{ emptyText }}
              scroll={{ x: view === "accounts" ? 740 : headings[view].reduce((sum, [, width]) => sum + width, 0) }}
              pagination={{ current: Math.min(page, Math.max(1, Math.ceil(visible.length / PAGE_SIZE))),
                onPageChange: setPage, pageSize: PAGE_SIZE, hideOnSinglePage: true, showSizeChanger: false, size: "sm" }}
            />
          )}
        </>
      )}
    </>
  );
}
