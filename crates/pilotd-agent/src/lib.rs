pub mod collector;
pub mod config;
pub mod firewall;
pub mod scheduler;
pub mod source;
pub mod systemd;
pub mod transport;
pub mod version;

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use pilotd_proto::v1::{ModuleState, ModuleStatus};
use serde::Serialize;
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::collector::{
    Collector, ConntrackCollector, DaeCollector, DomainAttrCollector, EbpfNetCollector,
    LanClientsCollector, NetIfCollector, ProbeCollector, SysCollector,
};
use crate::config::{AgentConfig, EffectiveConfigSnapshot};
use crate::scheduler::{CollectorScheduler, SchedulerConfig};
use crate::source::conntrack::SysfsCtnetlinkStatsSource;
use crate::source::domain_attr::new_shared_domain_obs_queue;
use crate::source::ebpf::{default_tc_backend, TcAttachPlan};
use crate::source::ebpf_cgroup::{default_cgroup_backend, CgroupAttachPlan};
use crate::source::lan_clients::new_shared_lan_obs_queue;
use crate::source::probe::ProbeBudget;
use crate::source::SystemSources;
use crate::transport::{TransportRunner, TransportStatus};
use crate::version::BuildInfo;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Serialize)]
struct ModuleStatusSummary {
    module_id: String,
    state: &'static str,
    active_interval_ms: u32,
    samples_emitted: u64,
    errors: u64,
    drops: u64,
    reason: String,
}

impl From<&ModuleStatus> for ModuleStatusSummary {
    fn from(s: &ModuleStatus) -> Self {
        let state = match ModuleState::try_from(s.state).unwrap_or(ModuleState::Unspecified) {
            ModuleState::Ok => "ok",
            ModuleState::Disabled => "disabled",
            ModuleState::Unauthorized => "unauthorized",
            ModuleState::Unsupported => "unsupported",
            ModuleState::PermissionDenied => "permission_denied",
            ModuleState::Degraded => "degraded",
            ModuleState::Error => "error",
            ModuleState::Unspecified => "unspecified",
        };
        Self {
            module_id: s.module_id.clone(),
            state,
            active_interval_ms: s.active_interval_ms,
            samples_emitted: s.samples_emitted,
            errors: s.errors,
            drops: s.drops,
            reason: s.reason.clone(),
        }
    }
}

#[derive(Serialize)]
struct StatusSnapshot<'a> {
    pid: u32,
    service: &'static str,
    version: &'static str,
    git_sha: &'static str,
    dirty: bool,
    build_time: &'static str,
    protocol_version: u32,
    state: &'static str,
    node_id: &'a str,
    state_dir: &'a Path,
    profile: &'static str,
    cap_eff: String,
    listening_sockets: usize,
    connected: bool,
    acked_seq: u64,
    config_version: u64,
    buffered_batches: usize,
    buffered_bytes: u64,
    in_flight_batches: u32,
    oldest_batch_age_ms: u64,
    evicted_batches: u64,
    dropped_oversize_samples: u64,
    hub_regression_events: u64,
    session_id_prefix: String,
    last_error: Option<String>,
    modules: Vec<ModuleStatusSummary>,
}

fn ensure_dir_0750(dir: &Path) -> Result<(), AgentError> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750))?;
    Ok(())
}

fn write_atomic(path: &Path, content: &[u8], mode: u32, sync: bool) -> Result<(), AgentError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content)?;
        if sync {
            f.sync_all()?;
        }
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

pub fn read_cap_eff() -> String {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|line| line.strip_prefix("CapEff:").map(|v| v.trim().to_string()))
        })
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn count_listening_sockets() -> usize {
    let mut my_inodes: HashSet<String> = HashSet::new();
    if let Ok(entries) = fs::read_dir("/proc/self/fd") {
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path()) {
                let s = target.to_string_lossy();
                if let Some(inode) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    my_inodes.insert(inode.to_string());
                }
            }
        }
    }
    let mut listening = 0usize;
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() > 9 && cols[3] == "0A" && my_inodes.contains(cols[9]) {
                    listening += 1;
                }
            }
        }
    }
    if let Ok(content) = fs::read_to_string("/proc/net/unix") {
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() > 6
                && cols[5] == "01"
                && cols[3] == "00010000"
                && my_inodes.contains(cols[6])
            {
                listening += 1;
            }
        }
    }
    listening
}

