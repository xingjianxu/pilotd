use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::TokenMetadata;
use crate::storage::observe::StorageCapacityDto;

#[derive(Serialize, TS)]
pub struct TerminalInfoDto {
    pub user: String,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ShellLoginDto {
    pub csrf_token: String,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct TerminalLoginDto {
    pub csrf_token: String,
    pub password: String,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct TerminalResizeDto {
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LoginRequestDto {
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionResponseDto {
    pub authenticated: bool,
    pub csrf_token: String,
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TokenMetadataDto {
    pub token_id: String,
    pub node_id: String,
    pub label: String,
    pub fingerprint_prefix: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number | null")]
    pub expires_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub revoked_at_ms: Option<i64>,
    pub status: String,
}

impl From<TokenMetadata> for TokenMetadataDto {
    fn from(m: TokenMetadata) -> Self {
        Self {
            token_id: m.token_id,
            node_id: m.node_id,
            label: m.label,
            fingerprint_prefix: m.fingerprint_prefix,
            created_at_ms: m.created_at_ms,
            expires_at_ms: m.expires_at_ms,
            revoked_at_ms: m.revoked_at_ms,
            status: m.status.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TokenListResponseDto {
    pub tokens: Vec<TokenMetadataDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct IssueTokenRequestDto {
    pub node_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct IssuedTokenResponseDto {
    pub token: String,
    pub token_id: String,
    pub node_id: String,
    pub label: String,
    pub fingerprint_prefix: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number | null")]
    pub expires_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub revoked_at_ms: Option<i64>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RotateTokenRequestDto {
    #[serde(default = "default_grace_ttl")]
    #[ts(type = "number")]
    pub grace_ttl_secs: u64,
    #[serde(default)]
    pub label: Option<String>,
}

fn default_grace_ttl() -> u64 {
    300
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RotateTokenResponseDto {
    pub token: String,
    pub token_id: String,
    pub node_id: String,
    pub label: String,
    pub fingerprint_prefix: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number | null")]
    pub expires_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub revoked_at_ms: Option<i64>,
    pub status: String,
    pub rotated_from: String,
    #[ts(type = "number")]
    pub old_expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RevokeTokenResponseDto {
    pub token_id: String,
    #[ts(type = "number")]
    pub revoked_at_ms: i64,
    #[ts(type = "number")]
    pub closed_streams: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MetricDatumDto {
    pub value: Option<f64>,
    pub quality: String,
    #[ts(type = "number | null")]
    pub collected_at_ms: Option<i64>,
    pub provisional: bool,
}

impl MetricDatumDto {
    pub fn no_data() -> Self {
        Self {
            value: None,
            quality: "no_data".to_string(),
            collected_at_ms: None,
            provisional: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PrimaryInterfaceDto {
    pub iface: String,
    pub operstate: String,
    pub rx_bytes_per_sec: MetricDatumDto,
    pub tx_bytes_per_sec: MetricDatumDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModuleHealthDto {
    pub module_id: String,
    pub state: String,
    #[serde(default)]
    pub coverage: String,
    pub active_interval_ms: u32,
    #[ts(type = "number")]
    pub samples_emitted: u64,
    #[ts(type = "number")]
    pub errors: u64,
    #[ts(type = "number")]
    pub drops: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub kernel_ring_drops: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub map_entries_used: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub map_entries_max: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub map_evictions: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BufferStatsDto {
    #[ts(type = "number")]
    pub buffered_batches: u64,
    #[ts(type = "number")]
    pub buffered_bytes: u64,
    #[ts(type = "number")]
    pub in_flight_batches: u64,
    #[ts(type = "number")]
    pub oldest_batch_age_ms: u64,
    #[ts(type = "number")]
    pub evicted_batches: u64,
    #[ts(type = "number")]
    pub dropped_oversize_samples: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ActiveLeaseDto {
    pub lease_id: String,
    pub module_id: String,
    pub requested_interval_ms: u32,
    pub effective_interval_ms: u32,
    pub include_details: bool,
    pub effective_include_details: bool,
    pub effective_ttl_ms: u32,
    pub accepted: bool,
    pub reason: String,
    #[ts(type = "number")]
    pub subscriber_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModuleSubscriptionDto {
    pub node_id: String,
    pub module_id: String,
    pub interval_ms: u32,
    #[serde(default)]
    pub include_details: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FlowEntryDto {
    pub src_ip: String,
    pub dst_ip: String,
    pub src_port: u32,
    pub dst_port: u32,
    pub proto: u32,
    pub nat_src_ip: Option<String>,
    pub nat_dst_ip: Option<String>,
    pub nat_src_port: u32,
    pub nat_dst_port: u32,
    pub tcp_state: String,
    pub fwmark: Option<u32>,
    pub ctmark: Option<u32>,
    #[ts(type = "number")]
    pub packets_orig: u64,
    #[ts(type = "number")]
    pub packets_reply: u64,
    pub acct_available: bool,
    #[ts(type = "number")]
    pub bytes_orig: u64,
    #[ts(type = "number")]
    pub bytes_reply: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TcpStateCountDto {
    pub state: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ClientActiveFlowsDto {
    pub client_ip: String,
    pub active_flows: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FlowSnapshotDto {
    pub node_id: String,
    #[ts(type = "number")]
    pub snapshot_id: u64,
    #[ts(type = "number")]
    pub collected_at_ms: i64,
    pub aggregation_coverage: String,
    pub display_truncated: bool,
    pub scan_incomplete: bool,
    pub filter_scope: String,
    pub total_scanned: u32,
    pub entries: Vec<FlowEntryDto>,
    pub tcp_state_counts: Vec<TcpStateCountDto>,
    pub client_active_flows: Vec<ClientActiveFlowsDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InterfaceInfoDto {
    pub name: String,
    pub ifindex: u32,
    pub operstate: String,
    pub mtu: u32,
    pub kind: String,
    pub parent_iface: String,
    pub vlan_id: u32,
    pub mac: String,
    #[ts(type = "number | null")]
    pub pppoe_uptime_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RouteEntryDto {
    pub dst_ip: String,
    pub prefix_len: u32,
    pub gateway_ip: String,
    pub out_iface: String,
    pub metric: u32,
    pub table_id: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NeighborEntryDto {
    pub ip: String,
    pub mac: String,
    pub iface: String,
    pub state: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WireGuardPeerDto {
    pub iface: String,
    pub public_key_b64: String,
    pub endpoint_ip: String,
    pub endpoint_port: u32,
    #[ts(type = "number")]
    pub latest_handshake_sec: i64,
    #[ts(type = "number")]
    pub rx_bytes: u64,
    #[ts(type = "number")]
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeTopologyDto {
    pub node_id: String,
    #[ts(type = "number")]
    pub collected_at_ms: i64,
    #[ts(type = "number")]
    pub snapshot_seq: u64,
    pub coverage: String,
    pub degraded_reason: String,
    pub interfaces: Vec<InterfaceInfoDto>,
    pub routes: Vec<RouteEntryDto>,
    pub neighbors: Vec<NeighborEntryDto>,
    pub wg_peers: Vec<WireGuardPeerDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProbeTargetSummaryDto {
    pub target: String,
    pub protocol: String,
    pub rtt_ms: MetricDatumDto,
    pub jitter_ms: MetricDatumDto,
    pub loss_ppm: MetricDatumDto,
    pub sent: MetricDatumDto,
    pub lost: MetricDatumDto,
    pub dns_duration_ms: MetricDatumDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeProbesResponseDto {
    pub node_id: String,
    pub targets: Vec<ProbeTargetSummaryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TrafficSourceBucketDto {
    pub source: String,
    pub obs: String,
    pub target: String,
    pub ip_version: String,
    pub policy: String,
    pub latest_bytes_delta: MetricDatumDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeTrafficSummaryDto {
    pub node_id: String,
    pub note: String,
    pub tc_observations: Vec<TrafficSourceBucketDto>,
    pub cgroup_services: Vec<TrafficSourceBucketDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LanClientRankDto {
    pub scope: String,
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub evidence: String,
    pub policy: String,
    #[ts(type = "number")]
    pub upload_bytes: u64,
    #[ts(type = "number")]
    pub download_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number | null")]
    pub last_collected_at_ms: Option<i64>,
    pub quality: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeLanClientsResponseDto {
    pub node_id: String,
    pub module_state: String,
    pub coverage: String,
    pub reason: String,
    pub source_note: String,
    pub clients: Vec<LanClientRankDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LanClientHourlyRankDto {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub evidence: String,
    pub policy: String,
    #[ts(type = "number")]
    pub upload_bytes: u64,
    #[ts(type = "number")]
    pub download_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub covered_duration_ms: u64,
    #[ts(type = "number")]
    pub sample_count: u64,
    #[ts(type = "number")]
    pub quality_flags: u32,
    pub is_overflow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LanClientPolicyRankDto {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub policy: String,
    #[ts(type = "number")]
    pub upload_bytes: u64,
    #[ts(type = "number")]
    pub download_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub client_count: u64,
    #[ts(type = "number")]
    pub quality_flags: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LanClientHourlyBucketDto {
    #[ts(type = "number")]
    pub bucket_start_ms: i64,
    #[ts(type = "number")]
    pub upload_bytes: u64,
    #[ts(type = "number")]
    pub download_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub covered_duration_ms: u64,
    #[ts(type = "number")]
    pub quality_flags: u32,
    #[ts(type = "number")]
    pub merged_rows: u64,
    #[ts(type = "number")]
    pub merged_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeLanClientsHistoryResponseDto {
    pub node_id: String,
    #[ts(type = "number")]
    pub window_start_ms: i64,
    #[ts(type = "number")]
    pub window_end_ms: i64,
    pub retention_days: u32,
    pub truncated: bool,
    #[ts(type = "number")]
    pub merged_rows: u64,
    #[ts(type = "number")]
    pub merged_bytes: u64,
    #[ts(type = "number")]
    pub total_clients: u64,
    #[ts(type = "number")]
    pub returned_clients: u64,
    pub source_note: String,
    pub clients: Vec<LanClientHourlyRankDto>,
    pub policies: Vec<LanClientPolicyRankDto>,
    pub hourly: Vec<LanClientHourlyBucketDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DomainRankDto {
    pub scope: String,
    pub observation_point: String,
    pub direction: String,
    pub source: String,
    pub domain: String,
    pub evidence: String,
    pub metering_coverage: String,
    #[ts(type = "number")]
    pub bytes: u64,
    #[ts(type = "number")]
    pub sample_count: u64,
    #[ts(type = "number")]
    pub covered_duration_ms: u64,
    #[ts(type = "number")]
    pub quality_flags: u32,
    pub is_estimated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DomainLiveRankDto {
    pub scope: String,
    pub observation_point: String,
    pub direction: String,
    pub source: String,
    pub domain: String,
    pub evidence: String,
    pub metering_coverage: String,
    #[ts(type = "number")]
    pub bytes: u64,
    #[ts(type = "number | null")]
    pub last_collected_at_ms: Option<i64>,
    pub quality: String,
    pub is_estimated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeDomainsResponseDto {
    pub node_id: String,
    pub module_state: String,
    pub coverage: String,
    pub reason: String,
    pub source_note: String,
    pub estimated: bool,
    pub domains: Vec<DomainLiveRankDto>,
    pub coverage_by_obs: Vec<DomainObsCoverageDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DomainObsCoverageDto {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    #[ts(type = "number")]
    pub observed_bytes: u64,
    #[ts(type = "number")]
    pub attributed_bytes: u64,
    #[ts(type = "number")]
    pub other_bytes: u64,
    #[ts(type = "number")]
    pub unknown_bytes: u64,
    pub attribution_coverage_ratio: Option<f64>,
    pub metering_coverage: String,
    #[ts(type = "number")]
    pub quality_flags: u32,
    pub estimated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DomainHourlyBucketDto {
    #[ts(type = "number")]
    pub bucket_start_ms: i64,
    pub scope: String,
    pub observation_point: String,
    #[ts(type = "number")]
    pub observed_bytes: u64,
    #[ts(type = "number")]
    pub attributed_bytes: u64,
    #[ts(type = "number")]
    pub other_bytes: u64,
    #[ts(type = "number")]
    pub unknown_bytes: u64,
    pub attribution_coverage_ratio: Option<f64>,
    pub metering_coverage: String,
    #[ts(type = "number")]
    pub quality_flags: u32,
    pub estimated: bool,
    #[ts(type = "number")]
    pub merged_rows: u64,
    #[ts(type = "number")]
    pub merged_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeDomainsHistoryResponseDto {
    pub node_id: String,
    #[ts(type = "number")]
    pub window_start_ms: i64,
    #[ts(type = "number")]
    pub window_end_ms: i64,
    pub retention_days: u32,
    pub truncated: bool,
    pub estimated: bool,
    #[ts(type = "number")]
    pub merged_rows: u64,
    #[ts(type = "number")]
    pub merged_bytes: u64,
    #[ts(type = "number")]
    pub total_domains: u64,
    #[ts(type = "number")]
    pub returned_domains: u64,
    pub source_note: String,
    pub domains: Vec<DomainRankDto>,
    pub coverage_by_obs: Vec<DomainObsCoverageDto>,
    pub hourly: Vec<DomainHourlyBucketDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ConntrackSummaryDto {
    pub node_id: String,
    pub count: MetricDatumDto,
    pub max: MetricDatumDto,
    pub utilization_pct: MetricDatumDto,
    pub insert_failed: MetricDatumDto,
    pub drop: MetricDatumDto,
    pub early_drop: MetricDatumDto,
    pub module_state: String,
    pub reason: String,
    pub capacity_available: bool,
    pub stats_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeOverviewDto {
    pub node_id: String,
    pub online: bool,
    pub hostname: String,
    pub kernel_release: String,
    pub arch: String,
    pub agent_version: String,
    #[ts(type = "number")]
    pub connected_at_ms: i64,
    #[ts(type = "number")]
    pub last_seen_ms: i64,
    #[ts(type = "number | null")]
    pub last_sample_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub data_age_ms: Option<i64>,
    #[ts(type = "number")]
    pub acked_seq: u64,
    #[ts(type = "number")]
    pub session_changes: u64,
    pub backfilling: bool,
    pub buffer: Option<BufferStatsDto>,
    pub cpu_utilization: MetricDatumDto,
    pub softirq_pct: MetricDatumDto,
    pub mem_used_pct: MetricDatumDto,
    pub mem_used_bytes: MetricDatumDto,
    pub mem_total_bytes: MetricDatumDto,
    pub load_1m: MetricDatumDto,
    pub primary_net_if: Option<PrimaryInterfaceDto>,
    pub modules: Vec<ModuleHealthDto>,
    #[serde(default)]
    pub capabilities: Vec<ModuleCapabilityDto>,
    #[serde(default)]
    pub active_leases: Vec<ActiveLeaseDto>,
    #[serde(default)]
    pub conntrack: Option<ConntrackSummaryDto>,
    #[serde(default)]
    pub probes: Vec<ProbeTargetSummaryDto>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub pppoe_uptime_secs: Option<u64>,
    #[serde(default)]
    pub available_cpus: Vec<String>,
    #[serde(default)]
    pub available_ifaces: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MonitorSeriesDto {
    pub metric_id: String,
    pub labels_json: String,
    pub values: Vec<Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MonitorWindowDto {
    #[ts(type = "number")]
    pub server_time_ms: i64,
    #[ts(type = "number[]")]
    pub timestamps_ms: Vec<i64>,
    pub intervals_ms: Vec<u32>,
    pub series: Vec<MonitorSeriesDto>,
    pub truncated: bool,
    pub provisional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemorySeriesDto {
    #[ts(type = "number[]")]
    pub timestamps_ms: Vec<i64>,
    pub intervals_ms: Vec<u32>,
    pub provisional: Vec<bool>,
    pub values: std::collections::BTreeMap<String, Vec<Option<f64>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeDetailSeriesDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub memory: Option<MemorySeriesDto>,
    pub node_id: String,
    pub cpu: String,
    pub iface: Option<String>,
    pub available_cpus: Vec<String>,
    pub available_ifaces: Vec<String>,
    pub cpu_util: Vec<SeriesPointDto>,
    pub cpu_softirq_pct: Vec<SeriesPointDto>,
    pub cpu_iowait_pct: Vec<SeriesPointDto>,
    pub softirq_net_rx_rate: Vec<SeriesPointDto>,
    pub softirq_net_tx_rate: Vec<SeriesPointDto>,
    pub if_rx_bytes_rate: Vec<SeriesPointDto>,
    pub if_tx_bytes_rate: Vec<SeriesPointDto>,
    pub if_rx_pps: Vec<SeriesPointDto>,
    pub if_tx_pps: Vec<SeriesPointDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SeriesPointDto {
    #[ts(type = "number")]
    pub ts_ms: i64,
    pub value: Option<f64>,
    pub quality: String,
    pub provisional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeSeriesDto {
    pub node_id: String,
    pub primary_iface: Option<String>,
    pub cpu: Vec<SeriesPointDto>,
    pub softirq: Vec<SeriesPointDto>,
    pub net_rx: Vec<SeriesPointDto>,
    pub net_tx: Vec<SeriesPointDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StorageSummaryDto {
    pub storage_ok: bool,
    #[ts(type = "number")]
    pub db_size_bytes: u64,
    #[ts(type = "number")]
    pub committed_batches: u64,
    #[ts(type = "number")]
    pub committed_gaps: u64,
    #[ts(type = "number")]
    pub write_errors: u64,
    #[ts(type = "number")]
    pub pending_batches: usize,
    #[ts(type = "number")]
    pub pending_bytes: usize,
    pub last_write_error: Option<String>,
    #[serde(default)]
    #[ts(type = "number")]
    pub realtime_memory_bytes: usize,
    #[serde(default)]
    #[ts(type = "number")]
    pub realtime_peak_memory_bytes: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub realtime_memory_budget_bytes: usize,
    #[serde(default)]
    #[ts(type = "number")]
    pub slow_client_disconnects: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub flow_snapshot_replacements: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub pending_recompute_buckets: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub retention_deleted_rows: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct HistoryPointDto {
    #[ts(type = "number")]
    pub bucket_start_ms: i64,
    #[ts(type = "number")]
    pub sample_count: i64,
    #[ts(type = "number")]
    pub covered_duration_ms: i64,
    pub coverage_ratio: f64,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub weighted_mean: Option<f64>,
    #[ts(type = "number")]
    pub delta_sum: i64,
    pub effective_rate_per_sec: Option<f64>,
    pub peak_rate: Option<f64>,
    #[ts(type = "number")]
    pub ratio_num: i64,
    #[ts(type = "number")]
    pub ratio_den: i64,
    pub loss_ppm: Option<u32>,
    #[ts(type = "number")]
    pub quality_flags: i64,
    pub last_state: Option<String>,
    pub state_durations_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct HistorySeriesDto {
    pub metric_id: String,
    pub labels_json: String,
    pub points: Vec<HistoryPointDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct HistoryQueryResponseDto {
    pub node_id: String,
    pub source_tier: String,
    #[ts(type = "number")]
    pub granularity_ms: i64,
    #[ts(type = "number")]
    pub start_ms: i64,
    #[ts(type = "number")]
    pub end_ms: i64,
    pub pending_recompute: bool,
    pub gaps: Vec<SequenceGapDto>,
    pub series: Vec<HistorySeriesDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct OverviewSnapshotDto {
    #[ts(type = "number")]
    pub server_time_ms: i64,
    pub nodes: Vec<NodeOverviewDto>,
    pub series: Vec<NodeSeriesDto>,
    pub storage: StorageSummaryDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModuleConfigDto {
    pub module_id: String,
    pub enabled: bool,
    pub interval_ms: u32,
    #[serde(default)]
    pub realtime_interval_ms: u32,
    #[serde(default)]
    pub topology_every_n: u32,
    #[serde(default)]
    pub details_allowed: bool,
    #[serde(default)]
    pub probe_targets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModuleCapabilityDto {
    pub module_id: String,
    pub state: String,
    pub min_interval_ms: u32,
    pub supports_details: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SequenceGapDto {
    #[ts(type = "number")]
    pub first_seq: u64,
    #[ts(type = "number")]
    pub last_seq: u64,
    pub reason: String,
    #[ts(type = "number")]
    pub recorded_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeIngestStatsDto {
    #[ts(type = "number")]
    pub dropped_expired_samples: u64,
    #[ts(type = "number")]
    pub dropped_anomaly_samples: u64,
    #[ts(type = "number")]
    pub gap_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeConfigDetailDto {
    pub node_id: String,
    pub online: bool,
    #[ts(type = "number")]
    pub desired_version: u64,
    pub desired_modules: Vec<ModuleConfigDto>,
    #[ts(type = "number")]
    pub effective_version: u64,
    pub effective_modules: Vec<ModuleConfigDto>,
    pub last_ack_status: String,
    pub last_ack_reason: String,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
    pub capabilities: Vec<ModuleCapabilityDto>,
    pub modules: Vec<ModuleHealthDto>,
    pub buffer: Option<BufferStatsDto>,
    pub ingest_stats: NodeIngestStatsDto,
    pub gaps: Vec<SequenceGapDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeConfigsListResponseDto {
    pub nodes: Vec<NodeConfigDetailDto>,
    pub storage: StorageSummaryDto,
    #[serde(default)]
    pub capacity: StorageCapacityDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UpdateNodeConfigRequestDto {
    pub modules: Vec<ModuleConfigDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UserAccountDto {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub primary_group: String,
    pub groups: Vec<String>,
    pub home: String,
    pub shell: String,
    pub status: String,
    #[ts(type = "number | null")]
    pub last_login: Option<i64>,
    pub last_host: String,
    pub last_tty: String,
    pub last_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UserSessionDto {
    pub user: String,
    pub tty: String,
    pub host: String,
    #[ts(type = "number")]
    pub login: i64,
    #[ts(type = "number | null")]
    pub logout: Option<i64>,
    #[ts(type = "number | null")]
    pub idle_secs: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LoginFailureDto {
    pub user: String,
    pub host: String,
    pub reason: String,
    #[ts(type = "number")]
    pub time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UsersSnapshotDto {
    #[ts(type = "number")]
    pub collected_at_secs: i64,
    pub view: String,
    pub source: String,
    pub warnings: Vec<String>,
    pub truncated: bool,
    pub accounts: Vec<UserAccountDto>,
    pub sessions: Vec<UserSessionDto>,
    pub failures: Vec<LoginFailureDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DiskDeviceDto {
    pub name: String,
    pub kind: String,
    pub model: String,
    pub parents: Vec<String>,
    #[ts(type = "number")]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DiskFilesystemDto {
    pub id: String,
    pub fs_type: String,
    pub devices: Vec<String>,
    pub mount_points: Vec<String>,
    #[ts(type = "number | null")]
    pub total_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub used_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub available_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DiskSubvolumeDto {
    pub filesystem_id: String,
    #[ts(type = "number")]
    pub subvol_id: u64,
    pub path: String,
    pub mount_points: Vec<String>,
    pub quota_status: String,
    #[ts(type = "number | null")]
    pub referenced_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub exclusive_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DiskResponseDto {
    #[ts(type = "number")]
    pub collected_at_secs: i64,
    pub devices: Vec<DiskDeviceDto>,
    pub filesystems: Vec<DiskFilesystemDto>,
    pub subvolumes: Vec<DiskSubvolumeDto>,
    pub truncated: bool,
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DhcpLeaseDto {
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub client_id: String,
    #[ts(type = "number")]
    pub expires_at_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DhcpResponseDto {
    #[ts(type = "number")]
    pub collected_at_secs: i64,
    pub leases: Vec<DhcpLeaseDto>,
    pub truncated: bool,
    pub malformed_lines: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SystemdServiceDto {
    pub name: String,
    pub description: String,
    pub active_state: String,
    pub sub_state: String,
    pub unit_file_state: String,
    pub can_control: bool,
    pub can_log: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SystemdServicesResponseDto {
    pub services: Vec<SystemdServiceDto>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SystemdActionDto {
    Start,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SystemdActionRequestDto {
    pub unit: String,
    pub action: SystemdActionDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct JournalEntryDto {
    pub cursor: String,
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    pub priority: u32,
    pub message: String,
    pub category: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SystemdLogsResponseDto {
    pub entries: Vec<JournalEntryDto>,
    pub has_more: bool,
    pub scan_cursor: String,
    pub newest_cursor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Subscribe {
        #[serde(default)]
        node_ids: Vec<String>,
        #[serde(default)]
        modules: Vec<String>,
        #[serde(default)]
        requests: Vec<ModuleSubscriptionDto>,
        #[serde(default)]
        view: Option<String>,
    },
    Ping {
        id: String,
    },
    JournalFollow {
        node_id: String,
        unit: String,
        #[serde(default)]
        cursor: String,
    },
    SystemJournalFollow {
        node_id: String,
        subscription_id: u32,
        #[serde(default)]
        cursor: String,
        #[serde(default)]
        category: String,
        max_priority: Option<u32>,
    },
    JournalCancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    Snapshot {
        snapshot: OverviewSnapshotDto,
    },
    Delta {
        #[ts(type = "number")]
        server_time_ms: i64,
        node: Box<NodeOverviewDto>,
        points: NodeSeriesDto,
        storage: StorageSummaryDto,
    },
    FlowSnapshot {
        snapshot: FlowSnapshotDto,
    },
    FlowCleared {
        node_id: String,
    },
    Topology {
        topology: NodeTopologyDto,
    },
    LeaseStatus {
        node_id: String,
        leases: Vec<ActiveLeaseDto>,
    },
    Pong {
        id: String,
        #[ts(type = "number")]
        server_time_ms: i64,
    },
    Error {
        message: String,
    },
    SystemJournal {
        node_id: String,
        subscription_id: u32,
        entries: Vec<JournalEntryDto>,
        error: String,
    },
    Journal {
        node_id: String,
        unit: String,
        entries: Vec<JournalEntryDto>,
        error: String,
    },
}

pub fn export_all_ts_types(out_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if out_dir.exists() {
        for entry in fs::read_dir(out_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("ts") {
                fs::remove_file(path)?;
            }
        }
    } else {
        fs::create_dir_all(out_dir)?;
    }

    TerminalInfoDto::export_all_to(out_dir)?;
    ShellLoginDto::export_all_to(out_dir)?;
    TerminalLoginDto::export_all_to(out_dir)?;
    TerminalResizeDto::export_all_to(out_dir)?;
    LoginRequestDto::export_all_to(out_dir)?;
    SessionResponseDto::export_all_to(out_dir)?;
    TokenMetadataDto::export_all_to(out_dir)?;
    TokenListResponseDto::export_all_to(out_dir)?;
    IssueTokenRequestDto::export_all_to(out_dir)?;
    IssuedTokenResponseDto::export_all_to(out_dir)?;
    RotateTokenRequestDto::export_all_to(out_dir)?;
    RotateTokenResponseDto::export_all_to(out_dir)?;
    RevokeTokenResponseDto::export_all_to(out_dir)?;
    MetricDatumDto::export_all_to(out_dir)?;
    BufferStatsDto::export_all_to(out_dir)?;
    ActiveLeaseDto::export_all_to(out_dir)?;
    ModuleSubscriptionDto::export_all_to(out_dir)?;
    FlowEntryDto::export_all_to(out_dir)?;
    TcpStateCountDto::export_all_to(out_dir)?;
    ClientActiveFlowsDto::export_all_to(out_dir)?;
    FlowSnapshotDto::export_all_to(out_dir)?;
    InterfaceInfoDto::export_all_to(out_dir)?;
    RouteEntryDto::export_all_to(out_dir)?;
    NeighborEntryDto::export_all_to(out_dir)?;
    WireGuardPeerDto::export_all_to(out_dir)?;
    NodeTopologyDto::export_all_to(out_dir)?;
    ProbeTargetSummaryDto::export_all_to(out_dir)?;
    NodeProbesResponseDto::export_all_to(out_dir)?;
    TrafficSourceBucketDto::export_all_to(out_dir)?;
    NodeTrafficSummaryDto::export_all_to(out_dir)?;
    LanPeersDto::export_all_to(out_dir)?;
    LanClientRankDto::export_all_to(out_dir)?;
    NodeLanClientsResponseDto::export_all_to(out_dir)?;
    LanClientHourlyRankDto::export_all_to(out_dir)?;
    LanClientPolicyRankDto::export_all_to(out_dir)?;
    LanClientHourlyBucketDto::export_all_to(out_dir)?;
    NodeLanClientsHistoryResponseDto::export_all_to(out_dir)?;
    DomainRankDto::export_all_to(out_dir)?;
    DomainLiveRankDto::export_all_to(out_dir)?;
    DomainObsCoverageDto::export_all_to(out_dir)?;
    DomainHourlyBucketDto::export_all_to(out_dir)?;
    NodeDomainsResponseDto::export_all_to(out_dir)?;
    NodeDomainsHistoryResponseDto::export_all_to(out_dir)?;
    ConntrackSummaryDto::export_all_to(out_dir)?;
    PrimaryInterfaceDto::export_all_to(out_dir)?;
    ModuleHealthDto::export_all_to(out_dir)?;
    NodeOverviewDto::export_all_to(out_dir)?;
    MonitorWindowDto::export_all_to(out_dir)?;
    NodeDetailSeriesDto::export_all_to(out_dir)?;
    SeriesPointDto::export_all_to(out_dir)?;
    NodeSeriesDto::export_all_to(out_dir)?;
    StorageSummaryDto::export_all_to(out_dir)?;
    HistoryPointDto::export_all_to(out_dir)?;
    HistorySeriesDto::export_all_to(out_dir)?;
    HistoryQueryResponseDto::export_all_to(out_dir)?;
    OverviewSnapshotDto::export_all_to(out_dir)?;
    ModuleConfigDto::export_all_to(out_dir)?;
    ModuleCapabilityDto::export_all_to(out_dir)?;
    SequenceGapDto::export_all_to(out_dir)?;
    NodeIngestStatsDto::export_all_to(out_dir)?;
    NodeConfigDetailDto::export_all_to(out_dir)?;
    NodeConfigsListResponseDto::export_all_to(out_dir)?;
    UpdateNodeConfigRequestDto::export_all_to(out_dir)?;
    UsersSnapshotDto::export_all_to(out_dir)?;
    HardwareAssetsResponseDto::export_all_to(out_dir)?;
    pilotd_packages::PackageReply::export_all_to(out_dir)?;
    pilotd_packages::PackagePlan::export_all_to(out_dir)?;
    PortsResponseDto::export_all_to(out_dir)?;
    DiskResponseDto::export_all_to(out_dir)?;
    DhcpResponseDto::export_all_to(out_dir)?;
    SystemdServicesResponseDto::export_all_to(out_dir)?;
    SystemdActionRequestDto::export_all_to(out_dir)?;
    SystemdLogsResponseDto::export_all_to(out_dir)?;
    WsClientMessage::export_all_to(out_dir)?;
    WsServerMessage::export_all_to(out_dir)?;

    let mut names: Vec<String> = fs::read_dir(out_dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".ts") && n != "index.ts")
        .map(|n| n.trim_end_matches(".ts").to_string())
        .collect();
    names.sort();

    let mut index = String::from(
        "// This file was generated by pilotd-hub ts-rs exporter. Do not edit manually.\n",
    );
    for name in names {
        index.push_str(&format!("export type {{ {name} }} from \"./{name}\";\n"));
    }
    fs::write(out_dir.join("index.ts"), index)?;
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, TS)]
pub struct LanPeerRowDto {
    pub ips: Vec<String>,
    pub scopes: Vec<String>,
    pub via: String,
    pub scope: String,
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub peer: String,
    #[ts(type = "number")]
    pub upload: u64,
    #[ts(type = "number")]
    pub download: u64,
    pub up_bps: Option<f64>,
    pub down_bps: Option<f64>,
    #[ts(type = "number")]
    pub merged: u64,
    #[ts(type = "number")]
    pub last_ms: i64,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct LanPeerPointDto {
    #[ts(type = "number")]
    pub ts: i64,
    pub up_bps: Option<f64>,
    pub down_bps: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, TS)]
pub struct LanPeersDto {
    pub device: Option<LanPeerRowDto>,
    pub interfaces: Vec<LanPeerRowDto>,
    pub rows: Vec<LanPeerRowDto>,
    pub total: usize,
    pub points: Vec<LanPeerPointDto>,
    pub partial: bool,
    #[ts(type = "number")]
    pub last_ms: i64,
    pub offline: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct PortOwnerDto {
    pub pid: u32,
    pub start_ticks: String,
    pub name: String,
    pub user: String,
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct PortEndpointDto {
    pub protocol: String,
    pub address: String,
    pub port: u32,
    pub ifindex: u32,
    pub owners: Vec<PortOwnerDto>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct PortsResponseDto {
    pub session: String,
    #[ts(type = "number")]
    pub collected_at_secs: i64,
    pub endpoints: Vec<PortEndpointDto>,
    pub partial: bool,
    pub truncated: bool,
    pub owners_restricted: bool,
    pub owners_partial: bool,
}

#[derive(Serialize, TS)]
pub struct HardwareSystemDto {
    pub cpu_model: String,
    pub cpu_vendor: String,
    pub arch: String,
    pub sockets: Option<u32>,
    pub cores: Option<u32>,
    pub threads: Option<u32>,
    pub microcode: String,
    pub vendor: String,
    pub product: String,
    pub serial: String,
    pub uuid: String,
    pub board_vendor: String,
    pub board_model: String,
    pub board_version: String,
    pub board_serial: String,
    pub bios_vendor: String,
    pub bios_version: String,
    pub bios_date: String,
    pub boot_mode: String,
}

#[derive(Serialize, TS)]
pub struct HardwareMemoryDto {
    pub slot: u32,
    pub locator: String,
    pub bank: String,
    pub present: Option<bool>,
    #[ts(type = "number | null")]
    pub size_bytes: Option<u64>,
    pub kind: String,
    pub form_factor: String,
    pub speed_mts: Option<u32>,
    pub configured_mts: Option<u32>,
    pub manufacturer: String,
    pub part_number: String,
    pub serial: String,
}

#[derive(Serialize, TS)]
pub struct HardwarePciDto {
    pub address: String,
    pub class_code: String,
    pub class_name: String,
    pub vendor_id: String,
    pub device_id: String,
    pub vendor: String,
    pub model: String,
    pub driver: String,
    pub serial: String,
}

#[derive(Serialize, TS)]
pub struct HardwareUsbDto {
    pub port: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: String,
    pub product: String,
    pub speed_mbps: String,
    pub drivers: String,
    pub serial: String,
}

#[derive(Serialize, TS)]
pub struct HardwareNicDto {
    pub name: String,
    pub bus: String,
    pub model: String,
    pub mac: String,
    pub driver: String,
    pub driver_version: String,
    pub firmware: String,
}

#[derive(Serialize, TS)]
pub struct HardwareAssetsResponseDto {
    #[ts(type = "number")]
    pub collected_at_secs: i64,
    pub identifiers_allowed: bool,
    pub system: HardwareSystemDto,
    pub memory: Vec<HardwareMemoryDto>,
    pub pci: Vec<HardwarePciDto>,
    pub usb: Vec<HardwareUsbDto>,
    pub nics: Vec<HardwareNicDto>,
    pub warnings: Vec<String>,
    pub truncated: bool,
}
