use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr};

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricSample, ObservationPoint, TrafficDirection,
    TrafficSource,
};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::ingest::aggregate::{
    split_integer_proportionally, QUALITY_FLAG_CLOCK_ANOMALY, QUALITY_FLAG_COUNTER_RESET,
    QUALITY_FLAG_ESTIMATED, QUALITY_FLAG_GAP, QUALITY_FLAG_NO_DATA, QUALITY_FLAG_PARTIAL,
};
use crate::storage::{HubDb, StorageError};

pub const BUCKET_1H_MS: i64 = 60 * 60 * 1_000;
pub const RETENTION_30D_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
pub const DEFAULT_MAX_DIMENSIONS_PER_NODE_HOUR: usize = 512;
pub const DEFAULT_RANKING_LIMIT: usize = 200;
pub const MAX_RANKING_LIMIT: usize = 2_000;

pub const OVERFLOW_LABEL: &str = "other";
pub const OVERFLOW_EVIDENCE: &str = "merged";

pub fn bucket_start_1h(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_1H_MS) * BUCKET_1H_MS
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LanClientHourlyKey {
    pub node_id: String,
    pub bucket_start_ms: i64,
    pub scope: String,
    pub observation_point: String,
    pub direction: String,
    pub source: String,
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub evidence: String,
    pub policy: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanClientHourlyDelta {
    pub bytes_delta: u64,
    pub sample_count: u64,
    pub covered_duration_ms: u64,
    pub quality_flags: u32,
    pub is_overflow: bool,
}

impl LanClientHourlyDelta {
    pub fn merge_from(&mut self, other: &Self) {
        self.bytes_delta = self.bytes_delta.saturating_add(other.bytes_delta);
        self.sample_count = self.sample_count.saturating_add(other.sample_count);
        self.covered_duration_ms = self
            .covered_duration_ms
            .saturating_add(other.covered_duration_ms);
        self.quality_flags |= other.quality_flags;
        self.is_overflow |= other.is_overflow;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanClientHourlyRankRow {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub ip: String,
    pub mac: String,
    pub hostname: String,
    pub evidence: String,
    pub policy: String,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub total_bytes: u64,
    pub covered_duration_ms: u64,
    pub sample_count: u64,
    pub quality_flags: u32,
    pub is_overflow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanClientPolicyRankRow {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub policy: String,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub total_bytes: u64,
    pub client_count: u64,
    pub quality_flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanClientHourlyBucketRow {
    pub bucket_start_ms: i64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub total_bytes: u64,
    pub covered_duration_ms: u64,
    pub quality_flags: u32,
    pub merged_rows: u64,
    pub merged_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanClientRankingResult {
    pub node_id: String,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub retention_days: u32,
    pub truncated: bool,
    pub merged_rows: u64,
    pub merged_bytes: u64,
    pub total_clients: u64,
    pub returned_clients: u64,
    pub clients: Vec<LanClientHourlyRankRow>,
    pub policies: Vec<LanClientPolicyRankRow>,
    pub hourly: Vec<LanClientHourlyBucketRow>,
}

fn quality_to_flag(q: DataQuality) -> u32 {
    match q {
        DataQuality::NoData => QUALITY_FLAG_NO_DATA,
        DataQuality::Partial => QUALITY_FLAG_PARTIAL,
        DataQuality::Estimated => QUALITY_FLAG_ESTIMATED,
        DataQuality::Gap => QUALITY_FLAG_GAP,
        DataQuality::ClockAnomaly => QUALITY_FLAG_CLOCK_ANOMALY,
        DataQuality::CounterReset => QUALITY_FLAG_COUNTER_RESET,
        DataQuality::Ok | DataQuality::Unspecified => 0,
    }
}

fn compute_hour_overlaps(
    collected_at_ms: i64,
    covered_duration_ms: Option<u64>,
) -> Vec<(i64, u64)> {
    let dur = covered_duration_ms.unwrap_or(0);
    if dur == 0 {
        return vec![(bucket_start_1h(collected_at_ms), 0)];
    }
    let clamped = dur.min(86_400_000) as i64;
    let start_ms = collected_at_ms.saturating_sub(clamped);
    let end_ms = collected_at_ms;
    if start_ms >= end_ms {
        return vec![(bucket_start_1h(collected_at_ms), 0)];
    }
    let mut slices = Vec::new();
    let mut b = bucket_start_1h(start_ms);
    while b < end_ms {
        let b_end = b.saturating_add(BUCKET_1H_MS);
        let seg_start = start_ms.max(b);
        let seg_end = end_ms.min(b_end);
        if seg_end > seg_start {
            slices.push((b, (seg_end - seg_start) as u64));
        }
        b = b_end;
    }
    if slices.is_empty() {
        slices.push((bucket_start_1h(collected_at_ms), 0));
    }
    slices
}

fn fmt_ip_bytes(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?).to_string()),
        16 => Some(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?).to_string()),
        _ => None,
    }
}

fn fmt_mac_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.len() == 6 && bytes.iter().any(|&b| b != 0) {
        Some(format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
        ))
    } else {
        None
    }
}

