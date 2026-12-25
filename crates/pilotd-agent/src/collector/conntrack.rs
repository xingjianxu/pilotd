use std::collections::HashMap;
use std::sync::Arc;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit, ModuleCapability, ModuleState,
};

use crate::collector::{
    make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::source::conntrack::{ConntrackCpuStats, ConntrackStatsSource};
use crate::source::SourceError;

#[derive(Debug, Default)]
struct FieldBaseline {
    by_cpu: HashMap<u16, u32>,
}

enum DeltaResult {
    BaselineSet,
    Reset,
    NoData,
    Ok(u64),
}

impl FieldBaseline {
    fn update<F>(&mut self, cpus: &[ConntrackCpuStats], extract: F) -> DeltaResult
    where
        F: Fn(&ConntrackCpuStats) -> Option<u32>,
    {
        let mut saw_any = false;
        let mut saw_prev = false;
        let mut reset = false;
        let mut delta_sum = 0u64;

        for cpu in cpus {
            let Some(curr) = extract(cpu) else {
                continue;
            };
            saw_any = true;
            if let Some(&prev) = self.by_cpu.get(&cpu.cpu_id) {
                saw_prev = true;
                if curr < prev {
                    reset = true;
                } else {
                    delta_sum = delta_sum.saturating_add((curr - prev) as u64);
                }
            }
            self.by_cpu.insert(cpu.cpu_id, curr);
        }

        if !saw_any {
            DeltaResult::NoData
        } else if reset {
            DeltaResult::Reset
        } else if !saw_prev {
            DeltaResult::BaselineSet
        } else {
            DeltaResult::Ok(delta_sum)
        }
    }
}

pub struct ConntrackCollector {
    default_interval_ms: u32,
    source: Arc<dyn ConntrackStatsSource>,
    insert_failed_base: FieldBaseline,
    drop_base: FieldBaseline,
    early_drop_base: FieldBaseline,
}

impl ConntrackCollector {
    pub fn new(default_interval_ms: u32, source: Arc<dyn ConntrackStatsSource>) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(5_000),
            source,
            insert_failed_base: FieldBaseline::default(),
            drop_base: FieldBaseline::default(),
            early_drop_base: FieldBaseline::default(),
        }
    }
}

fn push_delta_sample(
    out: &mut Vec<MetricSample>,
    ts: i64,
    metric_id: &str,
    res: DeltaResult,
    cov: CoverageState,
) {
    match res {
        DeltaResult::Ok(d) => out.push(make_sample(
            ts,
            metric_id,
            MetricUnit::Count,
            MetricKind::CounterDelta,
            Vec::new(),
            None,
            DataQuality::Ok,
            cov,
            Some(Value::CounterDelta(d)),
        )),
        DeltaResult::Reset => out.push(make_sample(
            ts,
            metric_id,
            MetricUnit::Count,
            MetricKind::CounterDelta,
            Vec::new(),
            None,
            DataQuality::CounterReset,
            CoverageState::Partial,
            None,
        )),
        DeltaResult::BaselineSet | DeltaResult::NoData => out.push(make_sample(
            ts,
            metric_id,
            MetricUnit::Count,
            MetricKind::CounterDelta,
            Vec::new(),
            None,
            DataQuality::NoData,
            cov,
            None,
        )),
    }
}

