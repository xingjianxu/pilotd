use std::fs;
use std::path::{Path, PathBuf};

use pilotd_proto::v1::metric_sample::Value as SampleValue;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    BoostLease, BufferStats, ByteBasis, ClientActiveFlows, ConfigAck, ConfigAckStatus, ConfigPush,
    CoverageState, DataQuality, FlowEntry, FlowSnapshot, HelloReq, InterfaceInfo, Label,
    MetricBatch, MetricBatchFrame, MetricKind, MetricSample, MetricUnit, ModuleCapability,
    ModuleConfig, ModuleState, ModuleStatus, NeighborEntry, NodeStatusReport, ObservationPoint,
    RateValue, RatioValue, RouteEntry, SequenceGap, StateValue, TcpStateCount, TelemetryFrame,
    TopologySnapshot, TrafficDelta, TrafficDirection, TrafficSource, WireGuardPeer,
};
use pilotd_proto::validate::{
    validate_flow_snapshot, validate_hello_req, validate_metric_sample, validate_stream_binding,
    validate_telemetry_frame, validate_topology_snapshot, ProtocolError,
};
use pilotd_proto::{FILE_DESCRIPTOR_SET, META_CONN_ID, META_NODE_ID, PROTOCOL_VERSION};
use prost::Message;
use prost_types::FileDescriptorSet;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/proto")
}

fn sample_hello() -> HelloReq {
    HelloReq {
        node_id: "router-main".into(),
        session_id: vec![0x11; 16],
        protocol_version: PROTOCOL_VERSION,
        agent_version: "0.1.0".into(),
        capabilities: vec![
            ModuleCapability {
                module_id: "sys".into(),
                state: ModuleState::Ok as i32,
                min_interval_ms: 1000,
                supports_details: false,
                reason: String::new(),
            },
            ModuleCapability {
                module_id: "ebpf_net".into(),
                state: ModuleState::Unauthorized as i32,
                min_interval_ms: 1000,
                supports_details: false,
                reason: "allow_ebpf_tc=false".into(),
            },
        ],
        config_version: 3,
        last_assigned_seq: 105,
        local_first_seq: 101,
        local_last_seq: 105,
        max_in_flight_batches: 32,
        max_in_flight_bytes: 1024 * 1024,
        hostname: "router-01".into(),
        kernel_release: "7.3.0-arch1-1".into(),
        arch: "x86_64".into(),
        supports_systemd: false,
        supports_process: false,
        supports_terminal: false,
        supports_shell: false,
        supports_dhcp: false,
        supports_system_logs: false,
        supports_users: false,
        supports_dae: false,
        supports_firewall: false,
        supports_disk: false,
        supports_hardware_assets: false,
        supports_ports: false,
        supports_packages: false,
    }
}

