import { Alert, Button, Tag } from "@bixlab/mtone";
import { DetailTable, type DetailColumn } from "../components/DetailTable";
import type {
  DomainHourlyBucketDto, DomainLiveRankDto, DomainObsCoverageDto, DomainRankDto,
  NodeDomainsHistoryResponseDto, NodeDomainsResponseDto,
} from "../generated";
import {
  formatAttributionRatio, formatBytes, formatCoverageLabel, formatDirectionLabel,
  formatDomainEvidenceLabel, formatModuleStateLabel,
} from "../stores/overviewStore";

type DomainRow = DomainRankDto | DomainLiveRankDto;

const domainCoverageColumns: DetailColumn<DomainObsCoverageDto>[] = [
  { key: "scope", title: "网络范围", dataIndex: "scope", width: 100 },
  { key: "obs", compact: "label", title: "观测点", dataIndex: "observation_point", width: 115 },
  {
    key: "observed", compact: "summary",
    title: "观测流量",
    dataIndex: "observed_bytes",
    width: 115,
    render: (_v, r) => <span className="tabular">{formatBytes(r.observed_bytes)}</span>,
  },
  {
    key: "attributed",
    title: "已归属流量",
    dataIndex: "attributed_bytes",
    width: 135,
    render: (_v, r) => <span className="tabular">{formatBytes(r.attributed_bytes)}</span>,
  },
  {
    key: "other",
    title: "其他域名流量",
    dataIndex: "other_bytes",
    width: 115,
    render: (_v, r) => <span className="tabular">{formatBytes(r.other_bytes)}</span>,
  },
  {
    key: "unknown", compact: "summary",
    title: "未归属",
    dataIndex: "unknown_bytes",
    width: 130,
    render: (_v, r) => <span className="tabular">{formatBytes(r.unknown_bytes)}</span>,
  },
  {
    key: "attr_cov", compact: "badge",
    title: "归属覆盖率",
    dataIndex: "attribution_coverage_ratio",
    width: 110,
    render: (_v, r) => (
      <Tag>{formatAttributionRatio(r.attribution_coverage_ratio)}</Tag>
    ),
  },
  {
    key: "meter_cov",
    title: "计量覆盖状态",
    dataIndex: "metering_coverage",
    width: 115,
    render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
  },
  {
    key: "estimated",
    title: "统计方式",
    dataIndex: "estimated",
    width: 90,
    render: (_v, r) => <Tag>{r.estimated ? "含估算" : "直接统计"}</Tag>,
  },
];

const domainColumns: DetailColumn<DomainRow>[] = [
  { key: "scope", title: "网络范围", dataIndex: "scope", width: 95 },
  { key: "obs", title: "观测点", dataIndex: "observation_point", width: 110 },
  {
    key: "direction", compact: "summary",
    title: "方向",
    dataIndex: "direction",
    width: 110,
    render: (_v, r) => <Tag>{formatDirectionLabel(r.direction)}</Tag>,
  },
  {
    key: "domain", compact: "label",
    title: "域名 / 分类",
    dataIndex: "domain",
    width: 210,
    render: (_v, r) => (
      <span className="tabular">
        {r.domain === "other"
          ? "其他域名（合并）"
          : r.domain === "unknown"
            ? "未归属"
            : r.domain}
      </span>
    ),
  },
  {
    key: "evidence", compact: "summary",
    title: "识别依据 / 未归属原因",
    dataIndex: "evidence",
    width: 180,
    render: (_v, r) => <Tag>{formatDomainEvidenceLabel(r.evidence)}</Tag>,
  },
  {
    key: "metering_coverage",
    title: "计量覆盖",
    dataIndex: "metering_coverage",
    width: 100,
    render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
  },
  {
    key: "bytes", compact: "badge",
    title: "流量",
    dataIndex: "bytes",
    width: 110,
    render: (_v, r) => <span className="tabular">{formatBytes(r.bytes)}</span>,
  },
  {
    key: "attr",
    title: "归属状态",
    dataIndex: "is_estimated",
    width: 95,
    render: (_v, r) => (
      <Tag>
        {r.domain === "unknown" ? "未归属"
          : r.is_estimated || r.domain === "other" ? "估算" : "已识别"}
      </Tag>
    ),
  },
];