pub fn build_default_collectors(cfg: &AgentConfig) -> Vec<Box<dyn Collector>> {
    let interval = cfg.effective_default_interval_ms();
    let probe_budget = ProbeBudget {
        max_concurrency: cfg.probe.max_concurrency,
        timeout_ms: cfg.probe.timeout_ms,
        count_per_cycle: cfg.probe.count_per_cycle,
        max_targets: cfg.probe.max_targets,
    };
    let ct_source =
        std::sync::Arc::new(SysfsCtnetlinkStatsSource::from_proc_root(&cfg.proc_root()));
    let mut ebpf = cfg.ebpf.clone();
    let host = ebpf.resolve_sources();
    let feed = source::domain_live::SharedFeed::default();
    let tc_plan = TcAttachPlan {
        obj_path: ebpf.obj_path.clone(),
        lan_ifaces: ebpf.tc_lan_ifaces.clone(),
        wan_ifaces: ebpf.tc_wan_ifaces.clone(),
        max_map_entries: ebpf.max_map_entries,
        max_map_bytes: ebpf.max_map_bytes,
    };
    let cgroup_plan = CgroupAttachPlan {
        obj_path: ebpf.obj_path.clone(),
        cgroup_paths: ebpf.cgroup_paths.clone(),
        max_entries_per_cgroup: pilotd_ebpf_common::MAX_CGROUP_KEYS,
    };
    let lan_obs_queue = new_shared_lan_obs_queue();
    let lan_scope = ebpf
        .tc_lan_ifaces
        .first()
        .cloned()
        .unwrap_or_else(|| "lan".to_string());
    let ebpf_collector = EbpfNetCollector::new(
        interval,
        cfg.policy.allow_ebpf_tc,
        tc_plan,
        ebpf.software_offload_active,
        default_tc_backend(host, cfg.policy.allow_lan_peers, feed.clone()),
    )
    .with_cgroup(
        cfg.policy.allow_ebpf_cgroup,
        cgroup_plan,
        default_cgroup_backend(),
    )
    .with_domains(cfg.node.node_id.clone(), feed.clone())
    .with_lan_obs_queue(lan_obs_queue.clone());
    let lan_clients_collector = LanClientsCollector::new(
        interval,
        cfg.policy.allow_ebpf_tc,
        cfg.policy.allow_dhcp_leases,
        cfg.policy.dhcp_lease_file.clone(),
        lan_scope,
        lan_obs_queue,
    )
    .with_peers(cfg.policy.allow_lan_peers);
    let domain_obs_available = cfg.policy.allow_ebpf_tc && !ebpf.tc_lan_ifaces.is_empty();
    let domain_attr_collector = DomainAttrCollector::new(
        cfg.node.node_id.clone(),
        interval,
        cfg.policy.allow_domain_tracking,
        domain_obs_available,
        new_shared_domain_obs_queue(),
    )
    .with_feed(feed);
    let mut collectors: Vec<Box<dyn Collector>> = vec![
        Box::new(SysCollector::new(interval).with_systemd_exclusions(cfg.systemd.exclude.clone())),
        Box::new(NetIfCollector::new(interval)),
        Box::new(ConntrackCollector::new(interval, ct_source)),
        Box::new(ProbeCollector::new(
            interval,
            cfg.policy.probe_targets.clone(),
            probe_budget,
        )),
        Box::new(ebpf_collector),
        Box::new(lan_clients_collector),
        Box::new(domain_attr_collector),
    ];
    // Keep automatic discovery scheduled even if dae starts later. A local
    // interval floor above the history limit must not prevent Agent startup.
    if cfg.dae.enabled != Some(false)
        && cfg.limits.min_interval_ms <= u64::from(pilotd_proto::dae_history::MAX_INTERVAL_MS)
    {
        collectors.push(Box::new(DaeCollector::new(cfg.dae_monitor())));
    }
    collectors
}

