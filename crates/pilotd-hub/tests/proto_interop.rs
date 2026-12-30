use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pilotd_agent::transport::AgentGrpcClient;
use pilotd_hub::auth::{StreamRegistry, TokenStore};
use pilotd_hub::grpc::PilotdGrpcService;
use pilotd_hub::ingest::{IngestConfig, IngestService};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{LeaseConfig, LeaseDemand, LeaseManager, RealtimeStore};
use pilotd_hub::storage::HubDb;
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    metric_sample, AgentControl, ControlPing, CoverageState, CpuCoreSample, CpuDetailSnapshot,
    DataQuality, ErrorCode, FlowSnapshot, HelloReq, Label, LeaseAck, MetricBatch, MetricBatchFrame,
    MetricKind, MetricSample, MetricUnit, ModuleCapability, ModuleState, SequenceGap,
    TelemetryFrame,
};
use pilotd_proto::PROTOCOL_VERSION;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Server};
use tonic::Code;

async fn spawn_minimal_hub() -> (
    String,
    String,
    std::path::PathBuf,
    tokio::task::JoinHandle<()>,
    HubDb,
    LeaseManager,
    RealtimeStore,
) {
    let dir = std::env::temp_dir().join(format!("pilotd-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("interop.db");
    let db = HubDb::open(&db_path, "NORMAL").unwrap();
    let tokens = TokenStore::new(db.clone(), StreamRegistry::default());
    let issued = tokens.issue("node-interop-1", "test", None).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let realtime = RealtimeStore::default();
    let nodes = NodeRegistry::default();
    let leases = LeaseManager::new(LeaseConfig::default(), nodes.clone(), realtime.clone());
    let ingest_config = IngestConfig {
        flush_interval_ms: 50,
        ..Default::default()
    };
    let ingest = IngestService::start(db.clone(), realtime.clone(), nodes.clone(), ingest_config);
    let svc = PilotdGrpcService::with_services_and_leases(
        tokens,
        ingest,
        realtime.clone(),
        nodes,
        leases.clone(),
    )
    .into_server();
    let handle = tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(svc)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    (
        format!("http://{addr}"),
        issued.token,
        dir,
        handle,
        db,
        leases,
        realtime,
    )
}

#[tokio::test]
async fn monitoring_stream_binding_ack_and_cpu_detail_lifecycle() {
    let (url, token, tmp_dir, server, db, leases, realtime) = spawn_minimal_hub().await;
    let node_id = "node-interop-1";
    let channel = Channel::from_shared(url).unwrap().connect().await.unwrap();
    let mut client = AgentGrpcClient::new(channel, "node-interop-1", Some(token));

    // 1. Reject unsupported protocol version on ControlStream with ErrorNotice.
    let (bad_tx, bad_rx) = mpsc::channel(4);
    bad_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: "node-interop-1".into(),
                session_id: vec![0x01; 16],
                protocol_version: 99,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    drop(bad_tx);
    let mut bad_in = client.open_control_stream(bad_rx).await.unwrap();
    let notice = bad_in.message().await.unwrap().unwrap();
    match notice.body {
        Some(HubCtrlBody::Error(e)) => {
            assert_eq!(e.code, ErrorCode::UnsupportedProtocolVersion as i32);
            assert_eq!(e.min_supported_protocol_version, 1);
            assert_eq!(e.max_supported_protocol_version, 1);
        }
        other => panic!("expected ErrorNotice, got {other:?}"),
    }
    let err = bad_in.message().await.unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition);

    // 2. Reject unbound x-conn-id on TelemetryStream.
    let (_un_tx, un_rx) = mpsc::channel(4);
    let un_err = client
        .open_telemetry_stream("bogus-conn", un_rx)
        .await
        .unwrap_err();
    assert_eq!(un_err.code(), Code::Unauthenticated);
    let cpu_err = client
        .send_cpu_detail_stream("bogus-conn", tokio_stream::empty())
        .await
        .unwrap_err();
    assert_eq!(cpu_err.code(), Code::Unauthenticated);

    // 3. Valid ControlStream handshake -> conn_id.
    let (ctrl_tx, ctrl_rx) = mpsc::channel(8);
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: "node-interop-1".into(),
                session_id: vec![0x33; 16],
                protocol_version: PROTOCOL_VERSION,
                max_in_flight_batches: 32,
                max_in_flight_bytes: 1024 * 1024,
                capabilities: vec![ModuleCapability {
                    module_id: "sys".into(),
                    state: ModuleState::Ok as i32,
                    min_interval_ms: 1000,
                    supports_details: true,
                    reason: String::new(),
                }],
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let mut ctrl_in = client.open_control_stream(ctrl_rx).await.unwrap();
    let ack = match ctrl_in.message().await.unwrap().unwrap().body {
        Some(HubCtrlBody::HelloAck(a)) => a,
        other => panic!("expected HelloAck, got {other:?}"),
    };
    assert_eq!(ack.protocol_version, PROTOCOL_VERSION);
    assert!(
        !ack.supports_systemd && !ack.supports_system_logs,
        "legacy agents do not negotiate service access"
    );
    assert!(!ack.supports_users);
    assert!(!ack.supports_dae);
    assert!(!ack.supports_firewall);
    assert!(!ack.supports_disk);
    assert!(!ack.supports_hardware_assets);
    assert!(!ack.supports_ports);
    assert!(!ack.supports_packages);
    assert!(!ack.supports_dhcp, "legacy agents do not negotiate DHCP");
    let conn_id = ack.conn_id;

    // Ping/pong round-trip on ControlStream.
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Ping(ControlPing {
                id: 7,
                sent_ns: 12345,
            })),
        })
        .await
        .unwrap();
    match ctrl_in.message().await.unwrap().unwrap().body {
        Some(HubCtrlBody::Pong(p)) => assert_eq!(p.id, 7),
        other => panic!("expected Pong, got {other:?}"),
    }

    // 4. TelemetryStream batch + gap cumulative ACK.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let (tel_tx, tel_rx) = mpsc::channel(8);
    let mut tel_in = client
        .open_telemetry_stream(&conn_id, tel_rx)
        .await
        .unwrap();
    tel_tx
        .send(TelemetryFrame {
            session_id: vec![0x33; 16],
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 1,
                batch: Some(MetricBatch {
                    history_only: false,
                    peer_windows: Vec::new(),
                    created_at_ms: now,
                    samples: vec![MetricSample {
                        collected_at_ms: now,
                        metric_id: "sys.cpu.utilization".into(),
                        unit: MetricUnit::Percent as i32,
                        kind: MetricKind::Gauge as i32,
                        quality: DataQuality::Ok as i32,
                        labels: vec![Label {
                            key: "cpu".into(),
                            value: "cpu0".into(),
                        }],
                        covered_duration_ms: Some(1000),
                        coverage: CoverageState::Full as i32,
                        value: Some(metric_sample::Value::GaugeValue(24.0)),
                    }],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let ack1 = tel_in.message().await.unwrap().unwrap();
    assert_eq!(ack1.acked_seq, 1);
    assert!(db
        .query_metrics_10s(
            node_id,
            "sys.cpu.utilization",
            None,
            now - 20_000,
            now + 20_000
        )
        .unwrap()
        .is_empty());
    assert_eq!(realtime.total_points(), 0);

    tel_tx
        .send(TelemetryFrame {
            session_id: vec![0x33; 16],
            body: Some(TelBody::Gap(SequenceGap {
                first_seq: 2,
                last_seq: 5,
                reason: "test_gap".into(),
            })),
        })
        .await
        .unwrap();
    let ack2 = tel_in.message().await.unwrap().unwrap();
    assert_eq!(ack2.acked_seq, 5);
    drop(tel_tx);

    let cpu_sub = leases.next_subscriber_id();
    let duplicate = leases.next_subscriber_id();
    let conntrack_sub = leases.next_subscriber_id();
    let cpu_demand = LeaseDemand {
        node_id: node_id.into(),
        module_id: "sys".into(),
        interval_ms: 1000,
        include_details: true,
    };
    leases.set_subscription(
        conntrack_sub,
        vec![LeaseDemand {
            module_id: "conntrack".into(),
            ..cpu_demand.clone()
        }],
    );
    leases.set_subscription(cpu_sub, vec![cpu_demand.clone()]);
    leases.set_subscription(duplicate, vec![cpu_demand.clone()]);
    let active = leases.active_for_node(node_id);
    assert_eq!(active.len(), 2);
    let cpu_lease = active
        .iter()
        .find(|lease| lease.module_id == "sys")
        .unwrap();
    assert_eq!(cpu_lease.subscriber_count, 2);
    let lease_id = cpu_lease.lease_id.clone();
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::LeaseAck(LeaseAck {
                lease_id: lease_id.clone(),
                accepted: true,
                effective_interval_ms: 1000,
                effective_ttl_ms: 15000,
                effective_include_details: true,
                reason: String::new(),
            })),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !leases
            .active_for_node(node_id)
            .iter()
            .any(|lease| lease.module_id == "sys" && lease.effective_include_details)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let snapshot = CpuDetailSnapshot {
        lease_id,
        collected_at_ms: now,
        cores: vec![CpuCoreSample {
            cpu: 0,
            utilization_pct: Some(24.0),
            ..Default::default()
        }],
    };
    let ack = client
        .send_cpu_detail_stream(
            &conn_id,
            tokio_stream::iter([snapshot.clone(), snapshot.clone()]),
        )
        .await
        .unwrap();
    assert_eq!(ack.received_snapshots, 1);
    assert!(realtime.estimated_memory_bytes() > 0);
    leases.remove_subscriber(duplicate);
    assert!(realtime.estimated_memory_bytes() > 0);
    leases.remove_subscriber(cpu_sub);
    assert_eq!(realtime.estimated_memory_bytes(), 0);
    assert!(leases.has_details_subscriber(node_id));
    leases.set_subscription(cpu_sub, vec![cpu_demand]);
    let ack = client
        .send_cpu_detail_stream(&conn_id, tokio_stream::once(snapshot))
        .await
        .unwrap();
    assert_eq!(ack.received_snapshots, 0);
    assert_eq!(realtime.estimated_memory_bytes(), 0);

    // 5. FlowStream responds strictly when client stream closes.
    let (flow_tx, flow_rx) = mpsc::channel(4);
    let mut flow_client = client.clone();
    let cid = conn_id.clone();
    let flow_task = tokio::spawn(async move { flow_client.send_flow_stream(&cid, flow_rx).await });
    flow_tx
        .send(FlowSnapshot {
            session_id: vec![0x33; 16],
            snapshot_id: 1,
            collected_at_ms: 2000,
            aggregation_coverage: CoverageState::Full as i32,
            ..Default::default()
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !flow_task.is_finished(),
        "FlowStreamAck must wait for stream end"
    );
    drop(flow_tx);
    let flow_ack = flow_task.await.unwrap().unwrap();
    assert_eq!(flow_ack.received_snapshots, 1);
    assert!(flow_ack.received_bytes > 0);

    drop(ctrl_tx);
    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
