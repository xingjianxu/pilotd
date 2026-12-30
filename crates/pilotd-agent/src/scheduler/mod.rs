mod observation;
mod regular;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{
    BoostLease, ConfigAck, ConfigAckStatus, ConfigPush, CoverageState, LeaseAck, MetricSample,
    ModuleCapability, ModuleConfig, ModuleState, ModuleStatus, TopologySnapshot,
};
use prost::Message;
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::collector::{
    CollectContext, CollectOutput, Collector, CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::config::{
    validate_module_policy as validate_base_module_policy, EffectiveConfigSnapshot, LimitsConfig,
    ModuleSnapshotConfig, PolicyConfig,
};
use crate::source::SystemSources;

use self::observation::{
    CollectionObservation, CollectionOutputSize, CollectionTick, Observations,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Regular,
    RealtimeOnly,
    HistoryOnly,
}

#[derive(Debug, Clone)]
pub struct CollectedBatch {
    pub delivery: Delivery,
    pub module_id: String,
    pub collected_at_ms: i64,
    pub samples: Vec<MetricSample>,
    pub topologies: Vec<TopologySnapshot>,
    pub peer_windows: Vec<pilotd_proto::v1::LanPeerWindow>,
}

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub limits: LimitsConfig,
    pub policy: PolicyConfig,
    pub state_dir: PathBuf,
    pub default_interval_ms: u32,
    pub collector: crate::config::CollectorSection,
    pub enable_all_by_default: bool,
    pub collect_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
    pub sample_channel_capacity: usize,
    pub systemd_units: Vec<String>,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            limits: LimitsConfig::default(),
            policy: PolicyConfig::default(),
            state_dir: PathBuf::new(),
            default_interval_ms: 30_000,
            collector: Default::default(),
            enable_all_by_default: true,
            collect_timeout_ms: 5_000,
            shutdown_timeout_ms: 3_000,
            sample_channel_capacity: 64,
            systemd_units: Vec::new(),
        }
    }
}

struct ModuleRuntimeState {
    status: ModuleStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowLeaseTarget {
    pub interval_ms: u32,
    pub max_entries: u32,
}

#[derive(Debug, Clone)]
struct ActiveLeaseEntry {
    module_id: String,
    interval_ms: u32,
    include_details: bool,
    expires_at: tokio::time::Instant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CpuDetailLease {
    pub id: String,
    pub interval_ms: u32,
}

struct SchedulerConfigState {
    version: u64,
    last_ack_status: ConfigAckStatus,
    last_ack_reason: String,
    effective_modules: HashMap<String, ModuleSnapshotConfig>,
    // Only Hub overrides belong in the on-disk snapshot. Zero means inherit.
    realtime_overrides: HashMap<String, u32>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ModuleDiagnostics {
    module_id: String,
    state: i32,
    interval_ms: u32,
    base_interval_ms: Option<u32>,
    active_leases: usize,
    samples_emitted: u64,
    errors: u64,
    dropped_samples: u64,
    kernel_ring_drops: u64,
    timing: Option<CollectionObservation>,
}

#[derive(Clone)]
struct Schedule {
    config: EffectiveModuleConfig,
    regular_ms: u32,
    // Downstream consumers must drain the shared TC feed before its bounded
    // queue fills, even if only the other consumer has a live subscriber.
    drain_only: bool,
}

#[derive(Clone)]
pub struct SchedulerHandle {
    capabilities: Vec<ModuleCapability>,
    observations: Arc<Observations>,
    statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    schedule_txs: HashMap<String, watch::Sender<Schedule>>,
    flow_lease_tx: watch::Sender<Option<FlowLeaseTarget>>,
    cpu_detail_lease_tx: watch::Sender<Option<CpuDetailLease>>,
    collector: crate::config::CollectorSection,
    limits: LimitsConfig,
    policy: PolicyConfig,
    state_dir: PathBuf,
    metas: HashMap<String, CollectorMeta>,
    config_state: Arc<Mutex<SchedulerConfigState>>,
    leases: Arc<Mutex<HashMap<String, ActiveLeaseEntry>>>,
}

impl SchedulerHandle {
    pub fn capabilities(&self) -> Vec<ModuleCapability> {
        self.capabilities.clone()
    }

    pub(crate) fn cpu_detail_lease_rx(&self) -> watch::Receiver<Option<CpuDetailLease>> {
        self.cpu_detail_lease_tx.subscribe()
    }

    pub fn module_statuses(&self) -> Vec<ModuleStatus> {
        read_statuses(&self.statuses)
    }

    pub(crate) fn diagnostics_active(&self) -> bool {
        self.observations.active()
    }

    pub(crate) fn refresh_diagnostics(&self) {
        self.observations.refresh();
    }

    pub(crate) fn diagnostics(&self) -> Vec<ModuleDiagnostics> {
        let mut observations = self.observations.snapshot();
        let mut leases = HashMap::new();
        if let Ok(guard) = self.leases.lock() {
            let now = tokio::time::Instant::now();
            for lease in guard.values().filter(|lease| lease.expires_at > now) {
                *leases.entry(lease.module_id.clone()).or_insert(0) += 1;
            }
        }
        let statuses = self.module_statuses();
        let config = self.config_state.lock().ok();
        statuses
            .into_iter()
            .map(|status| {
                let base_interval_ms = config.as_ref().and_then(|guard| {
                    guard
                        .effective_modules
                        .get(&status.module_id)
                        .map(|module| module.interval_ms)
                });
                ModuleDiagnostics {
                    state: status.state,
                    interval_ms: status.active_interval_ms,
                    base_interval_ms,
                    active_leases: leases.get(&status.module_id).copied().unwrap_or(0),
                    samples_emitted: status.samples_emitted,
                    errors: status.errors,
                    dropped_samples: status.drops,
                    kernel_ring_drops: status.kernel_ring_drops,
                    timing: observations.remove(&status.module_id),
                    module_id: status.module_id,
                }
            })
            .collect()
    }

    pub fn config_version(&self) -> u64 {
        self.config_state.lock().map(|g| g.version).unwrap_or(0)
    }

