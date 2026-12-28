import { useEffect, useRef, useState } from "react";
import { Alert, Button, Dialog, Drawer, DataTable, Input, Tag, type DataTableColumn } from "@bixlab/mtone";
import { ApiError, requestJson } from "../api/client";
import { formatBytes } from "../bytes";
import { CompactFields, CompactRow, useCompactLayout } from "../components/CompactList";
import type { PackageChange, PackagePlan, PackageReply, PackageRow, PackageTask } from "../generated";
import "./packages.css";

const tabs = { list: "已安装", search: "搜索软件包", updates: "可用更新", tasks: "任务" };
type Tab = keyof typeof tabs;
type Props = { nodeId: string; csrfToken: string; online: boolean; hidden: boolean };
const errors: Record<string, string> = {
  unsupported: "该节点未安装 Arch 软件包管理服务，或 Agent 版本过旧。",
  denied: "节点本机未授权此操作，请检查 [packages] 配置。",
  unavailable: "软件包服务暂不可用，请检查节点连接和本机套接字。",
  busy: "节点正在处理其他请求，请稍后查看任务。",
  permission_denied: "Agent 没有访问本机软件包服务的权限。",
  stale: "清单或会话已变化，请重新预览。",
  expired: "确认已过期，请重新预览。",
  not_found: "找不到该软件包或任务。",
  invalid_request: "请检查软件包名称和查询条件。",
  aur_unavailable: "暂时无法访问 AUR。",
  too_large: "结果过大，请缩小范围。",
  committing: "已进入提交阶段，无法取消。",
  offline: "节点离线。",
};
const stages: Record<string, string> = {
  preparing: "准备中",
  syncing: "同步仓库",
  checking: "检查更新",
  resolving: "解析依赖",
  review: "待审阅",
  building: "构建中",
  ready: "待确认",
  downloading: "下载中",
  committing: "提交中",
  done: "已完成",
  cancelled: "已取消",
  failed: "失败",
};
const running = (t: PackageTask) => !["done", "cancelled", "failed"].includes(t.stage);
const waiting = (t: PackageTask) => ["ready", "review"].includes(t.stage);
const sourceName = (src: string) =>
  src === "aur" ? "AUR" : src === "foreign" ? "外部包" : src === "local" ? "本机" : src;
const time = (date: number) => (date ? new Date(date * 1000).toLocaleString() : "—");
const failure = (e: unknown) =>
  (e instanceof ApiError && errors[e.message]) || "无法确认请求结果，请刷新任务核对主机状态。";

function Changes({ rows, upgrade }: { rows: PackageChange[]; upgrade?: (name: string) => void }) {
  return (
    <div className="pkg-changes">
      {rows.map((c) => (
        <div key={c.source + "/" + c.name} className="pkg-change">
          <b>{c.name}</b>
          <Tag tone={c.after ? undefined : "warning"}>{sourceName(c.source)}</Tag>
          <span className="tabular">
            {c.before || "新增"} → {c.after || "移除"}
          </span>
          {c.held && <Tag tone="warning">HoldPkg · 受保护</Tag>}
          {c.download > 0 && <span className="muted">{formatBytes(c.download)}</span>}
          {upgrade && c.source === "aur" && (
            <Button size="small" onClick={() => upgrade(c.name)}>
              审阅更新
            </Button>
          )}
          {c.digest && c.source === "aur" && <small>SHA-256 · {c.digest}</small>}
        </div>
      ))}
    </div>
  );
}

