import type {
  ConntrackSummaryDto,
  HistoryQueryResponseDto,
  IssueTokenRequestDto,
  IssuedTokenResponseDto,
  LoginRequestDto,
  NodeConfigDetailDto,
  NodeConfigsListResponseDto,
  NodeDetailSeriesDto,
  NodeDomainsHistoryResponseDto,
  NodeDomainsResponseDto,
  NodeLanClientsHistoryResponseDto,
  NodeLanClientsResponseDto,
  NodeProbesResponseDto,
  NodeTopologyDto,
  OverviewSnapshotDto,
  RevokeTokenResponseDto,
  RotateTokenRequestDto,
  RotateTokenResponseDto,
  SessionResponseDto,
  TokenListResponseDto,
  UpdateNodeConfigRequestDto,
} from "../generated";

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function requestJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    credentials: "same-origin",
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
  });
  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    try {
      const data = (await res.json()) as { error?: string };
      if (data.error) msg = data.error;
    } catch {
      // ignore parse failure
    }
    throw new ApiError(res.status, msg);
  }
  return (await res.json()) as T;
}

export async function fetchSession(): Promise<SessionResponseDto | null> {
  try {
    return await requestJson<SessionResponseDto>("/api/v1/auth/session", { method: "GET" });
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      return null;
    }
    throw err;
  }
}

export async function login(password: string): Promise<SessionResponseDto> {
  const body: LoginRequestDto = { password };
  return requestJson<SessionResponseDto>("/api/v1/auth/login", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export async function logout(csrfToken: string): Promise<void> {
  await requestJson<{ ok: boolean }>("/api/v1/auth/logout", {
    method: "POST",
    headers: { "X-CSRF-Token": csrfToken },
    body: "{}",
  });
}

export async function fetchOverview(): Promise<OverviewSnapshotDto> {
  return requestJson<OverviewSnapshotDto>("/api/v1/overview", { method: "GET" });
}

export async function fetchTokens(nodeId?: string): Promise<TokenListResponseDto> {
  const qs = nodeId ? `?node_id=${encodeURIComponent(nodeId)}` : "";
  return requestJson<TokenListResponseDto>(`/api/v1/tokens${qs}`, { method: "GET" });
}

export async function issueToken(
  csrfToken: string,
  req: IssueTokenRequestDto,
): Promise<IssuedTokenResponseDto> {
  return requestJson<IssuedTokenResponseDto>("/api/v1/tokens", {
    method: "POST",
    headers: { "X-CSRF-Token": csrfToken },
    body: JSON.stringify(req),
  });
}

export async function rotateToken(
  csrfToken: string,
  tokenId: string,
  req: RotateTokenRequestDto,
): Promise<RotateTokenResponseDto> {
  return requestJson<RotateTokenResponseDto>(
    `/api/v1/tokens/${encodeURIComponent(tokenId)}/rotate`,
    {
      method: "POST",
      headers: { "X-CSRF-Token": csrfToken },
      body: JSON.stringify(req),
    },
  );
}

export async function revokeToken(
  csrfToken: string,
  tokenId: string,
): Promise<RevokeTokenResponseDto> {
  return requestJson<RevokeTokenResponseDto>(
    `/api/v1/tokens/${encodeURIComponent(tokenId)}/revoke`,
    {
      method: "POST",
      headers: { "X-CSRF-Token": csrfToken },
      body: "{}",
    },
  );
}

export async function fetchNodeConfigs(): Promise<NodeConfigsListResponseDto> {
  return requestJson<NodeConfigsListResponseDto>("/api/v1/nodes/configs", { method: "GET" });
}

export async function fetchNodeConfig(nodeId: string): Promise<NodeConfigDetailDto> {
  return requestJson<NodeConfigDetailDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/config`,
    { method: "GET" },
  );
}

export async function updateNodeConfig(
  csrfToken: string,
  nodeId: string,
  req: UpdateNodeConfigRequestDto,
): Promise<NodeConfigDetailDto> {
  return requestJson<NodeConfigDetailDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/config`,
    {
      method: "PUT",
      headers: { "X-CSRF-Token": csrfToken },
      body: JSON.stringify(req),
    },
  );
}

export async function fetchNodeHistory(
  nodeId: string,
  params: {
    metricIds: string[];
    startMs: number;
    endMs: number;
    maxPoints?: number;
    labelsJson?: string;
  },
): Promise<HistoryQueryResponseDto> {
  const sp = new URLSearchParams({
    metric_ids: params.metricIds.join(","),
    start_ms: String(Math.floor(params.startMs)),
    end_ms: String(Math.ceil(params.endMs)),
    max_points: String(params.maxPoints ?? 300),
  });
  if (params.labelsJson) {
    sp.set("labels_json", params.labelsJson);
  }
  return requestJson<HistoryQueryResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/history?${sp.toString()}`,
    { method: "GET" },
  );
}

export async function fetchNodeTopology(nodeId: string): Promise<NodeTopologyDto> {
  return requestJson<NodeTopologyDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/topology`,
    { method: "GET" },
  );
}