    pub fn effective_modules(&self) -> Vec<ModuleConfig> {
        let Ok(guard) = self.config_state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<ModuleConfig> = guard
            .effective_modules
            .iter()
            .map(|(module_id, m)| ModuleConfig {
                module_id: module_id.clone(),
                enabled: m.enabled,
                realtime_interval_ms: m.realtime_interval_ms,
                interval_ms: m.interval_ms,
                topology_every_n: m.topology_every_n,
                details_allowed: m.details_allowed,
                probe_targets: m.probe_targets.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.module_id.cmp(&b.module_id));
        out
    }

    pub fn apply_config_push(&self, push: &ConfigPush) -> ConfigAck {
        let current_snapshot = |guard: &SchedulerConfigState| -> Vec<ModuleConfig> {
            let mut out: Vec<ModuleConfig> = guard
                .effective_modules
                .iter()
                .map(|(id, m)| ModuleConfig {
                    module_id: id.clone(),
                    enabled: m.enabled,
                    realtime_interval_ms: m.realtime_interval_ms,
                    interval_ms: m.interval_ms,
                    topology_every_n: m.topology_every_n,
                    details_allowed: m.details_allowed,
                    probe_targets: m.probe_targets.clone(),
                })
                .collect();
            out.sort_by(|a, b| a.module_id.cmp(&b.module_id));
            out
        };

        let mut guard = match self.config_state.lock() {
            Ok(g) => g,
            Err(_) => {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedInvalid as i32,
                    effective_modules: Vec::new(),
                    reason: "scheduler config lock poisoned".into(),
                };
            }
        };

        if push.version == 0 {
            return ConfigAck {
                version: 0,
                status: ConfigAckStatus::RejectedInvalid as i32,
                effective_modules: current_snapshot(&guard),
                reason: "config version must be >= 1".into(),
            };
        }
        if push.version < guard.version {
            return ConfigAck {
                version: push.version,
                status: ConfigAckStatus::RejectedStale as i32,
                effective_modules: current_snapshot(&guard),
                reason: format!(
                    "stale config version {} < active version {}",
                    push.version, guard.version
                ),
            };
        }
        if push.version == guard.version {
            return ConfigAck {
                version: guard.version,
                status: guard.last_ack_status as i32,
                effective_modules: current_snapshot(&guard),
                reason: if guard.last_ack_reason.is_empty() {
                    "idempotent duplicate config version".into()
                } else {
                    guard.last_ack_reason.clone()
                },
            };
        }

        // Validate every module against local policy before touching disk or workers.
        let mut next_modules = guard.effective_modules.clone();
        let mut overrides = guard.realtime_overrides.clone();
        let mut clamped_reasons: Vec<String> = Vec::new();
        for m in &push.modules {
            let mid = m.module_id.trim();
            if mid.is_empty() {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedInvalid as i32,
                    effective_modules: current_snapshot(&guard),
                    reason: "module_id must be non-empty".into(),
                };
            }
            if let Err(reason) = validate_module_policy(
                mid,
                m.enabled,
                m.details_allowed,
                &self.policy,
                self.metas.contains_key("dae"),
            ) {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedPolicy as i32,
                    effective_modules: current_snapshot(&guard),
                    reason,
                };
            }
            let validated_probe_targets = if mid == "probe" && !m.probe_targets.is_empty() {
                let mut targets = Vec::with_capacity(m.probe_targets.len());
                for raw in &m.probe_targets {
                    if let Err(reason) = crate::source::probe::validate_target_against_policy(
                        raw,
                        &self.policy.probe_targets,
                    ) {
                        return ConfigAck {
                            version: push.version,
                            status: ConfigAckStatus::RejectedPolicy as i32,
                            effective_modules: current_snapshot(&guard),
                            reason,
                        };
                    }
                    targets.push(raw.trim().to_string());
                }
                targets
            } else if !m.probe_targets.is_empty() {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedInvalid as i32,
                    effective_modules: current_snapshot(&guard),
                    reason: format!("{mid} does not accept probe_targets"),
                };
            } else {
                Vec::new()
            };
            let meta_min = self
                .metas
                .get(mid)
                .map(|meta| meta.min_interval_ms)
                .unwrap_or(1_000);
            let clamped =
                regular_interval_ms(mid, m.interval_ms, meta_min, self.limits.min_interval_ms);
            if clamped != m.interval_ms {
                clamped_reasons.push(format!(
                    "{mid}.interval_ms clamped from {} to {clamped} (local limits)",
                    m.interval_ms
                ));
            }
            overrides.insert(mid.to_owned(), m.realtime_interval_ms);
            let requested = if m.realtime_interval_ms == 0 {
                self.collector.realtime_interval(mid)
            } else {
                m.realtime_interval_ms
            };
            let realtime_interval_ms = clamp_interval_ms(
                requested,
                if mid == "conntrack" { 1000 } else { meta_min },
                self.limits.min_interval_ms,
            );
            if realtime_interval_ms != requested && m.realtime_interval_ms != 0 {
                clamped_reasons.push(format!(
                    "{mid}.realtime_interval_ms clamped to {realtime_interval_ms}"
                ));
            }
            let topology_every_n = if m.topology_every_n == 0 {
                10
            } else {
                m.topology_every_n
            };
            next_modules.insert(
                mid.to_string(),
                ModuleSnapshotConfig {
                    enabled: m.enabled,
                    realtime_interval_ms,
                    interval_ms: clamped,
                    topology_every_n,
                    details_allowed: m.details_allowed,
                    probe_targets: validated_probe_targets,
                },
            );
        }

        let ack_status = if clamped_reasons.is_empty() {
            ConfigAckStatus::Applied
        } else {
            ConfigAckStatus::Clamped
        };
        let ack_reason = clamped_reasons.join("; ");
        let status_label = match ack_status {
            ConfigAckStatus::Clamped => "clamped",
            _ => "applied",
        };

