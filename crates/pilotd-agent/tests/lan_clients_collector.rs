use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, EffectiveModuleConfig, InitContext, LanClientsCollector,
};
use pilotd_agent::source::lan_clients::{
    new_shared_lan_obs_queue, parse_dnsmasq_leases, read_dhcp_leases_if_authorized,
    LanClientObservation, LeaseReadResult,
};
use pilotd_agent::source::{
    NeighborReading, NetTopologySource, RouteReading, SourceError, SystemSources,
    WireGuardPeerReading,
};
use pilotd_proto::v1::{CoverageState, ModuleState, TrafficDirection};

struct MockTopo {
    neighbors: Arc<Mutex<Vec<NeighborReading>>>,
}
impl NetTopologySource for MockTopo {
    fn read_routes(&self, _: &HashMap<u32, String>) -> Result<Vec<RouteReading>, SourceError> {
        Ok(Vec::new())
    }
    fn read_neighbors(
        &self,
        _: &HashMap<u32, String>,
    ) -> Result<Vec<NeighborReading>, SourceError> {
        Ok(self.neighbors.lock().unwrap().clone())
    }
    fn read_wg_peers(&self, _: &[String]) -> Result<Vec<WireGuardPeerReading>, SourceError> {
        Ok(Vec::new())
    }
}

fn cctx(ts: i64) -> CollectContext {
    CollectContext {
        collected_at_ms: ts,
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    }
}

fn init_ctx() -> InitContext {
    InitContext {
        sources: SystemSources::from_paths(
            "/proc".into(),
            "/sys".into(),
            "/nonexistent".into(),
            false,
        ),
        cap_eff_mask: 0,
        systemd_units: Vec::new(),
    }
}

