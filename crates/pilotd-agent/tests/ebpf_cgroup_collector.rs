use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, EbpfNetCollector, EffectiveModuleConfig,
};
use pilotd_agent::source::ebpf::{TcAttachPlan, TcAttachmentBackend, TcMapSnapshot};
use pilotd_agent::source::ebpf_cgroup::{
    CgroupAttachPlan, CgroupAttachmentBackend, CgroupFlowMapKey, CgroupMapSnapshot,
};
use pilotd_agent::source::SourceError;
use pilotd_ebpf_common::{
    CgroupMetaStats, FlowStats, TcMetaStats, HOOK_CGROUP_EGRESS, HOOK_CGROUP_INGRESS,
};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    ByteBasis, CoverageState, DataQuality, ModuleState, ObservationPoint, TrafficSource,
};

struct FailingTcBackend;
impl TcAttachmentBackend for FailingTcBackend {
    fn attach(
        &mut self,
        _plan: &TcAttachPlan,
        _budget: &pilotd_agent::source::ebpf::EbpfMapBudget,
    ) -> Result<(), SourceError> {
        Err(SourceError::PermissionDenied("tc denied".into()))
    }
    fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError> {
        Err(SourceError::Unavailable("tc unavailable".into()))
    }
    fn detach(&mut self) {}
    fn is_attached(&self) -> bool {
        false
    }
}

struct MockTcOk {
    attached: Arc<Mutex<bool>>,
}
impl TcAttachmentBackend for MockTcOk {
    fn attach(
        &mut self,
        _plan: &TcAttachPlan,
        _budget: &pilotd_agent::source::ebpf::EbpfMapBudget,
    ) -> Result<(), SourceError> {
        *self.attached.lock().unwrap() = true;
        Ok(())
    }
    fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError> {
        Ok(TcMapSnapshot {
            generation: 1,
            entries_max: 64,
            flows: Vec::new(),
            meta: TcMetaStats::default(),
            lan_iface: "veth-lan".into(),
            wan_iface: "veth-wan".into(),
        })
    }
    fn detach(&mut self) {
        *self.attached.lock().unwrap() = false;
    }
    fn is_attached(&self) -> bool {
        *self.attached.lock().unwrap()
    }
}

struct MockCgState {
    attached: HashMap<String, u64>,
    snapshots: Vec<CgroupMapSnapshot>,
    idx: usize,
    detach_calls: usize,
}
struct MockCgBackend {
    state: Arc<Mutex<MockCgState>>,
}
impl CgroupAttachmentBackend for MockCgBackend {
    fn sync_targets(&mut self, plan: &CgroupAttachPlan) -> HashMap<String, String> {
        let mut s = self.state.lock().unwrap();
        let mut errs = HashMap::new();
        for p in &plan.cgroup_paths {
            if p.contains("missing") {
                errs.insert(p.clone(), "No such file or directory".into());
            } else {
                s.attached.entry(p.clone()).or_insert(1);
            }
        }
        errs
    }
    fn read_snapshot(&mut self) -> Result<CgroupMapSnapshot, SourceError> {
        let mut s = self.state.lock().unwrap();
        let i = s.idx.min(s.snapshots.len().saturating_sub(1));
        s.idx += 1;
        Ok(s.snapshots[i].clone())
    }
    fn detach_all(&mut self) {
        let mut s = self.state.lock().unwrap();
        if !s.attached.is_empty() {
            s.detach_calls += 1;
        }
        s.attached.clear();
    }
    fn attached_count(&self) -> usize {
        self.state.lock().unwrap().attached.len()
    }
}

fn ctx(ts: i64) -> CollectContext {
    CollectContext {
        collected_at_ms: ts,
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    }
}

