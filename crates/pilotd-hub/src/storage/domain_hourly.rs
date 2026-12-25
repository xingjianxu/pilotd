use std::collections::{BTreeMap, BTreeSet, HashMap};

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
pub const DEFAULT_MAX_DOMAINS_PER_NODE_HOUR: usize = 512;
pub const DEFAULT_DOMAIN_LIMIT: usize = 200;
pub const MAX_DOMAIN_LIMIT: usize = 2_000;

pub const DOMAIN_OTHER: &str = "other";
pub const DOMAIN_UNKNOWN: &str = "unknown";
pub const EVIDENCE_MERGED: &str = "merged";

pub fn bucket_start_1h(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_1H_MS) * BUCKET_1H_MS
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainHourlyKey {
    pub node_id: String,
    pub bucket_start_ms: i64,
    pub scope: String,
    pub observation_point: String,
    pub direction: String,
    pub source: String,
    pub domain: String,
    pub evidence: String,
    pub metering_coverage: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainHourlyDelta {
    pub bytes_delta: u64,
    pub sample_count: u64,
    pub covered_duration_ms: u64,
    pub quality_flags: u32,
    pub is_estimated: bool,
}

impl DomainHourlyDelta {
    pub fn merge_from(&mut self, other: &Self) {
        self.bytes_delta = self.bytes_delta.saturating_add(other.bytes_delta);
        self.sample_count = self.sample_count.saturating_add(other.sample_count);
        self.covered_duration_ms = self
            .covered_duration_ms
            .saturating_add(other.covered_duration_ms);
        self.quality_flags |= other.quality_flags;
        self.is_estimated |= other.is_estimated;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DomainRankRow {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub domain: String,
    pub evidence: String,
    pub metering_coverage: String,
    pub bytes: u64,
    pub sample_count: u64,
    pub covered_duration_ms: u64,
    pub quality_flags: u32,
    pub is_estimated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DomainObsCoverageRow {
    pub scope: String,
    pub observation_point: String,
    pub source: String,
    pub observed_bytes: u64,
    pub attributed_bytes: u64,
    pub other_bytes: u64,
    pub unknown_bytes: u64,
    /// `None` when `observed_bytes == 0` (no data, never fabricated 0).
    pub attribution_coverage_ratio: Option<f64>,
    pub metering_coverage: String,
    pub quality_flags: u32,
    pub estimated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DomainHourlyBucketSummaryRow {
    pub bucket_start_ms: i64,
    pub scope: String,
    pub observation_point: String,
    pub observed_bytes: u64,
    pub attributed_bytes: u64,
    pub other_bytes: u64,
    pub unknown_bytes: u64,
    pub attribution_coverage_ratio: Option<f64>,
    pub metering_coverage: String,
    pub quality_flags: u32,
    pub estimated: bool,
    pub merged_rows: u64,
    pub merged_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DomainHistoryResult {
    pub node_id: String,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub retention_days: u32,
    pub truncated: bool,
    pub estimated: bool,
    pub merged_rows: u64,
    pub merged_bytes: u64,
    pub total_domains: u64,
    pub returned_domains: u64,
    pub domains: Vec<DomainRankRow>,
    pub coverage_by_obs: Vec<DomainObsCoverageRow>,
    pub hourly: Vec<DomainHourlyBucketSummaryRow>,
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

fn coverage_str(c: CoverageState) -> &'static str {
    match c {
        CoverageState::Full => "full",
        CoverageState::Partial => "partial",
        CoverageState::Unavailable => "unavailable",
        CoverageState::Unknown | CoverageState::Unspecified => "unknown",
    }
}

fn merge_metering_coverage(a: &str, b: &str) -> &'static str {
    if a == b {
        return match a {
            "full" => "full",
            "partial" => "partial",
            "unavailable" => "unavailable",
            _ => "unknown",
        };
    }
    if a == "unavailable" || b == "unavailable" || a == "partial" || b == "partial" {
        "partial"
    } else {
        "unknown"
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

fn label_val<'a>(sample: &'a MetricSample, key: &str) -> Option<&'a str> {
    sample
        .labels
        .iter()
        .find(|l| l.key == key)
        .map(|l| l.value.as_str())
        .filter(|s| !s.is_empty())
}

fn is_ebpf_domain_source(s: &str) -> bool {
    s == "ebpf_tc_domain" || s == "ebpf_tc" || s.starts_with("ebpf_tc_")
}

struct ParsedDomainSample {
    scope: String,
    observation_point: String,
    direction: String,
    source: String,
    domain: String,
    evidence: String,
    metering_coverage: String,
    bytes_delta: u64,
}

fn normalize_direction(d: &str) -> Option<&'static str> {
    match d {
        "upload" => Some("upload"),
        "download" => Some("download"),
        "ingress" => Some("ingress"),
        "egress" => Some("egress"),
        _ => None,
    }
}

fn parse_domain_sample(sample: &MetricSample) -> Option<ParsedDomainSample> {
    match &sample.value {
        Some(Value::CounterDelta(bytes)) => {
            if sample.metric_id != "domain_attr.traffic_bytes_delta"
                || sample.kind != MetricKind::CounterDelta as i32
            {
                return None;
            }
            let source = label_val(sample, "source")?;
            if !is_ebpf_domain_source(source) {
                return None;
            }
            let direction = normalize_direction(label_val(sample, "direction")?)?;
            let domain = label_val(sample, "domain")
                .unwrap_or(DOMAIN_UNKNOWN)
                .to_ascii_lowercase();
            let cov = CoverageState::try_from(sample.coverage).unwrap_or(CoverageState::Unknown);
            let metering_coverage = label_val(sample, "metering_coverage")
                .map(str::to_string)
                .unwrap_or_else(|| coverage_str(cov).to_string());
            Some(ParsedDomainSample {
                scope: label_val(sample, "scope").unwrap_or("unknown").to_string(),
                observation_point: label_val(sample, "obs").unwrap_or("unknown").to_string(),
                direction: direction.to_string(),
                source: source.to_string(),
                domain,
                evidence: label_val(sample, "evidence").unwrap_or("none").to_string(),
                metering_coverage,
                bytes_delta: *bytes,
            })
        }
        Some(Value::TrafficDelta(td)) => {
            if td.source != TrafficSource::DomainAttr as i32 {
                return None;
            }
            let direction = match TrafficDirection::try_from(td.direction).ok()? {
                TrafficDirection::Upload => "upload",
                TrafficDirection::Download => "download",
                TrafficDirection::Ingress => "ingress",
                TrafficDirection::Egress => "egress",
                TrafficDirection::Unspecified => return None,
            };
            let obs = match ObservationPoint::try_from(td.observation_point).ok()? {
                ObservationPoint::LanIngress => "lan_ingress",
                ObservationPoint::LanEgress => "lan_egress",
                ObservationPoint::WanIngress => "wan_ingress",
                ObservationPoint::WanEgress => "wan_egress",
                ObservationPoint::CgroupIngress => "cgroup_ingress",
                ObservationPoint::CgroupEgress => "cgroup_egress",
                ObservationPoint::Unspecified => return None,
            };
            let domain = if td.domain.trim().is_empty() {
                DOMAIN_UNKNOWN.to_string()
            } else {
                td.domain.trim().to_ascii_lowercase()
            };
            let cov = CoverageState::try_from(sample.coverage).unwrap_or(CoverageState::Unknown);
            let metering_coverage = label_val(sample, "metering_coverage")
                .map(str::to_string)
                .unwrap_or_else(|| coverage_str(cov).to_string());
            Some(ParsedDomainSample {
                scope: label_val(sample, "scope")
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if !td.iface.is_empty() {
                            td.iface.clone()
                        } else {
                            "unknown".to_string()
                        }
                    }),
                observation_point: obs.to_string(),
                direction: direction.to_string(),
                source: "ebpf_tc_domain".to_string(),
                domain,
                evidence: label_val(sample, "evidence")
                    .unwrap_or("dns_or_tls")
                    .to_string(),
                metering_coverage,
                bytes_delta: td.bytes_delta,
            })
        }
        None => {
            if sample.metric_id != "domain_attr.traffic_bytes_delta" {
                return None;
            }
            let source = label_val(sample, "source")?;
            if !is_ebpf_domain_source(source) {
                return None;
            }
            let direction = normalize_direction(label_val(sample, "direction")?)?;
            let cov = CoverageState::try_from(sample.coverage).unwrap_or(CoverageState::Unknown);
            Some(ParsedDomainSample {
                scope: label_val(sample, "scope").unwrap_or("unknown").to_string(),
                observation_point: label_val(sample, "obs").unwrap_or("unknown").to_string(),
                direction: direction.to_string(),
                source: source.to_string(),
                domain: label_val(sample, "domain")
                    .unwrap_or(DOMAIN_UNKNOWN)
                    .to_ascii_lowercase(),
                evidence: label_val(sample, "evidence").unwrap_or("none").to_string(),
                metering_coverage: label_val(sample, "metering_coverage")
                    .map(str::to_string)
                    .unwrap_or_else(|| coverage_str(cov).to_string()),
                bytes_delta: 0,
            })
        }
        _ => None,
    }
}

/// Aggregates eBPF-sourced domain traffic deltas across UTC-hour boundaries with exact
/// Hamilton largest-remainder byte conservation.
pub fn aggregate_domain_sample(
    out: &mut BTreeMap<DomainHourlyKey, DomainHourlyDelta>,
    node_id: &str,
    sample: &MetricSample,
) -> bool {
    let Some(parsed) = parse_domain_sample(sample) else {
        return false;
    };

    let quality = DataQuality::try_from(sample.quality).unwrap_or(DataQuality::Unspecified);
    let mut q_flag = quality_to_flag(quality);
    let is_estimated = quality == DataQuality::Estimated || parsed.domain == DOMAIN_OTHER;
    if is_estimated {
        q_flag |= QUALITY_FLAG_ESTIMATED;
    }
    if parsed.domain == DOMAIN_UNKNOWN || parsed.metering_coverage != "full" {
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
            let key = DomainHourlyKey {
                node_id: node_id.to_string(),
                bucket_start_ms: bucket_ms,
                scope: parsed.scope.clone(),
                observation_point: parsed.observation_point.clone(),
                direction: parsed.direction.clone(),
                source: parsed.source.clone(),
                domain: parsed.domain.clone(),
                evidence: parsed.evidence.clone(),
                metering_coverage: parsed.metering_coverage.clone(),
            };
            let entry = out.entry(key).or_default();
            entry.quality_flags |= effective_flag;
            entry.is_estimated |= is_estimated;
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
        let key = DomainHourlyKey {
            node_id: node_id.to_string(),
            bucket_start_ms: bucket_ms,
            scope: parsed.scope.clone(),
            observation_point: parsed.observation_point.clone(),
            direction: parsed.direction.clone(),
            source: parsed.source.clone(),
            domain: parsed.domain.clone(),
            evidence: parsed.evidence.clone(),
            metering_coverage: parsed.metering_coverage.clone(),
        };
        let delta = DomainHourlyDelta {
            bytes_delta: bytes_part,
            sample_count: 1,
            covered_duration_ms: ov,
            quality_flags: q_flag,
            is_estimated,
        };
        out.entry(key).or_default().merge_from(&delta);
    }
    true
}

/// Upserts domain hourly deltas inside the caller's SQLite transaction.
/// When distinct recognized domains per `(node_id, bucket_start_ms)` hit `max_domains`,
/// additional recognized domains are folded into `other` (`evidence='merged'`, `is_estimated=1`).
/// `unknown` is NEVER folded into `other`.
pub fn upsert_domain_hourly_tx(
    tx: &Transaction<'_>,
    deltas: &BTreeMap<DomainHourlyKey, DomainHourlyDelta>,
    max_domains_per_node_hour: usize,
) -> Result<(), rusqlite::Error> {
    if deltas.is_empty() {
        return Ok(());
    }
    let cap = max_domains_per_node_hour.max(1);
    let mut dim_counts: HashMap<(String, i64), usize> = HashMap::new();

    for (key, delta) in deltas {
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM domain_hourly
                 WHERE node_id = ?1 AND bucket_start_ms = ?2 AND scope = ?3
                   AND observation_point = ?4 AND direction = ?5 AND source = ?6
                   AND domain = ?7 AND evidence = ?8 AND metering_coverage = ?9",
                params![
                    key.node_id,
                    key.bucket_start_ms,
                    key.scope,
                    key.observation_point,
                    key.direction,
                    key.source,
                    key.domain,
                    key.evidence,
                    key.metering_coverage,
                ],
                |r| r.get(0),
            )
            .optional()?;

        let mut target_key = key.clone();
        let mut is_estimated = delta.is_estimated;
        let mut q_flags = delta.quality_flags;

        let is_special = key.domain == DOMAIN_UNKNOWN || key.domain == DOMAIN_OTHER;
        if exists.is_none() && !is_special {
            let nh_key = (key.node_id.clone(), key.bucket_start_ms);
            let cur_count = match dim_counts.get(&nh_key) {
                Some(&c) => c,
                None => {
                    let c: i64 = tx.query_row(
                        "SELECT COUNT(DISTINCT domain) FROM domain_hourly
                         WHERE node_id = ?1 AND bucket_start_ms = ?2
                           AND domain NOT IN ('other', 'unknown')",
                        params![key.node_id, key.bucket_start_ms],
                        |r| r.get(0),
                    )?;
                    let c = c.max(0) as usize;
                    dim_counts.insert(nh_key.clone(), c);
                    c
                }
            };

            if cur_count >= cap {
                target_key.domain = DOMAIN_OTHER.to_string();
                target_key.evidence = EVIDENCE_MERGED.to_string();
                is_estimated = true;
                q_flags |= QUALITY_FLAG_ESTIMATED | QUALITY_FLAG_PARTIAL;

                tx.execute(
                    "INSERT INTO domain_hourly_meta
                     (node_id, bucket_start_ms, merged_rows, merged_bytes)
                     VALUES (?1, ?2, 1, ?3)
                     ON CONFLICT(node_id, bucket_start_ms) DO UPDATE SET
                       merged_rows = domain_hourly_meta.merged_rows + 1,
                       merged_bytes = domain_hourly_meta.merged_bytes + excluded.merged_bytes",
                    params![key.node_id, key.bucket_start_ms, delta.bytes_delta as i64,],
                )?;
            } else {
                dim_counts.insert(nh_key, cur_count + 1);
            }
        }

        tx.execute(
            "INSERT INTO domain_hourly
             (node_id, bucket_start_ms, scope, observation_point, direction, source,
              domain, evidence, metering_coverage, bytes_delta, sample_count,
              covered_duration_ms, quality_flags, is_estimated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(
               node_id, bucket_start_ms, scope, observation_point, direction,
               source, domain, evidence, metering_coverage
             ) DO UPDATE SET
               bytes_delta = domain_hourly.bytes_delta + excluded.bytes_delta,
               sample_count = domain_hourly.sample_count + excluded.sample_count,
               covered_duration_ms = domain_hourly.covered_duration_ms + excluded.covered_duration_ms,
               quality_flags = domain_hourly.quality_flags | excluded.quality_flags,
               is_estimated = MAX(domain_hourly.is_estimated, excluded.is_estimated)",
            params![
                target_key.node_id,
                target_key.bucket_start_ms,
                target_key.scope,
                target_key.observation_point,
                target_key.direction,
                target_key.source,
                target_key.domain,
                target_key.evidence,
                target_key.metering_coverage,
                delta.bytes_delta as i64,
                delta.sample_count as i64,
                delta.covered_duration_ms as i64,
                q_flags as i64,
                if is_estimated { 1i64 } else { 0i64 },
            ],
        )?;
    }

    Ok(())
}

pub fn cleanup_domain_hourly_tx(
    tx: &Transaction<'_>,
    now_ms: i64,
    batch_limit: i64,
) -> Result<usize, rusqlite::Error> {
    let cutoff = now_ms.saturating_sub(RETENTION_30D_MS);
    let deleted = tx.execute(
        "DELETE FROM domain_hourly WHERE rowid IN (
            SELECT rowid FROM domain_hourly WHERE bucket_start_ms < ?1 LIMIT ?2
         )",
        params![cutoff, batch_limit],
    )?;
    tx.execute(
        "DELETE FROM domain_hourly_meta WHERE rowid IN (
            SELECT rowid FROM domain_hourly_meta WHERE bucket_start_ms < ?1 LIMIT ?2
         )",
        params![cutoff, batch_limit],
    )?;
    Ok(deleted)
}

