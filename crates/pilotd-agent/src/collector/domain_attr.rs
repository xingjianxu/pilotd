use std::collections::BTreeMap;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState, RatioValue,
    TrafficDirection,
};

use crate::collector::{
    label, make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError,
    CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::domain_attr::{
    apply_top_n_other, DnsAnswerEvidence, DomainEvidenceCache, DomainRollupEntry, EvidenceScope,
    SharedDomainObsQueue, DEFAULT_MAX_ENTRIES_PER_SCOPE, DEFAULT_MAX_EVIDENCE_TTL_SECS,
    DEFAULT_MAX_TOTAL_EVIDENCE_ENTRIES, DEFAULT_TOP_N_DOMAINS,
};
use crate::source::domain_live::SharedFeed;

fn coverage_label(c: CoverageState) -> &'static str {
    match c {
        CoverageState::Full => "full",
        CoverageState::Partial => "partial",
        CoverageState::Unavailable => "unavailable",
        CoverageState::Unknown | CoverageState::Unspecified => "unknown",
    }
}

fn dir_label(d: TrafficDirection) -> Option<&'static str> {
    match d {
        TrafficDirection::Upload => Some("upload"),
        TrafficDirection::Download => Some("download"),
        TrafficDirection::Ingress => Some("ingress"),
        TrafficDirection::Egress => Some("egress"),
        TrafficDirection::Unspecified => None,
    }
}

pub struct DomainAttrCollector {
    node_id: String,
    default_interval_ms: u32,
    allow_domain_tracking: bool,
    obs_point_available: bool,
    enabled: bool,
    top_n: usize,
    feed: Option<SharedFeed>,
    cache: DomainEvidenceCache,
    obs_queue: SharedDomainObsQueue,
}

impl DomainAttrCollector {
    pub fn new(
        node_id: String,
        default_interval_ms: u32,
        allow_domain_tracking: bool,
        obs_point_available: bool,
        obs_queue: SharedDomainObsQueue,
    ) -> Self {
        let enabled = allow_domain_tracking && obs_point_available;
        Self {
            node_id,
            default_interval_ms: default_interval_ms.max(3_000),
            allow_domain_tracking,
            obs_point_available,
            enabled,
            top_n: DEFAULT_TOP_N_DOMAINS,
            feed: None,
            cache: DomainEvidenceCache::new(
                DEFAULT_MAX_EVIDENCE_TTL_SECS,
                DEFAULT_MAX_ENTRIES_PER_SCOPE,
                DEFAULT_MAX_TOTAL_EVIDENCE_ENTRIES,
            ),
            obs_queue,
        }
    }

    pub(crate) fn with_feed(mut self, feed: SharedFeed) -> Self {
        self.feed = Some(feed);
        self
    }

    pub fn with_top_n(mut self, top_n: usize) -> Self {
        self.top_n = top_n.max(1);
        self
    }

    pub fn record_dns_evidence(
        &mut self,
        scope: &EvidenceScope,
        ev: &DnsAnswerEvidence,
        observed_at_ms: i64,
    ) {
        if !self.allow_domain_tracking || !self.obs_point_available || scope.node_id != self.node_id
        {
            return;
        }
        self.cache.record_dns_response(scope, ev, observed_at_ms);
    }

    pub fn record_tls_sni_evidence(
        &mut self,
        scope: &EvidenceScope,
        dst_ip: std::net::IpAddr,
        domain: &str,
        observed_at_ms: i64,
        ttl_secs: u32,
    ) {
        if !self.allow_domain_tracking || !self.obs_point_available || scope.node_id != self.node_id
        {
            return;
        }
        self.cache
            .record_tls_sni(scope, dst_ip, domain, observed_at_ms, ttl_secs);
    }

    pub fn revoke_authorization(&mut self) {
        self.allow_domain_tracking = false;
        self.enabled = false;
        self.release_resources();
    }

    pub fn set_observation_point_available(&mut self, available: bool) {
        self.obs_point_available = available;
        if !available {
            self.enabled = false;
            self.release_resources();
        }
    }

    pub fn cached_evidence_len(&self) -> usize {
        self.cache.len()
    }

    fn release_resources(&mut self) {
        self.cache.clear();
        if let Some(feed) = &self.feed {
            feed.lock().unwrap().set_enabled(false);
        }
        if let Ok(mut q) = self.obs_queue.lock() {
            q.clear();
            q.shrink_to_fit();
        }
    }
}

