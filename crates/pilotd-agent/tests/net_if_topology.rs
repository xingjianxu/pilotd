use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_agent::collector::metrics;
use pilotd_agent::collector::net_if::NetIfCollector;
use pilotd_agent::collector::{CollectContext, Collector, EffectiveModuleConfig, InitContext};
use pilotd_agent::config::TransportBufferConfig;
use pilotd_agent::source::{
    HwmonReading, HwmonSource, LoadAvg, MemInfo, NeighborReading, NetIfCounterReading, NetIfSource,
    NetTopologySource, ProcSource, ProcStatSnapshot, RouteReading, SoftirqCounts, SourceError,
    SystemSources, SystemdSource, SystemdUnitSnapshot, WireGuardPeerReading,
};
use pilotd_agent::transport::buffer::BatchAggregator;
use pilotd_proto::v1::{CoverageState, DataQuality, ModuleState, RouteEntry, TopologySnapshot};
use prost::Message;

struct StubProc;
impl ProcSource for StubProc {
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_stat(&self) -> Result<ProcStatSnapshot, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
    fn read_softirqs(&self) -> Result<SoftirqCounts, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
    fn read_meminfo(&self) -> Result<MemInfo, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
    fn read_loadavg(&self) -> Result<LoadAvg, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
    fn read_cap_eff_mask(&self) -> Result<u64, SourceError> {
        Ok(0)
    }
}

struct StubHwmon;
impl HwmonSource for StubHwmon {
    fn probe(&self) -> Result<usize, SourceError> {
        Ok(0)
    }
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
}

struct StubSystemd;
impl SystemdSource for StubSystemd {
    fn probe(&self) -> Result<(), SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
    fn read_unit(&self, _unit: &str) -> Result<SystemdUnitSnapshot, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
}

struct ReplayNetIf {
    frames: Mutex<VecDeque<Vec<NetIfCounterReading>>>,
}
impl NetIfSource for ReplayNetIf {
    fn source_name(&self) -> &'static str {
        "replay"
    }
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError> {
        self.frames
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| SourceError::Unavailable("no more frames".into()))
    }
}