impl Collector for ConntrackCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "conntrack",
            min_interval_ms: 5_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: true,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        let cap_res = self.source.read_capacity();
        let stats_res = self.source.read_cpu_stats();

        if let Ok(ref cpus) = stats_res {
            let _ = self.insert_failed_base.update(cpus, |c| c.insert_failed);
            let _ = self.drop_base.update(cpus, |c| c.drop);
            let _ = self.early_drop_base.update(cpus, |c| c.early_drop);
        }

        match (cap_res, stats_res) {
            (Ok(_), Ok(_)) => ModuleCapability {
                module_id: "conntrack".into(),
                state: ModuleState::Ok as i32,
                min_interval_ms: 5_000,
                supports_details: true,
                reason: String::new(),
            },
            (Ok(_), Err(e)) => ModuleCapability {
                module_id: "conntrack".into(),
                state: ModuleState::Degraded as i32,
                min_interval_ms: 5_000,
                supports_details: true,
                reason: format!("stats: {e}"),
            },
            (Err(e), Ok(_)) => ModuleCapability {
                module_id: "conntrack".into(),
                state: ModuleState::Degraded as i32,
                min_interval_ms: 5_000,
                supports_details: true,
                reason: format!("capacity: {e}"),
            },
            (Err(ce), Err(se)) => {
                let state = match (&ce, &se) {
                    (SourceError::PermissionDenied(_), _)
                    | (_, SourceError::PermissionDenied(_)) => ModuleState::PermissionDenied,
                    _ => ModuleState::Unsupported,
                };
                ModuleCapability {
                    module_id: "conntrack".into(),
                    state: state as i32,
                    min_interval_ms: 5_000,
                    supports_details: true,
                    reason: format!("capacity: {ce}; stats: {se}"),
                }
            }
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let ts = ctx.collected_at_ms;
        let mut samples = Vec::with_capacity(6);
        let mut reasons = Vec::new();

        let cap_ok = match self.source.read_capacity() {
            Ok(cap) => {
                samples.push(make_sample(
                    ts,
                    metrics::CONNTRACK_COUNT,
                    MetricUnit::Count,
                    MetricKind::Gauge,
                    Vec::new(),
                    None,
                    DataQuality::Ok,
                    CoverageState::Full,
                    Some(Value::GaugeValue(cap.count as f64)),
                ));
                samples.push(make_sample(
                    ts,
                    metrics::CONNTRACK_MAX,
                    MetricUnit::Count,
                    MetricKind::Gauge,
                    Vec::new(),
                    None,
                    DataQuality::Ok,
                    CoverageState::Full,
                    Some(Value::GaugeValue(cap.max as f64)),
                ));
                if cap.max > 0 {
                    let pct = (cap.count as f64 * 100.0) / (cap.max as f64);
                    samples.push(make_sample(
                        ts,
                        metrics::CONNTRACK_UTILIZATION_PCT,
                        MetricUnit::Percent,
                        MetricKind::Gauge,
                        Vec::new(),
                        None,
                        DataQuality::Ok,
                        CoverageState::Full,
                        Some(Value::GaugeValue(pct)),
                    ));
                } else {
                    reasons.push("capacity: nf_conntrack_max is 0".to_string());
                    samples.push(make_sample(
                        ts,
                        metrics::CONNTRACK_UTILIZATION_PCT,
                        MetricUnit::Percent,
                        MetricKind::Gauge,
                        Vec::new(),
                        None,
                        DataQuality::NoData,
                        CoverageState::Partial,
                        None,
                    ));
                }
                true
            }
            Err(e) => {
                reasons.push(format!("capacity: {e}"));
                for mid in [
                    metrics::CONNTRACK_COUNT,
                    metrics::CONNTRACK_MAX,
                    metrics::CONNTRACK_UTILIZATION_PCT,
                ] {
                    samples.push(make_sample(
                        ts,
                        mid,
                        if mid == metrics::CONNTRACK_UTILIZATION_PCT {
                            MetricUnit::Percent
                        } else {
                            MetricUnit::Count
                        },
                        MetricKind::Gauge,
                        Vec::new(),
                        None,
                        DataQuality::NoData,
                        CoverageState::Unavailable,
                        None,
                    ));
                }
                false
            }
        };

        let stats_ok = match self.source.read_cpu_stats() {
            Ok(cpus) => {
                let d_ins = self.insert_failed_base.update(&cpus, |c| c.insert_failed);
                let d_drop = self.drop_base.update(&cpus, |c| c.drop);
                let d_early = self.early_drop_base.update(&cpus, |c| c.early_drop);
                let reset = matches!(d_ins, DeltaResult::Reset)
                    || matches!(d_drop, DeltaResult::Reset)
                    || matches!(d_early, DeltaResult::Reset);
                if reset {
                    reasons.push("stats: counter regression detected, baseline rebuilt".into());
                }
                push_delta_sample(
                    &mut samples,
                    ts,
                    metrics::CONNTRACK_INSERT_FAILED,
                    d_ins,
                    CoverageState::Full,
                );
                push_delta_sample(
                    &mut samples,
                    ts,
                    metrics::CONNTRACK_DROP,
                    d_drop,
                    CoverageState::Full,
                );
                push_delta_sample(
                    &mut samples,
                    ts,
                    metrics::CONNTRACK_EARLY_DROP,
                    d_early,
                    CoverageState::Full,
                );
                !reset
            }
            Err(e) => {
                reasons.push(format!("stats: {e}"));
                for mid in [
                    metrics::CONNTRACK_INSERT_FAILED,
                    metrics::CONNTRACK_DROP,
                    metrics::CONNTRACK_EARLY_DROP,
                ] {
                    samples.push(make_sample(
                        ts,
                        mid,
                        MetricUnit::Count,
                        MetricKind::CounterDelta,
                        Vec::new(),
                        None,
                        DataQuality::NoData,
                        CoverageState::Unavailable,
                        None,
                    ));
                }
                false
            }
        };

        if cap_ok && stats_ok && reasons.is_empty() {
            Ok(CollectOutput::ok(samples))
        } else {
            Ok(CollectOutput::degraded(samples, reasons.join("; ")))
        }
    }

    fn shutdown(&mut self) {}
}