fn sample_telemetry_batch() -> TelemetryFrame {
    let ts_ms = 1_798_171_200_123i64;
    TelemetryFrame {
        session_id: vec![0x22; 16],
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq: 42,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: ts_ms,
                samples: vec![
                    // Real zero CPU idle vs NO_DATA probe ratio
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "sys.cpu.softirq_ratio".into(),
                        unit: MetricUnit::Ratio as i32,
                        kind: MetricKind::Gauge as i32,
                        labels: vec![Label {
                            key: "cpu".into(),
                            value: "0".into(),
                        }],
                        covered_duration_ms: Some(1000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(SampleValue::GaugeValue(0.0)),
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "sys.temp".into(),
                        unit: MetricUnit::Millicelsius as i32,
                        kind: MetricKind::Temperature as i32,
                        labels: vec![Label {
                            key: "sensor".into(),
                            value: "cpu_pkg".into(),
                        }],
                        covered_duration_ms: Some(1000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(SampleValue::TempMillicelsius(54_375)),
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "probe.loss".into(),
                        unit: MetricUnit::Ppm as i32,
                        kind: MetricKind::Ratio as i32,
                        labels: vec![Label {
                            key: "target".into(),
                            value: "gw".into(),
                        }],
                        covered_duration_ms: Some(5000),
                        quality: DataQuality::NoData as i32,
                        coverage: CoverageState::Unavailable as i32,
                        value: None,
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "probe.loss.ok".into(),
                        unit: MetricUnit::Ppm as i32,
                        kind: MetricKind::Ratio as i32,
                        labels: vec![Label {
                            key: "target".into(),
                            value: "dns".into(),
                        }],
                        covered_duration_ms: Some(5000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(SampleValue::RatioValue(RatioValue {
                            numerator: 0,
                            denominator: 20,
                            loss_ppm: Some(0),
                        })),
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "net.rx_rate".into(),
                        unit: MetricUnit::BytesPerSec as i32,
                        kind: MetricKind::Rate as i32,
                        labels: vec![Label {
                            key: "iface".into(),
                            value: "eth0".into(),
                        }],
                        covered_duration_ms: Some(1000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(SampleValue::RateValue(RateValue {
                            value_per_sec: 12_500.0,
                            delta: 12_500,
                            peak_per_sec: 18_000.0,
                        })),
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "systemd.unit".into(),
                        unit: MetricUnit::State as i32,
                        kind: MetricKind::State as i32,
                        labels: vec![Label {
                            key: "unit".into(),
                            value: "nftables.service".into(),
                        }],
                        covered_duration_ms: Some(5000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(SampleValue::StateValue(StateValue {
                            current_state: "active".into(),
                            restart_count: 1,
                            state_since_ms: ts_ms - 60_000,
                        })),
                    },
                    MetricSample {
                        collected_at_ms: ts_ms,
                        metric_id: "ebpf.tc.client_bytes".into(),
                        unit: MetricUnit::Bytes as i32,
                        kind: MetricKind::TrafficDelta as i32,
                        labels: vec![],
                        covered_duration_ms: Some(1000),
                        quality: DataQuality::Estimated as i32,
                        coverage: CoverageState::Partial as i32,
                        value: Some(SampleValue::TrafficDelta(TrafficDelta {
                            source: TrafficSource::EbpfTc as i32,
                            observation_point: ObservationPoint::LanIngress as i32,
                            direction: TrafficDirection::Upload as i32,
                            byte_basis: ByteBasis::L2NoFcs as i32,
                            client_ip: vec![10, 0, 0, 2],
                            client_mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01],
                            fwmark: Some(0x10),
                            ctmark: None,
                            cgroup_path: String::new(),
                            domain: String::new(),
                            bytes_delta: 4096,
                            packets_delta: 6,
                            iface: "br-lan".into(),
                            vlan_tagged: false,
                        })),
                    },
                ],
                topologies: vec![TopologySnapshot {
                    collected_at_ms: ts_ms,
                    iface: "wg0".into(),
                    routes: vec![RouteEntry {
                        dst_ip: vec![10, 0, 0, 0],
                        prefix_len: 24,
                        gateway_ip: vec![],
                        out_iface: "br-lan".into(),
                        metric: 100,
                        table_id: 254,
                    }],
                    neighbors: vec![NeighborEntry {
                        ip: vec![0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2],
                        mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x02],
                        iface: "br-lan".into(),
                        state: 2,
                    }],
                    wg_peers: vec![WireGuardPeer {
                        public_key: vec![0x77; 32],
                        endpoint_ip: vec![198, 51, 100, 10],
                        endpoint_port: 51820,
                        latest_handshake_sec: 1_798_171_190,
                        rx_bytes: 1024,
                        tx_bytes: 2048,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }),
        })),
    }
}

fn sample_gap() -> TelemetryFrame {
    TelemetryFrame {
        session_id: vec![0x22; 16],
        body: Some(TelBody::Gap(SequenceGap {
            first_seq: 101,
            last_seq: 120,
            reason: "ring_buffer_evicted".into(),
        })),
    }
}

fn sample_status() -> NodeStatusReport {
    NodeStatusReport {
        reported_at_ms: 1_798_171_205_000,
        config_version: 3,
        modules: vec![ModuleStatus {
            module_id: "conntrack".into(),
            state: ModuleState::PermissionDenied as i32,
            coverage: CoverageState::Partial as i32,
            active_interval_ms: 15_000,
            samples_emitted: 12,
            errors: 0,
            drops: 0,
            kernel_ring_drops: 0,
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            reason: "CAP_NET_ADMIN missing".into(),
        }],
        buffer: Some(BufferStats {
            buffered_batches: 2,
            buffered_bytes: 1024,
            in_flight_batches: 1,
            oldest_batch_age_ms: 350,
            evicted_batches: 20,
            dropped_oversize_samples: 0,
        }),
        active_leases: 1,
    }
}

fn sample_flow_snapshot() -> FlowSnapshot {
    FlowSnapshot {
        session_id: vec![0x22; 16],
        snapshot_id: 7,
        collected_at_ms: 1_798_171_206_000,
        aggregation_coverage: CoverageState::Partial as i32,
        display_truncated: true,
        scan_incomplete: false,
        filter_scope: "ipv4_tcp".into(),
        total_scanned: 2001,
        entries: vec![FlowEntry {
            src_ip: vec![10, 0, 0, 2],
            dst_ip: vec![198, 51, 100, 5],
            src_port: 54321,
            dst_port: 443,
            proto: 6,
            nat_src_ip: vec![192, 0, 2, 1],
            nat_dst_ip: vec![],
            nat_src_port: 40001,
            nat_dst_port: 0,
            tcp_state: "ESTABLISHED".into(),
            fwmark: Some(1),
            ctmark: None,
            packets_orig: 10,
            packets_reply: 8,
            acct_available: false,
            bytes_orig: 0,
            bytes_reply: 0,
        }],
        tcp_state_counts: vec![TcpStateCount {
            state: "ESTABLISHED".into(),
            count: 2001,
        }],
        client_active_flows: vec![ClientActiveFlows {
            client_ip: vec![10, 0, 0, 2],
            active_flows: 42,
            truncated: true,
        }],
    }
}

fn check_no_generated_rs(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_no_generated_rs(&path);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(
                matches!(name, "lib.rs" | "validate.rs" | "dae.rs" | "dae_history.rs"),
                "unexpected generated file in src/: {}",
                path.display()
            );
        }
    }
}

