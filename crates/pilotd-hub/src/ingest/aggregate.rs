use std::collections::BTreeMap;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{DataQuality, Label, MetricSample};

pub const BUCKET_10S_MS: i64 = 10_000;

pub const QUALITY_FLAG_NO_DATA: u32 = 1 << 0;
pub const QUALITY_FLAG_PARTIAL: u32 = 1 << 1;
pub const QUALITY_FLAG_ESTIMATED: u32 = 1 << 2;
pub const QUALITY_FLAG_GAP: u32 = 1 << 3;
pub const QUALITY_FLAG_CLOCK_ANOMALY: u32 = 1 << 4;
pub const QUALITY_FLAG_COUNTER_RESET: u32 = 1 << 5;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BucketKey {
    pub node_id: String,
    pub metric_id: String,
    pub labels_json: String,
    pub bucket_start_ms: i64,
}

#[derive(Debug, Clone)]
pub struct BucketDelta {
    pub unit: i32,
    pub kind: i32,
    pub sample_count: u64,
    pub covered_duration_ms: u64,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub weighted_sum: f64,
    pub delta_sum: u64,
    pub peak_rate: Option<f64>,
    pub ratio_num: u64,
    pub ratio_den: u64,
    pub last_state: Option<String>,
    pub last_state_ts_ms: Option<i64>,
    pub last_restart_count: Option<u64>,
    pub state_durations: BTreeMap<String, u64>,
    pub quality_flags: u32,
}

impl BucketDelta {
    pub fn empty(unit: i32, kind: i32) -> Self {
        Self {
            unit,
            kind,
            sample_count: 0,
            covered_duration_ms: 0,
            min_val: None,
            max_val: None,
            weighted_sum: 0.0,
            delta_sum: 0,
            peak_rate: None,
            ratio_num: 0,
            ratio_den: 0,
            last_state: None,
            last_state_ts_ms: None,
            last_restart_count: None,
            state_durations: BTreeMap::new(),
            quality_flags: 0,
        }
    }

    pub fn merge_from(&mut self, other: &BucketDelta) {
        self.sample_count = self.sample_count.saturating_add(other.sample_count);
        self.covered_duration_ms = self
            .covered_duration_ms
            .saturating_add(other.covered_duration_ms);
        self.min_val = match (self.min_val, other.min_val) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.max_val = match (self.max_val, other.max_val) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.weighted_sum += other.weighted_sum;
        self.delta_sum = self.delta_sum.saturating_add(other.delta_sum);
        self.peak_rate = match (self.peak_rate, other.peak_rate) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.ratio_num = self.ratio_num.saturating_add(other.ratio_num);
        self.ratio_den = self.ratio_den.saturating_add(other.ratio_den);
        if let (Some(ref st), Some(ts)) = (&other.last_state, other.last_state_ts_ms) {
            if self.last_state_ts_ms.map(|old| ts >= old).unwrap_or(true) {
                self.last_state = Some(st.clone());
                self.last_state_ts_ms = Some(ts);
                self.last_restart_count = other.last_restart_count;
            }
        }
        for (k, v) in &other.state_durations {
            *self.state_durations.entry(k.clone()).or_insert(0) += *v;
        }
        self.quality_flags |= other.quality_flags;
    }
}

pub fn bucket_start_10s(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_10S_MS) * BUCKET_10S_MS
}

