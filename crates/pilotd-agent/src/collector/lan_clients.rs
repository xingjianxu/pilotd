use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState,
};

use crate::collector::{
    label, make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError,
    CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::lan_clients::{
    bind_observations, read_dhcp_leases_if_authorized, LeaseReadResult, SharedLanObsQueue,
};
use crate::source::NetTopologySource;

pub struct LanClientsCollector {
    default_interval_ms: u32,
    allow_ebpf_tc: bool,
    allow_dhcp_leases: bool,
    dhcp_lease_file: Option<PathBuf>,
    lan_scope: String,
    enabled: bool,
    obs_queue: SharedLanObsQueue,
    topology: Option<Arc<dyn NetTopologySource>>,
}

impl LanClientsCollector {
    pub fn new(
        default_interval_ms: u32,
        allow_ebpf_tc: bool,
        allow_dhcp_leases: bool,
        dhcp_lease_file: Option<PathBuf>,
        lan_scope: String,
        obs_queue: SharedLanObsQueue,
    ) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1_000),
            allow_ebpf_tc,
            allow_dhcp_leases,
            dhcp_lease_file,
            lan_scope,
            enabled: allow_ebpf_tc,
            obs_queue,
            topology: None,
        }
    }

    pub fn with_topology(mut self, topology: Arc<dyn NetTopologySource>) -> Self {
        self.topology = Some(topology);
        self
    }
}

impl Collector for LanClientsCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "lan_clients",
            min_interval_ms: 1_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        if self.topology.is_none() {
            self.topology = Some(ctx.sources.topology.clone());
        }
        if !self.allow_ebpf_tc {
            return ModuleCapability {
                module_id: "lan_clients".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "allow_ebpf_tc=false in local policy (no Conntrack byte fallback)".into(),
            };
        }
        let reason = if !self.allow_dhcp_leases {
            "neighbor-only mode (allow_dhcp_leases=false)"
        } else {
            "TC LAN + neighbor + authorized DHCP leases"
        };
        ModuleCapability {
            module_id: "lan_clients".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1_000,
            supports_details: false,
            reason: reason.into(),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        self.enabled = cfg.enabled && self.allow_ebpf_tc;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        if !self.allow_ebpf_tc {
            return Ok(CollectOutput {
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unauthorized,
                coverage: CoverageState::Unavailable,
                reason: "allow_ebpf_tc=false (no Conntrack byte fallback)".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                kernel_ring_drops: 0,
            });
        }
        if !self.enabled {
            return Ok(CollectOutput {
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Disabled,
                coverage: CoverageState::Unavailable,
                reason: "lan_clients disabled".into(),
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                kernel_ring_drops: 0,
            });
        }

        let observations = {
            let mut q = self
                .obs_queue
                .lock()
                .map_err(|_| CollectorError::Failed("lan_clients queue poisoned".into()))?;
            std::mem::take(&mut *q)
        };

        let mut issues = Vec::new();
        let neighbors = match self.topology.as_ref() {
            Some(topo) => match topo.read_neighbors(&HashMap::new()) {
                Ok(n) => n,
                Err(e) => {
                    issues.push(format!("neighbors unavailable: {e}"));
                    Vec::new()
                }
            },
            None => Vec::new(),
        };

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let leases = match read_dhcp_leases_if_authorized(
            self.allow_dhcp_leases,
            self.dhcp_lease_file.as_deref(),
            &self.lan_scope,
            now_secs,
        ) {
            LeaseReadResult::Authorized(list) => list,
            LeaseReadResult::Unauthorized => {
                issues.push("dhcp leases unauthorized (allow_dhcp_leases=false)".into());
                Vec::new()
            }
            LeaseReadResult::Unconfigured => {
                issues.push("dhcp lease file not configured".into());
                Vec::new()
            }
            LeaseReadResult::Failed(e) => {
                issues.push(e);
                Vec::new()
            }
        };

        let bound = bind_observations(&observations, &neighbors, &leases);
        let mut samples = Vec::with_capacity(bound.len());
        let any_unknown_identity = bound.iter().any(|r| r.identity_evidence == "unknown");

        for rec in bound {
            let metric_id = if rec.direction == "upload" {
                metrics::LAN_CLIENTS_UPLOAD_BYTES_DELTA
            } else {
                metrics::LAN_CLIENTS_DOWNLOAD_BYTES_DELTA
            };
            samples.push(make_sample(
                rec.collected_at_ms,
                metric_id,
                MetricUnit::Bytes,
                MetricKind::CounterDelta,
                vec![
                    label("scope", &rec.scope),
                    label("ip", &rec.ip),
                    label("mac", &rec.mac),
                    label("hostname", &rec.hostname),
                    label("evidence", rec.identity_evidence),
                    label("policy", &rec.policy),
                    label("source", "ebpf_tc_lan"),
                ],
                Some(ctx.expected_interval_ms),
                DataQuality::Ok,
                if rec.identity_evidence == "unknown" || rec.policy == "unknown" {
                    CoverageState::Partial
                } else {
                    CoverageState::Full
                },
                Some(Value::CounterDelta(rec.bytes_delta)),
            ));
        }

        if any_unknown_identity {
            issues.push("some clients have unknown identity".into());
        }

        let (state, coverage) = if issues.is_empty() {
            (ModuleState::Ok, CoverageState::Full)
        } else {
            (ModuleState::Degraded, CoverageState::Partial)
        };
        Ok(CollectOutput {
            samples,
            topologies: Vec::new(),
            state,
            coverage,
            reason: issues.join("; "),
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            kernel_ring_drops: 0,
        })
    }

    fn shutdown(&mut self) {}
}