#[test]
fn descriptor_enforces_monitoring_rpcs_reserved_tag_and_no_repo_bindings() {
    let fds = FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).unwrap();
    assert_eq!(fds.file.len(), 1);
    let file = &fds.file[0];
    assert_eq!(file.package(), "pilotd.v1");

    assert_eq!(file.service.len(), 1);
    let svc = &file.service[0];
    assert_eq!(svc.name(), "PilotdService");
    assert_eq!(svc.method.len(), 16);

    let methods: Vec<(&str, bool, bool)> = svc
        .method
        .iter()
        .map(|m| (m.name(), m.client_streaming(), m.server_streaming()))
        .collect();
    assert_eq!(
        methods,
        vec![
            ("ControlStream", true, true),
            ("TelemetryStream", true, true),
            ("FlowStream", true, false),
            ("CpuDetailStream", true, false),
            ("UsersStream", true, true),
            ("DaeStream", true, true),
            ("FirewallStream", true, true),
            ("HardwareAssetsStream", true, true),
            ("PackagesStream", true, true),
            ("PortsStream", true, true),
            ("DiskStream", true, true),
            ("ProcessStream", true, true),
            ("DhcpStream", true, true),
            ("TerminalStream", true, true),
            ("ShellStream", true, true),
            ("SystemdStream", true, true),
        ]
    );

    let tel_msg = file
        .message_type
        .iter()
        .find(|m| m.name() == "TelemetryFrame")
        .unwrap();
    assert!(
        tel_msg
            .reserved_range
            .iter()
            .any(|r| r.start() <= 4 && 4 < r.end()),
        "TelemetryFrame must reserve retired tag 4"
    );

    check_no_generated_rs(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"));
}