        // Atomically persist BEFORE updating live scheduler state or emitting success ACK.
        if !self.state_dir.as_os_str().is_empty() {
            let snapshot = EffectiveConfigSnapshot {
                version: push.version,
                modules: next_modules
                    .iter()
                    .map(|(id, m)| {
                        let mut saved = m.clone();
                        saved.realtime_interval_ms = overrides.get(id).copied().unwrap_or_default();
                        (id.clone(), saved)
                    })
                    .collect(),
                last_ack_status: status_label.to_string(),
                last_ack_reason: ack_reason.clone(),
            };
            if let Err(err) = snapshot.save_atomic(&self.state_dir) {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedInvalid as i32,
                    effective_modules: current_snapshot(&guard),
                    reason: format!("failed to persist effective-config.json: {err}"),
                };
            }
        }

        guard.version = push.version;
        guard.last_ack_status = ack_status;
        guard.last_ack_reason = ack_reason.clone();
        guard.effective_modules = next_modules;
        guard.realtime_overrides = overrides;

        if let Ok(mut leases_guard) = self.leases.lock() {
            // Drop any lease invalidated by updated module enablement/details policy.
            let cfg_ref = &guard.effective_modules;
            leases_guard.retain(|_, entry| {
                let Some(mc) = cfg_ref.get(&entry.module_id) else {
                    return entry.module_id == "conntrack" && self.policy.allow_conntrack_details;
                };
                if !mc.enabled {
                    return false;
                }
                if entry.module_id == "conntrack" && entry.include_details && !mc.details_allowed {
                    return false;
                }
                true
            });
            self.recompute_schedules_locked(&guard, &leases_guard);
        } else {
            let empty = HashMap::new();
            self.recompute_schedules_locked(&guard, &empty);
        }