const domainHourlyColumns: DetailColumn<DomainHourlyBucketDto>[] = [
  {
    key: "bucket", compact: "label",
    title: "起始时间（UTC）",
    dataIndex: "bucket_start_ms",
    width: 170,
    render: (_v, r) => (
      <span className="tabular">
        {new Date(r.bucket_start_ms).toISOString().slice(0, 16).replace("T", " ")}
      </span>
    ),
  },
  { key: "scope", title: "网络范围", dataIndex: "scope", width: 90 },
  { key: "obs", compact: "summary", title: "观测点", dataIndex: "observation_point", width: 110 },
  {
    key: "observed", compact: "summary",
    title: "观测流量",
    dataIndex: "observed_bytes",
    width: 100,
    render: (_v, r) => <span className="tabular">{formatBytes(r.observed_bytes)}</span>,
  },
  {
    key: "attributed",
    title: "已归属流量",
    dataIndex: "attributed_bytes",
    width: 100,
    render: (_v, r) => <span className="tabular">{formatBytes(r.attributed_bytes)}</span>,
  },
  {
    key: "other",
    title: "其他域名流量",
    dataIndex: "other_bytes",
    width: 130,
    render: (_v, r) => <span className="tabular">{formatBytes(r.other_bytes)}</span>,
  },
  {
    key: "unknown",
    title: "未归属",
    dataIndex: "unknown_bytes",
    width: 95,
    render: (_v, r) => <span className="tabular">{formatBytes(r.unknown_bytes)}</span>,
  },
  {
    key: "attr_cov", compact: "badge",
    title: "归属覆盖率",
    dataIndex: "attribution_coverage_ratio",
    width: 105,
    render: (_v, r) => <Tag>{formatAttributionRatio(r.attribution_coverage_ratio)}</Tag>,
  },
  {
    key: "meter_cov",
    title: "计量覆盖",
    dataIndex: "metering_coverage",
    width: 100,
    render: (_v, r) => <Tag>{formatCoverageLabel(r.metering_coverage)}</Tag>,
  },
  {
    key: "merged",
    title: "统计方式 / 节点合并量",
    dataIndex: "merged_rows",
    width: 150,
    render: (_v, r) => (
      <Tag>
        {r.merged_rows > 0
          ? `合并 ${r.merged_rows} 条 (${formatBytes(r.merged_bytes)})`
          : r.estimated
            ? "含估算"
            : "直接统计"}
      </Tag>
    ),
  },
];

export function DomainsPanel({ data, onDaeConnections }: {
  data: NodeDomainsResponseDto | NodeDomainsHistoryResponseDto;
  onDaeConnections?: (domain: string) => void;
}) {
  const live = "module_state" in data ? data : null;
  const history = "hourly" in data ? data : null;
  if (live && !live.domains.length && !live.coverage_by_obs.length
      && (live.coverage === "unavailable" || !["ok", "no_data"].includes(live.module_state))) {
    return <div className="page-stack">
      <Alert tone="info" title={`域名识别${formatModuleStateLabel(live.module_state)}，请检查 Agent 的域名跟踪授权和网络观测点。`} />
      {live.reason && <details className="node-diagnostics"><summary>采集诊断</summary>{live.reason}</details>}
    </div>;
  }

  const columns = onDaeConnections && live ? [...domainColumns, {
    key: "dae", title: "代理连接", width: 118, dataIndex: "domain" as const, compact: "summary" as const,
    render: (_value: unknown, row: DomainRow) => row.domain && !["other", "unknown"].includes(row.domain)
      ? <Button size="small" variant="ghost" aria-label={`查看 ${row.domain} 的 dae 代理连接`}
          onClick={() => onDaeConnections(row.domain)}>查看 dae</Button> : null,
  }] : domainColumns;

  return <div className="page-stack">
    <div className="module-badges tabular">
      {live && <>
        <Tag>状态 {formatModuleStateLabel(live.module_state)}</Tag>
        <Tag>计量覆盖 {formatCoverageLabel(live.coverage)}</Tag>
      </>}
      {history && <>
        <Tag>保留期 {history.retention_days} 天</Tag>
        <Tag>每小时统计记录 {history.hourly.length}</Tag>
      </>}
      <Tag>观测分组 {data.coverage_by_obs.length}</Tag>
      <Tag>排行记录 {history?.total_domains ?? data.domains.length}</Tag>
      {data.estimated && <Tag>含估算</Tag>}
    </div>
    <div className="muted">
      {data.source_note} {history ? "历史流量按小时汇总，时间采用 UTC。" : ""}
      {data.estimated && "估算流量仅供分析，部分域名可能合并为「其他域名」。"}
    </div>
    {live?.reason && <Alert tone="info" title={live.reason} />}
    {history && (history.truncated || history.merged_rows > 0) && (
      <Alert tone="info" title={`当前显示 ${history.returned_domains} / ${history.total_domains} 项。` +
        (history.merged_rows ? `已合并 ${history.merged_rows} 条记录（${formatBytes(history.merged_bytes)}）。` : "")} />
    )}
    {data.coverage_by_obs.length ? <>
      <h3 className="section-title">各观测点的流量与归属覆盖率</h3>
      <DetailTable rowKey={r => `${r.scope}-${r.observation_point}-${r.source}`}
        columns={domainCoverageColumns} dataSource={data.coverage_by_obs} width={1020} />
    </> : <span className="muted" role="status">归属覆盖率无数据</span>}
    {data.domains.length > 0 && <>
      <h3 className="section-title">域名流量排行（估算）</h3>
      <DetailTable<DomainRow> rowKey={r => JSON.stringify([r.scope, r.observation_point, r.direction, r.source,
        r.domain, r.evidence, r.metering_coverage])}
        columns={columns} dataSource={data.domains} width={columns === domainColumns ? 980 : 1098} />
    </>}
    {history && history.hourly.length > 0 && <>
      <h3 className="section-title">每小时流量与归属覆盖率</h3>
      <DetailTable rowKey={r => `${r.bucket_start_ms}-${r.scope}-${r.observation_point}`}
        columns={domainHourlyColumns} dataSource={history.hourly} width={1120} />
    </>}
  </div>;
}
