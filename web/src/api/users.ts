import type { UsersSnapshotDto } from "../generated";
import { requestJson } from "./client";

export type UserView = "accounts" | "sessions" | "history" | "failures";

export type { UsersSnapshotDto as UsersSnapshot } from "../generated";

export function fetchUsers(node: string, view: UserView, signal: AbortSignal) {
  return requestJson<UsersSnapshotDto>(
    `/api/v1/nodes/${encodeURIComponent(node)}/users/${view}`,
    { signal, cache: "no-store" },
  );
}