fn label_val<'a>(sample: &'a MetricSample, key: &str) -> Option<&'a str> {
    sample
        .labels
        .iter()
        .find(|l| l.key == key)
        .map(|l| l.value.as_str())
        .filter(|s| !s.is_empty())
}

fn is_ebpf_tc_source(s: &str) -> bool {
    s == "ebpf_tc" || s == "ebpf_tc_lan" || s.starts_with("ebpf_tc_")
}

struct ParsedClientSample {
    scope: String,
    observation_point: String,
    direction: &'static str,
    source: String,
    ip: String,
    mac: String,
    hostname: String,
    evidence: String,
    policy: String,
    bytes_delta: u64,
}

fn parse_lan_client_sample(sample: &MetricSample) -> Option<ParsedClientSample> {
    match &sample.value {
        Some(Value::CounterDelta(bytes)) => {
            if sample.kind != MetricKind::CounterDelta as i32 {
                return None;
            }
            let direction = match sample.metric_id.as_str() {
                "lan_clients.upload_bytes_delta" => "upload",
                "lan_clients.download_bytes_delta" => "download",
                _ => return None,
            };
            let source = label_val(sample, "source")?;
            if !is_ebpf_tc_source(source) {
                return None;
            }
            let obs_default = if direction == "upload" {
                "lan_ingress"
            } else {
                "lan_egress"
            };
            Some(ParsedClientSample {
                scope: label_val(sample, "scope").unwrap_or("unknown").to_string(),
                observation_point: label_val(sample, "obs").unwrap_or(obs_default).to_string(),
                direction,
                source: source.to_string(),
                ip: label_val(sample, "ip").unwrap_or("unknown").to_string(),
                mac: label_val(sample, "mac").unwrap_or("unknown").to_string(),
                hostname: label_val(sample, "hostname")
                    .unwrap_or("unknown")
                    .to_string(),
                evidence: label_val(sample, "evidence")
                    .unwrap_or("unknown")
                    .to_string(),
                policy: label_val(sample, "policy").unwrap_or("unknown").to_string(),
                bytes_delta: *bytes,
            })
        }
        Some(Value::TrafficDelta(td)) => {
            // The raw interface stream is also emitted as identity-bound lan_clients counters.
            // Keep legacy, explicitly scoped traffic deltas but never add both streams.
            if td.source != TrafficSource::EbpfTc as i32 || label_val(sample, "scope").is_none() {
                return None;
            }
            let direction = match TrafficDirection::try_from(td.direction).ok()? {
                TrafficDirection::Upload => "upload",
                TrafficDirection::Download => "download",
                _ => return None,
            };
            let obs = match ObservationPoint::try_from(td.observation_point).ok()? {
                ObservationPoint::LanIngress => "lan_ingress",
                ObservationPoint::LanEgress => "lan_egress",
                _ => return None,
            };
            let ip = fmt_ip_bytes(&td.client_ip).unwrap_or_else(|| "unknown".to_string());
            let mac = fmt_mac_bytes(&td.client_mac).unwrap_or_else(|| "unknown".to_string());
            let policy = match td.fwmark {
                Some(m) if m != 0 => format!("0x{m:x}"),
                _ => label_val(sample, "policy").unwrap_or("unknown").to_string(),
            };
            let scope = label_val(sample, "scope")
                .map(str::to_string)
                .or_else(|| {
                    if !td.iface.is_empty() {
                        Some(td.iface.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "unknown".to_string());
            let hostname = label_val(sample, "hostname")
                .unwrap_or("unknown")
                .to_string();
            let evidence = label_val(sample, "evidence")
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if mac != "unknown" {
                        "neighbor".to_string()
                    } else {
                        "unknown".to_string()
                    }
                });
            Some(ParsedClientSample {
                scope,
                observation_point: obs.to_string(),
                direction,
                source: "ebpf_tc_lan".to_string(),
                ip,
                mac,
                hostname,
                evidence,
                policy,
                bytes_delta: td.bytes_delta,
            })
        }
        None => {
            let direction = match sample.metric_id.as_str() {
                "lan_clients.upload_bytes_delta" => "upload",
                "lan_clients.download_bytes_delta" => "download",
                _ => return None,
            };
            let source = label_val(sample, "source")?;
            if !is_ebpf_tc_source(source) {
                return None;
            }
            let obs_default = if direction == "upload" {
                "lan_ingress"
            } else {
                "lan_egress"
            };
            Some(ParsedClientSample {
                scope: label_val(sample, "scope").unwrap_or("unknown").to_string(),
                observation_point: label_val(sample, "obs").unwrap_or(obs_default).to_string(),
                direction,
                source: source.to_string(),
                ip: label_val(sample, "ip").unwrap_or("unknown").to_string(),
                mac: label_val(sample, "mac").unwrap_or("unknown").to_string(),
                hostname: label_val(sample, "hostname")
                    .unwrap_or("unknown")
                    .to_string(),
                evidence: label_val(sample, "evidence")
                    .unwrap_or("unknown")
                    .to_string(),
                policy: label_val(sample, "policy").unwrap_or("unknown").to_string(),
                bytes_delta: 0,
            })
        }
        _ => None,
    }
}

/// Aggregates a single `MetricSample` into UTC-hour buckets if and only if it carries
/// a verifiable LAN eBPF TC source. Cross-hour deltas are split with Hamilton largest-remainder
/// conservation so `sum(bucket bytes) == sample bytes_delta`.
pub fn aggregate_lan_client_sample(
    out: &mut BTreeMap<LanClientHourlyKey, LanClientHourlyDelta>,
    node_id: &str,
    sample: &MetricSample,
) -> bool {
    let Some(parsed) = parse_lan_client_sample(sample) else {
        return false;
    };

    let quality = DataQuality::try_from(sample.quality).unwrap_or(DataQuality::Unspecified);
    let coverage = CoverageState::try_from(sample.coverage).unwrap_or(CoverageState::Unspecified);
    let mut q_flag = quality_to_flag(quality);
    if coverage == CoverageState::Partial
        || parsed.evidence == "unknown"
        || parsed.policy == "unknown"
    {
        q_flag |= QUALITY_FLAG_PARTIAL;
    }

    let slices = compute_hour_overlaps(sample.collected_at_ms, sample.covered_duration_ms);
    let non_value_quality = sample.value.is_none()
        || matches!(
            quality,
            DataQuality::NoData
                | DataQuality::Gap
                | DataQuality::CounterReset
                | DataQuality::ClockAnomaly
        );

    if non_value_quality {
        let effective_flag = if q_flag != 0 {
            q_flag
        } else {
            QUALITY_FLAG_NO_DATA
        };
        for (bucket_ms, _) in slices {
            let key = LanClientHourlyKey {
                node_id: node_id.to_string(),
                bucket_start_ms: bucket_ms,
                scope: parsed.scope.clone(),
                observation_point: parsed.observation_point.clone(),
                direction: parsed.direction.to_string(),
                source: parsed.source.clone(),
                ip: parsed.ip.clone(),
                mac: parsed.mac.clone(),
                hostname: parsed.hostname.clone(),
                evidence: parsed.evidence.clone(),
                policy: parsed.policy.clone(),
            };
            let entry = out.entry(key).or_default();
            entry.quality_flags |= effective_flag;
        }
        return true;
    }

    let overlaps: Vec<u64> = slices.iter().map(|&(_, ov)| ov).collect();
    let split_bytes = if slices.len() == 1 {
        vec![parsed.bytes_delta]
    } else {
        split_integer_proportionally(parsed.bytes_delta, &overlaps)
    };

    for ((bucket_ms, ov), bytes_part) in slices.into_iter().zip(split_bytes) {
        let key = LanClientHourlyKey {
            node_id: node_id.to_string(),
            bucket_start_ms: bucket_ms,
            scope: parsed.scope.clone(),
            observation_point: parsed.observation_point.clone(),
            direction: parsed.direction.to_string(),
            source: parsed.source.clone(),
            ip: parsed.ip.clone(),
            mac: parsed.mac.clone(),
            hostname: parsed.hostname.clone(),
            evidence: parsed.evidence.clone(),
            policy: parsed.policy.clone(),
        };
        let delta = LanClientHourlyDelta {
            bytes_delta: bytes_part,
            sample_count: 1,
            covered_duration_ms: ov,
            quality_flags: q_flag,
            is_overflow: false,
        };
        out.entry(key).or_default().merge_from(&delta);
    }
    true
}

/// Applies hourly deltas inside an existing SQLite transaction, enforcing a per-(node, hour)
/// dimension cap. Excess distinct dimensions are folded into an explicit overflow row
/// (`ip='other'`, `evidence='merged'`, `is_overflow=1`) and recorded in `lan_client_hourly_meta`.
pub fn upsert_lan_client_hourly_tx(
    tx: &Transaction<'_>,
    deltas: &BTreeMap<LanClientHourlyKey, LanClientHourlyDelta>,
    max_dims_per_node_hour: usize,
) -> Result<(), rusqlite::Error> {
    if deltas.is_empty() {
        return Ok(());
    }
    let cap = max_dims_per_node_hour.max(1);
    let mut dim_counts: HashMap<(String, i64), usize> = HashMap::new();

    for (key, delta) in deltas {
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM lan_client_hourly
                 WHERE node_id = ?1 AND bucket_start_ms = ?2 AND scope = ?3
                   AND observation_point = ?4 AND direction = ?5 AND source = ?6
                   AND ip = ?7 AND mac = ?8 AND hostname = ?9 AND evidence = ?10 AND policy = ?11",
                params![
                    key.node_id,
                    key.bucket_start_ms,
                    key.scope,
                    key.observation_point,
                    key.direction,
                    key.source,
                    key.ip,
                    key.mac,
                    key.hostname,
                    key.evidence,
                    key.policy,
                ],
                |r| r.get(0),
            )
            .optional()?;

        let mut target_key = key.clone();
        let mut is_overflow = delta.is_overflow;

        if exists.is_none() && !is_overflow {
            let nh_key = (key.node_id.clone(), key.bucket_start_ms);
            let cur_count = match dim_counts.get(&nh_key) {
                Some(&c) => c,
                None => {
                    let c: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM lan_client_hourly
                         WHERE node_id = ?1 AND bucket_start_ms = ?2 AND is_overflow = 0",
                        params![key.node_id, key.bucket_start_ms],
                        |r| r.get(0),
                    )?;
                    let c = c.max(0) as usize;
                    dim_counts.insert(nh_key.clone(), c);
                    c
                }
            };

            if cur_count >= cap {
                is_overflow = true;
                target_key.ip = OVERFLOW_LABEL.to_string();
                target_key.mac = OVERFLOW_LABEL.to_string();
                target_key.hostname = OVERFLOW_LABEL.to_string();
                target_key.evidence = OVERFLOW_EVIDENCE.to_string();
                target_key.policy = OVERFLOW_LABEL.to_string();

                tx.execute(
                    "INSERT INTO lan_client_hourly_meta
                     (node_id, bucket_start_ms, merged_rows, merged_bytes)
                     VALUES (?1, ?2, 1, ?3)
                     ON CONFLICT(node_id, bucket_start_ms) DO UPDATE SET
                       merged_rows = lan_client_hourly_meta.merged_rows + 1,
                       merged_bytes = lan_client_hourly_meta.merged_bytes + excluded.merged_bytes",
                    params![key.node_id, key.bucket_start_ms, delta.bytes_delta as i64,],
                )?;
            } else {
                dim_counts.insert(nh_key, cur_count + 1);
            }
        }

        let q_flags = if is_overflow {
            delta.quality_flags | QUALITY_FLAG_PARTIAL
        } else {
            delta.quality_flags
        };

        tx.execute(
            "INSERT INTO lan_client_hourly
             (node_id, bucket_start_ms, scope, observation_point, direction, source,
              ip, mac, hostname, evidence, policy, bytes_delta, sample_count,
              covered_duration_ms, quality_flags, is_overflow)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(
               node_id, bucket_start_ms, scope, observation_point, direction,
               source, ip, mac, hostname, evidence, policy
             ) DO UPDATE SET
               bytes_delta = lan_client_hourly.bytes_delta + excluded.bytes_delta,
               sample_count = lan_client_hourly.sample_count + excluded.sample_count,
               covered_duration_ms = lan_client_hourly.covered_duration_ms + excluded.covered_duration_ms,
               quality_flags = lan_client_hourly.quality_flags | excluded.quality_flags,
               is_overflow = MAX(lan_client_hourly.is_overflow, excluded.is_overflow)",
            params![
                target_key.node_id,
                target_key.bucket_start_ms,
                target_key.scope,
                target_key.observation_point,
                target_key.direction,
                target_key.source,
                target_key.ip,
                target_key.mac,
                target_key.hostname,
                target_key.evidence,
                target_key.policy,
                delta.bytes_delta as i64,
                delta.sample_count as i64,
                delta.covered_duration_ms as i64,
                q_flags as i64,
                if is_overflow { 1i64 } else { 0i64 },
            ],
        )?;
    }

    Ok(())
}

