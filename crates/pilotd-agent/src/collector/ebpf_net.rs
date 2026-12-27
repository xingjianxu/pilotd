use std::time::Instant;

use pilotd_ebpf_common::{
    HOOK_CGROUP_EGRESS, HOOK_CGROUP_INGRESS, HOOK_FORWARD_UPLOAD, HOOK_LAN_EGRESS,
    HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS,
};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    ByteBasis, CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState,
    ObservationPoint, TrafficDelta, TrafficDirection, TrafficSource,
};

use crate::collector::{
    label, make_sample, metrics, CollectContext, CollectOutput, Collector, CollectorError,
    CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::source::domain_live::SharedFeed;
use crate::source::ebpf::{
    btf_available, has_tc_capabilities, read_possible_cpus, EbpfMapBudget, FlowDeltaEngine,
    TcAttachPlan, TcAttachmentBackend, CAP_BPF_BIT, CAP_NET_ADMIN_BIT,
};
use crate::source::ebpf_cgroup::{
    CgroupAttachPlan, CgroupAttachmentBackend, CgroupDeltaEngine, UnavailableCgroupBackend,
};
use crate::source::lan_clients::{LanClientObservation, SharedLanObsQueue};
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
        HOOK_CGROUP_INGRESS => (
            ObservationPoint::CgroupIngress,
            TrafficDirection::Ingress,
            "cgroup_ingress",
        ),
        HOOK_CGROUP_EGRESS => (
            ObservationPoint::CgroupEgress,
            TrafficDirection::Egress,
            "cgroup_egress",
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
    allow_ebpf_cgroup: bool,
    enabled: bool,
    plan: TcAttachPlan,
    cgroup_plan: Option<CgroupAttachPlan>,
    budget: EbpfMapBudget,
    software_offload_active: Option<bool>,
    backend: Box<dyn TcAttachmentBackend>,
    cgroup_backend: Box<dyn CgroupAttachmentBackend>,
    engine: FlowDeltaEngine,
    cgroup_engine: CgroupDeltaEngine,
    last_attach_error: Option<(ModuleState, String)>,
    total_evictions: u64,
    total_insert_failed: u64,
    total_counter_resets: u64,
    cg_total_evictions: u64,
    cg_total_insert_failed: u64,
    cg_total_counter_resets: u64,
    domain_feed: Option<(String, SharedFeed)>,
    lan_obs_queue: Option<SharedLanObsQueue>,
    cap_eff_mask: u64,
    initialized: bool,
    previous_tc: Option<Instant>,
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
            allow_ebpf_cgroup: false,
            enabled: allow_ebpf_tc && plan.obj_path.is_some(),
            plan,
            cgroup_plan: None,
            budget,
            software_offload_active,
            backend,
            cgroup_backend: Box::new(UnavailableCgroupBackend::new(
                "cgroup backend not configured",
            )),
            engine: FlowDeltaEngine::new(),
            cgroup_engine: CgroupDeltaEngine::new(),
            last_attach_error: None,
            total_evictions: 0,
            total_insert_failed: 0,
            total_counter_resets: 0,
            cg_total_evictions: 0,
            cg_total_insert_failed: 0,
            cg_total_counter_resets: 0,
            domain_feed: None,
            lan_obs_queue: None,
            cap_eff_mask: 0,
            initialized: false,
            previous_tc: None,
        }
    }

    pub(crate) fn with_domains(mut self, node: String, feed: SharedFeed) -> Self {
        self.domain_feed = Some((node, feed));
        self
    }

    pub fn with_lan_obs_queue(mut self, queue: SharedLanObsQueue) -> Self {
        self.lan_obs_queue = Some(queue);
        self
    }

    pub fn with_cgroup(
        mut self,
        allow_ebpf_cgroup: bool,
        plan: CgroupAttachPlan,
        backend: Box<dyn CgroupAttachmentBackend>,
    ) -> Self {
        self.allow_ebpf_cgroup = allow_ebpf_cgroup;
        if allow_ebpf_cgroup && plan.obj_path.is_some() {
            self.enabled = true;
        }
        self.cgroup_plan = Some(plan);
        self.cgroup_backend = backend;
        self
    }

    pub fn set_allow_ebpf_tc(&mut self, allowed: bool) {
        self.allow_ebpf_tc = allowed;
        if !allowed {
            self.backend.detach();
            self.engine.reset();
            self.last_attach_error = None;
        }
    }

    pub fn set_allow_ebpf_cgroup(&mut self, allowed: bool) {
        self.allow_ebpf_cgroup = allowed;
        if !allowed {
            self.cgroup_backend.detach_all();
            self.cgroup_engine.reset();
        }
    }

    pub fn is_attached(&self) -> bool {
        self.backend.is_attached()
    }

    pub fn cgroup_attached_count(&self) -> usize {
        self.cgroup_backend.attached_count()
    }

    pub fn map_budget(&self) -> &EbpfMapBudget {
        &self.budget
    }

    fn try_attach_tc(&mut self) -> Result<(), (ModuleState, String)> {
        if self.backend.is_attached() {
            return Ok(());
        }
        if !self.allow_ebpf_tc {
            return Err((ModuleState::Unauthorized, "allow_ebpf_tc=false".into()));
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

        if !self.allow_ebpf_tc && !self.allow_ebpf_cgroup {
            return ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "allow_ebpf_tc=false, allow_ebpf_cgroup=false in local policy".into(),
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
        let has_bpf = (ctx.cap_eff_mask & (1u64 << CAP_BPF_BIT)) != 0;
        let is_root = unsafe { libc::geteuid() } == 0;
        let tc_cap_ok = self.allow_ebpf_tc && (has_tc_capabilities(ctx.cap_eff_mask) || is_root);
        let cg_cap_ok = self.allow_ebpf_cgroup && (has_bpf || is_root);
        if !tc_cap_ok && !cg_cap_ok {
            return ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::PermissionDenied as i32,
                min_interval_ms: 1_000,
                supports_details: false,
                reason: "missing CAP_BPF/CAP_NET_ADMIN for authorized eBPF sources".into(),
            };
        }
        #[cfg(not(feature = "ebpf"))]
        {
            let has_obj = self.plan.obj_path.is_some()
                || self
                    .cgroup_plan
                    .as_ref()
                    .and_then(|p| p.obj_path.as_ref())
                    .is_some();
            if has_obj {
                return ModuleCapability {
                    module_id: "ebpf_net".into(),
                    state: ModuleState::Unsupported as i32,
                    min_interval_ms: 1_000,
                    supports_details: false,
                    reason: "binary built without optional 'ebpf' feature".into(),
                };
            }
        }

        let mut notes = Vec::new();
        if self.allow_ebpf_tc {
            notes.push(format!(
                "tc={} entries (~{} KiB/{} CPUs)",
                self.budget.max_entries,
                self.budget.estimated_bytes / 1024,
                self.budget.possible_cpus
            ));
        }
        if self.allow_ebpf_cgroup {
            let count = self
                .cgroup_plan
                .as_ref()
                .map(|p| p.cgroup_paths.len())
                .unwrap_or(0);
            notes.push(format!("cgroup_targets={count}"));
        }
        ModuleCapability {
            module_id: "ebpf_net".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1_000,
            supports_details: false,
            reason: notes.join("; "),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        let next_enabled = cfg.enabled && (self.allow_ebpf_tc || self.allow_ebpf_cgroup);
        if !next_enabled {
            if self.backend.is_attached() {
                self.backend.detach();
                self.engine.reset();
                self.last_attach_error = None;
            }
            if self.cgroup_backend.attached_count() > 0 {
                self.cgroup_backend.detach_all();
                self.cgroup_engine.reset();
            }
        }
        self.enabled = next_enabled;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let _started = Instant::now();
        if !self.allow_ebpf_tc && !self.allow_ebpf_cgroup {
            self.backend.detach();
            self.cgroup_backend.detach_all();
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Unauthorized,
                coverage: CoverageState::Unavailable,
                reason: "allow_ebpf_tc=false, allow_ebpf_cgroup=false in local policy".into(),
                map_entries_used: 0,
                map_entries_max: self.budget.max_entries as u64,
                map_evictions: self.total_evictions + self.cg_total_evictions,
                kernel_ring_drops: 0,
            });
        }
        if !self.enabled {
            self.backend.detach();
            self.engine.reset();
            self.cgroup_backend.detach_all();
            self.cgroup_engine.reset();
            return Ok(CollectOutput {
                peer_windows: Vec::new(),
                samples: Vec::new(),
                topologies: Vec::new(),
                state: ModuleState::Disabled,
                coverage: CoverageState::Unavailable,
                reason: "ebpf_net disabled".into(),
                map_entries_used: 0,
                map_entries_max: self.budget.max_entries as u64,
                map_evictions: self.total_evictions + self.cg_total_evictions,
                kernel_ring_drops: 0,
            });
        }

        let mut samples = Vec::new();
        let mut issues: Vec<String> = Vec::new();
        let mut any_ok = false;
        let mut any_partial = false;
        let mut total_entries_used = 0u64;
        let mut total_entries_max = 0u64;

        // 1. Independent TC metering source.
        if self.allow_ebpf_tc {
            match self.try_attach_tc() {
                Err((_, reason)) => {
                    any_partial = true;
                    issues.push(format!("tc: {reason}"));
                }
                Ok(()) => match self.backend.read_snapshot() {
                    Err(err) => {
                        any_partial = true;
                        issues.push(format!("tc read failed: {err}"));
                    }
                    Ok(snap) => {
                        any_ok = true;
                        let delta = self.engine.process(&snap);
                        self.total_insert_failed = self
                            .total_insert_failed
                            .saturating_add(delta.insert_failed_delta);
                        self.total_evictions =
                            self.total_evictions.saturating_add(delta.disappeared_keys);
                        self.total_counter_resets = self
                            .total_counter_resets
                            .saturating_add(delta.counter_resets);
                        total_entries_used = total_entries_used.saturating_add(delta.entries_used);
                        total_entries_max = total_entries_max.saturating_add(delta.entries_max);

                        let mut tc_cov = CoverageState::Full;
                        if delta.generation_rebuilt {
                            tc_cov = CoverageState::Partial;
                            any_partial = true;
                            issues.push("tc: map rebuilt; baseline reset (gap)".into());
                        }
                        if delta.insert_failed_delta > 0 {
                            tc_cov = CoverageState::Partial;
                            any_partial = true;
                            issues.push(format!(
                                "tc: map insert_failed +{}",
                                delta.insert_failed_delta
                            ));
                        }
                        if delta.disappeared_keys > 0 {
                            tc_cov = CoverageState::Partial;
                            any_partial = true;
                            issues.push(format!(
                                "tc: map evicted/removed {} keys",
                                delta.disappeared_keys
                            ));
                        }
                        if delta.counter_resets > 0 {
                            tc_cov = CoverageState::Partial;
                            any_partial = true;
                            issues.push(format!("tc: counter resets {}", delta.counter_resets));
                        }
                        if self.software_offload_active == Some(true)
                            || (delta.total_egress_bytes > 0 && delta.unmarked_egress_bytes > 0)
                        {
                            tc_cov = CoverageState::Partial;
                            any_partial = true;
                            if delta.total_egress_bytes > 0 {
                                let pct = (delta.unmarked_egress_bytes as f64
                                    / delta.total_egress_bytes as f64)
                                    * 100.0;
                                issues.push(format!(
                                    "fwmark missing on {pct:.1}% of wan_egress bytes (policy=unknown)"
                                ));
                            } else {
                                issues.push(
                                    "tc: software flow offload active; fwmark coverage partial"
                                        .into(),
                                );
                            }
                        }

                        if let Some((node, feed)) = &self.domain_feed {
                            if let Ok(mut feed) = feed.lock() {
                                feed.publish(
                                    node,
                                    ctx.collected_at_ms,
                                    &delta.deltas,
                                    tc_cov,
                                    snap.meta.evidence_drops,
                                );
                            }
                        }
                        let previous = self.previous_tc.replace(ctx.now);
                        let elapsed = previous
                            .map(|t| ctx.now.saturating_duration_since(t).as_millis() as u64)
                            .unwrap_or(0);
                        if !delta.baseline_established && elapsed > 0 {
                            if let Some(ref queue) = self.lan_obs_queue {
                                let partial = delta.insert_failed_delta > 0
                                    || delta.disappeared_keys > 0
                                    || delta.counter_resets > 0
                                    || delta.parse_errors_delta > 0
                                    || self.software_offload_active == Some(true)
                                    || elapsed > ctx.expected_interval_ms.saturating_mul(3);
                                publish_lan(
                                    queue,
                                    &self.plan.lan_ifaces,
                                    &delta.deltas,
                                    ctx.collected_at_ms,
                                    elapsed,
                                    partial,
                                );
                            }
                        }
                        for d in &delta.deltas {
                            if d.key.hook_id == HOOK_FORWARD_UPLOAD {
                                continue;
                            }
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
                            let sample_cov = if d.key.hook_id == HOOK_WAN_EGRESS && d.key.mark == 0
                            {
                                CoverageState::Partial
                            } else {
                                tc_cov
                            };

                            let client_ip_bytes = d.key.client_ip_bytes();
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
                                Some(elapsed),
                                quality,
                                sample_cov,
                                if d.counter_reset {
                                    None
                                } else {
                                    Some(Value::TrafficDelta(TrafficDelta {
                                        source: TrafficSource::EbpfTc as i32,
                                        observation_point: obs as i32,
                                        direction: dir as i32,
                                        byte_basis: if self.backend.is_layer3(d.key.ifindex) {
                                            ByteBasis::L3Ip
                                        } else {
                                            ByteBasis::L2NoFcs
                                        }
                                            as i32,
                                        client_ip: client_ip_bytes,
                                        client_mac: Vec::new(),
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

                        for (mid, val) in [
                            (metrics::EBPF_MAP_ENTRIES_USED, delta.entries_used as f64),
                            (metrics::EBPF_MAP_ENTRIES_MAX, delta.entries_max as f64),
                            (
                                metrics::EBPF_MAP_INSERT_FAILED,
                                self.total_insert_failed as f64,
                            ),
                            (metrics::EBPF_MAP_EVICTIONS, self.total_evictions as f64),
                            (
                                metrics::EBPF_COUNTER_RESETS,
                                self.total_counter_resets as f64,
                            ),
                        ] {
                            samples.push(make_sample(
                                ctx.collected_at_ms,
                                mid,
                                MetricUnit::Count,
                                MetricKind::Gauge,
                                vec![label("source", "ebpf_tc")],
                                Some(ctx.expected_interval_ms),
                                DataQuality::Ok,
                                tc_cov,
                                Some(Value::GaugeValue(val)),
                            ));
                        }
                    }
                },
            }
        } else {
            self.backend.detach();
        }

        // 2. Independent cgroup_skb metering source (never summed with TC totals).
        if self.allow_ebpf_cgroup {
            if let Some(ref cg_plan) = self.cgroup_plan {
                let target_errors = self.cgroup_backend.sync_targets(cg_plan);
                for (path, err) in &target_errors {
                    any_partial = true;
                    issues.push(format!("cgroup {path}: {err}"));
                }

                if self.cgroup_backend.attached_count() > 0 {
                    match self.cgroup_backend.read_snapshot() {
                        Err(err) => {
                            any_partial = true;
                            issues.push(format!("cgroup read failed: {err}"));
                        }
                        Ok(snap) => {
                            any_ok = true;
                            let delta = self.cgroup_engine.process(&snap);
                            self.cg_total_insert_failed = self
                                .cg_total_insert_failed
                                .saturating_add(delta.insert_failed_delta);
                            self.cg_total_evictions = self
                                .cg_total_evictions
                                .saturating_add(delta.disappeared_keys);
                            self.cg_total_counter_resets = self
                                .cg_total_counter_resets
                                .saturating_add(delta.counter_resets);
                            total_entries_used =
                                total_entries_used.saturating_add(delta.entries_used);
                            total_entries_max = total_entries_max.saturating_add(delta.entries_max);

                            let mut cg_cov = if target_errors.is_empty() {
                                CoverageState::Full
                            } else {
                                CoverageState::Partial
                            };
                            if !delta.rebuilt_cgroups.is_empty() {
                                cg_cov = CoverageState::Partial;
                                any_partial = true;
                                issues.push(format!(
                                    "cgroup rebuilt baseline (gap): {}",
                                    delta.rebuilt_cgroups.join(", ")
                                ));
                            }
                            if delta.counter_resets > 0 {
                                cg_cov = CoverageState::Partial;
                                any_partial = true;
                                issues.push(format!(
                                    "cgroup: counter resets {}",
                                    delta.counter_resets
                                ));
                            }

                            for d in &delta.deltas {
                                let (obs, dir, hook_label) = obs_and_dir(d.key.direction);
                                let ip_ver = if d.key.ip_version == 4 { "4" } else { "6" };
                                let quality = if d.counter_reset {
                                    DataQuality::CounterReset
                                } else {
                                    DataQuality::Ok
                                };
                                samples.push(make_sample(
                                    ctx.collected_at_ms,
                                    metrics::EBPF_CGROUP_TRAFFIC_BYTES,
                                    MetricUnit::Bytes,
                                    MetricKind::TrafficDelta,
                                    vec![
                                        label("source", "ebpf_cgroup"),
                                        label("obs", hook_label),
                                        label("cgroup", &d.key.cgroup_path),
                                        label("ip_version", ip_ver),
                                    ],
                                    Some(ctx.expected_interval_ms),
                                    quality,
                                    cg_cov,
                                    if d.counter_reset {
                                        None
                                    } else {
                                        Some(Value::TrafficDelta(TrafficDelta {
                                            source: TrafficSource::EbpfCgroup as i32,
                                            observation_point: obs as i32,
                                            direction: dir as i32,
                                            byte_basis: ByteBasis::L3Ip as i32,
                                            client_ip: Vec::new(),
                                            client_mac: Vec::new(),
                                            fwmark: None,
                                            ctmark: None,
                                            cgroup_path: d.key.cgroup_path.clone(),
                                            domain: String::new(),
                                            bytes_delta: d.bytes_delta,
                                            packets_delta: d.packets_delta,
                                            iface: String::new(),
                                            vlan_tagged: false,
                                        }))
                                    },
                                ));
                            }

                            for (mid, val) in [
                                (metrics::EBPF_MAP_ENTRIES_USED, delta.entries_used as f64),
                                (metrics::EBPF_MAP_ENTRIES_MAX, delta.entries_max as f64),
                                (
                                    metrics::EBPF_MAP_INSERT_FAILED,
                                    self.cg_total_insert_failed as f64,
                                ),
                                (metrics::EBPF_MAP_EVICTIONS, self.cg_total_evictions as f64),
                            ] {
                                samples.push(make_sample(
                                    ctx.collected_at_ms,
                                    mid,
                                    MetricUnit::Count,
                                    MetricKind::Gauge,
                                    vec![label("source", "ebpf_cgroup")],
                                    Some(ctx.expected_interval_ms),
                                    DataQuality::Ok,
                                    cg_cov,
                                    Some(Value::GaugeValue(val)),
                                ));
                            }
                        }
                    }
                }
            }
        } else {
            self.cgroup_backend.detach_all();
        }

        let (state, coverage) = if !any_ok && any_partial {
            (ModuleState::Degraded, CoverageState::Unavailable)
        } else if any_partial {
            (ModuleState::Degraded, CoverageState::Partial)
        } else if any_ok {
            (ModuleState::Ok, CoverageState::Full)
        } else {
            (ModuleState::Disabled, CoverageState::Unavailable)
        };

        Ok(CollectOutput {
            peer_windows: Vec::new(),
            samples,
            topologies: Vec::new(),
            state,
            coverage,
            reason: issues.join("; "),
            map_entries_used: total_entries_used,
            map_entries_max: total_entries_max,
            map_evictions: self.total_evictions + self.cg_total_evictions,
            kernel_ring_drops: 0,
        })
    }

    fn shutdown(&mut self) {
        self.backend.detach();
        self.engine.reset();
        self.cgroup_backend.detach_all();
        self.cgroup_engine.reset();
    }
}

// Queue complete TC scans atomically so a simultaneous consumer never sees half an interval.
fn publish_lan(
    queue: &SharedLanObsQueue,
    scopes: &[String],
    deltas: &[crate::source::ebpf::TcFlowDelta],
    at: i64,
    duration_ms: u64,
    partial: bool,
) {
    let Ok(mut q) = queue.lock() else { return };
    if q.disabled {
        return;
    }
    if q.observations.len() + deltas.len() > 8192 || q.windows.len() + scopes.len() > 1024 {
        q.observations.clear();
        q.windows.clear();
        q.dropped = true;
    }
    let partial = partial || q.dropped;
    for scope in scopes {
        q.windows.push(pilotd_proto::v1::LanPeerWindow {
            scope: scope.clone(),
            collected_at_ms: at,
            duration_ms,
            partial,
            parts: 1,
            ..Default::default()
        });
    }
    // Join the auxiliary egress counters only to the exact LAN key and
    // scan they describe. Never publish them as additional traffic.
    let mut uploads = std::collections::HashMap::<_, Vec<_>>::new();
    let mut names = std::collections::HashMap::new();
    let mut iface = |index| {
        names
            .entry(index)
            .or_insert_with(|| crate::source::ebpf::interface_name(index))
            .clone()
    };
    for d in deltas {
        if d.key.hook_id != HOOK_FORWARD_UPLOAD || d.counter_reset {
            continue;
        }
        if let Some(name) = iface(d.key.path_ifindex) {
            let mut key = d.key.clone();
            key.path_ifindex = 0;
            key.hook_id = HOOK_LAN_INGRESS;
            uploads
                .entry(key)
                .or_default()
                .push(pilotd_proto::v1::LanPathDelta {
                    iface: name,
                    upload: d.bytes_delta,
                    download: 0,
                });
        }
    }
    for d in deltas {
        if d.counter_reset {
            continue;
        }
        let remote = match d.key.hook_id {
            HOOK_LAN_INGRESS => d.key.dst_ip,
            HOOK_LAN_EGRESS => d.key.src_ip,
            _ => continue,
        };
        let fmt = |addr: [u8; 16]| {
            if d.key.ip_version == 4 {
                std::net::Ipv4Addr::new(addr[12], addr[13], addr[14], addr[15]).to_string()
            } else {
                std::net::Ipv6Addr::from(addr).to_string()
            }
        };
        let mut paths = uploads.remove(&d.key).unwrap_or_default();
        // Map scans are not atomic. Discard inconsistent attribution.
        if paths.iter().map(|p| p.upload as u128).sum::<u128>() > d.bytes_delta as u128 {
            paths.clear();
        }
        if d.key.hook_id == HOOK_LAN_EGRESS && d.key.path_ifindex != 0 {
            if let Some(name) = iface(d.key.path_ifindex) {
                paths.push(pilotd_proto::v1::LanPathDelta {
                    iface: name,
                    download: d.bytes_delta,
                    upload: 0,
                });
            }
        }
        q.observations.push(LanClientObservation {
            paths,
            collected_at_ms: at,
            scope: d.iface.clone(),
            ip: fmt(if d.key.hook_id == HOOK_LAN_INGRESS {
                d.key.src_ip
            } else {
                d.key.dst_ip
            }),
            peer: fmt(remote),
            ip_version: d.key.ip_version,
            direction: obs_and_dir(d.key.hook_id).1,
            bytes_delta: d.bytes_delta,
            packets_delta: d.packets_delta,
            fwmark: (d.key.mark != 0).then_some(d.key.mark),
        });
    }
}