impl Collector for DomainAttrCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "domain_attr",
            min_interval_ms: 3_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        if !self.allow_domain_tracking {
            return ModuleCapability {
                module_id: "domain_attr".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 3_000,
                supports_details: false,
                reason: "allow_domain_tracking=false in local policy".into(),
            };
        }
        if !self.obs_point_available {
            return ModuleCapability {
                module_id: "domain_attr".into(),
                state: ModuleState::Unsupported as i32,
                min_interval_ms: 3_000,
                supports_details: false,
                reason: "no approved observation point available for domain attribution".into(),
            };
        }
        ModuleCapability {
            module_id: "domain_attr".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 3_000,
            supports_details: false,
            reason: "DNS/TLS domain attribution authorized".into(),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        let next_enabled = cfg.enabled && self.allow_domain_tracking && self.obs_point_available;
        if !next_enabled {
            self.release_resources();
        } else if let Some(feed) = &self.feed {
            feed.lock().unwrap().set_enabled(true);
        }
        self.enabled = next_enabled;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        if !self.allow_domain_tracking {
            self.release_resources();
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unauthorized,
                coverage: CoverageState::Unavailable,
                reason: "allow_domain_tracking=false in local policy".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: self.cache.evictions,
                kernel_ring_drops: 0,
            });
        }
        if !self.obs_point_available {
            self.release_resources();
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unsupported,
                coverage: CoverageState::Unavailable,
                reason: "observation point unavailable".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: self.cache.evictions,
                kernel_ring_drops: 0,
            });
        }
        if !self.enabled {
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Disabled,
                coverage: CoverageState::Unavailable,
                reason: "domain_attr disabled".into(),
                map_entries_used: self.cache.len() as u64,
                map_entries_max: DEFAULT_MAX_TOTAL_EVIDENCE_ENTRIES as u64,
                map_evictions: self.cache.evictions,
                kernel_ring_drops: 0,
            });
        }

        let mut drops = 0;
        let capture_ok;
        let observations = if let Some(feed) = &self.feed {
            let mut feed = feed
                .lock()
                .map_err(|_| CollectorError::Failed("domain feed poisoned".into()))?;
            if std::mem::take(&mut feed.reset) {
                self.cache.clear();
            }
            if !feed.attached {
                let mut out = CollectOutput::degraded(
                    Vec::new(),
                    "LAN 流量观测点未挂载，请检查 eBPF 模块状态和网卡配置".into(),
                );
                out.coverage = CoverageState::Unavailable;
                return Ok(out);
            }
            drops = feed.dropped;
            #[cfg(feature = "ebpf")]
            {
                capture_ok =
                    feed.drain_evidence(&self.node_id, ctx.collected_at_ms, &mut self.cache);
            }
            #[cfg(not(feature = "ebpf"))]
            {
                capture_ok = false;
            }
            std::mem::take(&mut feed.observations)
        } else {
            capture_ok = true;
            let mut q = self
                .obs_queue
                .lock()
                .map_err(|_| CollectorError::Failed("domain_attr queue poisoned".into()))?;
            std::mem::take(&mut *q)
        };

        type AggKey = (String, String, String, String, String, String);
        let mut agg: BTreeMap<AggKey, u64> = BTreeMap::new();
        let mut obs_totals: BTreeMap<(String, String), (u64, u64, CoverageState)> = BTreeMap::new();
        let mut any_unknown = false;

        for obs in observations {
            // Strictly isolate per-node evidence.
            if obs.scope.node_id != self.node_id {
                continue;
            }
            let Some(dir) = dir_label(obs.direction) else {
                continue;
            };
            let decision =
                self.cache
                    .attribute(&obs.scope, obs.dst_ip, obs.collected_at_ms, obs.flags);
            let evidence = if decision.domain == "unknown" {
                any_unknown = true;
                decision.unattributed.as_str().to_string()
            } else {
                decision.source.as_str().to_string()
            };
            let cov_str = coverage_label(obs.metering_coverage).to_string();
            let key = (
                obs.scope.network_scope.clone(),
                obs.scope.observation_point.clone(),
                dir.to_string(),
                decision.domain.clone(),
                evidence,
                cov_str,
            );
            let bytes = agg.entry(key).or_insert(0);
            *bytes = bytes.saturating_add(obs.bytes_delta);

            let tot = obs_totals
                .entry((obs.scope.network_scope, obs.scope.observation_point))
                .or_insert((0, 0, obs.metering_coverage));
            if tot.2 != obs.metering_coverage {
                tot.2 = CoverageState::Partial;
            }
            tot.1 = tot.1.saturating_add(obs.bytes_delta);
            if decision.domain != "unknown" {
                tot.0 = tot.0.saturating_add(obs.bytes_delta);
            }
        }

        // Attribution can be zero even when every byte was metered.
        let coverage = obs_totals
            .values()
            .map(|t| t.2)
            .reduce(|a, b| if a == b { a } else { CoverageState::Partial })
            .unwrap_or(CoverageState::Unknown);
        let raw_rows: Vec<DomainRollupEntry> = agg
            .into_iter()
            .map(
                |(
                    (scope, observation_point, direction, domain, evidence, metering_coverage),
                    bytes_delta,
                )| DomainRollupEntry {
                    scope,
                    observation_point,
                    direction,
                    domain,
                    evidence,
                    metering_coverage,
                    bytes_delta,
                    estimated: false,
                },
            )
            .collect();
        let rolled = apply_top_n_other(raw_rows, self.top_n);

        let mut samples = Vec::with_capacity(rolled.len() + obs_totals.len());
        for row in rolled {
            let quality = if row.estimated {
                DataQuality::Estimated
            } else {
                DataQuality::Ok
            };
            let cov = match row.metering_coverage.as_str() {
                "full" => CoverageState::Full,
                "partial" => CoverageState::Partial,
                "unavailable" => CoverageState::Unavailable,
                _ => CoverageState::Unknown,
            };
            samples.push(make_sample(
                ctx.collected_at_ms,
                metrics::DOMAIN_ATTR_TRAFFIC_BYTES_DELTA,
                MetricUnit::Bytes,
                MetricKind::CounterDelta,
                vec![
                    label("scope", &row.scope),
                    label("obs", &row.observation_point),
                    label("direction", &row.direction),
                    label("domain", &row.domain),
                    label("evidence", &row.evidence),
                    label("source", "ebpf_tc_domain"),
                    label("metering_coverage", &row.metering_coverage),
                ],
                Some(ctx.expected_interval_ms),
                quality,
                cov,
                Some(Value::CounterDelta(row.bytes_delta)),
            ));
        }

        for ((scope, obs_point), (attributed_bytes, observed_bytes, metering)) in obs_totals {
            let (quality, value) = if observed_bytes == 0 {
                (DataQuality::NoData, None)
            } else {
                let ppm = ((attributed_bytes as u128 * 1_000_000 + (observed_bytes as u128 / 2))
                    / observed_bytes as u128)
                    .min(1_000_000) as u32;
                (
                    DataQuality::Ok,
                    Some(Value::RatioValue(RatioValue {
                        numerator: attributed_bytes,
                        denominator: observed_bytes,
                        loss_ppm: Some(ppm),
                    })),
                )
            };
            samples.push(make_sample(
                ctx.collected_at_ms,
                metrics::DOMAIN_ATTR_ATTRIBUTION_COVERAGE,
                MetricUnit::Ratio,
                MetricKind::Ratio,
                vec![
                    label("scope", &scope),
                    label("obs", &obs_point),
                    label("source", "ebpf_tc_domain"),
                ],
                Some(ctx.expected_interval_ms),
                quality,
                if observed_bytes == 0 {
                    CoverageState::Unknown
                } else {
                    metering
                },
                value,
            ));
        }

        let empty = samples.is_empty();
        Ok(CollectOutput {
            peer_windows: Vec::new(),
            samples,
            topologies: Vec::new(),
            state: if !capture_ok || (!empty && coverage != CoverageState::Full) {
                ModuleState::Degraded
            } else {
                ModuleState::Ok
            },
            coverage,
            reason: if !capture_ok {
                "DNS/TLS 证据通道不可用，请检查 eBPF 程序版本".into()
            } else if empty {
                "本周期暂无 LAN 流量增量".into()
            } else if any_unknown {
                "部分流量缺少可见的 DNS 或 TLS 域名证据，已计入 unknown".into()
            } else {
                String::new()
            },
            map_entries_used: self.cache.len() as u64,
            map_entries_max: DEFAULT_MAX_TOTAL_EVIDENCE_ENTRIES as u64,
            map_evictions: self.cache.evictions,
            kernel_ring_drops: drops,
        })
    }

    fn shutdown(&mut self) {
        self.release_resources();
    }
}