function Review({ task, disabled, approve }: { task: PackageTask; disabled: boolean; approve: () => void }) {
  const [opened, setOpened] = useState(new Set<string>());
  const review = task.stage === "review";
  const removed = task.changes.filter((c) => !c.after).length;
  return (
    <div className="pkg-review">
      {review ? (
        <>
          <Alert
            tone="warning"
            title="请逐份检查社区构建脚本和依赖文件。构建将在隔离环境中执行，安装脚本可能获得主机 root 权限。"
          />
          {task.files.map((file) => (
            <details
              key={file.path}
              onToggle={(e) => {
                if (e.currentTarget.open) setOpened((old) => new Set(old).add(file.path));
              }}
            >
              <summary>{file.path}</summary>
              <pre>{file.text}</pre>
            </details>
          ))}
        </>
      ) : (
        <>
          <Alert
            tone="warning"
            title={
              task.changes.some((c) => c.after)
                ? "安装会同时升级系统。请核对以下所有变更，提交后无法取消。"
                : "将从主机移除以下软件包，相关服务可能中断。"
            }
          />
          <strong>
            共 {task.changes.length} 项 · 移除 {removed} 项 · 预计下载{" "}
            {formatBytes(task.changes.reduce((s, c) => s + c.download, 0))}
          </strong>
          <Changes rows={task.changes} />
        </>
      )}
      {task.ticket ? (
        <div className="topbar-group">
          <Button
            tone={review ? "accent" : "danger"}
            disabled={disabled || (review && opened.size !== task.files.length)}
            onClick={approve}
          >
            {review ? "已审阅，开始构建" : "确认执行"}
          </Button>
          <small className="muted">
            {review && `已打开 ${opened.size} / ${task.files.length} 份 · `}确认有效期 15 分钟
          </small>
        </div>
      ) : (
        <Alert tone="info" title="仅发起操作的原会话和连接可以确认。连接已变化时请取消并重新预览。" />
      )}
    </div>
  );
}

