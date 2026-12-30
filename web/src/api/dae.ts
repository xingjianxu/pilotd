import { ApiError, requestJson } from "./client";

export type DaeConnectionFilter = { sourceIps: string[] } | { domain: string };
export type DaeView = "overview" | "connections" | "dns" | "diagnostics";

export function daePath(nodeId: string, resource: DaeView | "selections"): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/dae/${resource}`;
}

export function fetchDae<T>(nodeId: string, view: DaeView, signal: AbortSignal): Promise<T> {
  return requestJson<T>(daePath(nodeId, view), { signal, cache: "no-store" });
}

export function daeErrorLabel(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 401) return "会话已失效，请重新登录。";
    switch (error.message) {
      case "disabled": return "Agent 本机已关闭 dae 监测。";
      case "unconfigured": return "已检测到 dae 进程，当前无法读取原生 API。请检查 dae 的监听开关和本机地址。";
      case "denied": return "读取被拒绝，请核对本机明细授权、API 密钥和文件权限。";
      case "permission_denied": return "已发现 dae，原生 API 需要认证。请在 Agent 本机指定 [dae].token_file。";
      case "api_denied":
      case "authentication_failed": return "dae API 拒绝读取，请检查 Agent 本机的 API 授权。";
      case "unsupported": return "该 Agent 或 dae 版本不支持此视图。";
      case "offline": return "节点离线。";
      case "unavailable": return "本机 dae API 或采集连接暂不可用，请检查服务及回环监听。";
      case "timeout": return "读取 dae 超时。";
      case "busy": return "dae 查询繁忙。";
      case "invalid_response": return "dae 返回了无法识别的响应。";
      case "too_large": return "dae 响应超过读取上限。";
      case "not_found": return "暂未发现本机 dae。服务可用后将自动开始监测。";
      case "not found": return "找不到此节点或 dae 接口。";
    }
    if (error.status === 404 || error.status === 501) return "该 Agent 或 Hub 版本不支持此视图。";
  }
  return "无法读取 dae 数据。";
}

export function retryDae(error: unknown): boolean {
  // Native discovery can succeed later without an Agent restart.
  if (error instanceof ApiError && ["not_found", "unconfigured", "permission_denied"].includes(error.message)) {
    return true;
  }
  return !(error instanceof ApiError && (
    [401, 403, 404, 501].includes(error.status) ||
    ["disabled", "denied", "unsupported", "api_denied", "authentication_failed"].includes(error.message)
  ));
}

export type DaeSnapshot = {
  view: DaeView;
  collected_at_ms: number;
  truncated: boolean;
  errors: { section: string; code: string }[];
  overview: DaeOverview | null;
  connections: DaeConnections | null;
  dns: DaeDns | null;
  diagnostics: DaeDiagnostics | null;
};

export type DaeOverview = {
  process?: {
    pid: number;
    uptime_seconds: number | null;
    rss_bytes: number | null;
    threads: number;
    api_status: "unconfigured" | "permission_denied" | "unsupported";
  };
  version: string | null;
  runtime: {
    instance_id: string;
    state: string;
    uptime_seconds: number | null;
    generation_id: string;
    datapath_state: string;
    observed_by: string;
    tcp: number | null;
    udp: number | null;
    upload_bytes: number | null;
    download_bytes: number | null;
    upload_bps: number | null;
    download_bps: number | null;
  } | null;
  counter_since: string | null;
  outbounds: DaeOutbound[];
  groups: DaeGroup[];
  nodes: DaeNode[];
};

export type DaeOutbound = {
  name: string;
  kind: string;
  active_connections: number;
  upload_bytes: number;
  download_bytes: number;
  errors: number | null;
};

export type DaeGroup = {
  id: string;
  name: string;
  policy: string;
  member_count: number;
  tcp_member_id: string | null;
  udp_member_id: string | null;
};

export type DaeNode = {
  id: string;
  name: string;
  protocol: string | null;
  group_ids: string[];
  health: DaeHealth[];
};

export type DaeHealth = {
  transport: string;
  purpose: string;
  ip_version: string;
  state: string;
  latency_ms: number | null;
  moving_avg_ms: number | null;
  avg10_ms: number | null;
  observed_at: string;
};

export type DaeConnections = {
  visibility: string;
  total_tcp: number;
  total_udp: number;
  rows: DaeConnection[];
};

export type DaeConnection = {
  id: string;
  source_ip: string | null;
  transport: string;
  state: string;
  src: string | null;
  dst: string | null;
  domain: string | null;
  outbound: string | null;
  group_id: string | null;
  node_id: string | null;
  chain_source: string | null;
  upload_bytes: number | null;
  download_bytes: number | null;
};

export type DaeDns = {
  total_entries: number | null;
  capacity: number | null;
  total_records: number | null;
  entries: {
    domain: string;
    qtype: string;
    status: string;
    answers: string[];
    expires_at: string;
  }[];
  records: {
    observed_at: string;
    src: string | null;
    domain: string;
    qtype: string;
    status: string;
    cached: boolean;
    upstream: string | null;
    elapsed_ms: number;
    answers: string[];
  }[];
  rules: DaeRule[];
};

export type DaeRule = {
  direction: string;
  index: number;
  expression: string;
  action: string;
  upstream: string | null;
  kind: string;
  must: boolean;
};

export type DaeDiagnostics = {
  datapath: {
    state: string;
    visibility: string;
    backend: string | null;
    health: string | null;
    programs: string | null;
    hooks: string | null;
    routing_state: string | null;
    routing_generation_id: string | null;
    epoch: string | null;
    maps_state: string | null;
    occupancy: number | null;
    capacity: number | null;
    attachments: {
      name: string;
      kind: string;
      interface: string | null;
      direction: string | null;
      hook: string | null;
      state: string;
    }[];
  } | null;
  generation_id: string | null;
  rules: DaeRule[];
  fallback: string | null;
};

export type DaeSelection = {
  observed_at_ms: number;
  group_id: string;
  group_name: string;
  protocol: string;
  from_node_id: string;
  to_node_id: string;
  from_node_name: string | null;
  to_node_name: string | null;
};

export type DaeSelections = { events: DaeSelection[]; truncated: boolean };