#[test]
fn round_trip_config_lease_and_golden_fixtures() {
    let dir = fixture_dir();
    if std::env::var("PILOTD_WRITE_FIXTURES").ok().as_deref() == Some("1") {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("v1_hello_req.bin"), sample_hello().encode_to_vec()).unwrap();
        fs::write(
            dir.join("v1_telemetry_batch.bin"),
            sample_telemetry_batch().encode_to_vec(),
        )
        .unwrap();
        fs::write(
            dir.join("v1_sequence_gap.bin"),
            sample_gap().encode_to_vec(),
        )
        .unwrap();
        fs::write(
            dir.join("v1_node_status.bin"),
            sample_status().encode_to_vec(),
        )
        .unwrap();
        fs::write(
            dir.join("v1_flow_snapshot.bin"),
            sample_flow_snapshot().encode_to_vec(),
        )
        .unwrap();
    }

    let hello_bytes = fs::read(dir.join("v1_hello_req.bin")).unwrap();
    let hello = HelloReq::decode(hello_bytes.as_slice()).unwrap();
    validate_hello_req(&hello).unwrap();
    assert_eq!(hello, sample_hello());

    let tel_bytes = fs::read(dir.join("v1_telemetry_batch.bin")).unwrap();
    let tel = TelemetryFrame::decode(tel_bytes.as_slice()).unwrap();
    validate_telemetry_frame(&tel).unwrap();
    assert_eq!(tel, sample_telemetry_batch());

    let batch = match tel.body.as_ref().unwrap() {
        TelBody::Batch(b) => b.batch.as_ref().unwrap(),
        _ => panic!("expected batch"),
    };
    assert_eq!(batch.samples[0].quality, DataQuality::Ok as i32);
    assert_eq!(batch.samples[0].value, Some(SampleValue::GaugeValue(0.0)));
    assert_eq!(batch.samples[2].quality, DataQuality::NoData as i32);
    assert_eq!(batch.samples[2].value, None);
    assert_eq!(
        batch.samples[1].value,
        Some(SampleValue::TempMillicelsius(54_375))
    );
    assert_eq!(batch.topologies[0].neighbors[0].ip.len(), 16);
    assert_eq!(batch.topologies[0].neighbors[0].mac.len(), 6);
    assert_eq!(batch.topologies[0].wg_peers[0].public_key.len(), 32);

    let gap_bytes = fs::read(dir.join("v1_sequence_gap.bin")).unwrap();
    let gap = TelemetryFrame::decode(gap_bytes.as_slice()).unwrap();
    validate_telemetry_frame(&gap).unwrap();
    assert_eq!(gap, sample_gap());

    let status_bytes = fs::read(dir.join("v1_node_status.bin")).unwrap();
    let status = NodeStatusReport::decode(status_bytes.as_slice()).unwrap();
    assert_eq!(status, sample_status());

    let flow_bytes = fs::read(dir.join("v1_flow_snapshot.bin")).unwrap();
    let flow = FlowSnapshot::decode(flow_bytes.as_slice()).unwrap();
    validate_flow_snapshot(&flow).unwrap();
    assert_eq!(flow, sample_flow_snapshot());

    let push = ConfigPush {
        version: 4,
        modules: vec![ModuleConfig {
            module_id: "sys".into(),
            enabled: true,
            realtime_interval_ms: 0,
            interval_ms: 1000,
            topology_every_n: 10,
            details_allowed: false,
            probe_targets: vec![],
        }],
    };
    let ack = ConfigAck {
        version: 4,
        status: ConfigAckStatus::Clamped as i32,
        effective_modules: push.modules.clone(),
        reason: "clamped to local min_interval_ms".into(),
    };
    assert_eq!(
        ConfigPush::decode(push.encode_to_vec().as_slice()).unwrap(),
        push
    );
    assert_eq!(
        ConfigAck::decode(ack.encode_to_vec().as_slice()).unwrap(),
        ack
    );

    let lease = BoostLease {
        lease_id: "l-1".into(),
        module_id: "net_if".into(),
        interval_ms: 1000,
        ttl_ms: 15_000,
        include_details: false,
    };
    assert_eq!(
        BoostLease::decode(lease.encode_to_vec().as_slice()).unwrap(),
        lease
    );
}

