import { ApiError, requestJson } from "./client";

export type ProcessRow = {
  pid: number;
  ppid: number;
  name: string;
  user: string | null;
  uid: number | null;
  state: string;
  start_ticks: string;
  cpu_pct: number | null;
  rss_bytes: number | null;
  virt_bytes: number | null;
  threads: number | null;
  nice: number | null;
  priority: number | null;
  last_cpu: number | null;
  cpu_ms: number | null;
  elapsed_ms: number | null;
  unit: string | null;
  read_bps: number | null;
  write_bps: number | null;
  is_agent: boolean;
  kernel_thread?: boolean;
};

export type ProcessTarget = Pick<ProcessRow, "pid" | "start_ticks"> & { session: string };

export type ProcessSnapshot = {
  session: string;
  rows: ProcessRow[];
  sampled_at_ms: number;
  scan_ms: number;
  scanned: number;
  truncated: boolean;
  incomplete: boolean;
  mem_total_bytes: number | null;
  swap_used_bytes: number | null;
  cpu_count: number | null;
  min_interval_ms: number;
  io_available?: boolean;
};

export async function processQuery<T>(
  nodeId: string,
  request: Record<string, unknown>,
  csrfToken: string,
  signal?: AbortSignal,
): Promise<T> {
  const result = await requestJson<T & { error?: string }>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/processes`,
    {
      method: "POST",
      headers: { "X-CSRF-Token": csrfToken },
      body: JSON.stringify(request),
      cache: "no-store",
      signal,
    },
  );
  if (result.error) throw new ApiError(200, result.error);
  return result;
}

export function processErrorLabel(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 401) return "会话已失效，请重新登录。";
    if (error.status === 404 && error.message === "HTTP 404") return "该版本不支持进程查询。";
  }
  const code = typeof error === "string" ? error : error instanceof ApiError ? error.message : undefined;
  switch (code) {
    case "denied":
      return "Agent 本机未授权此进程查询或操作。";
    case "permission_denied":
      return "Agent 缺少所需的 Linux 进程权限。";
    case "not_found":
      return "目标进程或节点已不存在，请刷新确认。";
    case "unsupported":
      return "该节点的 Agent 不支持此进程功能。";
    case "offline":
      return "节点离线，暂时无法查看进程。";
    case "unavailable":
      return "进程查询连接暂不可用，请稍后刷新。";
    case "busy":
      return "进程查询繁忙，请稍后刷新。";
    case "timeout":
      return "进程查询超时，请稍后刷新。";
    case "invalid":
      return "进程查询参数无效。";
    default:
      return "暂时无法获取进程数据，请稍后刷新。";
  }
}
