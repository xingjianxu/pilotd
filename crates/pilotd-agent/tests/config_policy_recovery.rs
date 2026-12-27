use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use pilotd_agent::collector::{
    CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta, EffectiveModuleConfig,
    InitContext,
};
use pilotd_agent::config::{
    EffectiveConfigSnapshot, LimitsConfig, ModuleSnapshotConfig, PolicyConfig,
};
use pilotd_agent::scheduler::{CollectorScheduler, SchedulerConfig};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::{ConfigAckStatus, ConfigPush, ModuleCapability, ModuleConfig, ModuleState};

struct DummyCollector {
    module_id: &'static str,
    min_interval_ms: u32,
    supports_details: bool,
}

impl Collector for DummyCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: self.module_id,
            min_interval_ms: self.min_interval_ms,
            default_interval_ms: 15_000,
            supports_details: self.supports_details,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: self.module_id.into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: self.min_interval_ms,
            supports_details: self.supports_details,
            reason: String::new(),
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }

    fn collect(&mut self, _ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        Ok(CollectOutput::ok(vec![]))
    }

    fn shutdown(&mut self) {}
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pilotd-i16-agent-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn dummy_sources() -> SystemSources {
    SystemSources::from_paths(
        PathBuf::from("/proc"),
        PathBuf::from("/sys"),
        PathBuf::from("/nonexistent-dbus"),
        false,
    )
}