#[test]
fn rejects_unsupported_versions_and_invalid_frames_and_ignores_unknown_fields() {
    for bad_ver in [0, 2, 99] {
        let mut h = sample_hello();
        h.protocol_version = bad_ver;
        assert!(matches!(
            validate_hello_req(&h),
            Err(ProtocolError::UnsupportedProtocolVersion { got, .. }) if got == bad_ver
        ));
    }

    let mut bad_batch = sample_telemetry_batch();
    if let Some(TelBody::Batch(ref mut b)) = bad_batch.body {
        b.seq = 0;
    }
    assert!(validate_telemetry_frame(&bad_batch).is_err());

    let bad_gap = TelemetryFrame {
        session_id: vec![0x22; 16],
        body: Some(TelBody::Gap(SequenceGap {
            first_seq: 10,
            last_seq: 9,
            reason: "inverted".into(),
        })),
    };
    assert!(validate_telemetry_frame(&bad_gap).is_err());

    let empty_body = TelemetryFrame {
        session_id: vec![0x22; 16],
        body: None,
    };
    assert!(validate_telemetry_frame(&empty_body).is_err());

    let bad_session = TelemetryFrame {
        session_id: vec![0x22; 8],
        body: Some(TelBody::Gap(SequenceGap {
            first_seq: 1,
            last_seq: 1,
            reason: String::new(),
        })),
    };
    assert!(validate_telemetry_frame(&bad_session).is_err());

    let bad_ppm = MetricSample {
        collected_at_ms: 1,
        metric_id: "probe.loss".into(),
        unit: MetricUnit::Ppm as i32,
        kind: MetricKind::Ratio as i32,
        labels: vec![],
        covered_duration_ms: Some(1000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(SampleValue::RatioValue(RatioValue {
            numerator: 2,
            denominator: 1,
            loss_ppm: Some(1_000_001),
        })),
    };
    assert!(validate_metric_sample(&bad_ppm).is_err());

    let bad_nodata = MetricSample {
        collected_at_ms: 1,
        metric_id: "probe.loss".into(),
        unit: MetricUnit::Ppm as i32,
        kind: MetricKind::Ratio as i32,
        labels: vec![],
        covered_duration_ms: Some(1000),
        quality: DataQuality::NoData as i32,
        coverage: CoverageState::Unavailable as i32,
        value: Some(SampleValue::GaugeValue(0.0)),
    };
    assert!(validate_metric_sample(&bad_nodata).is_err());

    let mut bad_flow = sample_flow_snapshot();
    bad_flow.entries[0].src_ip = vec![10, 0, 0, 1, 9];
    assert!(validate_flow_snapshot(&bad_flow).is_err());

    let mut bad_port = sample_flow_snapshot();
    bad_port.entries[0].dst_port = 70_000;
    assert!(validate_flow_snapshot(&bad_port).is_err());

    let mut bad_proto = sample_flow_snapshot();
    bad_proto.entries[0].proto = 256;
    assert!(validate_flow_snapshot(&bad_proto).is_err());

    // HelloReq whitespace & seq range edge cases
    let mut ws_hello = sample_hello();
    ws_hello.node_id = " router-main ".into();
    assert!(validate_hello_req(&ws_hello).is_err());

    let mut bad_local_first = sample_hello();
    bad_local_first.local_first_seq = 0;
    bad_local_first.local_last_seq = 5;
    assert!(validate_hello_req(&bad_local_first).is_err());

    let mut bad_local_last = sample_hello();
    bad_local_last.local_last_seq = bad_local_last.last_assigned_seq + 1;
    assert!(validate_hello_req(&bad_local_last).is_err());

    // Telemetry batch must be present
    let none_batch = TelemetryFrame {
        session_id: vec![0x22; 16],
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq: 1,
            batch: None,
        })),
    };
    assert!(validate_telemetry_frame(&none_batch).is_err());

    // Sample quality/value & non-finite float checks
    let mut ok_empty = bad_nodata.clone();
    ok_empty.quality = DataQuality::Ok as i32;
    ok_empty.value = None;
    assert!(validate_metric_sample(&ok_empty).is_err());

    let mut unknown_q = ok_empty.clone();
    unknown_q.quality = 999;
    assert!(validate_metric_sample(&unknown_q).is_err());

    let mut nan_gauge = ok_empty.clone();
    nan_gauge.value = Some(SampleValue::GaugeValue(f64::NAN));
    assert!(validate_metric_sample(&nan_gauge).is_err());

    let mut inf_rate = ok_empty.clone();
    inf_rate.value = Some(SampleValue::RateValue(RateValue {
        value_per_sec: f64::INFINITY,
        delta: 1,
        peak_per_sec: 1.0,
    }));
    assert!(validate_metric_sample(&inf_rate).is_err());

    let mut bad_td = ok_empty;
    bad_td.value = Some(SampleValue::TrafficDelta(TrafficDelta {
        client_ip: vec![1, 2, 3],
        client_mac: vec![0; 6],
        ..Default::default()
    }));
    assert!(validate_metric_sample(&bad_td).is_err());
    bad_td.value = Some(SampleValue::TrafficDelta(TrafficDelta {
        client_ip: vec![10, 0, 0, 1],
        client_mac: vec![0; 5],
        ..Default::default()
    }));
    assert!(validate_metric_sample(&bad_td).is_err());

    // Topology validation negative cases
    let bad_route_topo = TopologySnapshot {
        routes: vec![RouteEntry {
            dst_ip: vec![10, 0, 0, 0],
            prefix_len: 33,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(validate_topology_snapshot(&bad_route_topo).is_err());

    let bad_wg_topo = TopologySnapshot {
        wg_peers: vec![WireGuardPeer {
            public_key: vec![1; 31],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(validate_topology_snapshot(&bad_wg_topo).is_err());

    let bad_mac_topo = TopologySnapshot {
        neighbors: vec![NeighborEntry {
            ip: vec![10, 0, 0, 2],
            mac: vec![1, 2, 3],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(validate_topology_snapshot(&bad_mac_topo).is_err());

    let bad_chunk_topo = TopologySnapshot {
        chunk_index: 2,
        chunk_total: 2,
        ..Default::default()
    };
    assert!(validate_topology_snapshot(&bad_chunk_topo).is_err());

    let bad_iface_mac = TopologySnapshot {
        interfaces: vec![InterfaceInfo {
            name: "eth0".into(),
            mac: vec![1, 2, 3],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(validate_topology_snapshot(&bad_iface_mac).is_err());

    // Metadata binding validation
    let mut meta = tonic::metadata::MetadataMap::new();
    assert!(validate_stream_binding(&meta).is_err());
    meta.insert(META_NODE_ID, "n1".parse().unwrap());
    assert!(validate_stream_binding(&meta).is_err());
    meta.insert(META_CONN_ID, "n1-1".parse().unwrap());
    let binding = validate_stream_binding(&meta).unwrap();
    assert_eq!(binding.node_id, "n1");
    assert_eq!(binding.conn_id, "n1-1");

    // Forward compatibility: append unknown proto3 varint field tag 99 (wire type 0 => (99<<3)|0 = 792)
    let mut bytes = sample_hello().encode_to_vec();
    bytes.extend_from_slice(&[0x98, 0x06, 0x2a]);
    let decoded = HelloReq::decode(bytes.as_slice()).unwrap();
    validate_hello_req(&decoded).unwrap();
    assert_eq!(decoded, sample_hello());
}