        ConfigAck {
            version: guard.version,
            status: ack_status as i32,
            effective_modules: current_snapshot(&guard),
            reason: ack_reason,
        }
    }

    pub fn flow_lease_rx(&self) -> watch::Receiver<Option<FlowLeaseTarget>> {
        self.flow_lease_tx.subscribe()
    }

    pub fn active_leases_count(&self) -> u64 {
        self.leases.lock().map(|g| g.len() as u64).unwrap_or(0)
    }

    pub fn apply_boost_lease(&self, lease: &BoostLease) -> LeaseAck {
        self.apply_boost_lease_at(lease, tokio::time::Instant::now())
    }

    pub fn apply_boost_lease_at(&self, lease: &BoostLease, now: tokio::time::Instant) -> LeaseAck {
        let reject = |reason: String| LeaseAck {
            lease_id: lease.lease_id.clone(),
            accepted: false,
            effective_interval_ms: 0,
            effective_ttl_ms: 0,
            effective_include_details: false,
            reason,
        };

        let lease_id = lease.lease_id.trim();
        let module_id = lease.module_id.trim();
        if lease_id.is_empty() || module_id.is_empty() {
            return reject("lease_id and module_id must be non-empty".into());
        }

        if module_id == "dae" {
            return reject(
                "dae supports regular monitoring and separate read-only snapshots".into(),
            );
        }

        let max_ttl_ms = self
            .limits
            .max_boost_ttl_secs
            .saturating_mul(1_000)
            .min(u32::MAX as u64) as u32;
        let requested_ttl = if lease.ttl_ms == 0 {
            15_000
        } else {
            lease.ttl_ms
        };
        let eff_ttl_ms = requested_ttl.min(max_ttl_ms).max(1);

        let cfg_guard = match self.config_state.lock() {
            Ok(g) => g,
            Err(_) => return reject("scheduler config lock poisoned".into()),
        };

        let requested = lease.interval_ms.max(
            cfg_guard
                .effective_modules
                .get(module_id)
                .map_or(0, |m| m.realtime_interval_ms),
        );
        let (eff_interval_ms, eff_details, reason) = if module_id == "conntrack" {
            if lease.include_details && !self.policy.allow_conntrack_details {
                return reject(
                    "conntrack details denied by local policy (allow_conntrack_details=false)"
                        .into(),
                );
            }
            if let Some(mc) = cfg_guard.effective_modules.get("conntrack") {
                if !mc.enabled {
                    return reject("conntrack module is disabled".into());
                }
                if lease.include_details && !mc.details_allowed {
                    return reject("conntrack details disabled in effective config".into());
                }
            }
            let clamped = clamp_interval_ms(requested, 1_000, self.limits.min_interval_ms);
            let mut notes = Vec::new();
            if clamped != lease.interval_ms {
                notes.push(format!("interval clamped to {clamped}ms"));
            }
            if eff_ttl_ms != requested_ttl {
                notes.push(format!("ttl clamped to {eff_ttl_ms}ms"));
            }
            (clamped, lease.include_details, notes.join("; "))
        } else {
            let Some(meta) = self.metas.get(module_id) else {
                return reject(format!("module '{module_id}' is not available"));
            };
            if !self.schedule_txs.contains_key(module_id) {
                return reject(format!("module '{module_id}' is not runnable"));
            }
            if lease.include_details && (module_id != "sys" || !meta.supports_details) {
                return reject(format!("module '{module_id}' does not support details"));
            }
            let enabled = cfg_guard
                .effective_modules
                .get(module_id)
                .map(|m| m.enabled)
                .unwrap_or(false);
            if !enabled {
                return reject(format!("module '{module_id}' is disabled"));
            }
            let clamped =
                clamp_interval_ms(requested, meta.min_interval_ms, self.limits.min_interval_ms);
            let mut notes = Vec::new();
            if clamped != lease.interval_ms {
                notes.push(format!("interval clamped to {clamped}ms"));
            }
            if eff_ttl_ms != requested_ttl {
                notes.push(format!("ttl clamped to {eff_ttl_ms}ms"));
            }
            (clamped, lease.include_details, notes.join("; "))
        };

        let expires_at = now + Duration::from_millis(eff_ttl_ms as u64);
        let mut leases_guard = match self.leases.lock() {
            Ok(g) => g,
            Err(_) => return reject("scheduler lease lock poisoned".into()),
        };
        leases_guard.insert(
            lease_id.to_string(),
            ActiveLeaseEntry {
                module_id: module_id.to_string(),
                interval_ms: lease.interval_ms,
                include_details: eff_details,
                expires_at,
            },
        );
        self.recompute_schedules_locked(&cfg_guard, &leases_guard);

        LeaseAck {
            lease_id: lease_id.to_string(),
            accepted: true,
            effective_interval_ms: eff_interval_ms,
            effective_ttl_ms: eff_ttl_ms,
            effective_include_details: eff_details,
            reason,
        }
    }

    pub fn release_boost_lease(&self, lease_id: &str) -> bool {
        let Ok(cfg_guard) = self.config_state.lock() else {
            return false;
        };
        let Ok(mut leases_guard) = self.leases.lock() else {
            return false;
        };
        let removed = leases_guard.remove(lease_id.trim()).is_some();
        if removed {
            self.recompute_schedules_locked(&cfg_guard, &leases_guard);
        }
        removed
    }

    pub fn expire_due_leases(&self) -> usize {
        self.expire_due_leases_at(tokio::time::Instant::now())
    }

    pub fn expire_due_leases_at(&self, now: tokio::time::Instant) -> usize {
        let Ok(cfg_guard) = self.config_state.lock() else {
            return 0;
        };
        let Ok(mut leases_guard) = self.leases.lock() else {
            return 0;
        };
        let before = leases_guard.len();
        leases_guard.retain(|_, entry| entry.expires_at > now);
        let removed = before.saturating_sub(leases_guard.len());
        if removed > 0 {
            self.recompute_schedules_locked(&cfg_guard, &leases_guard);
        }
        removed
    }

    pub fn next_lease_expiry(&self) -> Option<tokio::time::Instant> {
        self.leases
            .lock()
            .ok()
            .and_then(|g| g.values().map(|e| e.expires_at).min())
    }

    pub fn clear_all_leases(&self) {
        self.observations.clear();
        let Ok(cfg_guard) = self.config_state.lock() else {
            return;
        };
        let Ok(mut leases_guard) = self.leases.lock() else {
            return;
        };
        if !leases_guard.is_empty() {
            leases_guard.clear();
            self.recompute_schedules_locked(&cfg_guard, &leases_guard);
        }
    }

    fn recompute_schedules_locked(
        &self,
        cfg_guard: &SchedulerConfigState,
        leases_guard: &HashMap<String, ActiveLeaseEntry>,
    ) {
        let interval = |id: &str, base: &ModuleSnapshotConfig| {
            leases_guard
                .values()
                .filter(|l| l.module_id == id)
                .map(|l| l.interval_ms.max(base.realtime_interval_ms))
                .fold(base.interval_ms, u32::min)
        };
        let tc_ms = cfg_guard
            .effective_modules
            .get("ebpf_net")
            .filter(|m| m.enabled)
            .map(|m| interval("ebpf_net", m))
            .unwrap_or(u32::MAX);
        for (module_id, meta) in &self.metas {
            let Some(tx) = self.schedule_txs.get(module_id) else {
                continue;
            };
            let Some(base) = cfg_guard.effective_modules.get(module_id) else {
                continue;
            };
            let mut requested = interval(module_id, base);
            let drain_only = base.enabled
                && matches!(module_id.as_str(), "lan_clients" | "domain_attr")
                && requested == base.interval_ms
                && tc_ms < requested;
            if drain_only {
                requested = tc_ms;
            }
            let eff_interval =
                clamp_interval_ms(requested, meta.min_interval_ms, self.limits.min_interval_ms);
            let target = EffectiveModuleConfig {
                enabled: base.enabled,
                interval_ms: eff_interval,
                topology_every_n: base.topology_every_n,
                include_details: false,
                probe_targets: base.probe_targets.clone(),
            };
            tx.send_if_modified(|schedule| {
                let cur = &schedule.config;
                if schedule.regular_ms != base.interval_ms
                    || schedule.drain_only != drain_only
                    || cur.enabled != target.enabled
                    || cur.interval_ms != target.interval_ms
                    || cur.topology_every_n != target.topology_every_n
                    || cur.include_details != target.include_details
                    || cur.probe_targets != target.probe_targets
                {
                    *schedule = Schedule {
                        config: target,
                        regular_ms: base.interval_ms,
                        drain_only,
                    };
                    true
                } else {
                    false
                }
            });
        }

        let conntrack_allowed = self.policy.allow_conntrack_details
            && cfg_guard
                .effective_modules
                .get("conntrack")
                .map(|m| m.enabled && m.details_allowed)
                .unwrap_or(true);
        let flow_target = if conntrack_allowed {
            let min_iv = leases_guard
                .values()
                .filter(|l| l.module_id == "conntrack" && l.include_details)
                .map(|l| l.interval_ms)
                .min();
            min_iv.map(|iv| FlowLeaseTarget {
                interval_ms: clamp_interval_ms(
                    iv.max(
                        cfg_guard
                            .effective_modules
                            .get("conntrack")
                            .map_or(0, |m| m.realtime_interval_ms),
                    ),
                    1_000,
                    self.limits.min_interval_ms,
                ),
                max_entries: self.limits.max_flow_entries,
            })
        } else {
            None
        };
        self.flow_lease_tx.send_if_modified(|cur| {
            if *cur != flow_target {
                *cur = flow_target.clone();
                true
            } else {
                false
            }
        });

        let cpu_target = cfg_guard
            .effective_modules
            .get("sys")
            .filter(|module| module.enabled)
            .and_then(|_| {
                leases_guard
                    .iter()
                    .filter(|(_, lease)| lease.module_id == "sys" && lease.include_details)
                    .min_by_key(|(id, lease)| (lease.interval_ms, *id))
            })
            .map(|(id, lease)| CpuDetailLease {
                id: id.clone(),
                interval_ms: lease
                    .interval_ms
                    .max(cfg_guard.effective_modules["sys"].realtime_interval_ms),
            });
        self.cpu_detail_lease_tx.send_if_modified(|current| {
            if *current == cpu_target {
                return false;
            }
            *current = cpu_target;
            true
        });
    }
}

