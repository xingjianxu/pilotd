use std::sync::{Arc, Mutex};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, EbpfNetCollector, EffectiveModuleConfig, InitContext,
};
use pilotd_agent::source::ebpf::{
    FlowMapKey, TcAttachPlan, TcAttachmentBackend, TcMapSnapshot, CAP_BPF_BIT, CAP_NET_ADMIN_BIT,
};
use pilotd_agent::source::{SourceError, SystemSources};
use pilotd_ebpf_common::{FlowStats, TcMetaStats, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    ByteBasis, CoverageState, DataQuality, ModuleState, ObservationPoint, TrafficDirection,
    TrafficSource,
};

struct MockState {
    attached: bool,
    attach_calls: usize,
    detach_calls: usize,
    attach_err: Option<String>,
    snapshots: Vec<TcMapSnapshot>,
    read_idx: usize,
}

struct MockTcBackend {
    state: Arc<Mutex<MockState>>,
}

impl TcAttachmentBackend for MockTcBackend {
    fn attach(
        &mut self,
        _plan: &TcAttachPlan,
        _budget: &pilotd_agent::source::ebpf::EbpfMapBudget,
    ) -> Result<(), SourceError> {
        let mut s = self.state.lock().unwrap();
        s.attach_calls += 1;
        if let Some(ref e) = s.attach_err {
            if e.contains("permission") {
                return Err(SourceError::PermissionDenied(e.clone()));
            }
            return Err(SourceError::Unavailable(e.clone()));
        }
        s.attached = true;
        Ok(())
    }

    fn read_snapshot(&mut self) -> Result<TcMapSnapshot, SourceError> {
        let mut s = self.state.lock().unwrap();
        if !s.attached {
            return Err(SourceError::Unavailable("not attached".into()));
        }
        let idx = s.read_idx.min(s.snapshots.len().saturating_sub(1));
        s.read_idx += 1;
        s.snapshots
            .get(idx)
            .cloned()
            .ok_or_else(|| SourceError::Unavailable("no mock snapshot".into()))
    }

    fn detach(&mut self) {
        let mut s = self.state.lock().unwrap();
        if s.attached {
            s.detach_calls += 1;
        }
        s.attached = false;
    }

    fn is_layer3(&self, ifindex: u32) -> bool {
        ifindex == 42
    }

    fn is_attached(&self) -> bool {
        self.state.lock().unwrap().attached
    }
}

fn init_ctx(cap_mask: u64) -> InitContext {
    InitContext {
        sources: SystemSources::from_paths(
            "/proc".into(),
            "/sys".into(),
            "/nonexistent".into(),
            false,
        ),
        cap_eff_mask: cap_mask,
        systemd_units: Vec::new(),
    }
}

fn collect_ctx(ts: i64) -> CollectContext {
    CollectContext {
        collected_at_ms: ts,
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    }
}

fn mk_key(hook_id: u8, mark: u32, src_ip: [u8; 4], dst_ip: [u8; 4]) -> FlowMapKey {
    let mut s = [0u8; 16];
    s[12..16].copy_from_slice(&src_ip);
    let mut d = [0u8; 16];
    d[12..16].copy_from_slice(&dst_ip);
    FlowMapKey {
        hook_id,
        ip_version: 4,
        proto: 17,
        vlan_tagged: 0,
        mark,
        ifindex: 0,
        transport: 0,
        path_ifindex: 0,
        src_ip: s,
        dst_ip: d,
    }
}

#[test]
fn unauthorized_policy_never_attaches_and_reports_unauthorized() {
    let st = Arc::new(Mutex::new(MockState {
        attached: false,
        attach_calls: 0,
        detach_calls: 0,
        attach_err: None,
        snapshots: Vec::new(),
        read_idx: 0,
    }));
    let mut c = EbpfNetCollector::new(
        5000,
        false,
        TcAttachPlan {
            obj_path: None,
            lan_ifaces: vec!["veth-lan".into()],
            wan_ifaces: vec!["veth-wan".into()],
            max_map_entries: 4096,
            max_map_bytes: 16 * 1024 * 1024,
        },
        None,
        Box::new(MockTcBackend { state: st.clone() }),
    );
    let cap = c.init(&init_ctx(
        (1u64 << CAP_BPF_BIT) | (1u64 << CAP_NET_ADMIN_BIT),
    ));
    assert_eq!(cap.state, ModuleState::Unauthorized as i32);
    let out = c.collect(&collect_ctx(1_750_000_001_000)).unwrap();
    assert_eq!(out.state, ModuleState::Unauthorized);
    assert_eq!(st.lock().unwrap().attach_calls, 0);
}

