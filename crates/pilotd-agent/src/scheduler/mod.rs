use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{
    ConfigAck, ConfigAckStatus, ConfigPush, CoverageState, MetricSample, ModuleCapability,
    ModuleConfig, ModuleState, ModuleStatus, TopologySnapshot,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::collector::{
    CollectContext, Collector, CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::config::{
    validate_module_policy, EffectiveConfigSnapshot, LimitsConfig, ModuleSnapshotConfig,
    PolicyConfig,
};
use crate::source::SystemSources;

#[derive(Debug, Clone)]
pub struct CollectedBatch {
    pub module_id: String,
    pub collected_at_ms: i64,
    pub samples: Vec<MetricSample>,
    pub topologies: Vec<TopologySnapshot>,
}

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub limits: LimitsConfig,
    pub policy: PolicyConfig,
    pub state_dir: PathBuf,
    pub default_interval_ms: u32,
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
            default_interval_ms: 15_000,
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

struct SchedulerConfigState {
    version: u64,
    last_ack_status: ConfigAckStatus,
    last_ack_reason: String,
    effective_modules: HashMap<String, ModuleSnapshotConfig>,
}

#[derive(Clone)]
pub struct SchedulerHandle {
    capabilities: Vec<ModuleCapability>,
    statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    schedule_txs: HashMap<String, watch::Sender<EffectiveModuleConfig>>,
    limits: LimitsConfig,
    policy: PolicyConfig,
    state_dir: PathBuf,
    metas: HashMap<String, CollectorMeta>,
    config_state: Arc<Mutex<SchedulerConfigState>>,
}

impl SchedulerHandle {
    pub fn capabilities(&self) -> Vec<ModuleCapability> {
        self.capabilities.clone()
    }

    pub fn module_statuses(&self) -> Vec<ModuleStatus> {
        read_statuses(&self.statuses)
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
                interval_ms: m.interval_ms,
                topology_every_n: m.topology_every_n,
                details_allowed: m.details_allowed,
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
                    interval_ms: m.interval_ms,
                    topology_every_n: m.topology_every_n,
                    details_allowed: m.details_allowed,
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
            if let Err(reason) =
                validate_module_policy(mid, m.enabled, m.details_allowed, &self.policy)
            {
                return ConfigAck {
                    version: push.version,
                    status: ConfigAckStatus::RejectedPolicy as i32,
                    effective_modules: current_snapshot(&guard),
                    reason,
                };
            }
            let meta_min = self
                .metas
                .get(mid)
                .map(|meta| meta.min_interval_ms)
                .unwrap_or(1_000);
            let clamped = clamp_interval_ms(m.interval_ms, meta_min, self.limits.min_interval_ms);
            if clamped != m.interval_ms {
                clamped_reasons.push(format!(
                    "{mid}.interval_ms clamped from {} to {clamped} (local floor)",
                    m.interval_ms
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
                    interval_ms: clamped,
                    topology_every_n,
                    details_allowed: m.details_allowed,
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
                modules: next_modules.clone(),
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

        for (module_id, cfg) in &guard.effective_modules {
            if self.metas.contains_key(module_id) {
                if let Some(tx) = self.schedule_txs.get(module_id) {
                    let _ = tx.send(EffectiveModuleConfig {
                        enabled: cfg.enabled,
                        interval_ms: cfg.interval_ms,
                        topology_every_n: cfg.topology_every_n,
                        include_details: false,
                    });
                }
            }
        }

        ConfigAck {
            version: guard.version,
            status: ack_status as i32,
            effective_modules: current_snapshot(&guard),
            reason: ack_reason,
        }
    }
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

            // 2. Determine initial schedule from offline snapshot (re-validated against local policy/limits!)
            //    or safe low-freq defaults (ONLY `sys` and basic `net_if` enabled).
            let default_enabled = matches!(meta.module_id, "sys" | "net_if");
            let (mut req_enabled, req_interval, req_topo_n, mut req_details) = offline_snapshot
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
                    )
                })
                .unwrap_or((
                    default_enabled,
                    meta.default_interval_ms.max(cfg.default_interval_ms),
                    10,
                    false,
                ));

            if let Err(reason) =
                validate_module_policy(&module_id, req_enabled, req_details, &cfg.policy)
            {
                req_enabled = false;
                req_details = false;
                init_clamped_reasons.push(reason);
            }

            let clamped_interval = clamp_interval_ms(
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
            };
            effective_map.insert(
                module_id.clone(),
                ModuleSnapshotConfig {
                    enabled: effective_cfg.enabled,
                    interval_ms: effective_cfg.interval_ms,
                    topology_every_n: effective_cfg.topology_every_n,
                    details_allowed: req_details && meta.supports_details,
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
                let (sched_tx, sched_rx) = watch::channel(effective_cfg.clone());
                schedule_txs.insert(module_id.clone(), sched_tx);

                let handle = spawn_module_worker(
                    collector,
                    module_id,
                    sched_rx,
                    sample_tx.clone(),
                    statuses.clone(),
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
                    validate_module_policy(module_id, enabled, details_allowed, &cfg.policy)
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
                        interval_ms: clamped,
                        topology_every_n: if m.topology_every_n == 0 {
                            10
                        } else {
                            m.topology_every_n
                        },
                        details_allowed,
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

        let handle = SchedulerHandle {
            capabilities,
            statuses,
            schedule_txs,
            limits: cfg.limits,
            policy: cfg.policy,
            state_dir: cfg.state_dir,
            metas,
            config_state: Arc::new(Mutex::new(SchedulerConfigState {
                version: initial_version,
                last_ack_status: initial_ack_status,
                last_ack_reason: initial_ack_reason,
                effective_modules: effective_map,
            })),
        };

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
            include_details: include_details && meta.supports_details,
        };
        let _ = tx.send(eff.clone());
        Some(eff)
    }

    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        for worker in self.workers.drain(..) {
            let _ = worker.await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_module_worker(
    collector: Box<dyn Collector>,
    module_id: String,
    mut sched_rx: watch::Receiver<EffectiveModuleConfig>,
    sample_tx: mpsc::Sender<CollectedBatch>,
    statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    cancel: CancellationToken,
    collect_timeout: Duration,
    shutdown_timeout: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let collector_cell = Arc::new(Mutex::new(collector));
        let mut current_cfg = sched_rx.borrow().clone();
        if let Ok(mut c) = collector_cell.lock() {
            let _ = c.reconfigure(&current_cfg);
        }

        let mut last_collect_start: Option<Instant> = None;

        loop {
            if cancel.is_cancelled() {
                break;
            }

            if !current_cfg.enabled {
                update_disabled_status(&statuses, &module_id);
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    changed = sched_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        current_cfg = sched_rx.borrow().clone();
                        if let Ok(mut c) = collector_cell.lock() {
                            let _ = c.reconfigure(&current_cfg);
                        }
                    }
                }
                continue;
            }

            let interval = Duration::from_millis(current_cfg.interval_ms as u64);
            let next_wake = match last_collect_start {
                None => Instant::now(),
                Some(prev) => {
                    let target = prev + interval;
                    let now = Instant::now();
                    if target <= now {
                        // Skip missed ticks; avoid burst catch-up.
                        now
                    } else {
                        target
                    }
                }
            };

            let sleep_dur = next_wake.saturating_duration_since(Instant::now());
            if !sleep_dur.is_zero() {
                let mut awakened_by_cfg = false;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(sleep_dur) => {}
                    changed = sched_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        current_cfg = sched_rx.borrow().clone();
                        if let Ok(mut c) = collector_cell.lock() {
                            let _ = c.reconfigure(&current_cfg);
                        }
                        awakened_by_cfg = true;
                    }
                }
                if awakened_by_cfg {
                    continue;
                }
            }

            if cancel.is_cancelled() {
                break;
            }

            let tick_start = Instant::now();
            last_collect_start = Some(tick_start);
            let collected_at_ms = now_ms();
            let ctx = CollectContext {
                collected_at_ms,
                now: tick_start,
                expected_interval_ms: current_cfg.interval_ms as u64,
                include_details: current_cfg.include_details,
            };

            let cell_for_task = collector_cell.clone();
            let blocking = tokio::task::spawn_blocking(move || {
                let mut guard = cell_for_task
                    .lock()
                    .map_err(|_| "collector mutex poisoned".to_string())?;
                guard.collect(&ctx).map_err(|e| e.to_string())
            });

            match tokio::time::timeout(collect_timeout, blocking).await {
                Ok(Ok(Ok(output))) => {
                    let sample_count = output.samples.len() as u64;
                    let mut dropped = 0u64;
                    if !output.samples.is_empty() || !output.topologies.is_empty() {
                        let batch = CollectedBatch {
                            module_id: module_id.clone(),
                            collected_at_ms,
                            samples: output.samples,
                            topologies: output.topologies,
                        };
                        if sample_tx.try_send(batch).is_err() {
                            dropped = sample_count;
                        }
                    }
                    if let Ok(mut guard) = statuses.lock() {
                        if let Some(entry) = guard.get_mut(&module_id) {
                            entry.status.state = output.state as i32;
                            entry.status.coverage = output.coverage as i32;
                            entry.status.active_interval_ms = current_cfg.interval_ms;
                            entry.status.samples_emitted = entry
                                .status
                                .samples_emitted
                                .saturating_add(sample_count.saturating_sub(dropped));
                            entry.status.drops = entry.status.drops.saturating_add(dropped);
                            entry.status.reason = output.reason;
                        }
                    }
                }
                Ok(Ok(Err(err_msg))) => {
                    warn!(module = %module_id, error = %err_msg, "collector tick failed");
                    record_module_error(&statuses, &module_id, current_cfg.interval_ms, err_msg);
                }
                Ok(Err(join_err)) => {
                    warn!(module = %module_id, error = %join_err, "collector worker panicked");
                    record_module_error(
                        &statuses,
                        &module_id,
                        current_cfg.interval_ms,
                        format!("collector panicked: {join_err}"),
                    );
                }
                Err(_) => {
                    warn!(module = %module_id, "collector tick timed out");
                    record_module_error(
                        &statuses,
                        &module_id,
                        current_cfg.interval_ms,
                        "collection timed out".into(),
                    );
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