struct MockTopo {
    routes: Vec<RouteReading>,
    neighbors: Vec<NeighborReading>,
    wg_err: Option<String>,
    wg_peers: Vec<WireGuardPeerReading>,
}
impl NetTopologySource for MockTopo {
    fn read_routes(
        &self,
        _ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<RouteReading>, SourceError> {
        Ok(self.routes.clone())
    }
    fn read_neighbors(
        &self,
        _ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<NeighborReading>, SourceError> {
        Ok(self.neighbors.clone())
    }
    fn read_wg_peers(
        &self,
        _wg_ifaces: &[String],
    ) -> Result<Vec<WireGuardPeerReading>, SourceError> {
        if let Some(msg) = &self.wg_err {
            Err(SourceError::PermissionDenied(msg.clone()))
        } else {
            Ok(self.wg_peers.clone())
        }
    }
}

fn make_sources(frames: Vec<Vec<NetIfCounterReading>>, topo: MockTopo) -> SystemSources {
    SystemSources {
        proc_fs: Arc::new(StubProc),
        hwmon: Arc::new(StubHwmon),
        systemd: Arc::new(StubSystemd),
        net_if: Arc::new(ReplayNetIf {
            frames: Mutex::new(VecDeque::from(frames)),
        }),
        topology: Arc::new(topo),
    }
}

fn mk_if(
    name: &str,
    ifindex: u32,
    operstate: &str,
    kind: &str,
    parent: u32,
    vlan: u32,
    rx: u64,
) -> NetIfCounterReading {
    NetIfCounterReading {
        ifindex,
        name: name.into(),
        operstate: operstate.into(),
        mac: vec![0x02, 0x00, 0x00, 0x00, 0x00, ifindex as u8],
        mtu: 1500,
        kind: kind.into(),
        parent_ifindex: parent,
        vlan_id: vlan,
        rx_bytes: rx,
        tx_bytes: rx / 2,
        rx_packets: rx / 100,
        tx_packets: rx / 200,
        ..Default::default()
    }
}

#[test]
fn pppoe_uptime_tracks_monotonically_and_resets_on_ifindex_or_down() {
    let frames = vec![
        vec![mk_if("ppp0", 10, "up", "ppp", 0, 0, 100)],
        vec![mk_if("ppp0", 10, "up", "ppp", 0, 0, 200)],
        vec![mk_if("ppp0", 10, "down", "ppp", 0, 0, 200)],
        vec![mk_if("ppp0", 10, "up", "ppp", 0, 0, 300)],
        vec![mk_if("ppp0", 12, "up", "ppp", 0, 0, 50)],
        vec![mk_if("ppp0", 12, "up", "ppp", 0, 0, 150)],
    ];
    let mut c = NetIfCollector::new(1_000);
    c.init(&InitContext {
        sources: make_sources(
            frames,
            MockTopo {
                routes: vec![],
                neighbors: vec![],
                wg_err: None,
                wg_peers: vec![],
            },
        ),
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    c.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1_000,
        topology_every_n: 1,
        include_details: false,
        probe_targets: vec![],
    })
    .unwrap();

    let t0 = Instant::now();
    let get_uptime = |samples: &[pilotd_proto::v1::MetricSample]| -> Option<f64> {
        samples
            .iter()
            .find(|s| s.metric_id == metrics::NET_IF_PPPOE_UPTIME_SECS)
            .and_then(|s| match &s.value {
                Some(pilotd_proto::v1::metric_sample::Value::GaugeValue(v)) => Some(*v),
                _ => None,
            })
    };

    let o0 = c
        .collect(&CollectContext {
            collected_at_ms: 1_000,
            now: t0,
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o0.samples), Some(0.0));

    let o1 = c
        .collect(&CollectContext {
            collected_at_ms: 16_000,
            now: t0 + Duration::from_secs(15),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o1.samples), Some(15.0));

    let o2 = c
        .collect(&CollectContext {
            collected_at_ms: 20_000,
            now: t0 + Duration::from_secs(19),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o2.samples), None);

    let o3 = c
        .collect(&CollectContext {
            collected_at_ms: 25_000,
            now: t0 + Duration::from_secs(24),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o3.samples), Some(0.0));

    let o4 = c
        .collect(&CollectContext {
            collected_at_ms: 30_000,
            now: t0 + Duration::from_secs(29),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o4.samples), Some(0.0));
    let rx_reset = o4
        .samples
        .iter()
        .find(|s| s.metric_id == metrics::NET_IF_RX_BYTES_RATE)
        .unwrap();
    assert_eq!(rx_reset.quality, DataQuality::CounterReset as i32);

    let o5 = c
        .collect(&CollectContext {
            collected_at_ms: 37_000,
            now: t0 + Duration::from_secs(36),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(get_uptime(&o5.samples), Some(7.0));
}

#[test]
fn topology_cadence_and_wireguard_degradation_preserve_basic_metrics() {
    let frames = vec![
        vec![
            mk_if("eth0", 2, "up", "", 0, 0, 1_000),
            mk_if("eth0.100", 3, "up", "vlan", 2, 100, 500),
            mk_if("wg0", 4, "unknown", "wireguard", 0, 0, 200),
        ],
        vec![
            mk_if("eth0", 2, "up", "", 0, 0, 3_000),
            mk_if("eth0.100", 3, "up", "vlan", 2, 100, 900),
            mk_if("wg0", 4, "unknown", "wireguard", 0, 0, 400),
        ],
        vec![
            mk_if("eth0", 2, "up", "", 0, 0, 5_000),
            mk_if("eth0.100", 3, "up", "vlan", 2, 100, 1_200),
            mk_if("wg0", 4, "unknown", "wireguard", 0, 0, 600),
        ],
    ];
    let mut c = NetIfCollector::new(1_000);
    c.init(&InitContext {
        sources: make_sources(
            frames,
            MockTopo {
                routes: vec![RouteReading {
                    dst_ip: vec![10, 10, 0, 0],
                    prefix_len: 24,
                    gateway_ip: vec![10, 0, 0, 1],
                    out_iface: "eth0.100".into(),
                    metric: 100,
                    table_id: 254,
                }],
                neighbors: vec![NeighborReading {
                    ip: vec![10, 10, 0, 2],
                    mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01],
                    iface: "eth0.100".into(),
                    state: 0x80,
                }],
                wg_err: Some("cap_net_admin required".into()),
                wg_peers: vec![],
            },
        ),
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    c.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1_000,
        topology_every_n: 3,
        include_details: false,
        probe_targets: vec![],
    })
    .unwrap();

    let t0 = Instant::now();
    // Tick 1: emits topology (degraded because WireGuard returned PermissionDenied)
    let o1 = c
        .collect(&CollectContext {
            collected_at_ms: 1_000,
            now: t0,
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(o1.state, ModuleState::Degraded);
    assert_eq!(o1.topologies.len(), 1);
    let topo = &o1.topologies[0];
    assert_eq!(topo.coverage, CoverageState::Partial as i32);
    assert!(topo.degraded_reason.contains("wireguard"));
    let vlan_info = topo
        .interfaces
        .iter()
        .find(|i| i.name == "eth0.100")
        .unwrap();
    assert_eq!(vlan_info.parent_iface, "eth0");
    assert_eq!(vlan_info.vlan_id, 100);

    // Tick 2: skips topology, continues basic net_if rate samples
    let o2 = c
        .collect(&CollectContext {
            collected_at_ms: 2_000,
            now: t0 + Duration::from_secs(1),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(o2.state, ModuleState::Ok);
    assert!(o2.topologies.is_empty());
    assert!(o2
        .samples
        .iter()
        .any(|s| s.metric_id == metrics::NET_IF_RX_BYTES_RATE));

    // Tick 3: emits topology again with incremented snapshot_seq
    let o3 = c
        .collect(&CollectContext {
            collected_at_ms: 3_000,
            now: t0 + Duration::from_secs(2),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(o3.topologies.len(), 1);
    assert_eq!(o3.topologies[0].snapshot_seq, 2);
}

#[test]
fn aggregator_splits_400_routes_into_bounded_chunks_with_metadata() {
    let cfg = TransportBufferConfig {
        max_batch_bytes: 4 * 1024,
        ..Default::default()
    };
    let mut agg = BatchAggregator::new(&cfg);
    let routes: Vec<RouteEntry> = (0..400u32)
        .map(|i| RouteEntry {
            dst_ip: vec![10, ((i >> 8) & 0xff) as u8, (i & 0xff) as u8, 0],
            prefix_len: 24,
            gateway_ip: vec![10, 0, 0, 1],
            out_iface: "eth0.100".into(),
            metric: 100 + i,
            table_id: 254,
        })
        .collect();
    let topo = TopologySnapshot {
        collected_at_ms: 10_000,
        snapshot_seq: 7,
        coverage: CoverageState::Partial as i32,
        degraded_reason: "wireguard: denied".into(),
        routes,
        ..Default::default()
    };
    let t0 = tokio::time::Instant::now();
    let mut batches = agg.push_collected(vec![], vec![topo], t0);
    if let Some(last) = agg.flush_now() {
        batches.push(last);
    }
    let chunks: Vec<&TopologySnapshot> = batches.iter().flat_map(|b| &b.topologies).collect();
    assert!(chunks.len() > 1, "expected multi-chunk split");
    let expected_total = chunks.len() as u32;
    let mut seen_indices = Vec::new();
    let mut total_routes = 0usize;
    for b in &batches {
        assert!(b.encoded_len() + 36 <= cfg.max_batch_bytes);
        for c in &b.topologies {
            assert_eq!(c.snapshot_seq, 7);
            assert_eq!(c.chunk_total, expected_total);
            assert_eq!(c.coverage, CoverageState::Partial as i32);
            assert_eq!(c.degraded_reason, "wireguard: denied");
            seen_indices.push(c.chunk_index);
            total_routes += c.routes.len();
        }
    }
    seen_indices.sort();
    assert_eq!(seen_indices, (0..expected_total).collect::<Vec<_>>());
    assert_eq!(total_routes, 400);
}
