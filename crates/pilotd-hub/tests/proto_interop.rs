use std::time::Duration;

use pilotd_agent::transport::AgentGrpcClient;
use pilotd_hub::auth::{StreamRegistry, TokenStore};
use pilotd_hub::grpc::PilotdGrpcService;
use pilotd_hub::storage::HubDb;
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, ControlPing, CoverageState, ErrorCode, FlowSnapshot, HelloReq, MetricBatch,
    MetricBatchFrame, SequenceGap, TelemetryFrame,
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
) {
    let dir = std::env::temp_dir().join(format!("pilotd-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("interop.db");
    let db = HubDb::open(&db_path, "NORMAL").unwrap();
    let tokens = TokenStore::new(db, StreamRegistry::default());
    let issued = tokens.issue("node-interop-1", "test", None).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = PilotdGrpcService::new(tokens).into_server();
    let handle = tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(svc)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    (format!("http://{addr}"), issued.token, dir, handle)
}

#[tokio::test]
async fn three_rpcs_binding_version_rejection_and_flow_ack_on_close() {
    let (url, token, tmp_dir, server) = spawn_minimal_hub().await;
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
                    created_at_ms: 1000,
                    samples: vec![],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let ack1 = tel_in.message().await.unwrap().unwrap();
    assert_eq!(ack1.acked_seq, 1);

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