#[test]
fn monotonic_deltas_fwmark_distinction_eviction_and_revoke_detach() {
    let k_lan = mk_key(HOOK_LAN_INGRESS, 0, [10, 202, 1, 2], [192, 0, 2, 2]);
    let mut k_wan_marked = mk_key(HOOK_WAN_EGRESS, 0x1234, [192, 0, 2, 1], [192, 0, 2, 2]);
    k_wan_marked.ifindex = 42; // PPP, alongside an Ethernet WAN.
    let k_wan_unmarked = mk_key(HOOK_WAN_EGRESS, 0, [192, 0, 2, 1], [192, 0, 2, 2]);

    let st = Arc::new(Mutex::new(MockState {
        attached: false,
        attach_calls: 0,
        detach_calls: 0,
        attach_err: None,
        snapshots: vec![
            TcMapSnapshot {
                generation: 1,
                entries_max: 256,
                flows: vec![(
                    k_lan.clone(),
                    FlowStats {
                        packets: 2,
                        bytes: 2000,
                    },
                )],
                meta: TcMetaStats::default(),
                lan_iface: "veth-lan".into(),
                wan_iface: "veth-wan".into(),
            },
            TcMapSnapshot {
                generation: 1,
                entries_max: 256,
                flows: vec![
                    (
                        k_lan.clone(),
                        FlowStats {
                            packets: 12,
                            bytes: 12420,
                        },
                    ),
                    (
                        k_wan_marked.clone(),
                        FlowStats {
                            packets: 10,
                            bytes: 10420,
                        },
                    ),
                    (
                        k_wan_unmarked.clone(),
                        FlowStats {
                            packets: 50,
                            bytes: 50000,
                        },
                    ),
                ],
                meta: TcMetaStats::default(),
                lan_iface: "veth-lan".into(),
                wan_iface: "veth-wan".into(),
            },
            TcMapSnapshot {
                generation: 1,
                entries_max: 256,
                flows: vec![(
                    k_lan.clone(),
                    FlowStats {
                        packets: 1,
                        bytes: 100,
                    },
                )],
                meta: TcMetaStats {
                    insert_failed: 3,
                    ..Default::default()
                },
                lan_iface: "veth-lan".into(),
                wan_iface: "veth-wan".into(),
            },
        ],
        read_idx: 0,
    }));

    let mut c = EbpfNetCollector::new(
        1000,
        true,
        TcAttachPlan {
            obj_path: None,
            lan_ifaces: vec!["veth-lan".into()],
            wan_ifaces: vec!["veth-wan".into()],
            max_map_entries: 4096,
            max_map_bytes: 16 * 1024 * 1024,
        },
        Some(false),
        Box::new(MockTcBackend { state: st.clone() }),
    );
    let cap = c.init(&init_ctx(
        (1u64 << CAP_BPF_BIT) | (1u64 << CAP_NET_ADMIN_BIT),
    ));
    assert_eq!(cap.state, ModuleState::Ok as i32);

    c.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: Vec::new(),
    })
    .unwrap();

    // Baseline read establishes state with zero traffic delta emitted.
    let o0 = c.collect(&collect_ctx(1_750_000_001_000)).unwrap();
    assert!(o0
        .samples
        .iter()
        .all(|s| s.metric_id != metrics::EBPF_TC_TRAFFIC_BYTES));
    assert!(c.is_attached());

    // Second read emits exact monotonic deltas with distinct fwmark vs unknown & no ctmark.
    let o1 = c.collect(&collect_ctx(1_750_000_002_000)).unwrap();
    assert_eq!(o1.state, ModuleState::Degraded);
    assert_eq!(o1.coverage, CoverageState::Partial);
    assert!(o1.reason.contains("policy=unknown"));

    let mut seen_lan = false;
    let mut seen_wan_marked = false;
    let mut seen_wan_unmarked = false;
    for s in o1
        .samples
        .iter()
        .filter(|s| s.metric_id == metrics::EBPF_TC_TRAFFIC_BYTES)
    {
        let Some(Value::TrafficDelta(td)) = s.value.as_ref() else {
            panic!("expected TrafficDelta");
        };
        assert_eq!(td.source, TrafficSource::EbpfTc as i32);
        assert_eq!(
            td.ctmark, None,
            "ctmark must never be fabricated from fwmark"
        );

        if td.observation_point == ObservationPoint::LanIngress as i32 {
            assert_eq!(td.byte_basis, ByteBasis::L2NoFcs as i32);
            assert_eq!(td.direction, TrafficDirection::Upload as i32);
            assert_eq!(td.client_ip, vec![10, 202, 1, 2]);
            assert_eq!(td.fwmark, None);
            assert_eq!(td.bytes_delta, 10420);
            seen_lan = true;
        } else if td.observation_point == ObservationPoint::WanEgress as i32 {
            assert_eq!(td.direction, TrafficDirection::Egress as i32);
            if td.fwmark == Some(0x1234) {
                assert_eq!(td.byte_basis, ByteBasis::L3Ip as i32);
                assert_eq!(td.bytes_delta, 10420);
                seen_wan_marked = true;
            } else {
                assert_eq!(td.fwmark, None);
                assert_eq!(td.byte_basis, ByteBasis::L2NoFcs as i32);
                assert_eq!(td.bytes_delta, 50000);
                assert_eq!(s.coverage, CoverageState::Partial as i32);
                seen_wan_unmarked = true;
            }
        }
    }
    assert!(seen_lan && seen_wan_marked && seen_wan_unmarked);

    // Third read detects counter reset + insert_failed + evicted keys.
    let o2 = c.collect(&collect_ctx(1_750_000_003_000)).unwrap();
    assert_eq!(o2.state, ModuleState::Degraded);
    assert_eq!(o2.map_evictions, 2);
    assert!(o2
        .samples
        .iter()
        .any(|s| s.metric_id == metrics::EBPF_TC_TRAFFIC_BYTES
            && s.quality == DataQuality::CounterReset as i32
            && s.value.is_none()));

    // Policy revocation immediately detaches instance resources.
    c.set_allow_ebpf_tc(false);
    assert!(!c.is_attached());
    assert_eq!(st.lock().unwrap().detach_calls, 1);
}
