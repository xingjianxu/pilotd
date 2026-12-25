use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{
    CoverageState, MetricSample, ModuleCapability, ModuleState, ModuleStatus, TopologySnapshot,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::collector::{
    CollectContext, Collector, CollectorMeta, EffectiveModuleConfig, InitContext,
};
use crate::config::{EffectiveConfigSnapshot, LimitsConfig};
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

pub struct CollectorScheduler {
    capabilities: Vec<ModuleCapability>,
    statuses: Arc<Mutex<HashMap<String, ModuleRuntimeState>>>,
    schedule_txs: HashMap<String, watch::Sender<EffectiveModuleConfig>>,
    workers: Vec<JoinHandle<()>>,
    cancel: CancellationToken,
    limits: LimitsConfig,
    metas: HashMap<String, CollectorMeta>,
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

            // 2. Determine initial schedule from offline snapshot or safe low-freq defaults.
            // Without a valid offline snapshot, ONLY low-frequency `sys` and `net_if` are enabled.
            let default_enabled = matches!(meta.module_id, "sys" | "net_if");
            let requested_cfg = offline_snapshot
                .and_then(|snap| snap.modules.get(&module_id))
                .map(|m| EffectiveModuleConfig {
                    enabled: m.enabled,
                    interval_ms: m.interval_ms,
                    include_details: false,
                })
                .unwrap_or(EffectiveModuleConfig {
                    enabled: default_enabled,
                    interval_ms: meta.default_interval_ms.max(cfg.default_interval_ms),
                    include_details: false,
                });

            let clamped_interval = clamp_interval_ms(
                requested_cfg.interval_ms,
                meta.min_interval_ms,
                cfg.limits.min_interval_ms,
            );
            let effective_cfg = EffectiveModuleConfig {
                enabled: requested_cfg.enabled,
                interval_ms: clamped_interval,
                include_details: requested_cfg.include_details && meta.supports_details,
            };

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

        (
            Self {
                capabilities,
                statuses,
                schedule_txs,
                workers,
                cancel,
                limits: cfg.limits,
                metas,
            },
            sample_rx,
        )
    }

    pub fn capabilities(&self) -> Vec<ModuleCapability> {
        self.capabilities.clone()
    }

    pub fn module_statuses(&self) -> Vec<ModuleStatus> {
        read_statuses(&self.statuses)
    }

    pub fn status_reader(&self) -> Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync> {
        let statuses = self.statuses.clone();
        Arc::new(move || read_statuses(&statuses))
    }

    pub fn update_schedule(
        &self,
        module_id: &str,
        enabled: bool,
        requested_interval_ms: u32,
        include_details: bool,
    ) -> Option<EffectiveModuleConfig> {
        let meta = self.metas.get(module_id)?;
        let tx = self.schedule_txs.get(module_id)?;
        let eff = EffectiveModuleConfig {
            enabled,
            interval_ms: clamp_interval_ms(
                requested_interval_ms,
                meta.min_interval_ms,
                self.limits.min_interval_ms,
            ),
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