pub fn compute_coverage_ratio(attributed_bytes: u64, observed_bytes: u64) -> Option<f64> {
    if observed_bytes == 0 {
        None
    } else {
        Some((attributed_bytes as f64) / (observed_bytes as f64))
    }
}

pub fn query_domain_history(
    db: &HubDb,
    node_id: &str,
    start_ms: i64,
    end_ms: i64,
    obs_filter: Option<&str>,
    limit: usize,
) -> Result<DomainHistoryResult, StorageError> {
    let clamped_limit = limit.clamp(1, MAX_DOMAIN_LIMIT);
    let (eff_start, eff_end) = if end_ms <= start_ms {
        (start_ms, start_ms)
    } else if end_ms.saturating_sub(start_ms) > RETENTION_30D_MS {
        (end_ms.saturating_sub(RETENTION_30D_MS), end_ms)
    } else {
        (start_ms, end_ms)
    };
    let obs_opt = obs_filter.map(str::trim).filter(|s| !s.is_empty());

    db.with_read_conn(|conn| {
        type DomainKey = (String, String, String, String, String, String);
        type DomainAgg = (u64, u64, u64, u32, bool);
        type ObsKey = (String, String, String);
        type ObsAgg = (u64, u64, u64, u64, String, u32, bool);
        type HourObsKey = (i64, String, String);
        type HourObsAgg = (u64, u64, u64, u64, String, u32, bool);

        let mut domain_map: BTreeMap<DomainKey, DomainAgg> = BTreeMap::new();
        let mut obs_map: BTreeMap<ObsKey, ObsAgg> = BTreeMap::new();
        let mut hour_map: BTreeMap<HourObsKey, HourObsAgg> = BTreeMap::new();
        let mut any_estimated = false;

        let mut handle_row = |scope: String,
                              obs: String,
                              source: String,
                              domain: String,
                              evidence: String,
                              metering_cov: String,
                              bucket_ms: i64,
                              bytes: u64,
                              sc: u64,
                              cov_ms: u64,
                              qf: u32,
                              est: bool| {
            any_estimated |= est;
            let dkey = (
                scope.clone(),
                obs.clone(),
                source.clone(),
                domain.clone(),
                evidence,
                metering_cov.clone(),
            );
            let dentry = domain_map.entry(dkey).or_insert((0, 0, 0, 0, false));
            dentry.0 = dentry.0.saturating_add(bytes);
            dentry.1 = dentry.1.saturating_add(sc);
            dentry.2 = dentry.2.saturating_add(cov_ms);
            dentry.3 |= qf;
            dentry.4 |= est;

            let is_unknown = domain == DOMAIN_UNKNOWN;
            let is_other = domain == DOMAIN_OTHER;

            let okey = (scope.clone(), obs.clone(), source);
            let oentry = obs_map
                .entry(okey)
                .or_insert_with(|| (0, 0, 0, 0, metering_cov.clone(), 0, false));
            oentry.0 = oentry.0.saturating_add(bytes);
            if is_unknown {
                oentry.3 = oentry.3.saturating_add(bytes);
            } else {
                oentry.1 = oentry.1.saturating_add(bytes);
                if is_other {
                    oentry.2 = oentry.2.saturating_add(bytes);
                }
            }
            oentry.4 = merge_metering_coverage(&oentry.4, &metering_cov).to_string();
            oentry.5 |= qf;
            oentry.6 |= est;

            let hkey = (bucket_ms, scope, obs);
            let hentry = hour_map
                .entry(hkey)
                .or_insert_with(|| (0, 0, 0, 0, metering_cov.clone(), 0, false));
            hentry.0 = hentry.0.saturating_add(bytes);
            if is_unknown {
                hentry.3 = hentry.3.saturating_add(bytes);
            } else {
                hentry.1 = hentry.1.saturating_add(bytes);
                if is_other {
                    hentry.2 = hentry.2.saturating_add(bytes);
                }
            }
            hentry.4 = merge_metering_coverage(&hentry.4, &metering_cov).to_string();
            hentry.5 |= qf;
            hentry.6 |= est;
        };

        if let Some(obs_f) = obs_opt {
            let mut stmt = conn.prepare(
                "SELECT scope, observation_point, source, domain, evidence, metering_coverage,
                        bucket_start_ms, bytes_delta, sample_count, covered_duration_ms,
                        quality_flags, is_estimated
                 FROM domain_hourly
                 WHERE node_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms < ?3
                   AND observation_point = ?4",
            )?;
            let rows = stmt.query_map(params![node_id, eff_start, eff_end, obs_f], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?.max(0) as u64,
                    r.get::<_, i64>(8)?.max(0) as u64,
                    r.get::<_, i64>(9)?.max(0) as u64,
                    r.get::<_, i64>(10)?.max(0) as u32,
                    r.get::<_, i64>(11)? != 0,
                ))
            })?;
            for r in rows {
                let t = r?;
                handle_row(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7, t.8, t.9, t.10, t.11);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT scope, observation_point, source, domain, evidence, metering_coverage,
                        bucket_start_ms, bytes_delta, sample_count, covered_duration_ms,
                        quality_flags, is_estimated
                 FROM domain_hourly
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
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?.max(0) as u64,
                    r.get::<_, i64>(8)?.max(0) as u64,
                    r.get::<_, i64>(9)?.max(0) as u64,
                    r.get::<_, i64>(10)?.max(0) as u32,
                    r.get::<_, i64>(11)? != 0,
                ))
            })?;
            for r in rows {
                let t = r?;
                handle_row(t.0, t.1, t.2, t.3, t.4, t.5, t.6, t.7, t.8, t.9, t.10, t.11);
            }
        }

        let mut meta_by_hour: BTreeMap<i64, (u64, u64)> = BTreeMap::new();
        let mut merged_rows = 0u64;
        let mut merged_bytes = 0u64;
        let mut meta_stmt = conn.prepare(
            "SELECT bucket_start_ms, merged_rows, merged_bytes
             FROM domain_hourly_meta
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
            let (bms, cnt, bytes) = mr?;
            meta_by_hour.insert(bms, (cnt, bytes));
            merged_rows = merged_rows.saturating_add(cnt);
            merged_bytes = merged_bytes.saturating_add(bytes);
        }

        let mut domains: Vec<DomainRankRow> = domain_map
            .into_iter()
            .map(
                |(
                    (scope, observation_point, source, domain, evidence, metering_coverage),
                    (bytes, sample_count, covered_duration_ms, quality_flags, is_estimated),
                )| DomainRankRow {
                    scope,
                    observation_point,
                    source,
                    domain,
                    evidence,
                    metering_coverage,
                    bytes,
                    sample_count,
                    covered_duration_ms,
                    quality_flags,
                    is_estimated,
                },
            )
            .collect();
        domains.sort_by(|a, b| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| a.domain.cmp(&b.domain))
                .then_with(|| a.scope.cmp(&b.scope))
        });

        let total_domains = domains.len() as u64;
        let result_truncated = domains.len() > clamped_limit;
        if result_truncated {
            domains.truncate(clamped_limit);
        }
        let returned_domains = domains.len() as u64;

        let coverage_by_obs: Vec<DomainObsCoverageRow> = obs_map
            .into_iter()
            .map(
                |(
                    (scope, observation_point, source),
                    (observed, attributed, other, unknown, metering_coverage, qf, est),
                )| DomainObsCoverageRow {
                    scope,
                    observation_point,
                    source,
                    observed_bytes: observed,
                    attributed_bytes: attributed,
                    other_bytes: other,
                    unknown_bytes: unknown,
                    attribution_coverage_ratio: compute_coverage_ratio(attributed, observed),
                    metering_coverage,
                    quality_flags: qf,
                    estimated: est,
                },
            )
            .collect();

        let hour_keys: BTreeSet<(i64, String, String)> = hour_map.keys().cloned().collect();
        let hourly: Vec<DomainHourlyBucketSummaryRow> = hour_keys
            .into_iter()
            .map(|(bms, scope, obs)| {
                let (observed, attributed, other, unknown, metering_cov, qf, est) =
                    hour_map[&(bms, scope.clone(), obs.clone())].clone();
                let (mr, mb) = meta_by_hour.get(&bms).copied().unwrap_or((0, 0));
                DomainHourlyBucketSummaryRow {
                    bucket_start_ms: bms,
                    scope,
                    observation_point: obs,
                    observed_bytes: observed,
                    attributed_bytes: attributed,
                    other_bytes: other,
                    unknown_bytes: unknown,
                    attribution_coverage_ratio: compute_coverage_ratio(attributed, observed),
                    metering_coverage: metering_cov,
                    quality_flags: qf,
                    estimated: est || mr > 0,
                    merged_rows: mr,
                    merged_bytes: mb,
                }
            })
            .collect();

        Ok(DomainHistoryResult {
            node_id: node_id.to_string(),
            window_start_ms: eff_start,
            window_end_ms: eff_end,
            retention_days: 30,
            truncated: merged_rows > 0 || result_truncated,
            estimated: any_estimated || merged_rows > 0,
            merged_rows,
            merged_bytes,
            total_domains,
            returned_domains,
            domains,
            coverage_by_obs,
            hourly,
        })
    })
}