pub fn canonical_labels_json(labels: &[Label]) -> String {
    if labels.is_empty() {
        return "{}".to_string();
    }
    let mut map = BTreeMap::new();
    for l in labels {
        map.insert(l.key.as_str(), l.value.as_str());
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
}

/// Splits an integer `total` across buckets proportionally to `overlaps` using
/// Hamilton's largest-remainder method so `sum(result) == total` holds strictly.
pub fn split_integer_proportionally(total: u64, overlaps: &[u64]) -> Vec<u64> {
    if overlaps.is_empty() {
        return Vec::new();
    }
    let total_dur: u128 = overlaps.iter().map(|&d| d as u128).sum();
    if total_dur == 0 || total == 0 {
        return vec![0; overlaps.len()];
    }

    let mut base = Vec::with_capacity(overlaps.len());
    let mut remainders = Vec::with_capacity(overlaps.len());
    let mut assigned = 0u64;

    for (idx, &ov) in overlaps.iter().enumerate() {
        let prod = (total as u128) * (ov as u128);
        let q = (prod / total_dur) as u64;
        let r = prod % total_dur;
        base.push(q);
        remainders.push((r, idx));
        assigned = assigned.saturating_add(q);
    }

    let leftover = total.saturating_sub(assigned) as usize;
    // Descending remainder; tie-break by earlier bucket index for determinism.
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for &(_, idx) in remainders.iter().take(leftover) {
        base[idx] = base[idx].saturating_add(1);
    }
    base
}

/// Computes `(bucket_start_ms, overlap_ms)` slices for a sample ending at `collected_at_ms`
/// covering `[collected_at_ms - covered_duration_ms, collected_at_ms)`.
/// When `covered_duration_ms` is 0 or None, returns a single slice with `overlap_ms = 0`.
pub fn compute_bucket_overlaps(
    collected_at_ms: i64,
    covered_duration_ms: Option<u64>,
) -> Vec<(i64, u64)> {
    let dur = covered_duration_ms.unwrap_or(0);
    if dur == 0 {
        return vec![(bucket_start_10s(collected_at_ms), 0)];
    }
    // Cap absurd single-sample span (> 24h) to avoid pathological fan-out loops.
    let clamped_dur = dur.min(86_400_000) as i64;
    let start_ms = collected_at_ms.saturating_sub(clamped_dur);
    let end_ms = collected_at_ms;
    if start_ms >= end_ms {
        return vec![(bucket_start_10s(collected_at_ms), 0)];
    }

    let mut slices = Vec::new();
    let mut b = bucket_start_10s(start_ms);
    while b < end_ms {
        let b_end = b.saturating_add(BUCKET_10S_MS);
        let seg_start = start_ms.max(b);
        let seg_end = end_ms.min(b_end);
        if seg_end > seg_start {
            slices.push((b, (seg_end - seg_start) as u64));
        }
        b = b_end;
    }
    if slices.is_empty() {
        slices.push((bucket_start_10s(collected_at_ms), 0));
    }
    slices
}

fn quality_to_flag(quality: DataQuality) -> u32 {
    match quality {
        DataQuality::NoData => QUALITY_FLAG_NO_DATA,
        DataQuality::Partial => QUALITY_FLAG_PARTIAL,
        DataQuality::Estimated => QUALITY_FLAG_ESTIMATED,
        DataQuality::Gap => QUALITY_FLAG_GAP,
        DataQuality::ClockAnomaly => QUALITY_FLAG_CLOCK_ANOMALY,
        DataQuality::CounterReset => QUALITY_FLAG_COUNTER_RESET,
        DataQuality::Ok | DataQuality::Unspecified => 0,
    }
}

pub fn aggregate_sample(
    out: &mut BTreeMap<BucketKey, BucketDelta>,
    node_id: &str,
    sample: &MetricSample,
) {
    let labels_json = canonical_labels_json(&sample.labels);
    let quality = DataQuality::try_from(sample.quality).unwrap_or(DataQuality::Unspecified);
    let q_flag = quality_to_flag(quality);
    let slices = compute_bucket_overlaps(sample.collected_at_ms, sample.covered_duration_ms);

    // Non-value quality states (NO_DATA / GAP / COUNTER_RESET / CLOCK_ANOMALY without value)
    // record explicit quality_flags without fabricating zeros or coverage duration.
    if sample.value.is_none()
        || matches!(
            quality,
            DataQuality::NoData
                | DataQuality::Gap
                | DataQuality::CounterReset
                | DataQuality::ClockAnomaly
        )
    {
        for (bucket_start_ms, _) in slices {
            let key = BucketKey {
                node_id: node_id.to_string(),
                metric_id: sample.metric_id.clone(),
                labels_json: labels_json.clone(),
                bucket_start_ms,
            };
            let entry = out
                .entry(key)
                .or_insert_with(|| BucketDelta::empty(sample.unit, sample.kind));
            entry.quality_flags |= if q_flag != 0 {
                q_flag
            } else {
                QUALITY_FLAG_NO_DATA
            };
        }
        return;
    }

    let overlaps: Vec<u64> = slices.iter().map(|&(_, ov)| ov).collect();

    match sample.value.as_ref() {
        Some(Value::GaugeValue(v)) => {
            for (bucket_start_ms, ov) in slices {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.min_val = Some(*v);
                d.max_val = Some(*v);
                d.weighted_sum = (*v) * (ov as f64);
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::TempMillicelsius(temp_mc)) => {
            let v = *temp_mc as f64;
            for (bucket_start_ms, ov) in slices {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.min_val = Some(v);
                d.max_val = Some(v);
                d.weighted_sum = v * (ov as f64);
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::CounterDelta(delta)) => {
            let parts = split_integer_proportionally(*delta, &overlaps);
            for ((bucket_start_ms, ov), part) in slices.into_iter().zip(parts) {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.delta_sum = part;
                d.min_val = Some(part as f64);
                d.max_val = Some(part as f64);
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::RateValue(r)) => {
            let parts = split_integer_proportionally(r.delta, &overlaps);
            let peak = r.peak_per_sec.max(r.value_per_sec);
            for ((bucket_start_ms, ov), part) in slices.into_iter().zip(parts) {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.delta_sum = part;
                d.min_val = Some(r.value_per_sec);
                d.max_val = Some(r.value_per_sec);
                d.weighted_sum = r.value_per_sec * (ov as f64);
                d.peak_rate = Some(peak);
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::RatioValue(r)) => {
            let nums = split_integer_proportionally(r.numerator, &overlaps);
            let dens = split_integer_proportionally(r.denominator, &overlaps);
            for (((bucket_start_ms, ov), num), den) in slices.into_iter().zip(nums).zip(dens) {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.ratio_num = num;
                d.ratio_den = den;
                if let Some(ppm) = r.loss_ppm {
                    d.min_val = Some(ppm as f64);
                    d.max_val = Some(ppm as f64);
                }
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::StateValue(sv)) => {
            for (bucket_start_ms, ov) in slices {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.last_state = Some(sv.current_state.clone());
                d.last_state_ts_ms = Some(sample.collected_at_ms);
                d.last_restart_count = Some(sv.restart_count);
                if ov > 0 {
                    d.state_durations.insert(sv.current_state.clone(), ov);
                }
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        Some(Value::TrafficDelta(td)) => {
            let parts = split_integer_proportionally(td.bytes_delta, &overlaps);
            for ((bucket_start_ms, ov), part) in slices.into_iter().zip(parts) {
                let mut d = BucketDelta::empty(sample.unit, sample.kind);
                d.sample_count = 1;
                d.covered_duration_ms = ov;
                d.delta_sum = part;
                d.quality_flags = q_flag;
                insert_or_merge(
                    out,
                    node_id,
                    &sample.metric_id,
                    &labels_json,
                    bucket_start_ms,
                    d,
                );
            }
        }
        None => {}
    }
}

fn insert_or_merge(
    out: &mut BTreeMap<BucketKey, BucketDelta>,
    node_id: &str,
    metric_id: &str,
    labels_json: &str,
    bucket_start_ms: i64,
    delta: BucketDelta,
) {
    let key = BucketKey {
        node_id: node_id.to_string(),
        metric_id: metric_id.to_string(),
        labels_json: labels_json.to_string(),
        bucket_start_ms,
    };
    if let Some(existing) = out.get_mut(&key) {
        existing.merge_from(&delta);
    } else {
        out.insert(key, delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hamilton_split_conserves_exact_integer_sum() {
        // 100 bytes over 3 buckets with overlaps [3333, 3333, 3334]
        let parts = split_integer_proportionally(100, &[3333, 3333, 3334]);
        assert_eq!(parts.iter().sum::<u64>(), 100);
        assert_eq!(parts, vec![33, 33, 34]);

        // 10 bytes over 3 equal buckets -> [4, 3, 3], sum == 10
        let parts2 = split_integer_proportionally(10, &[1000, 1000, 1000]);
        assert_eq!(parts2.iter().sum::<u64>(), 10);
        assert_eq!(parts2, vec![4, 3, 3]);
    }

    #[test]
    fn bucket_overlaps_align_to_utc_10s_boundaries() {
        // 15s sample ending at 1700000015000 covers [1700000000000, 1700000015000)
        // -> 10s in [1700000000000, 1700000010000) and 5s in [1700000010000, 1700000020000)
        let slices = compute_bucket_overlaps(1_700_000_015_000, Some(15_000));
        assert_eq!(
            slices,
            vec![(1_700_000_000_000, 10_000), (1_700_000_010_000, 5_000)]
        );
    }
}
