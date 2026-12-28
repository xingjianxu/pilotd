import type { ReactNode } from "react";
import { Alert, Tag } from "@bixlab/mtone";
import type { NodeTopologyDto } from "../generated";
import { formatCoverageLabel } from "../stores/overviewStore";

export function TopologySection({ id, title, count, action, children }: {
  id: string; title: string; count: number; action?: ReactNode; children: ReactNode;
}) {
  return <section className="topology-section" aria-labelledby={id}>
    <div className="section-header">
      <h3 id={id} tabIndex={-1} className="section-title">{title} <span className="muted">{count || "暂无记录"}</span></h3>
      {count > 0 && action}
    </div>
    {count > 0 && children}
  </section>;
}

export function TopologySnapshot({ topology, online, children }: {
  topology: NodeTopologyDto | null;
  online: boolean;
  children: (snapshot: NodeTopologyDto) => ReactNode;
}) {
  if (!topology) return <span role="status" className="muted">{online ? "等待网络拓扑快照…" : "节点离线，暂无拓扑快照"}</span>;
  const degraded = topology.coverage !== "full" || !!topology.degraded_reason;
  return <div className="page-stack">
    <div className="module-badges tabular">
      <Tag tone={degraded ? "warning" : "success"} title={topology.coverage}>覆盖 {formatCoverageLabel(topology.coverage)}</Tag>
      <span className="muted">{online ? "快照" : "离线快照"} #{topology.snapshot_seq} · {new Date(topology.collected_at_ms).toLocaleString("zh-CN", { hour12: false })}</span>
    </div>
    {degraded && <Alert tone="warning" title="拓扑采集不完整，部分数据可能未上报。" />}
    {topology.degraded_reason && <details className="node-diagnostics">
      <summary>采集诊断</summary><code>{topology.degraded_reason}</code>
    </details>}
    {children(topology)}
  </div>;
}
