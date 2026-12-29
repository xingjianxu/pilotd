use std::sync::Arc;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit, ModuleCapability,
    ModuleState, RatioValue,
};
use tokio::runtime::Runtime;

use crate::collector::{
    label, make_sample, metrics, AsyncCollection, CollectContext, CollectOutput, Collector,
    CollectorError, CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::probe::{
    icmp_raw_socket_available, parse_allowlist, parse_probe_target, run_probe_cycle, DnsResolver,
    ProbeAllowRule, ProbeBudget, ProbeProtocol, ProbeSampleResult, ProbeTarget, TokioDnsResolver,
};

pub struct ProbeCollector {
    default_interval_ms: u32,
    policy_entries: Vec<String>,
    allow_rules: Arc<Vec<ProbeAllowRule>>,
    active_targets: Vec<ProbeTarget>,
    budget: ProbeBudget,
    resolver: Arc<dyn DnsResolver>,
    icmp_available: bool,
    rt: Option<Runtime>,
}

impl ProbeCollector {
    pub fn new(default_interval_ms: u32, policy_entries: Vec<String>, budget: ProbeBudget) -> Self {
        let resolver = Arc::new(TokioDnsResolver::new(budget.max_concurrency));
        Self::with_resolver(default_interval_ms, policy_entries, budget, resolver, None)
    }

    pub fn with_resolver(
        default_interval_ms: u32,
        policy_entries: Vec<String>,
        budget: ProbeBudget,
        resolver: Arc<dyn DnsResolver>,
        icmp_available_override: Option<bool>,
    ) -> Self {
        let allow_rules = parse_allowlist(&policy_entries);
        let active_targets: Vec<ProbeTarget> = allow_rules
            .iter()
            .filter_map(|r| r.as_concrete_target())
            .take(budget.max_targets.max(1))
            .collect();
        let icmp_available = icmp_available_override.unwrap_or_else(icmp_raw_socket_available);
        Self {
            default_interval_ms: default_interval_ms.max(1_000),
            policy_entries,
            allow_rules: Arc::new(allow_rules),
            active_targets,
            budget,
            resolver,
            icmp_available,
            rt: None,
        }
    }

    fn ensure_runtime(&mut self) -> Result<&Runtime, CollectorError> {
        if self.rt.is_none() {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| CollectorError::Failed(format!("probe runtime init failed: {e}")))?;
            self.rt = Some(rt);
        }
        Ok(self.rt.as_ref().unwrap())
    }
}

impl Collector for ProbeCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "probe",
            min_interval_ms: 1_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        if self.policy_entries.is_empty() || self.allow_rules.is_empty() {
            return ModuleCapability {
                module_id: "probe".into(),
                state: ModuleState::Disabled as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "probe_targets is empty in local policy".into(),
            };
        }

        let has_icmp = self
            .allow_rules
            .iter()
            .any(|r| r.protocol == ProbeProtocol::Icmp);
        let has_non_icmp = self
            .allow_rules
            .iter()
            .any(|r| r.protocol != ProbeProtocol::Icmp);

        if has_icmp && !self.icmp_available {
            let state = if has_non_icmp {
                ModuleState::Degraded
            } else {
                ModuleState::PermissionDenied
            };
            return ModuleCapability {
                module_id: "probe".into(),
                state: state as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: if has_non_icmp {
                    "CAP_NET_RAW missing; raw ICMP degraded, TCP/DNS active".into()
                } else {
                    "CAP_NET_RAW missing; raw ICMP unavailable".into()
                },
            };
        }

        ModuleCapability {
            module_id: "probe".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1_000,
            supports_details: false,
            reason: String::new(),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        if cfg.probe_targets.is_empty() {
            self.active_targets = self
                .allow_rules
                .iter()
                .filter_map(|r| r.as_concrete_target())
                .take(self.budget.max_targets.max(1))
                .collect();
            return Ok(());
        }
        let mut next = Vec::new();
        for raw in cfg
            .probe_targets
            .iter()
            .take(self.budget.max_targets.max(1))
        {
            let parsed = parse_probe_target(raw).map_err(CollectorError::Config)?;
            if !self.allow_rules.iter().any(|r| r.allows_target(&parsed)) {
                return Err(CollectorError::Config(format!(
                    "probe target '{raw}' denied by local policy"
                )));
            }
            next.push(parsed);
        }
        self.active_targets = next;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let cycle = self.collect_async(ctx).expect("probe collection is async");
        self.ensure_runtime()?.block_on(cycle)
    }

    fn collect_async(&mut self, _ctx: &CollectContext) -> Option<AsyncCollection> {
        let targets = self.active_targets.clone();
        let rules = self.allow_rules.clone();
        let resolver = self.resolver.clone();
        let budget = self.budget.clone();
        Some(Box::pin(async move {
            if targets.is_empty() {
                return Ok(CollectOutput::degraded(
                    Vec::new(),
                    "no concrete probe targets configured".into(),
                ));
            }
            let results = run_probe_cycle(&targets, rules, resolver, &budget).await;
            Ok(Self::samples(results))
        }))
    }

    fn shutdown(&mut self) {
        self.rt.take();
    }
}