#[test]
fn dhcp_reassignment_and_ipv6_rotation_preserve_temporal_identity_and_scope_isolation() {
    let tmp = std::env::temp_dir().join(format!("pilotd-27-leases-{}.txt", std::process::id()));
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let future = now_secs + 3600;
    let expired = now_secs - 60;

    // t=1 leases: 10.202.1.10 -> aa:bb:cc:dd:ee:01 (laptop)
    fs::write(
        &tmp,
        format!(
            "{future} aa:bb:cc:dd:ee:01 10.202.1.10 laptop *\n\
             {expired} de:ad:be:ef:00:01 10.202.1.99 expired-host *\n"
        ),
    )
    .unwrap();

    let parsed = parse_dnsmasq_leases(&fs::read_to_string(&tmp).unwrap(), "br-lan", now_secs);
    assert_eq!(parsed.len(), 1, "expired lease must be ignored");
    assert_eq!(parsed[0].hostname, "laptop");

    let neighbors = Arc::new(Mutex::new(vec![
        NeighborReading {
            ip: vec![10, 202, 1, 10],
            mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01],
            iface: "br-lan".into(),
            state: 2,
        },
        // Same IP on a different network scope (br-guest) must stay isolated!
        NeighborReading {
            ip: vec![10, 202, 1, 10],
            mac: vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            iface: "br-guest".into(),
            state: 2,
        },
    ]));
    let topo = Arc::new(MockTopo {
        neighbors: neighbors.clone(),
    });
    let queue = new_shared_lan_obs_queue();

    let mut collector = LanClientsCollector::new(
        1000,
        true,
        true,
        Some(tmp.clone()),
        "br-lan".into(),
        queue.clone(),
    )
    .with_topology(topo);

    let cap = collector.init(&init_ctx());
    assert_eq!(cap.state, ModuleState::Ok as i32);
    collector
        .reconfigure(&EffectiveModuleConfig {
            enabled: true,
            interval_ms: 1000,
            topology_every_n: 10,
            include_details: false,
            probe_targets: Vec::new(),
        })
        .unwrap();

    // t=1: laptop upload + guest isolated client + WAN observation (must be ignored!)
    {
        let mut q = queue.lock().unwrap();
        q.observations.push(LanClientObservation {
            paths: vec![],
            peer: "203.0.113.2".into(),
            collected_at_ms: 1_750_000_001_000,
            scope: "br-lan".into(),
            ip: "10.202.1.10".into(),
            ip_version: 4,
            direction: TrafficDirection::Upload,
            bytes_delta: 4000,
            packets_delta: 4,
            fwmark: Some(0x1234),
        });
        q.observations.push(LanClientObservation {
            paths: vec![],
            peer: "203.0.113.2".into(),
            collected_at_ms: 1_750_000_001_000,
            scope: "br-guest".into(),
            ip: "10.202.1.10".into(),
            ip_version: 4,
            direction: TrafficDirection::Download,
            bytes_delta: 2000,
            packets_delta: 2,
            fwmark: None,
        });
        q.observations.push(LanClientObservation {
            paths: vec![],
            peer: "203.0.113.2".into(),
            collected_at_ms: 1_750_000_001_000,
            scope: "wan0".into(),
            ip: "192.0.2.1".into(),
            ip_version: 4,
            direction: TrafficDirection::Egress,
            bytes_delta: 99999,
            packets_delta: 50,
            fwmark: Some(0x1234),
        });
    }

    let o1 = collector.collect(&cctx(1_750_000_001_000)).unwrap();
    assert_eq!(
        o1.samples.len(),
        2,
        "WAN egress must never be double-counted"
    );
    let laptop_s = o1
        .samples
        .iter()
        .find(|s| s.metric_id == metrics::LAN_CLIENTS_UPLOAD_BYTES_DELTA)
        .unwrap();
    assert!(laptop_s
        .labels
        .iter()
        .any(|l| l.key == "hostname" && l.value == "laptop"));
    assert!(laptop_s
        .labels
        .iter()
        .any(|l| l.key == "mac" && l.value == "aa:bb:cc:dd:ee:01"));
    assert!(laptop_s
        .labels
        .iter()
        .any(|l| l.key == "policy" && l.value == "0x1234"));
    let guest_s = o1
        .samples
        .iter()
        .find(|s| s.metric_id == metrics::LAN_CLIENTS_DOWNLOAD_BYTES_DELTA)
        .unwrap();
    assert!(guest_s
        .labels
        .iter()
        .any(|l| l.key == "mac" && l.value == "11:22:33:44:55:66"));
    assert!(guest_s
        .labels
        .iter()
        .any(|l| l.key == "hostname" && l.value == "unknown"));
    assert!(guest_s
        .labels
        .iter()
        .any(|l| l.key == "policy" && l.value == "unknown"));

    // t=2: DHCP reassigns 10.202.1.10 -> cc:dd:ee:ff:00:02 (phone), plus IPv6 temp addr rotation
    fs::write(
        &tmp,
        format!("{future} cc:dd:ee:ff:00:02 10.202.1.10 phone *\n"),
    )
    .unwrap();
    *neighbors.lock().unwrap() = vec![NeighborReading {
        ip: vec![10, 202, 1, 10],
        mac: vec![0xcc, 0xdd, 0xee, 0xff, 0x00, 0x02],
        iface: "br-lan".into(),
        state: 2,
    }];
    {
        let mut q = queue.lock().unwrap();
        q.observations.push(LanClientObservation {
            paths: vec![],
            peer: "203.0.113.2".into(),
            collected_at_ms: 1_750_000_002_000,
            scope: "br-lan".into(),
            ip: "10.202.1.10".into(),
            ip_version: 4,
            direction: TrafficDirection::Upload,
            bytes_delta: 8000,
            packets_delta: 8,
            fwmark: None,
        });
        q.observations.push(LanClientObservation {
            paths: vec![],
            peer: "203.0.113.2".into(),
            collected_at_ms: 1_750_000_002_000,
            scope: "br-lan".into(),
            ip: "fd00:202:1::abcd".into(),
            ip_version: 6,
            direction: TrafficDirection::Upload,
            bytes_delta: 1500,
            packets_delta: 1,
            fwmark: None,
        });
    }

    let o2 = collector.collect(&cctx(1_750_000_002_000)).unwrap();
    assert_eq!(o2.samples.len(), 2);
    // Old laptop_s still holds "laptop" / aa:bb:cc:dd:ee:01; new sample holds "phone" / cc:dd:ee:ff:00:02!
    assert!(laptop_s
        .labels
        .iter()
        .any(|l| l.key == "hostname" && l.value == "laptop"));
    let phone_s = o2
        .samples
        .iter()
        .find(|s| {
            s.labels
                .iter()
                .any(|l| l.key == "ip" && l.value == "10.202.1.10")
        })
        .unwrap();
    assert!(phone_s
        .labels
        .iter()
        .any(|l| l.key == "hostname" && l.value == "phone"));
    assert!(phone_s
        .labels
        .iter()
        .any(|l| l.key == "mac" && l.value == "cc:dd:ee:ff:00:02"));
    let v6_unknown = o2
        .samples
        .iter()
        .find(|s| {
            s.labels
                .iter()
                .any(|l| l.key == "ip" && l.value == "fd00:202:1::abcd")
        })
        .unwrap();
    assert!(v6_unknown
        .labels
        .iter()
        .any(|l| l.key == "evidence" && l.value == "unknown"));

    let _ = fs::remove_file(&tmp);
}