fn write_status(
    cfg: &AgentConfig,
    build: &BuildInfo,
    cap_eff: &str,
    listening_sockets: usize,
    config_version: u64,
    transport: &TransportStatus,
    statuses: &[ModuleStatus],
) -> Result<(), AgentError> {
    if let Some(status_file) = cfg.runtime.status_file.as_deref() {
        let snap = StatusSnapshot {
            pid: std::process::id(),
            service: build.service,
            version: build.version,
            git_sha: build.git_sha,
            dirty: build.dirty,
            build_time: build.build_time,
            protocol_version: build.protocol_version,
            state: "ready",
            node_id: &cfg.node.node_id,
            state_dir: &cfg.node.state_dir,
            profile: cfg.profile_name(),
            cap_eff: cap_eff.to_string(),
            listening_sockets,
            connected: transport.connected,
            acked_seq: transport.acked_seq,
            config_version,
            buffered_batches: transport.buffered_batches,
            buffered_bytes: transport.buffered_bytes,
            in_flight_batches: transport.in_flight_batches,
            oldest_batch_age_ms: transport.oldest_batch_age_ms,
            evicted_batches: transport.evicted_batches,
            dropped_oversize_samples: transport.dropped_oversize_samples,
            hub_regression_events: transport.hub_regression_events,
            session_id_prefix: transport.session_id_prefix.clone(),
            last_error: transport.last_error.clone(),
            modules: statuses.iter().map(ModuleStatusSummary::from).collect(),
        };
        write_atomic(
            status_file,
            serde_json::to_string(&snap)?.as_bytes(),
            0o640,
            false,
        )?;
    }
    Ok(())
}

pub async fn run_with_shutdown(
    cfg: AgentConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), AgentError> {
    let build = BuildInfo::current();
    ensure_dir_0750(&cfg.node.state_dir)?;

    let cap_eff = read_cap_eff();
    let listening_sockets = count_listening_sockets();

    let sources = SystemSources::from_paths(
        cfg.proc_root(),
        cfg.sys_root(),
        cfg.dbus_socket(),
        cfg.use_netlink(),
    );
    let offline_snapshot = EffectiveConfigSnapshot::load_from_state_dir(&cfg.node.state_dir);
    let default_interval_ms = cfg.effective_default_interval_ms();
    let sched_cfg = SchedulerConfig {
        collector: cfg.collector.clone(),
        limits: cfg.limits.clone(),
        policy: cfg.policy.clone(),
        state_dir: cfg.node.state_dir.clone(),
        default_interval_ms,
        enable_all_by_default: cfg.collector.enable_all_by_default,
        systemd_units: cfg.collector.systemd_units.clone(),
        ..SchedulerConfig::default()
    };

    let (scheduler, sample_rx) = CollectorScheduler::start(
        build_default_collectors(&cfg),
        sources,
        sched_cfg,
        offline_snapshot.as_ref(),
    );

    let cancel = CancellationToken::new();
    let sched_handle = scheduler.handle();
    let capabilities = sched_handle.capabilities();
    let status_reader = scheduler.status_reader();
    let transport = TransportRunner::start_with_scheduler(
        cfg.clone(),
        capabilities,
        status_reader,
        Some(sched_handle),
        sample_rx,
        cancel.clone(),
    );

    if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
        write_atomic(
            pid_file,
            format!("{}\n", std::process::id()).as_bytes(),
            0o640,
            false,
        )?;
    }
    write_status(
        &cfg,
        &build,
        &cap_eff,
        listening_sockets,
        scheduler.config_version(),
        &transport.status(),
        &scheduler.module_statuses(),
    )?;

    info!(
        version = build.version,
        git_sha = build.git_sha,
        node_id = %cfg.node.node_id,
        profile = cfg.profile_name(),
        default_interval_ms,
        listening_sockets,
        state_dir = %cfg.node.state_dir.display(),
        "pilotd-agent ready"
    );

    let status_interval_ms = (default_interval_ms as u64).clamp(1_000, 15_000);
    let mut status_tick = tokio::time::interval(Duration::from_millis(status_interval_ms));
    status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_listening_sockets = listening_sockets;
    let mut last_socket_scan = tokio::time::Instant::now();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = status_tick.tick() => {
                if last_socket_scan.elapsed() >= Duration::from_secs(30) {
                    last_listening_sockets = count_listening_sockets();
                    last_socket_scan = tokio::time::Instant::now();
                }
                let _ = write_status(
                    &cfg,
                    &build,
                    &cap_eff,
                    last_listening_sockets,
                    scheduler.config_version(),
                    &transport.status(),
                    &scheduler.module_statuses(),
                );
            }
        }
    }

    cancel.cancel();
    transport.join().await;
    scheduler.shutdown().await;

    if let Some(status_file) = cfg.runtime.status_file.as_deref() {
        remove_if_exists(status_file);
    }
    if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
        remove_if_exists(pid_file);
    }
    info!("pilotd-agent stopped cleanly");
    Ok(())
}

pub async fn run(cfg: AgentConfig) -> Result<(), AgentError> {
    let (tx, rx) = watch::channel(false);
    let sig_tx = tx.clone();
    tokio::spawn(async move {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
        let _ = sig_tx.send(true);
    });
    run_with_shutdown(cfg, rx).await
}
