use std::time::Instant;

use pilotd_ebpf_common::{HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    ByteBasis, CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState,
    ObservationPoint, TrafficDelta, TrafficDirection, TrafficSource,
};

use crate::collector::{
    label, make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError,
    CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::ebpf::{
    btf_available, has_tc_capabilities, read_possible_cpus, EbpfMapBudget, FlowDeltaEngine,
    TcAttachPlan, TcAttachmentBackend, CAP_BPF_BIT, CAP_NET_ADMIN_BIT,
};
use crate::source::SourceError;

fn obs_and_dir(hook_id: u8) -> (ObservationPoint, TrafficDirection, &'static str) {
    match hook_id {
        HOOK_LAN_INGRESS => (
            ObservationPoint::LanIngress,
            TrafficDirection::Upload,
            "lan_ingress",
        ),
        HOOK_LAN_EGRESS => (
            ObservationPoint::LanEgress,
            TrafficDirection::Download,
            "lan_egress",
        ),
        HOOK_WAN_INGRESS => (
            ObservationPoint::WanIngress,
            TrafficDirection::Ingress,
            "wan_ingress",
        ),
        HOOK_WAN_EGRESS => (
            ObservationPoint::WanEgress,
            TrafficDirection::Egress,
            "wan_egress",
        ),
        _ => (
            ObservationPoint::Unspecified,
            TrafficDirection::Unspecified,
            "unknown",
        ),
    }
}

pub struct EbpfNetCollector {
    default_interval_ms: u32,
    allow_ebpf_tc: bool,
    enabled: bool,
    plan: TcAttachPlan,
    budget: EbpfMapBudget,
    software_offload_active: Option<bool>,
    backend: Box<dyn TcAttachmentBackend>,
    engine: FlowDeltaEngine,
    last_attach_error: Option<(ModuleState, String)>,
    total_evictions: u64,
    total_insert_failed: u64,
    total_counter_resets: u64,
    cap_eff_mask: u64,
    initialized: bool,
}

impl EbpfNetCollector {
    pub fn new(
        default_interval_ms: u32,
        allow_ebpf_tc: bool,
        plan: TcAttachPlan,
        software_offload_active: Option<bool>,
        backend: Box<dyn TcAttachmentBackend>,
    ) -> Self {
        let possible_cpus = read_possible_cpus();
        let budget =
            EbpfMapBudget::compute(plan.max_map_bytes, plan.max_map_entries, possible_cpus);
        Self {
            default_interval_ms: default_interval_ms.max(1_000),
            allow_ebpf_tc,
            enabled: allow_ebpf_tc && plan.obj_path.is_some(),
            plan,
            budget,
            software_offload_active,
            backend,
            engine: FlowDeltaEngine::new(),
            last_attach_error: None,
            total_evictions: 0,
            total_insert_failed: 0,
            total_counter_resets: 0,
            cap_eff_mask: 0,
            initialized: false,
        }
    }

    pub fn set_allow_ebpf_tc(&mut self, allowed: bool) {
        self.allow_ebpf_tc = allowed;
        if !allowed {
            self.backend.detach();
            self.engine.reset();
            self.last_attach_error = None;
        }
    }

    pub fn is_attached(&self) -> bool {
        self.backend.is_attached()
    }

    pub fn map_budget(&self) -> &EbpfMapBudget {
        &self.budget
    }

    fn try_attach_if_needed(&mut self) -> Result<(), (ModuleState, String)> {
        if self.backend.is_attached() {
            return Ok(());
        }
        if !self.allow_ebpf_tc {
            return Err((
                ModuleState::Unauthorized,
                "ebpf_net TC denied by local policy (allow_ebpf_tc=false)".into(),
            ));
        }
        if !btf_available() {
            return Err((
                ModuleState::Unsupported,
                "kernel BTF (/sys/kernel/btf/vmlinux) unavailable".into(),
            ));
        }
        match self.backend.attach(&self.plan, &self.budget) {
            Ok(()) => {
                self.engine.reset();
                self.last_attach_error = None;
                Ok(())
            }
            Err(SourceError::PermissionDenied(msg)) => {
                let st = (ModuleState::PermissionDenied, msg);
                self.last_attach_error = Some(st.clone());
                Err(st)
            }
            Err(e) => {
                let st = (ModuleState::Degraded, e.to_string());
                self.last_attach_error = Some(st.clone());
                Err(st)
            }
        }
    }
}

impl Collector for EbpfNetCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "ebpf_net",
            min_interval_ms: 1_000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: (1u64 << CAP_BPF_BIT) | (1u64 << CAP_NET_ADMIN_BIT),
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        self.cap_eff_mask = ctx.cap_eff_mask;
        self.initialized = true;

        if !self.allow_ebpf_tc {
            return ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "allow_ebpf_tc=false in local policy".into(),
            };
        }
        if !btf_available() {
            return ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::Unsupported as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "kernel BTF (/sys/kernel/btf/vmlinux) unavailable".into(),
            };
        }
        if !has_tc_capabilities(ctx.cap_eff_mask) && unsafe { libc::geteuid() } != 0 {
            return ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::PermissionDenied as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "missing CAP_BPF and/or CAP_NET_ADMIN for TC eBPF".into(),
            };
        }
        #[cfg(not(feature = "ebpf"))]
        {
            if self.plan.obj_path.is_some() {
                return ModuleCapability {
                    module_id: "ebpf_net".into(),
                    state: ModuleState::Unsupported as i32,
                    min_interval_ms: 1_000,
                    supports_details: false,
                    reason: "binary built without optional 'ebpf' feature".into(),
                };
            }
        }

        ModuleCapability {
            module_id: "ebpf_net".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1_000,
            supports_details: false,
            reason: format!(
                "tc map budget: {} entries (~{} KiB for {} possible CPUs)",
                self.budget.max_entries,
                self.budget.estimated_bytes / 1024,
                self.budget.possible_cpus
            ),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        let next_enabled = cfg.enabled && self.allow_ebpf_tc;
        if !next_enabled && self.backend.is_attached() {
            self.backend.detach();
            self.engine.reset();
            self.last_attach_error = None;
        }
        self.enabled = next_enabled;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let _started = Instant::now();
        if !self.allow_ebpf_tc {
            self.backend.detach();
            return Ok(CollectOutput {
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unauthorized,
                coverage: CoverageState::Unavailable,
                reason: "allow_ebpf_tc=false in local policy".into(),
                map_entries_used: 0,
                map_entries_max: self.budget.max_entries as u64,
                map_evictions: self.total_evictions,
                kernel_ring_drops: 0,
            });
        }
        if !self.enabled {
            if self.backend.is_attached() {
                self.backend.detach();
                self.engine.reset();
            }
            return Ok(CollectOutput {
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Disabled,
                coverage: CoverageState::Unavailable,
                reason: "ebpf_net TC disabled".into(),
                map_entries_used: 0,
                map_entries_max: self.budget.max_entries as u64,
                map_evictions: self.total_evictions,
                kernel_ring_drops: 0,
            });
        }

        if let Err((state, reason)) = self.try_attach_if_needed() {
            return Ok(CollectOutput {
                samples: Vec::new(),
                topologies: Vec::new(),
                state,
                coverage: CoverageState::Unavailable,
                reason,
                map_entries_used: 0,
                map_entries_max: self.budget.max_entries as u64,
                map_evictions: self.total_evictions,
                kernel_ring_drops: 0,
            });
        }

        let snap = match self.backend.read_snapshot() {
            Ok(s) => s,
            Err(err) => {
                return Ok(CollectOutput {
                    samples: Vec::new(),
                    topologies: Vec::new(),
                    state: ModuleState::Degraded,
                    coverage: CoverageState::Unknown,
                    reason: format!("TC map read failed: {err}"),
                    map_entries_used: 0,
                    map_entries_max: self.budget.max_entries as u64,
                    map_evictions: self.total_evictions,
                    kernel_ring_drops: 0,
                });
            }
        };

        let delta = self.engine.process(&snap);
        self.total_insert_failed = self
            .total_insert_failed
            .saturating_add(delta.insert_failed_delta);
        self.total_evictions = self.total_evictions.saturating_add(delta.disappeared_keys);
        self.total_counter_resets = self
            .total_counter_resets
            .saturating_add(delta.counter_resets);

        let mut degraded_reasons: Vec<String> = Vec::new();
        let mut coverage = CoverageState::Full;

        if delta.generation_rebuilt {
            coverage = CoverageState::Partial;
            degraded_reasons.push("map rebuilt; baseline reset (gap)".into());
        }
        if delta.insert_failed_delta > 0 {
            coverage = CoverageState::Partial;
            degraded_reasons.push(format!("map insert_failed +{}", delta.insert_failed_delta));
        }
        if delta.disappeared_keys > 0 {
            coverage = CoverageState::Partial;
            degraded_reasons.push(format!(
                "map evicted/removed {} keys",
                delta.disappeared_keys
            ));
        }
        if delta.counter_resets > 0 {
            coverage = CoverageState::Partial;
            degraded_reasons.push(format!("counter resets {}", delta.counter_resets));
        }
        if self.software_offload_active == Some(true)
            || (delta.total_egress_bytes > 0 && delta.unmarked_egress_bytes > 0)
        {
            coverage = CoverageState::Partial;
            if delta.total_egress_bytes > 0 {
                let pct =
                    (delta.unmarked_egress_bytes as f64 / delta.total_egress_bytes as f64) * 100.0;
                degraded_reasons.push(format!(
                    "fwmark missing on {pct:.1}% of wan_egress bytes (policy=unknown)"
                ));
            } else {
                degraded_reasons
                    .push("software flow offload active; fwmark coverage partial".into());
            }
        }

        let mut samples = Vec::with_capacity(delta.deltas.len() + 5);
        for d in &delta.deltas {
            let (obs, dir, hook_label) = obs_and_dir(d.key.hook_id);
            let policy_label = if d.key.mark == 0 {
                "unknown".to_string()
            } else {
                format!("0x{:x}", d.key.mark)
            };
            let ip_ver = if d.key.ip_version == 4 { "4" } else { "6" };
            let quality = if d.counter_reset {
                DataQuality::CounterReset
            } else if delta.generation_rebuilt {
                DataQuality::Gap
            } else {
                DataQuality::Ok
            };
            let sample_cov = if d.key.hook_id == HOOK_WAN_EGRESS && d.key.mark == 0 {
                CoverageState::Partial
            } else {
                coverage
            };

            samples.push(make_sample(
                ctx.collected_at_ms,
                metrics::EBPF_TC_TRAFFIC_BYTES,
                MetricUnit::Bytes,
                MetricKind::TrafficDelta,
                vec![
                    label("source", "ebpf_tc"),
                    label("obs", hook_label),
                    label("iface", &d.iface),
                    label("ip_version", ip_ver),
                    label("policy", policy_label),
                ],
                Some(ctx.expected_interval_ms),
                quality,
                sample_cov,
                if d.counter_reset {
                    None
                } else {
                    Some(Value::TrafficDelta(TrafficDelta {
                        source: TrafficSource::EbpfTc as i32,
                        observation_point: obs as i32,
                        direction: dir as i32,
                        byte_basis: ByteBasis::L2NoFcs as i32,
                        client_ip: d.key.client_ip_bytes(),
                        client_mac: Vec::new(),
                        // fwmark == 0 means missing/unknown packet mark; never conflated with ctmark.
                        fwmark: (d.key.mark != 0).then_some(d.key.mark),
                        ctmark: None,
                        cgroup_path: String::new(),
                        domain: String::new(),
                        bytes_delta: d.bytes_delta,
                        packets_delta: d.packets_delta,
                        iface: d.iface.clone(),
                        vlan_tagged: d.key.vlan_tagged != 0,
                    }))
                },
            ));
        }

        for (mid, unit, val) in [
            (
                metrics::EBPF_MAP_ENTRIES_USED,
                MetricUnit::Count,
                delta.entries_used as f64,
            ),
            (
                metrics::EBPF_MAP_ENTRIES_MAX,
                MetricUnit::Count,
                delta.entries_max as f64,
            ),
            (
                metrics::EBPF_MAP_INSERT_FAILED,
                MetricUnit::Count,
                self.total_insert_failed as f64,
            ),
            (
                metrics::EBPF_MAP_EVICTIONS,
                MetricUnit::Count,
                self.total_evictions as f64,
            ),
            (
                metrics::EBPF_COUNTER_RESETS,
                MetricUnit::Count,
                self.total_counter_resets as f64,
            ),
        ] {
            samples.push(make_sample(
                ctx.collected_at_ms,
                mid,
                unit,
                MetricKind::Gauge,
                vec![label("source", "ebpf_tc")],
                Some(ctx.expected_interval_ms),
                DataQuality::Ok,
                coverage,
                Some(Value::GaugeValue(val)),
            ));
        }

        let state = if degraded_reasons.is_empty() {
            ModuleState::Ok
        } else {
            ModuleState::Degraded
        };
        let reason = degraded_reasons.join("; ");
        Ok(CollectOutput {
            samples,
            topologies: Vec::new(),
            state,
            coverage,
            reason,
            map_entries_used: delta.entries_used,
            map_entries_max: delta.entries_max,
            map_evictions: self.total_evictions,
            kernel_ring_drops: 0,
        })
    }

    fn shutdown(&mut self) {
        self.backend.detach();
        self.engine.reset();
    }
}