#[test]
fn unauthorized_dhcp_and_disabled_tc_never_read_files_or_fallback_to_conntrack() {
    let secret_path = std::path::Path::new("/nonexistent/forbidden-dhcp.leases");
    let res = read_dhcp_leases_if_authorized(false, Some(secret_path), "br-lan", 100);
    assert!(matches!(res, LeaseReadResult::Unauthorized));

    let queue = new_shared_lan_obs_queue();
    let mut c = LanClientsCollector::new(
        1000,
        false,
        false,
        Some(secret_path.to_path_buf()),
        "br-lan".into(),
        queue,
    );
    let cap = c.init(&init_ctx());
    assert_eq!(cap.state, ModuleState::Unauthorized as i32);
    let out = c.collect(&cctx(1_750_000_001_000)).unwrap();
    assert_eq!(out.state, ModuleState::Unauthorized);
    assert_eq!(out.coverage, CoverageState::Unavailable);
    assert!(out.samples.is_empty());
}

#[test]
fn peer_pairs_merge_policies_and_directions_and_respect_local_policy() {
    for allowed in [true, false] {
        let queue = new_shared_lan_obs_queue();
        let mut collector =
            LanClientsCollector::new(5000, true, false, None, "lan".into(), queue.clone())
                .with_peers(allowed);
        let at = 1_750_000_001_000;
        {
            let mut q = queue.lock().unwrap();
            q.windows.push(pilotd_proto::v1::LanPeerWindow {
                scope: "lan".into(),
                collected_at_ms: at,
                duration_ms: 4782,
                parts: 1,
                ..Default::default()
            });
            for (mark, direction, bytes) in [
                (1, TrafficDirection::Upload, 250),
                (2, TrafficDirection::Upload, 500),
                (3, TrafficDirection::Download, 1500),
            ] {
                q.observations.push(LanClientObservation {
                    paths: vec![],
                    scope: "lan".into(),
                    collected_at_ms: at,
                    ip: "192.0.2.1".into(),
                    peer: "198.51.100.1".into(),
                    ip_version: 4,
                    direction,
                    bytes_delta: bytes,
                    packets_delta: 1,
                    fwmark: Some(mark),
                });
            }
        }
        let out = collector.collect(&cctx(at)).unwrap();
        assert_eq!(out.samples.len(), 3);
        assert_eq!(out.peer_windows.len(), usize::from(allowed));
        if allowed {
            let window = &out.peer_windows[0];
            assert_eq!(window.duration_ms, 4782);
            assert_eq!(window.rows.len(), 1);
            let row = &window.rows[0];
            assert_eq!((row.upload, row.download), (750, 1500));
            assert_eq!(row.mac, "unknown");
        }
    }
}