export function Packages({ nodeId, csrfToken, online, hidden }: Props) {
  const compact = useCompactLayout();
  const [tab, setTab] = useState<Tab>("list");
  const [text, setText] = useState("");
  const [query, setQuery] = useState("");
  const [source, setSource] = useState("");
  const [sort, setSort] = useState("name");
  const [reason, setReason] = useState("");
  const [page, setPage] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const [data, setData] = useState<PackageReply>();
  const [summary, setSummary] = useState<PackageReply>();
  const [tasks, setTasks] = useState<PackageTask[]>([]);
  const [detail, setDetail] = useState<PackageRow>();
  const [remove, setRemove] = useState<string>();
  const [recursive, setRecursive] = useState(false);
  const [loading, setLoading] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const action = useRef<AbortController | null>(null);
  const base = `/api/v1/nodes/${encodeURIComponent(nodeId)}/packages`;
  const active = tasks.find(running);
  const updates = tasks.find((t) => t.title === "检查更新" && t.stage === "done");
  const blocked = !online || hidden || pending;
  const readOnly = !summary?.manage;
  const busy = blocked || !!active || readOnly;
  const browsing = tab === "list" || tab === "search";

  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    if (!online || hidden) return;
    const ctrl = new AbortController();
    const read = (path: string) =>
      requestJson<PackageReply>(base + path, { cache: "no-store", signal: ctrl.signal });
    let timer: number | undefined;
    async function inventory() {
      const result = await read("");
      if (!ctrl.signal.aborted) setSummary(result);
    }
    async function poll(first: boolean) {
      try {
        const status = await read("/tasks");
        if (ctrl.signal.aborted) return;
        setTasks(status.tasks);
        setSummary((prev) => prev && { ...prev, manage: status.manage, aur: status.aur });
        if (status.tasks.some((t) => running(t) && !waiting(t))) {
          timer = window.setTimeout(() => void poll(false), 1500);
        } else if (!first && !status.tasks.some(running)) {
          // Refresh installed versions once, never repeat AUR searches on a timer.
          if (tab === "list") setRefresh((v) => v + 1);
          else await inventory();
        }
      } catch (e) {
        if (!ctrl.signal.aborted) setError(failure(e));
      }
    }
    async function load() {
      setError("");
      setLoading(true);
      try {
        if (!browsing || (tab === "search" && !query)) {
          await inventory();
          return;
        }
        const qs = new URLSearchParams({ q: query, source, sort, reason, page: String(page) });
        const result = await read((tab === "list" ? "" : "/search") + "?" + qs);
        if (ctrl.signal.aborted) return;
        setData(result);
        if (tab === "list") setSummary(result);
      } catch (e) {
        if (!ctrl.signal.aborted) setError(failure(e));
      } finally {
        if (!ctrl.signal.aborted) setLoading(false);
      }
    }
    void poll(true);
    void load();
    return () => {
      ctrl.abort();
      window.clearTimeout(timer);
    };
  }, [base, online, hidden, tab, query, source, sort, reason, page, refresh, browsing]);

  function switchTab(next: Tab) {
    if (next === tab) return;
    setTab(next);
    setText("");
    setQuery("");
    setPage(0);
    setReason("");
    setSort("name");
    setSource("");
    setData(undefined);
  }
  async function send(path: string, body?: object) {
    if (blocked || action.current) return;
    const ctrl = new AbortController();
    action.current = ctrl;
    setError("");
    setPending(true);
    try {
      const reply = await requestJson<PackageReply>(base + path, {
        signal: ctrl.signal,
        cache: "no-store",
        ...(body ? { method: "POST", headers: { "X-CSRF-Token": csrfToken }, body: JSON.stringify(body) } : {}),
      });
      if (ctrl.signal.aborted) return;
      if (!body) setDetail(reply.rows[0]);
      else {
        setDetail(undefined);
        setRemove(undefined);
        setTasks(reply.tasks);
        switchTab(path === "/updates" ? "updates" : "tasks");
        setRefresh((v) => v + 1);
      }
    } catch (e) {
      if (!ctrl.signal.aborted) {
        setError(failure(e));
        setDetail(undefined);
        setRemove(undefined);
      }
    } finally {
      action.current = null;
      setPending(false);
    }
  }
  const prepare = (plan: PackagePlan) => void send("/prepare", plan);
  const install = (name: string, source: string) => prepare({ name, source, action: "install", recursive: false });
  const inspect = (r: PackageRow) =>
    void send("/detail?" + new URLSearchParams({ name: r.name, source: tab === "list" ? "local" : r.source }));
  const actions = (r: PackageRow) => (
    <div className="topbar-group">
      <Button size="small" disabled={blocked} onClick={() => inspect(r)}>
        详情
      </Button>
      {tab === "list" ? (
        <Button
          size="small"
          disabled={busy}
          onClick={() => {
            setRecursive(false);
            setRemove(r.name);
          }}
        >
          卸载
        </Button>
      ) : (
        <Button
          size="small"
          disabled={busy || r.installed === r.version}
          onClick={() => install(r.name, r.source)}
        >
          {r.installed === r.version ? "已安装" : r.installed ? "更新" : "安装"}
        </Button>
      )}
    </div>
  );
  const origin = (r: PackageRow) => <Tag>{r.aur_match ? "外部包 · AUR 同名" : sourceName(r.source)}</Tag>;
  const columns: DataTableColumn<PackageRow>[] = [
    {
      key: "name",
      title: "软件包",
      width: 260,
      render: (_, r) => (
        <div className="pkg-name">
          <strong>{r.name}</strong>
          <small className="muted">{r.description}</small>
        </div>
      ),
    },
    {
      key: "version",
      title: "版本",
      width: 155,
      render: (_, r) => <span className="pkg-version">{r.version}</span>,
    },
    { key: "source", title: "来源", width: 115, render: (_, r) => origin(r) },
    {
      key: "status",
      title: tab === "list" ? "安装原因" : "已安装版本",
      width: 129,
      render: (_, r) =>
        tab === "list" ? (r.orphan ? "孤立依赖" : r.dependency ? "依赖" : "显式安装") : r.installed || "—",
    },
    { key: "size", title: "安装大小", width: 103, render: (_, r) => (r.size ? formatBytes(r.size) : "—") },
    { key: "actions", title: "操作", width: 154, render: (_, r) => actions(r) },
  ];
  const pages = Math.max(1, Math.ceil((data?.total ?? 0) / 50));
  const empty = loading ? "正在读取软件包…" : "没有符合条件的软件包";
  return (
    <section className="disk-stack pkg-panel" aria-label="节点软件包管理">
      <div className="pkg-stats tabular">
        {[
          ["已安装", summary?.installed],
          ["可用更新", updates?.changes.length],
          ["外部包", summary?.foreign],
          ["安装占用", summary && formatBytes(summary.size)],
        ].map(([key, value]) => (
          <div key={key}>
            <span className="muted">{key}</span>
            <strong>{value ?? "—"}</strong>
          </div>
        ))}
      </div>
      <div className="topbar">
        <div className="topbar-group">
          {(Object.keys(tabs) as Tab[]).map((id) => (
            <Button
              size="small"
              key={id}
              aria-pressed={tab === id}
              tone={tab === id ? "accent" : "neutral"}
              onClick={() => switchTab(id)}
            >
              {tabs[id]}
            </Button>
          ))}
        </div>
        <div className="topbar-group">
          <Button size="small" disabled={blocked || loading} onClick={() => setRefresh((v) => v + 1)}>
            刷新
          </Button>
          <Button
            size="small"
            title={summary?.aur ? "将向 AUR 发送外部包名" : undefined}
            disabled={blocked || !!active}
            onClick={() => void send("/updates", {})}
          >
            检查更新
          </Button>
        </div>
      </div>
      {!online && <Alert tone="info" title="节点已离线，重连后请核对任务状态。" />}
      {error && <Alert tone="warning" title={error} />}
      {summary && readOnly && <Alert tone="info" title="本机仅允许查看软件包。" />}
      {active && tab !== "tasks" && (
        <div className="topbar-group" role="status">
          <Tag>{stages[active.stage]}</Tag>
          {active.title} · {active.detail}
          <Button size="small" onClick={() => switchTab("tasks")}>
            查看任务
          </Button>
        </div>
      )}
      {browsing && (
        <>
          <form
            className="topbar-group"
            onSubmit={(e) => {
              e.preventDefault();
              setPage(0);
              setQuery(text.trim());
              setRefresh((v) => v + 1);
            }}
          >
            <Input
              className="ops-search"
              aria-label="软件包名称或描述"
              placeholder="软件包名称或描述"
              maxLength={128}
              value={text}
              onChange={(e) => setText(e.target.value)}
            />
            <Button type="submit" size="small" disabled={blocked || (tab === "search" && text.trim().length < 2)}>
              搜索
            </Button>
            <select
              className="detail-select"
              aria-label="软件包来源"
              value={source}
              onChange={(e) => {
                setSource(e.target.value);
                setPage(0);
              }}
            >
              <option value="">全部来源</option>
              {summary?.repos.map((repo) => (
                <option key={repo}>{repo}</option>
              ))}
              {tab === "list" && <option value="foreign">外部包</option>}
              {summary?.aur && <option value="aur">{tab === "list" ? "AUR 同名" : "AUR"}</option>}
            </select>
            {tab === "list" && (
              <select
                className="detail-select"
                aria-label="安装原因"
                value={reason}
                onChange={(e) => {
                  setReason(e.target.value);
                  setPage(0);
                }}
              >
                <option value="">全部原因</option>
                <option value="explicit">显式安装</option>
                <option value="dependency">依赖</option>
                <option value="orphan">孤立依赖</option>
              </select>
            )}
            <select
              className="detail-select"
              aria-label="软件包排序"
              value={sort}
              onChange={(e) => {
                setSort(e.target.value);
                setPage(0);
              }}
            >
              <option value="name">按名称</option>
              <option value="size">按大小</option>
              <option value="date">按安装时间</option>
            </select>
          </form>
          {tab === "search" && !query ? (
            <p className="muted">输入至少两个字符，搜索节点仓库{summary?.aur ? "和 AUR" : ""}。</p>
          ) : (
            <>
              {data?.warning && <Alert tone="warning" title={data.warning} />}
              {source === "aur" && tab === "list" && (
                <span className="muted">检查更新后标记同名候选，无法据此确认安装来源。</span>
              )}
              {compact ? (
                <ul className="compact-list">
                  {data?.rows.map((r) => (
                    <CompactRow key={r.source + "/" + r.name} label={r.name} badge={origin(r)}>
                      <p>{r.description}</p>
                      <CompactFields
                        fields={[
                          ["版本", r.version],
                          ["安装大小", r.size ? formatBytes(r.size) : "—"],
                        ]}
                      />
                      {actions(r)}
                    </CompactRow>
                  ))}
                  {!data?.rows.length && <li>{empty}</li>}
                </ul>
              ) : (
                <DataTable<PackageRow>
                  size="small"
                  columns={columns}
                  rowKey={(r) => r.source + "/" + r.name}
                  dataSource={data?.rows ?? []}
                  locale={{ emptyText: empty }}
                  pagination={false}
                  scroll={{ x: 916 }}
                />
              )}
              <div className="topbar-group tabular">
                <span className="muted">
                  {data?.total ?? 0} 个包 · {page + 1} / {pages} 页
                </span>
                <Button size="small" disabled={loading || !page} onClick={() => setPage(page - 1)}>
                  上一页
                </Button>
                <Button size="small" disabled={loading || page + 1 >= pages} onClick={() => setPage(page + 1)}>
                  下一页
                </Button>
              </div>
            </>
          )}
        </>
      )}
      {tab === "updates" && (
        <>
          <div className="topbar">
            <span className="muted">
              {updates ? time(updates.started) + " · " + updates.detail : "尚无检查结果"}
            </span>
            <Button
              disabled={busy}
              onClick={() => prepare({ action: "upgrade", name: "", source: "repo", recursive: false })}
            >
              全系统升级
            </Button>
          </div>
          <span className="muted">
            仓库包统一升级。AUR 仅表示外部包有同名候选，需单独审阅。{summary?.aur && "检查会向 AUR 发送外部包名。"}
          </span>
          {updates &&
            (updates.changes.length ? (
              <Changes rows={updates.changes} upgrade={busy ? undefined : (name) => install(name, "aur")} />
            ) : (
              <p>未发现可用更新。</p>
            ))}
          {tasks[0]?.stage === "failed" && <Alert tone="error" title={tasks[0].detail} />}
        </>
      )}
      {tab === "tasks" && (
        <>
          {!tasks.length && <p className="muted">暂无软件包任务。</p>}
          {tasks.map((t) => (
            <article className="pkg-task" key={t.id}>
              <div className="topbar">
                <div className="topbar-group">
                  <strong>{t.title}</strong>
                  <Tag tone={t.stage === "failed" ? "error" : t.stage === "done" ? "success" : undefined}>
                    {stages[t.stage]}
                  </Tag>
                  <small className="muted">{time(t.started)}</small>
                </div>
                {t.cancellable && (
                  <Button
                    size="small"
                    disabled={blocked || readOnly}
                    onClick={() => void send("/tasks/" + t.id + "/cancel", {})}
                  >
                    取消任务
                  </Button>
                )}
              </div>
              <span role="status">{t.detail}</span>
              {waiting(t) ? (
                <Review
                  key={t.id + t.stage}
                  task={t}
                  disabled={blocked || readOnly}
                  approve={() =>
                    void send(t.stage === "review" ? "/build" : "/commit", { id: t.id, ticket: t.ticket })
                  }
                />
              ) : (
                running(t) && <progress value={t.progress || undefined} max={100} aria-label={t.title} />
              )}
            </article>
          ))}
        </>
      )}
      <Drawer
        open={!!detail}
        title={detail?.name}
        onOpenChange={(open) => {
          if (!open) setDetail(undefined);
        }}
      >
        {detail && (
          <div className="pkg-review">
            <p>{detail.description}</p>
            <CompactFields
              fields={[
                ["来源", origin(detail)],
                ["版本", detail.version],
                ["已安装", detail.installed],
                ["安装时间", time(detail.date)],
                ["许可证", detail.licenses.join(", ")],
                ["项目地址", detail.url],
                ["依赖", detail.depends.join(", ")],
                ["被依赖", detail.required_by.join(", ")],
              ]}
            />
            {detail.source === "aur" && (
              <CompactFields
                fields={[
                  ["维护者", detail.maintainer || "无人维护"],
                  ["投票", detail.votes],
                  ["流行度", detail.popularity],
                  ["过期标记", detail.outdated ? "已过期" : "未标记"],
                ]}
              />
            )}
          </div>
        )}
      </Drawer>
      <Dialog
        open={!!remove}
        title={"卸载 " + remove}
        onOpenChange={(open) => {
          if (!open) setRemove(undefined);
        }}
        footer={
          <Button
            disabled={busy}
            onClick={() => prepare({ action: "remove", name: remove!, source: "local", recursive })}
          >
            预览卸载清单
          </Button>
        }
      >
        <label>
          <input type="checkbox" checked={recursive} onChange={(e) => setRecursive(e.target.checked)} />{" "}
          同时清理不再需要的依赖
        </label>
      </Dialog>
    </section>
  );
}