// A dae collector exists only when the local [dae] section authorizes it.
fn validate_module_policy(
    module: &str,
    enabled: bool,
    details: bool,
    policy: &PolicyConfig,
    has_dae: bool,
) -> Result<(), String> {
    if module != "dae" {
        return validate_base_module_policy(module, enabled, details, policy);
    }
    if enabled && !has_dae {
        return Err("dae monitoring is disabled by local policy".into());
    }
    if details {
        return Err("dae details use a separate local policy".into());
    }
    Ok(())
}

pub struct CollectorScheduler {
    handle: SchedulerHandle,
    workers: Vec<JoinHandle<()>>,
    cancel: CancellationToken,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn regular_interval_ms(module: &str, requested: u32, meta_min: u32, local_min: u64) -> u32 {
    let requested = if module == "dae" {
        requested.min(pilotd_proto::dae_history::MAX_INTERVAL_MS)
    } else {
        requested
    };
    clamp_interval_ms(requested, meta_min, local_min)
}

fn clamp_interval_ms(requested_ms: u32, meta_min_ms: u32, limit_min_ms: u64) -> u32 {
    let floor = (meta_min_ms as u64).max(limit_min_ms).min(u32::MAX as u64) as u32;
    requested_ms.max(floor).max(1)
}

impl CollectorScheduler {
    pub fn start(
        collectors: Vec<Box<dyn Collector>>,
        sources: SystemSources,
        cfg: SchedulerConfig,
        offline_snapshot: Option<&EffectiveConfigSnapshot>,
    ) -> (Self, mpsc::Receiver<CollectedBatch>) {
        let cap_eff_mask = sources.proc_fs.read_cap_eff_mask().unwrap_or(0);
        let init_ctx = InitContext {
            sources,
            cap_eff_mask,
            systemd_units: cfg.systemd_units.clone(),
        };

        let (sample_tx, sample_rx) = mpsc::channel(cfg.sample_channel_capacity.max(1));
        let statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let cancel = CancellationToken::new();
        let observations = Arc::new(Observations::default());

        let mut capabilities = Vec::new();
        let mut schedule_txs = HashMap::new();
        let mut workers = Vec::new();
        let mut metas = HashMap::new();
        let mut effective_map: HashMap<String, ModuleSnapshotConfig> = HashMap::new();
        let mut init_clamped_reasons: Vec<String> = Vec::new();

        for mut collector in collectors {
            let meta = collector.meta();
            let module_id = meta.module_id.to_string();
            metas.insert(module_id.clone(), meta.clone());

            // 1. Check declared required capabilities against actual CapEff before init.
            let missing_caps = meta.required_caps & !cap_eff_mask;
            let capability = if missing_caps != 0 {
                ModuleCapability {
                    module_id: module_id.clone(),
                    state: ModuleState::PermissionDenied as i32,
                    min_interval_ms: meta.min_interval_ms,
                    supports_details: meta.supports_details,
                    reason: format!("missing required capabilities mask {missing_caps:#018x}"),
                }
            } else {
                collector.init(&init_ctx)
            };

            let init_state =
                ModuleState::try_from(capability.state).unwrap_or(ModuleState::Unspecified);

            // 2. Use the saved module settings or local startup defaults, then apply local policy.
            let default_enabled = (cfg.enable_all_by_default
                && (meta.module_id != "probe" || !cfg.policy.probe_targets.is_empty()))
                || matches!(meta.module_id, "sys" | "net_if" | "dae")
                || (meta.module_id == "conntrack" && cfg.policy.allow_conntrack_details);
            let default_details =
                meta.module_id == "conntrack" && cfg.policy.allow_conntrack_details;
            let (mut req_enabled, req_interval, req_topo_n, mut req_details, mut req_probe_targets) =
                offline_snapshot
                    .and_then(|snap| snap.modules.get(&module_id))
                    .map(|m| {
                        (
                            m.enabled,
                            m.interval_ms,
                            if m.topology_every_n == 0 {
                                10
                            } else {
                                m.topology_every_n
                            },
                            m.details_allowed,
                            m.probe_targets.clone(),
                        )
                    })
                    .unwrap_or((
                        default_enabled,
                        cfg.collector
                            .modules
                            .get(&module_id)
                            .and_then(|m| m.interval_ms)
                            .unwrap_or(meta.default_interval_ms.max(cfg.default_interval_ms)),
                        10,
                        default_details,
                        Vec::new(),
                    ));

            if let Err(reason) =
                validate_module_policy(&module_id, req_enabled, req_details, &cfg.policy, true)
            {
                req_enabled = false;
                req_details = false;
                req_probe_targets.clear();
                init_clamped_reasons.push(reason);
            }
            if module_id == "probe" && !req_probe_targets.is_empty() {
                let mut valid = Vec::new();
                for raw in &req_probe_targets {
                    if let Err(reason) = crate::source::probe::validate_target_against_policy(
                        raw,
                        &cfg.policy.probe_targets,
                    ) {
                        init_clamped_reasons.push(reason);
                    } else {
                        valid.push(raw.clone());
                    }
                }
                req_probe_targets = valid;
            }

            let clamped_interval = regular_interval_ms(
                &module_id,
                req_interval,
                meta.min_interval_ms,
                cfg.limits.min_interval_ms,
            );
            if clamped_interval != req_interval {
                init_clamped_reasons.push(format!(
                    "{module_id}.interval_ms clamped from {req_interval} to {clamped_interval}"
                ));
            }
            let effective_cfg = EffectiveModuleConfig {
                enabled: req_enabled,
                interval_ms: clamped_interval,
                topology_every_n: req_topo_n,
                include_details: false,
                probe_targets: req_probe_targets.clone(),
            };
            effective_map.insert(
                module_id.clone(),
                ModuleSnapshotConfig {
                    enabled: effective_cfg.enabled,
                    realtime_interval_ms: clamp_interval_ms(
                        offline_snapshot
                            .and_then(|snap| snap.modules.get(&module_id))
                            .map(|m| m.realtime_interval_ms)
                            .filter(|v| *v != 0)
                            .unwrap_or_else(|| cfg.collector.realtime_interval(&module_id)),
                        if module_id == "conntrack" {
                            1000
                        } else {
                            meta.min_interval_ms
                        },
                        cfg.limits.min_interval_ms,
                    ),
                    interval_ms: effective_cfg.interval_ms,
                    topology_every_n: effective_cfg.topology_every_n,
                    details_allowed: req_details && meta.supports_details,
                    probe_targets: req_probe_targets,
                },
            );

            let runnable = matches!(init_state, ModuleState::Ok | ModuleState::Degraded);
            let initial_status_state = if !runnable {
                init_state
            } else if !effective_cfg.enabled {
                ModuleState::Disabled
            } else {
                init_state
            };

            let status = ModuleStatus {
                module_id: module_id.clone(),
                state: initial_status_state as i32,
                coverage: if initial_status_state == ModuleState::Ok {
                    CoverageState::Full as i32
                } else if initial_status_state == ModuleState::Degraded {
                    CoverageState::Partial as i32
                } else {
                    CoverageState::Unavailable as i32
                },
                active_interval_ms: if runnable && effective_cfg.enabled {
                    effective_cfg.interval_ms
                } else {
                    0
                },
                samples_emitted: 0,
                errors: 0,
                drops: 0,
                kernel_ring_drops: 0,
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                reason: capability.reason.clone(),
            };

            capabilities.push(capability);
            if let Ok(mut guard) = statuses.lock() {
                guard.insert(module_id.clone(), ModuleRuntimeState { status });
            }

            if runnable {
                let (sched_tx, sched_rx) = watch::channel(Schedule {
                    config: effective_cfg.clone(),
                    regular_ms: clamped_interval,
                    drain_only: false,
                });
                schedule_txs.insert(module_id.clone(), sched_tx);

                let handle = spawn_module_worker(
                    collector,
                    module_id,
                    sched_rx,
                    sample_tx.clone(),
                    clamp_interval_ms(0, meta.min_interval_ms, cfg.limits.min_interval_ms),
                    statuses.clone(),
                    observations.clone(),
                    cancel.clone(),
                    Duration::from_millis(cfg.collect_timeout_ms.max(100)),
                    Duration::from_millis(cfg.shutdown_timeout_ms.max(100)),
                );
                workers.push(handle);
            } else {
                warn!(
                    module = %module_id,
                    state = ?init_state,
                    "collector disabled due to capability/probe result"
                );
                collector.shutdown();
            }
        }

        if let Some(snap) = offline_snapshot {
            for (module_id, m) in &snap.modules {
                if effective_map.contains_key(module_id) {
                    continue;
                }
                let mut enabled = m.enabled;
                let mut details_allowed = m.details_allowed;
                if let Err(reason) =
                    validate_module_policy(module_id, enabled, details_allowed, &cfg.policy, false)
                {
                    enabled = false;
                    details_allowed = false;
                    init_clamped_reasons.push(reason);
                }
                let clamped = clamp_interval_ms(m.interval_ms, 1_000, cfg.limits.min_interval_ms);
                effective_map.insert(
                    module_id.clone(),
                    ModuleSnapshotConfig {
                        enabled,
                        realtime_interval_ms: m.realtime_interval_ms,
                        interval_ms: clamped,
                        topology_every_n: if m.topology_every_n == 0 {
                            10
                        } else {
                            m.topology_every_n
                        },
                        details_allowed,
                        probe_targets: m.probe_targets.clone(),
                    },
                );
            }
        }

        let initial_version = offline_snapshot.map(|s| s.version).unwrap_or(0);
        let initial_ack_status = if !init_clamped_reasons.is_empty() {
            ConfigAckStatus::Clamped
        } else if offline_snapshot.is_some() {
            match offline_snapshot
                .map(|s| s.last_ack_status.as_str())
                .unwrap_or("applied")
            {
                "clamped" => ConfigAckStatus::Clamped,
                _ => ConfigAckStatus::Applied,
            }
        } else {
            ConfigAckStatus::Applied
        };
        let initial_ack_reason = if !init_clamped_reasons.is_empty() {
            init_clamped_reasons.join("; ")
        } else {
            offline_snapshot
                .map(|s| s.last_ack_reason.clone())
                .unwrap_or_default()
        };

        let (flow_lease_tx, _) = watch::channel(None);
        let (cpu_detail_lease_tx, _) = watch::channel(None);
        let handle = SchedulerHandle {
            collector: cfg.collector,
            capabilities,
            observations,
            statuses,
            schedule_txs,
            flow_lease_tx,
            cpu_detail_lease_tx,
            limits: cfg.limits,
            policy: cfg.policy,
            state_dir: cfg.state_dir,
            metas,
            config_state: Arc::new(Mutex::new(SchedulerConfigState {
                version: initial_version,
                last_ack_status: initial_ack_status,
                last_ack_reason: initial_ack_reason,
                effective_modules: effective_map,
                realtime_overrides: offline_snapshot
                    .into_iter()
                    .flat_map(|snap| snap.modules.iter())
                    .map(|(id, m)| (id.clone(), m.realtime_interval_ms))
                    .collect(),
            })),
            leases: Arc::new(Mutex::new(HashMap::new())),
        };

        if let Ok(state) = handle.config_state.lock() {
            handle.recompute_schedules_locked(&state, &HashMap::new());
        }
        (
            Self {
                handle,
                workers,
                cancel,
            },
            sample_rx,
        )
    }