pub fn cleanup_lan_client_hourly_tx(
    tx: &Transaction<'_>,
    now_ms: i64,
    batch_limit: i64,
) -> Result<usize, rusqlite::Error> {
    let cutoff = now_ms.saturating_sub(RETENTION_30D_MS);
    let deleted = tx.execute(
        "DELETE FROM lan_client_hourly WHERE rowid IN (
            SELECT rowid FROM lan_client_hourly WHERE bucket_start_ms < ?1 LIMIT ?2
         )",
        params![cutoff, batch_limit],
    )?;
    tx.execute(
        "DELETE FROM lan_client_hourly_meta WHERE rowid IN (
            SELECT rowid FROM lan_client_hourly_meta WHERE bucket_start_ms < ?1 LIMIT ?2
         )",
        params![cutoff, batch_limit],
    )?;
    Ok(deleted)
}

pub fn query_lan_client_ranking(
    db: &HubDb,
    node_id: &str,
    start_ms: i64,
    end_ms: i64,
    scope_filter: Option<&str>,
    limit: usize,
) -> Result<LanClientRankingResult, StorageError> {
    let clamped_limit = limit.clamp(1, MAX_RANKING_LIMIT);
    let (eff_start, eff_end) = if end_ms <= start_ms {
        (start_ms, start_ms)
    } else if end_ms.saturating_sub(start_ms) > RETENTION_30D_MS {
        (end_ms.saturating_sub(RETENTION_30D_MS), end_ms)
    } else {
        (start_ms, end_ms)
    };
    let scope_opt = scope_filter.map(str::trim).filter(|s| !s.is_empty());

    db.with_read_conn(|conn| {
        type ClientKey = (String, String, String, String, String, String, String, bool);
        type ClientAgg = (u64, u64, u64, u64, u32, BTreeSet<String>);
        type PolicyKey = (String, String, String);
        type PolicyAgg = (u64, u64, u32, BTreeSet<(String, String)>, BTreeSet<String>);

        let mut client_map: BTreeMap<ClientKey, ClientAgg> = BTreeMap::new();
        let mut policy_map: BTreeMap<PolicyKey, PolicyAgg> = BTreeMap::new();
        let mut hourly_map: BTreeMap<i64, (u64, u64, u64, u32)> = BTreeMap::new();
        let mut has_overflow_row = false;

        let mut process_row = |scope: String,
                               obs: String,
                               dir: String,
                               source: String,
                               ip: String,
                               mac: String,
                               hostname: String,
                               evidence: String,
                               policy: String,
                               bucket_ms: i64,
                               bytes: u64,
                               sc: u64,
                               cov: u64,
                               qf: u32,
                               is_overflow: bool| {
            if is_overflow {
                has_overflow_row = true;
            }
            let ckey = (
                scope.clone(),
                source.clone(),
                ip.clone(),
                mac.clone(),
                hostname,
                evidence,
                policy.clone(),
                is_overflow,
            );
            let centry = client_map
                .entry(ckey)
                .or_insert_with(|| (0, 0, 0, 0, 0, BTreeSet::new()));
            let pkey = (scope, source, policy);
            let pentry = policy_map
                .entry(pkey)
                .or_insert_with(|| (0, 0, 0, BTreeSet::new(), BTreeSet::new()));
            let hentry = hourly_map.entry(bucket_ms).or_insert((0, 0, 0, 0));

            if dir == "upload" {
                centry.0 = centry.0.saturating_add(bytes);
                pentry.0 = pentry.0.saturating_add(bytes);
                hentry.0 = hentry.0.saturating_add(bytes);
            } else {
                centry.1 = centry.1.saturating_add(bytes);
                pentry.1 = pentry.1.saturating_add(bytes);
                hentry.1 = hentry.1.saturating_add(bytes);
            }
            centry.2 = centry.2.saturating_add(cov);
            centry.3 = centry.3.saturating_add(sc);
            centry.4 |= qf;
            centry.5.insert(obs.clone());

            pentry.2 |= qf;
            if !is_overflow {
                pentry.3.insert((ip, mac));
            }
            pentry.4.insert(obs);

            hentry.2 = hentry.2.saturating_add(cov);
            hentry.3 |= qf;
        };

        if let Some(sc_filter) = scope_opt {
            let mut stmt = conn.prepare(
                "SELECT scope, observation_point, direction, source, ip, mac, hostname,
                        evidence, policy, bucket_start_ms, bytes_delta, sample_count,
                        covered_duration_ms, quality_flags, is_overflow
                 FROM lan_client_hourly
                 WHERE node_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms < ?3
                   AND scope = ?4",
            )?;
            let rows = stmt.query_map(params![node_id, eff_start, eff_end, sc_filter], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?.max(0) as u64,
                    r.get::<_, i64>(11)?.max(0) as u64,
                    r.get::<_, i64>(12)?.max(0) as u64,
                    r.get::<_, i64>(13)?.max(0) as u32,
                    r.get::<_, i64>(14)? != 0,
                ))
            })?;
            for r in rows {
                let t = r?;
                process_row(
                    t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7, t.8, t.9, t.10, t.11, t.12, t.13, t.14,
                );
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT scope, observation_point, direction, source, ip, mac, hostname,
                        evidence, policy, bucket_start_ms, bytes_delta, sample_count,
                        covered_duration_ms, quality_flags, is_overflow
                 FROM lan_client_hourly
                 WHERE node_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms < ?3",
            )?;
            let rows = stmt.query_map(params![node_id, eff_start, eff_end], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?.max(0) as u64,
                    r.get::<_, i64>(11)?.max(0) as u64,
                    r.get::<_, i64>(12)?.max(0) as u64,
                    r.get::<_, i64>(13)?.max(0) as u32,
                    r.get::<_, i64>(14)? != 0,
                ))
            })?;
            for r in rows {
                let t = r?;
                process_row(
                    t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7, t.8, t.9, t.10, t.11, t.12, t.13, t.14,
                );
            }
        }

        let mut meta_by_hour: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
        let mut merged_rows = 0u64;
        let mut merged_bytes = 0u64;
        let mut meta_stmt = conn.prepare(
            "SELECT bucket_start_ms, merged_rows, merged_bytes
             FROM lan_client_hourly_meta
             WHERE node_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms < ?3",
        )?;
        let meta_rows = meta_stmt.query_map(params![node_id, eff_start, eff_end], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })?;
        for mr in meta_rows {
            let (bms, mr_cnt, mr_bytes) = mr?;
            meta_by_hour.insert(bms, (mr_cnt, mr_bytes));
            merged_rows = merged_rows.saturating_add(mr_cnt);
            merged_bytes = merged_bytes.saturating_add(mr_bytes);
        }

        let mut clients: Vec<LanClientHourlyRankRow> = client_map
            .into_iter()
            .map(
                |(
                    (scope, source, ip, mac, hostname, evidence, policy, is_overflow),
                    (up, down, cov, sc, qf, obs_set),
                )| {
                    let observation_point = obs_set.into_iter().collect::<Vec<_>>().join("+");
                    LanClientHourlyRankRow {
                        scope,
                        observation_point,
                        source,
                        ip,
                        mac,
                        hostname,
                        evidence,
                        policy,
                        upload_bytes: up,
                        download_bytes: down,
                        total_bytes: up.saturating_add(down),
                        covered_duration_ms: cov,
                        sample_count: sc,
                        quality_flags: qf,
                        is_overflow,
                    }
                },
            )
            .collect();
        clients.sort_by(|a, b| {
            b.total_bytes
                .cmp(&a.total_bytes)
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.ip.cmp(&b.ip))
                .then_with(|| a.mac.cmp(&b.mac))
                .then_with(|| a.policy.cmp(&b.policy))
        });

        let total_clients = clients.len() as u64;
        let result_truncated = clients.len() > clamped_limit;
        if result_truncated {
            clients.truncate(clamped_limit);
        }
        let returned_clients = clients.len() as u64;

        let mut policies: Vec<LanClientPolicyRankRow> = policy_map
            .into_iter()
            .map(
                |((scope, source, policy), (up, down, qf, members, obs_set))| {
                    let observation_point = obs_set.into_iter().collect::<Vec<_>>().join("+");
                    LanClientPolicyRankRow {
                        scope,
                        observation_point,
                        source,
                        policy,
                        upload_bytes: up,
                        download_bytes: down,
                        total_bytes: up.saturating_add(down),
                        client_count: members.len() as u64,
                        quality_flags: qf,
                    }
                },
            )
            .collect();
        policies.sort_by(|a, b| {
            b.total_bytes
                .cmp(&a.total_bytes)
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.policy.cmp(&b.policy))
        });

        let mut hourly_keys: BTreeSet<i64> = hourly_map.keys().copied().collect();
        hourly_keys.extend(meta_by_hour.keys().copied());
        let hourly: Vec<LanClientHourlyBucketRow> = hourly_keys
            .into_iter()
            .map(|bms| {
                let (up, down, cov, qf) = hourly_map.get(&bms).copied().unwrap_or((0, 0, 0, 0));
                let (mr, mb) = meta_by_hour.get(&bms).copied().unwrap_or((0, 0));
                LanClientHourlyBucketRow {
                    bucket_start_ms: bms,
                    upload_bytes: up,
                    download_bytes: down,
                    total_bytes: up.saturating_add(down),
                    covered_duration_ms: cov,
                    quality_flags: qf,
                    merged_rows: mr,
                    merged_bytes: mb,
                }
            })
            .collect();

        Ok(LanClientRankingResult {
            node_id: node_id.to_string(),
            window_start_ms: eff_start,
            window_end_ms: eff_end,
            retention_days: 30,
            truncated: has_overflow_row || merged_rows > 0 || result_truncated,
            merged_rows,
            merged_bytes,
            total_clients,
            returned_clients,
            clients,
            policies,
            hourly,
        })
    })
}
