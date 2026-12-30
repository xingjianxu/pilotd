import { ApiError, requestJson } from "./client";
import type { FirewallManagementStatus } from "../components/FirewallEditor";

export type Verdict = "accept" | "drop" | "reject";
export type FirewallCounter = { packets: string; bytes: string };
export type NftTable = {
  family: string;
  name: string;
  handle?: number | string;
  comment?: string;
};
export type NftChain = NftTable & {
  table: string;
  type?: string;
  hook?: string;
  prio?: number;
  policy?: string;
};
export type NftSetType = string | string[] | { typeof: unknown };
export type NftSet = NftTable & {
  table: string;
  type?: NftSetType;
  map?: NftSetType;
  flags?: string[];
  elem?: unknown[];
  kind: string;
  elements_omitted?: number;
};
export type NftObject = Record<string, NftTable & { table?: string }>;
export type NftRule = {
  family: string;
  table: string;
  chain: string;
  handle: string;
  expr: unknown[];
  comment?: string;
  verdict: Verdict | null;
  counter: FirewallCounter | null;
  verdict_counted: boolean;
};

export type Ruleset = {
  collected_at_ms: number;
  fingerprint: string | null;
  member_fingerprints?: Record<"tables" | "chains" | "sets" | "rules" | "objects", string[]>;
  truncated: boolean;
  omitted_items: number;
  objects: NftObject[];
  tables: NftTable[];
  chains: NftChain[];
  sets: NftSet[];
  rules: NftRule[];
  verdicts: Record<Verdict, FirewallCounter & { rules: number; counted_rules: number }> & {
    unknown_rules: number;
  };
};

export type LogRank = { name: string; count: number };
export type FirewallLogs = {
  error: string;
  truncated: boolean;
  since_secs: number;
  total: number;
  sources: LogRank[];
  ports: LogRank[];
};

export type FirewallSnapshot = {
  collected_at_secs: number;
  ruleset: Ruleset;
  logs: FirewallLogs;
  management: FirewallManagementStatus | null;
};

export function fetchFirewall(nodeId: string, signal: AbortSignal) {
  return requestJson<FirewallSnapshot>(`/api/v1/nodes/${encodeURIComponent(nodeId)}/firewall`, {
    signal, cache: "no-store",
  });
}

export function firewallError(error: unknown, source = "防火墙"): string {
  if (error instanceof ApiError && error.status === 401) return "会话已失效，请重新登录。";
  const code = error instanceof ApiError ? error.message : error;
  switch (code) {
    case "disabled":
    case "unauthorized":
    case "denied": return `Agent 本机未授权读取${source}。`;
    case "permission_denied": return `Agent 缺少读取${source}所需的系统权限。`;
    case "unsupported": return `该节点的 Agent 或本机环境不支持${source}。`;
    case "not_found": return "找不到该节点。";
    case "offline": return "节点离线。";
    case "unavailable":
    case "stale_connection": return "节点连接暂不可用。";
    case "too_large": return `${source}数据超出采集上限。`;
    case "busy": return "节点正处理其他防火墙请求。";
    case "timeout": return `读取${source}超时。`;
    default: return `无法读取${source}。`;
  }
}

export function retryFirewall(error: unknown) {
  return !(error instanceof ApiError) ||
    [409, 429, 502, 503, 504].includes(error.status) && error.message !== "too_large";
}