    pub fn handle(&self) -> SchedulerHandle {
        self.handle.clone()
    }

    pub fn capabilities(&self) -> Vec<ModuleCapability> {
        self.handle.capabilities()
    }

    pub fn module_statuses(&self) -> Vec<ModuleStatus> {
        self.handle.module_statuses()
    }

    pub fn config_version(&self) -> u64 {
        self.handle.config_version()
    }

    pub fn effective_modules(&self) -> Vec<ModuleConfig> {
        self.handle.effective_modules()
    }

    pub fn apply_config_push(&self, push: &ConfigPush) -> ConfigAck {
        self.handle.apply_config_push(push)
    }

    pub fn status_reader(&self) -> Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync> {
        let statuses = self.handle.statuses.clone();
        Arc::new(move || read_statuses(&statuses))
    }

    pub fn update_schedule(
        &self,
        module_id: &str,
        enabled: bool,
        requested_interval_ms: u32,
        include_details: bool,
    ) -> Option<EffectiveModuleConfig> {
        let meta = self.handle.metas.get(module_id)?;
        let tx = self.handle.schedule_txs.get(module_id)?;
        let eff = EffectiveModuleConfig {
            enabled,
            interval_ms: clamp_interval_ms(
                requested_interval_ms,
                meta.min_interval_ms,
                self.handle.limits.min_interval_ms,
            ),
            topology_every_n: 10,
            include_details: include_details && meta.supports_details && module_id != "sys",
            probe_targets: Vec::new(),
        };
        let _ = tx.send(Schedule {
            config: eff.clone(),
            regular_ms: eff.interval_ms,
            drain_only: false,
        });
        Some(eff)
    }

    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        for worker in self.workers.drain(..) {
            let _ = worker.await;
        }
    }
}