#[tokio::test]
async fn config_push_atomic_save_clamping_idempotency_stale_and_policy_rejection() {
    let dir = temp_dir("push");
    let cfg = SchedulerConfig {
        limits: LimitsConfig {
            min_interval_ms: 3_000,
            max_boost_ttl_secs: 60,
            max_flow_entries: 2000,
        },
        policy: PolicyConfig {
            allow_ebpf_tc: false,
            allow_ebpf_cgroup: false,
            allow_conntrack_details: false,
            ..Default::default()
        },
        state_dir: dir.clone(),
        default_interval_ms: 15_000,
        ..SchedulerConfig::default()
    };
    let collectors: Vec<Box<dyn Collector>> = vec![
        Box::new(DummyCollector {
            module_id: "sys",
            min_interval_ms: 1_000,
            supports_details: false,
        }),
        Box::new(DummyCollector {
            module_id: "net_if",
            min_interval_ms: 1_000,
            supports_details: false,
        }),
        Box::new(DummyCollector {
            module_id: "conntrack",
            min_interval_ms: 2_000,
            supports_details: true,
        }),
    ];

    let (sched, _rx) = CollectorScheduler::start(collectors, dummy_sources(), cfg, None);
    assert_eq!(sched.config_version(), 0);

    // 1. Version 0 rejected.
    let ack0 = sched.apply_config_push(&ConfigPush {
        version: 0,
        modules: vec![],
    });
    assert_eq!(ack0.status, ConfigAckStatus::RejectedInvalid as i32);

    // 2. Version 1 with interval below local floor 3000ms -> CLAMPED and atomically persisted.
    let ack1 = sched.apply_config_push(&ConfigPush {
        version: 1,
        modules: vec![ModuleConfig {
            module_id: "sys".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 1_000,
            topology_every_n: 5,
            details_allowed: false,
            probe_targets: vec![],
        }],
    });
    assert_eq!(ack1.status, ConfigAckStatus::Clamped as i32);
    assert_eq!(ack1.version, 1);
    assert!(ack1.reason.contains("3000"));
    let sys_eff = ack1
        .effective_modules
        .iter()
        .find(|m| m.module_id == "sys")
        .unwrap();
    assert_eq!(sys_eff.interval_ms, 3_000);
    assert_eq!(sys_eff.topology_every_n, 5);
    assert_eq!(sched.config_version(), 1);
    let saved = EffectiveConfigSnapshot::load_from_state_dir(&dir).unwrap();
    assert_eq!(saved.version, 1);
    assert_eq!(saved.modules["sys"].interval_ms, 3_000);
    assert_eq!(saved.modules["sys"].realtime_interval_ms, 0);
    assert_eq!(sys_eff.realtime_interval_ms, 3000);

    // 3. Duplicate version 1 -> idempotent response (no bump).
    let ack1_dup = sched.apply_config_push(&ConfigPush {
        version: 1,
        modules: vec![ModuleConfig {
            module_id: "sys".into(),
            enabled: false,
            realtime_interval_ms: 0,
            interval_ms: 60_000,
            topology_every_n: 1,
            details_allowed: false,
            probe_targets: vec![],
        }],
    });
    assert_eq!(ack1_dup.version, 1);
    assert_eq!(ack1_dup.status, ConfigAckStatus::Clamped as i32);
    assert!(
        ack1_dup
            .effective_modules
            .iter()
            .find(|m| m.module_id == "sys")
            .unwrap()
            .enabled
    );

    // 4. Policy widening attempts (ebpf_net, conntrack details, probe) -> REJECTED_POLICY; v1 preserved!
    for bad in [
        ModuleConfig {
            module_id: "ebpf_net".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 5_000,
            topology_every_n: 10,
            details_allowed: false,
            probe_targets: vec![],
        },
        ModuleConfig {
            module_id: "conntrack".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 5_000,
            topology_every_n: 10,
            details_allowed: true,
            probe_targets: vec![],
        },
        ModuleConfig {
            module_id: "probe".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 5_000,
            topology_every_n: 10,
            details_allowed: false,
            probe_targets: vec![],
        },
    ] {
        let rej = sched.apply_config_push(&ConfigPush {
            version: 2,
            modules: vec![bad],
        });
        assert_eq!(rej.status, ConfigAckStatus::RejectedPolicy as i32);
        assert!(!rej.reason.is_empty());
        assert_eq!(sched.config_version(), 1);
        assert_eq!(
            EffectiveConfigSnapshot::load_from_state_dir(&dir)
                .unwrap()
                .version,
            1
        );
    }

    // 5. Valid version 3 applied cleanly.
    let ack3 = sched.apply_config_push(&ConfigPush {
        version: 3,
        modules: vec![ModuleConfig {
            module_id: "sys".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 5_000,
            topology_every_n: 8,
            details_allowed: false,
            probe_targets: vec![],
        }],
    });
    assert_eq!(ack3.status, ConfigAckStatus::Applied as i32);
    assert_eq!(sched.config_version(), 3);

    // 6. Stale version 2 rejected.
    let stale = sched.apply_config_push(&ConfigPush {
        version: 2,
        modules: vec![],
    });
    assert_eq!(stale.status, ConfigAckStatus::RejectedStale as i32);
    assert_eq!(sched.config_version(), 3);

    // 7. Simulated disk write failure (point state_dir at a regular file) keeps v3 intact.
    sched.shutdown().await;
    let file_as_dir = dir.join("not-a-dir");
    fs::write(&file_as_dir, b"blocker").unwrap();
    let prev_snap = EffectiveConfigSnapshot::load_from_state_dir(&dir).unwrap();
    let cfg_fail = SchedulerConfig {
        limits: LimitsConfig {
            min_interval_ms: 1_000,
            ..LimitsConfig::default()
        },
        policy: PolicyConfig::default(),
        state_dir: file_as_dir,
        default_interval_ms: 15_000,
        ..SchedulerConfig::default()
    };
    let (sched_fail, _rx2) = CollectorScheduler::start(
        vec![Box::new(DummyCollector {
            module_id: "sys",
            min_interval_ms: 1_000,
            supports_details: false,
        })],
        dummy_sources(),
        cfg_fail,
        Some(&prev_snap),
    );
    let fail_ack = sched_fail.apply_config_push(&ConfigPush {
        version: 4,
        modules: vec![ModuleConfig {
            module_id: "sys".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 2_000,
            topology_every_n: 10,
            details_allowed: false,
            probe_targets: vec![],
        }],
    });
    assert_eq!(fail_ack.status, ConfigAckStatus::RejectedInvalid as i32);
    assert_eq!(sched_fail.config_version(), 3);
    sched_fail.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn offline_restart_revalidates_local_limits_and_handles_missing_or_corrupt_snapshot() {
    let dir = temp_dir("offline");

    // 1. Missing snapshot -> local defaults include Conntrack details.
    let (sched_missing, _rx) = CollectorScheduler::start(
        vec![
            Box::new(DummyCollector {
                module_id: "sys",
                min_interval_ms: 1_000,
                supports_details: false,
            }),
            Box::new(DummyCollector {
                module_id: "net_if",
                min_interval_ms: 1_000,
                supports_details: false,
            }),
            Box::new(DummyCollector {
                module_id: "conntrack",
                min_interval_ms: 2_000,
                supports_details: true,
            }),
        ],
        dummy_sources(),
        SchedulerConfig {
            state_dir: dir.clone(),
            default_interval_ms: 15_000,
            ..SchedulerConfig::default()
        },
        None,
    );
    assert_eq!(sched_missing.config_version(), 0);
    let eff = sched_missing.effective_modules();
    assert!(eff.iter().find(|m| m.module_id == "sys").unwrap().enabled);
    assert!(
        eff.iter()
            .find(|m| m.module_id == "net_if")
            .unwrap()
            .enabled
    );
    assert!(eff
        .iter()
        .find(|m| m.module_id == "conntrack")
        .is_some_and(|m| m.enabled && m.details_allowed));
    sched_missing.shutdown().await;

    // 2. Corrupt snapshot -> treated as missing.
    fs::write(EffectiveConfigSnapshot::file_path(&dir), b"{broken").unwrap();
    assert!(EffectiveConfigSnapshot::load_from_state_dir(&dir).is_none());

    // 3. Valid snapshot created when policy was permissive, then restarted with tighter local limits/policy!
    let mut mods = HashMap::new();
    mods.insert(
        "sys".to_string(),
        ModuleSnapshotConfig {
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 1_000,
            topology_every_n: 5,
            details_allowed: false,
            probe_targets: vec![],
        },
    );
    mods.insert(
        "conntrack".to_string(),
        ModuleSnapshotConfig {
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 1_000,
            topology_every_n: 10,
            details_allowed: true,
            probe_targets: vec![],
        },
    );
    mods.insert(
        "ebpf_net".to_string(),
        ModuleSnapshotConfig {
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 1_000,
            topology_every_n: 10,
            details_allowed: false,
            probe_targets: vec![],
        },
    );
    EffectiveConfigSnapshot {
        version: 7,
        modules: mods,
        last_ack_status: "applied".into(),
        last_ack_reason: String::new(),
    }
    .save_atomic(&dir)
    .unwrap();
    let mode = fs::metadata(EffectiveConfigSnapshot::file_path(&dir))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let loaded = EffectiveConfigSnapshot::load_from_state_dir(&dir).unwrap();
    let (sched_tight, _rx2) = CollectorScheduler::start(
        vec![
            Box::new(DummyCollector {
                module_id: "sys",
                min_interval_ms: 1_000,
                supports_details: false,
            }),
            Box::new(DummyCollector {
                module_id: "conntrack",
                min_interval_ms: 2_000,
                supports_details: true,
            }),
        ],
        dummy_sources(),
        SchedulerConfig {
            state_dir: dir.clone(),
            default_interval_ms: 15_000,
            limits: LimitsConfig {
                min_interval_ms: 10_000,
                ..LimitsConfig::default()
            },
            policy: PolicyConfig {
                allow_conntrack_details: false,
                allow_ebpf_tc: false,
                allow_ebpf_cgroup: false,
                ..PolicyConfig::default()
            },
            ..SchedulerConfig::default()
        },
        Some(&loaded),
    );
    assert_eq!(sched_tight.config_version(), 7);
    let eff2 = sched_tight.effective_modules();
    let sys2 = eff2.iter().find(|m| m.module_id == "sys").unwrap();
    assert_eq!(sys2.interval_ms, 10_000, "re-clamped to new local floor");
    let ct2 = eff2.iter().find(|m| m.module_id == "conntrack").unwrap();
    assert!(!ct2.enabled && !ct2.details_allowed);
    let ebpf2 = eff2.iter().find(|m| m.module_id == "ebpf_net").unwrap();
    assert!(!ebpf2.enabled, "revoked ebpf_net must stay disabled");
    sched_tight.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn all_module_startup_defaults_respect_local_policy_and_saved_settings() {
    let collectors = || -> Vec<Box<dyn Collector>> {
        [
            "sys",
            "net_if",
            "conntrack",
            "probe",
            "ebpf_net",
            "lan_clients",
            "domain_attr",
        ]
        .into_iter()
        .map(|module_id| {
            Box::new(DummyCollector {
                module_id,
                min_interval_ms: 1_000,
                supports_details: module_id == "conntrack",
            }) as Box<dyn Collector>
        })
        .collect()
    };
    let startup = SchedulerConfig {
        policy: PolicyConfig {
            allow_ebpf_tc: false,
            allow_ebpf_cgroup: false,
            allow_domain_tracking: false,
            allow_conntrack_details: false,
            ..Default::default()
        },
        ..SchedulerConfig::default()
    };
    let (sched, _rx) =
        CollectorScheduler::start(collectors(), dummy_sources(), startup.clone(), None);
    let modules = sched.effective_modules();
    assert_eq!(modules.len(), 7);
    for module in modules {
        assert_eq!(
            module.enabled,
            matches!(module.module_id.as_str(), "sys" | "net_if" | "conntrack"),
            "{} must respect local policy",
            module.module_id
        );
        assert!(!module.details_allowed);
    }
    sched.shutdown().await;

    let authorized = SchedulerConfig {
        policy: PolicyConfig {
            probe_targets: vec!["tcp://127.0.0.1:8443".into()],
            ..PolicyConfig::default()
        },
        ..startup
    };
    let (sched, _rx) =
        CollectorScheduler::start(collectors(), dummy_sources(), authorized.clone(), None);
    assert!(sched
        .effective_modules()
        .iter()
        .all(|module| module.enabled));
    sched.shutdown().await;

    let snapshot = EffectiveConfigSnapshot {
        version: 1,
        modules: HashMap::from([(
            "probe".into(),
            ModuleSnapshotConfig {
                enabled: false,
                realtime_interval_ms: 0,
                interval_ms: 15_000,
                topology_every_n: 10,
                details_allowed: false,
                probe_targets: Vec::new(),
            },
        )]),
        last_ack_status: "applied".into(),
        last_ack_reason: String::new(),
    };
    let (sched, _rx) =
        CollectorScheduler::start(collectors(), dummy_sources(), authorized, Some(&snapshot));
    assert_eq!(sched.config_version(), snapshot.version);
    for module in sched.effective_modules() {
        assert_eq!(module.enabled, module.module_id != "probe");
    }
    sched.shutdown().await;
}

#[tokio::test]
async fn live_subscription_and_release_preserve_regular_deadline_and_coverage() {
    use pilotd_agent::collector::SysCollector;
    use pilotd_agent::config::AgentConfig;
    use pilotd_agent::scheduler::Delivery;
    use pilotd_proto::v1::BoostLease;
    use std::time::Duration;
    let settings: AgentConfig = toml::from_str(
        r#"
        [hub]
        transport = "uds"
        uds_path = "/run/pilotd/hub.sock"
        [collector.modules.sys]
        interval_ms = 4000
        realtime_interval_ms = 1100
    "#,
    )
    .unwrap();
    settings.validate(true).unwrap();
    assert_eq!(settings.effective_default_interval_ms(), 30_000);
    assert_eq!(settings.collector.realtime_interval("net_if"), 1000);
    let (scheduler, mut rx) = CollectorScheduler::start(
        vec![Box::new(SysCollector::new(30_000))],
        dummy_sources(),
        SchedulerConfig {
            collector: settings.collector,
            ..Default::default()
        },
        None,
    );
    let handle = scheduler.handle();
    let first = rx.recv().await.unwrap();
    assert_eq!(first.delivery, Delivery::Regular);
    assert_eq!(handle.effective_modules()[0].interval_ms, 4000);
    let ack = handle.apply_boost_lease(&BoostLease {
        lease_id: "live".into(),
        module_id: "sys".into(),
        interval_ms: 1000,
        ttl_ms: 15000,
        include_details: false,
    });
    assert_eq!(ack.effective_interval_ms, 1100);
    for _ in 0..2 {
        let live = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.delivery, Delivery::RealtimeOnly);
    }
    assert!(handle.release_boost_lease("live"));
    let next = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.delivery, Delivery::HistoryOnly);
    assert!((3900..4900).contains(&(next.collected_at_ms - first.collected_at_ms)));
    let cpu = next
        .samples
        .iter()
        .find(|s| s.metric_id == "sys.cpu.utilization")
        .unwrap();
    assert!((3900..4900).contains(&cpu.covered_duration_ms.unwrap()));
    scheduler.shutdown().await;
}