impl ProbeCollector {
    fn samples(results: Vec<ProbeSampleResult>) -> CollectOutput {
        let mut samples: Vec<MetricSample> = Vec::with_capacity(results.len() * 6);
        let mut degraded_reasons: Vec<String> = Vec::new();

        for r in results {
            let proto = r.protocol.as_str();
            let labels = vec![label("target", &r.target), label("protocol", proto)];
            let ts = r.collected_at_ms;

            if let Some(reason) = r.policy_rejected_reason {
                degraded_reasons.push(reason);
                samples.push(make_sample(
                    ts,
                    metrics::PROBE_RTT_MS,
                    MetricUnit::Milliseconds,
                    MetricKind::Gauge,
                    labels.clone(),
                    None,
                    DataQuality::NoData,
                    CoverageState::Unavailable,
                    None,
                ));
                samples.push(make_sample(
                    ts,
                    metrics::PROBE_LOSS_PPM,
                    MetricUnit::Ppm,
                    MetricKind::Ratio,
                    labels,
                    None,
                    DataQuality::NoData,
                    CoverageState::Unavailable,
                    None,
                ));
                continue;
            }

            if r.permission_denied {
                degraded_reasons.push(format!("{}: raw ICMP permission denied", r.target));
                samples.push(make_sample(
                    ts,
                    metrics::PROBE_RTT_MS,
                    MetricUnit::Milliseconds,
                    MetricKind::Gauge,
                    labels.clone(),
                    None,
                    DataQuality::NoData,
                    CoverageState::Unavailable,
                    None,
                ));
                samples.push(make_sample(
                    ts,
                    metrics::PROBE_LOSS_PPM,
                    MetricUnit::Ppm,
                    MetricKind::Ratio,
                    labels,
                    None,
                    DataQuality::NoData,
                    CoverageState::Unavailable,
                    None,
                ));
                continue;
            }

            let loss_ppm = if r.sent > 0 {
                Some(((r.lost as u128 * 1_000_000) / (r.sent as u128)) as u32)
            } else {
                None
            };
            let cov = if r.lost > 0 && r.lost < r.sent {
                CoverageState::Partial
            } else {
                CoverageState::Full
            };

            samples.push(make_sample(
                ts,
                metrics::PROBE_SENT,
                MetricUnit::Count,
                MetricKind::CounterDelta,
                labels.clone(),
                None,
                DataQuality::Ok,
                cov,
                Some(Value::CounterDelta(r.sent)),
            ));
            samples.push(make_sample(
                ts,
                metrics::PROBE_LOST,
                MetricUnit::Count,
                MetricKind::CounterDelta,
                labels.clone(),
                None,
                DataQuality::Ok,
                cov,
                Some(Value::CounterDelta(r.lost)),
            ));
            samples.push(make_sample(
                ts,
                metrics::PROBE_LOSS_PPM,
                MetricUnit::Ppm,
                MetricKind::Ratio,
                labels.clone(),
                None,
                if r.sent > 0 {
                    DataQuality::Ok
                } else {
                    DataQuality::NoData
                },
                cov,
                if r.sent > 0 {
                    Some(Value::RatioValue(RatioValue {
                        numerator: r.lost,
                        denominator: r.sent,
                        loss_ppm,
                    }))
                } else {
                    None
                },
            ));

            match r.rtt_ms {
                Some(rtt) => {
                    samples.push(make_sample(
                        ts,
                        metrics::PROBE_RTT_MS,
                        MetricUnit::Milliseconds,
                        MetricKind::Gauge,
                        labels.clone(),
                        None,
                        DataQuality::Ok,
                        cov,
                        Some(Value::GaugeValue(rtt)),
                    ));
                }
                None => {
                    samples.push(make_sample(
                        ts,
                        metrics::PROBE_RTT_MS,
                        MetricUnit::Milliseconds,
                        MetricKind::Gauge,
                        labels.clone(),
                        None,
                        DataQuality::NoData,
                        CoverageState::Partial,
                        None,
                    ));
                }
            }

            match r.jitter_ms {
                Some(jit) => {
                    samples.push(make_sample(
                        ts,
                        metrics::PROBE_JITTER_MS,
                        MetricUnit::Milliseconds,
                        MetricKind::Gauge,
                        labels.clone(),
                        None,
                        DataQuality::Ok,
                        cov,
                        Some(Value::GaugeValue(jit)),
                    ));
                }
                None => {
                    samples.push(make_sample(
                        ts,
                        metrics::PROBE_JITTER_MS,
                        MetricUnit::Milliseconds,
                        MetricKind::Gauge,
                        labels.clone(),
                        None,
                        DataQuality::NoData,
                        CoverageState::Partial,
                        None,
                    ));
                }
            }

            if r.protocol == ProbeProtocol::Dns {
                match r.dns_duration_ms {
                    Some(dns_ms) => {
                        samples.push(make_sample(
                            ts,
                            metrics::PROBE_DNS_DURATION_MS,
                            MetricUnit::Milliseconds,
                            MetricKind::Gauge,
                            labels,
                            None,
                            DataQuality::Ok,
                            cov,
                            Some(Value::GaugeValue(dns_ms)),
                        ));
                    }
                    None => {
                        samples.push(make_sample(
                            ts,
                            metrics::PROBE_DNS_DURATION_MS,
                            MetricUnit::Milliseconds,
                            MetricKind::Gauge,
                            labels,
                            None,
                            DataQuality::NoData,
                            CoverageState::Partial,
                            None,
                        ));
                    }
                }
            }
        }

        if degraded_reasons.is_empty() {
            CollectOutput::ok(samples)
        } else {
            CollectOutput::degraded(samples, degraded_reasons.join("; "))
        }
    }
}