enum TickFailure {
    Failed(String),
    TimedOut(JoinHandle<Result<CollectOutput, String>>),
}

#[allow(clippy::too_many_arguments)]
fn spawn_module_worker(
    collector: Box<dyn Collector>,
    module_id: String,
    mut sched_rx: watch::Receiver<Schedule>,
    sample_tx: mpsc::Sender<CollectedBatch>,
    min_ms: u32,
    statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    observations: Arc<Observations>,
    cancel: CancellationToken,
    collect_timeout: Duration,
    shutdown_timeout: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let collector_cell = Arc::new(Mutex::new(collector));
        let mut schedule = sched_rx.borrow_and_update().clone();
        if let Ok(mut c) = collector_cell.lock() {
            let _ = c.reconfigure(&schedule.config);
        }

        let mut last_regular: Option<Instant> = None;
        let mut window = regular::RegularWindow::default();
        let mut live_in_window = false;
        let mut pending_topologies = Vec::new();
        let mut last_collect_start: Option<Instant> = None;

        'worker: loop {
            if cancel.is_cancelled() {
                break;
            }

            if !schedule.config.enabled {
                last_regular = None;
                window = regular::RegularWindow::default();
                live_in_window = false;
                pending_topologies.clear();
                update_disabled_status(&statuses, &module_id);
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    changed = sched_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        schedule = sched_rx.borrow_and_update().clone();
                        if let Ok(mut c) = collector_cell.lock() {
                            let _ = c.reconfigure(&schedule.config);
                        }
                    }
                }
                continue;
            }

            let interval = Duration::from_millis(schedule.config.interval_ms as u64);
            // A lease changes only the next live deadline. Never move a regular
            // deadline on subscribe, renew or release. Coalesce ticks near the
            // boundary so even non-divisible periods respect the local floor.
            let floor = Duration::from_millis(min_ms.into());
            let regular_at = last_regular.map_or_else(Instant::now, |t| {
                t + Duration::from_millis(schedule.regular_ms.into())
            });
            let boosted = schedule.config.interval_ms < schedule.regular_ms;
            let next_wake = match last_collect_start {
                Some(prev)
                    if boosted
                        && prev + interval + floor <= regular_at + Duration::from_millis(50)
                        && Instant::now() + floor <= regular_at =>
                {
                    prev + interval
                }
                Some(prev) => regular_at.max(prev + floor),
                None => regular_at,
            };
            let sleep_dur = next_wake.saturating_duration_since(Instant::now());
            // Apply pending configuration even when a slow tick overruns the
            // next deadline.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                changed = sched_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    schedule = sched_rx.borrow_and_update().clone();
                    if let Ok(mut c) = collector_cell.lock() {
                        let _ = c.reconfigure(&schedule.config);
                    }
                    continue;
                }
                _ = async {
                    if !sleep_dur.is_zero() {
                        tokio::time::sleep(sleep_dur).await;
                    }
                } => {}
            }

            let tick_start = Instant::now();
            let regular_due = tick_start >= regular_at;
            if regular_due {
                last_regular = Some(tick_start);
            }
            let observed = observations.active();
            let missed_periods = if observed {
                last_collect_start
                    .map(|last| {
                        (tick_start.duration_since(last).as_millis() / interval.as_millis())
                            .saturating_sub(1) as u64
                    })
                    .unwrap_or(0)
            } else {
                0
            };
            last_collect_start = Some(tick_start);
            let collected_at_ms = now_ms();
            let ctx = CollectContext {
                collected_at_ms,
                now: tick_start,
                expected_interval_ms: schedule.config.interval_ms as u64,
                include_details: schedule.config.include_details,
            };

            let async_collection = collector_cell
                .lock()
                .ok()
                .and_then(|mut collector| collector.collect_async(&ctx));
            let result = if let Some(collection) = async_collection {
                let mut updates = sched_rx.clone();
                let targets_changed = updates.wait_for(|current| {
                    !current.config.enabled
                        || current.config.probe_targets != schedule.config.probe_targets
                });
                // Probe attempts have their own deadlines. Keep the cycle
                // running across interval changes and cancel obsolete targets.
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break 'worker,
                    _ = targets_changed => {
                        last_regular = None;
                        continue 'worker;
                    }
                    result = collection => result.map_err(|e| TickFailure::Failed(e.to_string())),
                }
            } else {
                let cell_for_task = collector_cell.clone();
                let collect_cancel = cancel.clone();
                let mut blocking = tokio::task::spawn_blocking(move || {
                    let mut guard = cell_for_task
                        .lock()
                        .map_err(|_| "collector mutex poisoned".to_string())?;
                    if collect_cancel.is_cancelled() {
                        return Err("collection cancelled".into());
                    }
                    guard.collect(&ctx).map_err(|e| e.to_string())
                });
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        blocking.abort();
                        break 'worker;
                    }
                    joined = &mut blocking => match joined {
                        Ok(result) => result.map_err(TickFailure::Failed),
                        Err(err) => Err(TickFailure::Failed(format!("collector panicked: {err}"))),
                    },
                    _ = tokio::time::sleep(collect_timeout) => Err(TickFailure::TimedOut(blocking)),
                }
            };
            if observed {
                let completed = Instant::now();
                let output = match &result {
                    Ok(output) => Some(CollectionOutputSize {
                        samples: output.samples.len(),
                        encoded_bytes: output
                            .peer_windows
                            .iter()
                            .map(Message::encoded_len)
                            .sum::<usize>()
                            + output
                                .samples
                                .iter()
                                .map(Message::encoded_len)
                                .sum::<usize>()
                            + output
                                .topologies
                                .iter()
                                .map(Message::encoded_len)
                                .sum::<usize>(),
                    }),
                    _ => None,
                };
                observations.record(
                    &module_id,
                    CollectionTick {
                        started: tick_start,
                        completed,
                        timeout: matches!(result, Err(TickFailure::TimedOut(_))),
                        missed_periods,
                        output,
                    },
                );
            }
            match result {
                Ok(output) => {
                    let sample_count = (output.samples.len() + output.peer_windows.len()) as u64;
                    let mut dropped = 0u64;
                    let mut batch = CollectedBatch {
                        delivery: Delivery::Regular,
                        peer_windows: output.peer_windows,
                        module_id: module_id.clone(),
                        collected_at_ms,
                        samples: output.samples,
                        topologies: output.topologies,
                    };
                    // Track the entire window across subscription and TC drain changes.
                    live_in_window |= boosted && !schedule.drain_only;
                    let split = live_in_window || boosted || !window.is_empty();
                    let live = (live_in_window
                        && !schedule.drain_only
                        && (!batch.samples.is_empty() || !batch.peer_windows.is_empty()))
                    .then(|| CollectedBatch {
                        delivery: Delivery::RealtimeOnly,
                        module_id: module_id.clone(),
                        collected_at_ms,
                        samples: batch.samples.clone(),
                        topologies: vec![],
                        peer_windows: batch.peer_windows.clone(),
                    });
                    if !batch.topologies.is_empty() {
                        pending_topologies = std::mem::take(&mut batch.topologies);
                    }
                    if split {
                        if live_in_window {
                            batch.delivery = Delivery::HistoryOnly;
                        }
                        dropped += window.add(&mut batch, regular_due, schedule.regular_ms);
                    }
                    if regular_due {
                        live_in_window = false;
                        batch.topologies = std::mem::take(&mut pending_topologies);
                        if (!batch.samples.is_empty()
                            || !batch.topologies.is_empty()
                            || !batch.peer_windows.is_empty())
                            && sample_tx.try_send(batch).is_err()
                        {
                            dropped += sample_count;
                        }
                    }
                    if let Some(live) = live {
                        if sample_tx.try_send(live).is_err() {
                            dropped += sample_count;
                        }
                    }
                    if let Ok(mut guard) = statuses.lock() {
                        if let Some(entry) = guard.get_mut(&module_id) {
                            entry.status.state = output.state as i32;
                            entry.status.coverage = output.coverage as i32;
                            entry.status.active_interval_ms = schedule.config.interval_ms;
                            entry.status.samples_emitted = entry
                                .status
                                .samples_emitted
                                .saturating_add(sample_count.saturating_sub(dropped));
                            entry.status.drops = entry.status.drops.saturating_add(dropped);
                            entry.status.map_entries_used = output.map_entries_used;
                            entry.status.map_entries_max = output.map_entries_max;
                            entry.status.map_evictions = output.map_evictions;
                            entry.status.kernel_ring_drops = output.kernel_ring_drops;
                            entry.status.reason = output.reason;
                        }
                    }
                }
                Err(TickFailure::Failed(err_msg)) => {
                    warn!(module = %module_id, error = %err_msg, "collector tick failed");
                    record_module_error(
                        &statuses,
                        &module_id,
                        schedule.config.interval_ms,
                        err_msg,
                    );
                }
                Err(TickFailure::TimedOut(blocking)) => {
                    warn!(module = %module_id, "collector tick timed out");
                    record_module_error(
                        &statuses,
                        &module_id,
                        schedule.config.interval_ms,
                        "collection timed out".into(),
                    );
                    // A running blocking task cannot be aborted. Discard its
                    // result and wait without holding the runtime thread or
                    // queuing another tick against the same collector.
                    blocking.abort();
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = blocking => {}
                    }
                }
            }
        }

        let cell_for_shutdown = collector_cell.clone();
        let _ = tokio::time::timeout(
            shutdown_timeout,
            tokio::task::spawn_blocking(move || {
                if let Ok(mut guard) = cell_for_shutdown.lock() {
                    guard.shutdown();
                }
            }),
        )
        .await;
        info!(module = %module_id, "collector worker stopped");
    })
}