export async function fetchNodeProbes(nodeId: string): Promise<NodeProbesResponseDto> {
  return requestJson<NodeProbesResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/probes`,
    { method: "GET" },
  );
}

export async function fetchNodeConntrack(nodeId: string): Promise<ConntrackSummaryDto> {
  return requestJson<ConntrackSummaryDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/conntrack`,
    { method: "GET" },
  );
}

export async function fetchNodeDetailSeries(
  nodeId: string,
  params?: { cpu?: string; iface?: string },
): Promise<NodeDetailSeriesDto> {
  const sp = new URLSearchParams();
  if (params?.cpu) sp.set("cpu", params.cpu);
  if (params?.iface) sp.set("iface", params.iface);
  const qs = sp.toString();
  return requestJson<NodeDetailSeriesDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/series${qs ? `?${qs}` : ""}`,
    { method: "GET" },
  );
}

export async function fetchNodeLanClients(
  nodeId: string,
): Promise<NodeLanClientsResponseDto> {
  return requestJson<NodeLanClientsResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/lan_clients`,
    { method: "GET" },
  );
}

export async function fetchNodeLanClientsHistory(
  nodeId: string,
  params?: { startMs?: number; endMs?: number; scope?: string; limit?: number },
): Promise<NodeLanClientsHistoryResponseDto> {
  const sp = new URLSearchParams();
  if (params?.startMs !== undefined) sp.set("start_ms", String(Math.floor(params.startMs)));
  if (params?.endMs !== undefined) sp.set("end_ms", String(Math.ceil(params.endMs)));
  if (params?.scope) sp.set("scope", params.scope);
  if (params?.limit !== undefined) sp.set("limit", String(params.limit));
  const qs = sp.toString();
  return requestJson<NodeLanClientsHistoryResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/lan_clients/history${qs ? `?${qs}` : ""}`,
    { method: "GET" },
  );
}

export async function fetchNodeDomains(
  nodeId: string,
  params?: { obs?: string; direction?: string },
): Promise<NodeDomainsResponseDto> {
  const sp = new URLSearchParams();
  if (params?.obs) sp.set("obs", params.obs);
  if (params?.direction) sp.set("direction", params.direction);
  const qs = sp.toString();
  return requestJson<NodeDomainsResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/domains${qs ? `?${qs}` : ""}`,
    { method: "GET" },
  );
}

export async function fetchNodeDomainsHistory(
  nodeId: string,
  params?: { startMs?: number; endMs?: number; obs?: string; direction?: string; limit?: number },
): Promise<NodeDomainsHistoryResponseDto> {
  const sp = new URLSearchParams();
  if (params?.startMs !== undefined) sp.set("start_ms", String(Math.floor(params.startMs)));
  if (params?.endMs !== undefined) sp.set("end_ms", String(Math.ceil(params.endMs)));
  if (params?.obs) sp.set("obs", params.obs);
  if (params?.direction) sp.set("direction", params.direction);
  if (params?.limit !== undefined) sp.set("limit", String(params.limit));
  const qs = sp.toString();
  return requestJson<NodeDomainsHistoryResponseDto>(
    `/api/v1/nodes/${encodeURIComponent(nodeId)}/domains/history${qs ? `?${qs}` : ""}`,
    { method: "GET" },
  );
}