#[test]
fn cgroup_tracks_two_services_independently_of_tc_and_degrades_missing_target() {
    let svc_a = "/sys/fs/cgroup/svc-a".to_string();
    let svc_b = "/sys/fs/cgroup/svc-b".to_string();
    let missing = "/sys/fs/cgroup/missing-svc".to_string();

    let mut gens = HashMap::new();
    gens.insert(svc_a.clone(), 1);
    gens.insert(svc_b.clone(), 1);

    let cg_state = Arc::new(Mutex::new(MockCgState {
        attached: HashMap::new(),
        snapshots: vec![
            CgroupMapSnapshot {
                generations: gens.clone(),
                entries_max: 2048,
                flows: vec![(
                    CgroupFlowMapKey {
                        cgroup_path: svc_a.clone(),
                        direction: HOOK_CGROUP_EGRESS,
                        ip_version: 4,
                        proto: 6,
                    },
                    FlowStats {
                        packets: 1,
                        bytes: 100,
                    },
                )],
                meta: CgroupMetaStats::default(),
                target_errors: HashMap::new(),
                attached_targets: vec![svc_a.clone(), svc_b.clone()],
            },
            CgroupMapSnapshot {
                generations: gens.clone(),
                entries_max: 2048,
                flows: vec![
                    (
                        CgroupFlowMapKey {
                            cgroup_path: svc_a.clone(),
                            direction: HOOK_CGROUP_EGRESS,
                            ip_version: 4,
                            proto: 6,
                        },
                        FlowStats {
                            packets: 11,
                            bytes: 5100,
                        },
                    ),
                    (
                        CgroupFlowMapKey {
                            cgroup_path: svc_b.clone(),
                            direction: HOOK_CGROUP_INGRESS,
                            ip_version: 4,
                            proto: 17,
                        },
                        FlowStats {
                            packets: 4,
                            bytes: 2000,
                        },
                    ),
                ],
                meta: CgroupMetaStats::default(),
                target_errors: HashMap::new(),
                attached_targets: vec![svc_a.clone(), svc_b.clone()],
            },
            // Counter reset on svc_a
            CgroupMapSnapshot {
                generations: gens,
                entries_max: 2048,
                flows: vec![(
                    CgroupFlowMapKey {
                        cgroup_path: svc_a.clone(),
                        direction: HOOK_CGROUP_EGRESS,
                        ip_version: 4,
                        proto: 6,
                    },
                    FlowStats {
                        packets: 1,
                        bytes: 50,
                    },
                )],
                meta: CgroupMetaStats::default(),
                target_errors: HashMap::new(),
                attached_targets: vec![svc_a.clone(), svc_b.clone()],
            },
        ],
        idx: 0,
        detach_calls: 0,
    }));

    // TC fails with permission denied, yet cgroup continues collecting!
    let mut c = EbpfNetCollector::new(
        1000,
        true,
        TcAttachPlan {
            obj_path: None,
            lan_ifaces: vec!["veth-lan".into()],
            wan_ifaces: Vec::new(),
            max_map_entries: 1024,
            max_map_bytes: 4 * 1024 * 1024,
        },
        None,
        Box::new(FailingTcBackend),
    )
    .with_cgroup(
        true,
        CgroupAttachPlan {
            obj_path: None,
            cgroup_paths: vec![svc_a.clone(), svc_b.clone(), missing.clone()],
            max_entries_per_cgroup: 1024,
        },
        Box::new(MockCgBackend {
            state: cg_state.clone(),
        }),
    );

    c.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: Vec::new(),
    })
    .unwrap();

    // Baseline read
    let o0 = c.collect(&ctx(1_750_000_001_000)).unwrap();
    assert_eq!(o0.state, ModuleState::Degraded);
    assert_eq!(o0.coverage, CoverageState::Partial);
    assert!(o0.reason.contains("tc:"));
    assert!(o0.reason.contains("missing-svc"));

    // Second read emits distinct per-service L3Ip TrafficDelta
    let o1 = c.collect(&ctx(1_750_000_002_000)).unwrap();
    let cg_samples: Vec<_> = o1
        .samples
        .iter()
        .filter(|s| s.metric_id == metrics::EBPF_CGROUP_TRAFFIC_BYTES)
        .collect();
    assert_eq!(cg_samples.len(), 2);
    for s in cg_samples {
        let Some(Value::TrafficDelta(td)) = s.value.as_ref() else {
            panic!("expected TrafficDelta");
        };
        assert_eq!(td.source, TrafficSource::EbpfCgroup as i32);
        assert_eq!(td.byte_basis, ByteBasis::L3Ip as i32);
        if td.cgroup_path == svc_a {
            assert_eq!(td.observation_point, ObservationPoint::CgroupEgress as i32);
            assert_eq!(td.bytes_delta, 5000);
        } else {
            assert_eq!(td.cgroup_path, svc_b);
            assert_eq!(td.observation_point, ObservationPoint::CgroupIngress as i32);
            assert_eq!(td.bytes_delta, 2000);
        }
    }

    // Third read reports CounterReset without fabricating zero bytes
    let o2 = c.collect(&ctx(1_750_000_003_000)).unwrap();
    assert!(o2.samples.iter().any(|s| {
        s.metric_id == metrics::EBPF_CGROUP_TRAFFIC_BYTES
            && s.quality == DataQuality::CounterReset as i32
            && s.value.is_none()
    }));
}

#[test]
fn revoking_cgroup_detaches_only_cgroup_and_leaves_tc_running() {
    let tc_attached = Arc::new(Mutex::new(false));
    let mut gens = HashMap::new();
    gens.insert("/sys/fs/cgroup/svc-a".to_string(), 1);
    let cg_state = Arc::new(Mutex::new(MockCgState {
        attached: HashMap::new(),
        snapshots: vec![CgroupMapSnapshot {
            generations: gens,
            entries_max: 2048,
            flows: Vec::new(),
            meta: CgroupMetaStats::default(),
            target_errors: HashMap::new(),
            attached_targets: vec!["/sys/fs/cgroup/svc-a".into()],
        }],
        idx: 0,
        detach_calls: 0,
    }));

    let mut c = EbpfNetCollector::new(
        1000,
        true,
        TcAttachPlan {
            obj_path: None,
            lan_ifaces: vec!["veth-lan".into()],
            wan_ifaces: Vec::new(),
            max_map_entries: 1024,
            max_map_bytes: 4 * 1024 * 1024,
        },
        None,
        Box::new(MockTcOk {
            attached: tc_attached.clone(),
        }),
    )
    .with_cgroup(
        true,
        CgroupAttachPlan {
            obj_path: None,
            cgroup_paths: vec!["/sys/fs/cgroup/svc-a".into()],
            max_entries_per_cgroup: 1024,
        },
        Box::new(MockCgBackend {
            state: cg_state.clone(),
        }),
    );

    c.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: Vec::new(),
    })
    .unwrap();

    let _ = c.collect(&ctx(1_750_000_001_000)).unwrap();
    assert!(*tc_attached.lock().unwrap());
    assert_eq!(c.cgroup_attached_count(), 1);

    c.set_allow_ebpf_cgroup(false);
    assert_eq!(c.cgroup_attached_count(), 0);
    assert_eq!(cg_state.lock().unwrap().detach_calls, 1);
    assert!(
        *tc_attached.lock().unwrap(),
        "TC must stay attached when only cgroup is revoked"
    );
}