fn read_statuses(statuses: &Arc<Mutex<HashMap<String, ModuleRuntimeState>>>) -> Vec<ModuleStatus> {
    let mut out = Vec::new();
    if let Ok(guard) = statuses.lock() {
        for state in guard.values() {
            out.push(state.status.clone());
        }
    }
    out.sort_by(|a, b| a.module_id.cmp(&b.module_id));
    out
}

fn update_disabled_status(statuses: &Arc<Mutex<HashMap<String, ModuleRuntimeState>>>, id: &str) {
    if let Ok(mut guard) = statuses.lock() {
        if let Some(entry) = guard.get_mut(id) {
            entry.status.state = ModuleState::Disabled as i32;
            entry.status.coverage = CoverageState::Unavailable as i32;
            entry.status.active_interval_ms = 0;
        }
    }
}

fn record_module_error(
    statuses: &Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    id: &str,
    interval_ms: u32,
    reason: String,
) {
    if let Ok(mut guard) = statuses.lock() {
        if let Some(entry) = guard.get_mut(id) {
            entry.status.state = ModuleState::Error as i32;
            entry.status.coverage = CoverageState::Unavailable as i32;
            entry.status.active_interval_ms = interval_ms;
            entry.status.errors = entry.status.errors.saturating_add(1);
            entry.status.reason = reason;
        }
    }
}
