use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_agent::config::{
    AgentConfig, CollectorSection, HubLinkConfig, LimitsConfig, NodeConfig, PolicyConfig,
    RuntimeConfig, TransportBufferConfig,
};
use pilotd_agent::scheduler::CollectedBatch;
use pilotd_agent::transport::buffer::{BackfillRateLimiter, BatchAggregator, TelemetryRingBuffer};
use pilotd_agent::transport::TransportRunner;
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::pilotd_service_server::{PilotdService, PilotdServiceServer};
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, CoverageState, DataQuality, FlowSnapshot, FlowStreamAck, HelloAck, HubControl,
    Label, MetricAck, MetricBatch, MetricKind, MetricSample, MetricUnit, RouteEntry,
    TelemetryFrame, TopologySnapshot,
};
use prost::Message;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tonic::transport::Server;
use tonic::{Request, Response, Status, Streaming};

fn make_sample(ts_ms: i64, metric_id: &str, pad: usize) -> MetricSample {
    let labels = if pad > 0 {
        vec![Label {
            key: "pad".into(),
            value: "x".repeat(pad),
        }]
    } else {
        vec![]
    };
    MetricSample {
        collected_at_ms: ts_ms,
        metric_id: metric_id.into(),
        unit: MetricUnit::Count as i32,
        kind: MetricKind::Gauge as i32,
        labels,
        covered_duration_ms: Some(1_000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(Value::GaugeValue(1.0)),
    }
}

fn make_batch(ts_ms: i64, pad: usize) -> MetricBatch {
    MetricBatch {
        history_only: false,
        peer_windows: Vec::new(),
        created_at_ms: ts_ms,
        samples: vec![make_sample(ts_ms, "sys.cpu.utilization", pad)],
        topologies: vec![],
    }
}

#[test]
fn aggregator_flushes_on_count_bytes_window_drops_oversize_and_splits_topology() {
    let cfg = TransportBufferConfig {
        flush_window_ms: 50,
        max_samples_per_batch: 3,
        max_batch_bytes: 1024,
        ..TransportBufferConfig::default()
    };
    let mut agg = BatchAggregator::new(&cfg);
    assert!(
        agg.deadline().is_none(),
        "idle aggregator must not arm timer"
    );

    let t0 = tokio::time::Instant::now();
    // 1 sample -> stays staged with deadline armed.
    let out = agg.push_collected(vec![make_sample(1_000, "m1", 0)], vec![], t0);
    assert!(out.is_empty());
    assert!(agg.deadline().is_some());

    // 2 more samples -> hits count=3 flush immediately.
    let out = agg.push_collected(
        vec![make_sample(1_001, "m2", 0), make_sample(1_002, "m3", 0)],
        vec![],
        t0,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].samples.len(), 3);
    assert!(agg.deadline().is_none());

    // Byte trigger: two 450-byte samples exceed 1024? No, three 450-byte samples trigger split.
    let out = agg.push_collected(
        vec![
            make_sample(1_010, "b1", 450),
            make_sample(1_011, "b2", 450),
            make_sample(1_012, "b3", 450),
        ],
        vec![],
        t0,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].samples.len(), 2);
    assert!(agg.flush_if_due(t0 + Duration::from_millis(10)).is_none());
    let flushed = agg
        .flush_if_due(t0 + Duration::from_millis(60))
        .expect("window flush");
    assert_eq!(flushed.samples.len(), 1);

    // Oversize indivisible sample dropped before seq assignment & counted.
    let out = agg.push_collected(vec![make_sample(2_000, "huge", 1_500)], vec![], t0);
    assert!(out.is_empty());
    assert_eq!(agg.dropped_oversize_samples(), 1);
    assert!(agg.is_empty());

    // Large topology snapshot split into <= max_batch_bytes batches.
    let routes: Vec<RouteEntry> = (0..120)
        .map(|i| RouteEntry {
            dst_ip: vec![10, 0, (i / 256) as u8, (i % 256) as u8],
            prefix_len: 32,
            gateway_ip: vec![10, 0, 0, 1],
            out_iface: "eth0".into(),
            metric: 100,
            table_id: 254,
        })
        .collect();
    let topo = TopologySnapshot {
        collected_at_ms: 3_000,
        iface: "eth0".into(),
        routes,
        neighbors: vec![],
        wg_peers: vec![],
        ..Default::default()
    };
    let mut batches = agg.push_collected(vec![], vec![topo], t0);
    if let Some(last) = agg.flush_now() {
        batches.push(last);
    }
    assert!(
        batches.len() > 1,
        "large topology must split across batches"
    );
    let total_routes: usize = batches
        .iter()
        .flat_map(|b| &b.topologies)
        .map(|t| t.routes.len())
        .sum();
    assert_eq!(total_routes, 120);
    for b in &batches {
        assert!(
            b.encoded_len() + 36 <= cfg.max_batch_bytes,
            "encoded chunk {} exceeded {}",
            b.encoded_len() + 36,
            cfg.max_batch_bytes
        );
    }
}

#[test]
fn ring_buffer_reconciles_eviction_101_200_against_hub_120_and_enforces_dual_window() {
    let sess = vec![0xAA; 16];
    let mut buf = TelemetryRingBuffer::new(1024 * 1024, 100);

    // Push 1..=200 (cap=100 -> evicts 1..=100, then push 101..=200).
    // First simulate Hub already acked 100, then evict 101..=200 while keeping 201..=210.
    for i in 1..=100 {
        buf.push_batch(make_batch(i * 1000, 10));
    }
    buf.apply_ack(100);
    assert!(buf.is_empty());

    // Fill 101..=200 (100 batches), then push 201..=300 (evicts 101..=200!).
    for i in 101..=200 {
        let out = buf.push_batch(make_batch(i * 1000, 10));
        assert_eq!(out.evicted_count, 0);
    }
    for i in 201..=300 {
        let out = buf.push_batch(make_batch(i * 1000, 10));
        assert_eq!(out.evicted_count, 1);
    }
    assert_eq!(buf.pending_gap().unwrap().first_seq, 101);
    assert_eq!(buf.pending_gap().unwrap().last_seq, 200);
    assert_eq!(buf.local_first_seq(), 201);
    assert_eq!(buf.local_last_seq(), 300);

    // Reconnect discovers Hub actually committed through 120 -> ONLY declare 121..=200.
    let rec = buf.reconcile_on_handshake(120);
    assert!(!rec.regression_detected);
    let mut sent_gap_up_to = 0;
    let gap_frame = buf
        .next_gap_frame(&sess, &mut sent_gap_up_to)
        .expect("gap frame must be emitted");
    match gap_frame.body {
        Some(TelBody::Gap(g)) => {
            assert_eq!(g.first_seq, 121);
            assert_eq!(g.last_seq, 200);
        }
        other => panic!("expected Gap, got {other:?}"),
    }

    // Gap must NOT consume ordinary in-flight batch window (in_flight == 0).
    assert_eq!(buf.in_flight_usage(), (0, 0));

    // Gap must stay retained until cumulative ACK >= 200.
    buf.apply_ack(199);
    assert!(buf.pending_gap().is_some());
    assert_eq!(buf.pending_gap().unwrap().first_seq, 200);

    // First batch after gap is strictly seq=201, enforcing byte window even with large batch window.
    let b201 = buf
        .next_batch_frame(&sess, 32, 180)
        .expect("first batch allowed even if > byte window");
    let seq201 = match b201.body {
        Some(TelBody::Batch(bf)) => bf.seq,
        other => panic!("expected Batch, got {other:?}"),
    };
    assert_eq!(seq201, 201);
    // Second batch blocked by byte window while 201 is in-flight.
    assert!(buf.next_batch_frame(&sess, 32, 180).is_none());

    buf.apply_ack(201);
    assert!(buf.pending_gap().is_none());
    let b202 = buf.next_batch_frame(&sess, 32, 1024 * 1024).unwrap();
    assert!(matches!(b202.body, Some(TelBody::Batch(bf)) if bf.seq == 202));
}

#[test]
fn ring_buffer_byte_cap_in_flight_eviction_and_hub_progress_regression() {
    let sess = vec![0xBB; 16];
    let mut buf = TelemetryRingBuffer::new(1024, 100);

    let o1 = buf.push_batch(make_batch(1_000, 300));
    assert_eq!(o1.assigned_seq, Some(1));
    let _f1 = buf.next_batch_frame(&sess, 10, 1024).unwrap();
    let _o2 = buf.push_batch(make_batch(2_000, 300));
    // Third 300B+ batch exceeds 1024B cap and evicts in-flight seq=1!
    let o3 = buf.push_batch(make_batch(3_000, 300));
    assert_eq!(o3.evicted_count, 1);
    assert!(o3.evicted_in_flight);
    assert!(buf.queued_bytes() <= 1024);

    // Simulate Hub previously committed 50, now regresses to 20 after crash/rollback.
    let mut reg_buf = TelemetryRingBuffer::new(64 * 1024, 100);
    for i in 1..=60 {
        reg_buf.push_batch(make_batch(i * 1000, 10));
    }
    reg_buf.apply_ack(50);
    assert_eq!(reg_buf.local_first_seq(), 51);

    let rec = reg_buf.reconcile_on_handshake(20);
    assert!(rec.regression_detected);
    assert!(rec.alert.unwrap().contains("21..=50"));
    assert_eq!(reg_buf.hub_regression_events(), 1);
    let mut sent_gap_up_to = 0;
    let gf = reg_buf.next_gap_frame(&sess, &mut sent_gap_up_to).unwrap();
    match gf.body {
        Some(TelBody::Gap(g)) => {
            assert_eq!(g.first_seq, 21);
            assert_eq!(g.last_seq, 50);
            assert_eq!(g.reason, "hub_progress_regression");
        }
        other => panic!("expected regression gap, got {other:?}"),
    }
    // Subsequently replays 51 in order and accepts ACKs moving back up past 20.
    let b51 = reg_buf.next_batch_frame(&sess, 32, 64 * 1024).unwrap();
    assert!(matches!(b51.body, Some(TelBody::Batch(bf)) if bf.seq == 51));
    reg_buf.apply_ack(51);
    assert_eq!(reg_buf.acked_seq(), 51);
    assert!(reg_buf.pending_gap().is_none());
}

#[test]
fn backfill_rate_limiter_enforces_configured_batches_per_sec() {
    let mut limiter = BackfillRateLimiter::new(20);
    let start = Instant::now();
    let mut allowed = 0u32;
    let mut t = start;
    while t.duration_since(start) < Duration::from_millis(500) {
        if limiter.try_acquire(t) {
            allowed += 1;
        }
        t += Duration::from_millis(5);
    }
    // Over 0.5s at 20/s with initial burst <= 4: expect ~13-14 batches, never unbounded.
    assert!(
        (10..=16).contains(&allowed),
        "expected ~13-14 batches in 500ms at 20/s, got {allowed}"
    );
}

#[derive(Default)]
struct MockCapture {
    hellos: Mutex<Vec<(Vec<u8>, u64, u64)>>,
    gaps: Mutex<Vec<(u64, u64, String)>>,
    seqs: Mutex<Vec<u64>>,
    conn_counter: AtomicU64,
    forced_ack: AtomicU64,
}

#[derive(Clone)]
struct MockHub {
    cap: Arc<MockCapture>,
    hold_acks: Arc<tokio::sync::Notify>,
    stall_acks: Arc<std::sync::atomic::AtomicBool>,
}

#[tonic::async_trait]
impl PilotdService for MockHub {
    type FirewallStreamStream = Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::FirewallRequest, Status>>
                + Send,
        >,
    >;

    async fn firewall_stream(
        &self,
        _request: Request<tonic::Streaming<pilotd_proto::v1::FirewallResponse>>,
    ) -> Result<Response<Self::FirewallStreamStream>, Status> {
        panic!("agent must not open firewall stream without negotiation");
    }

    type DaeStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::DaeRequest, Status>> + Send>,
    >;

    async fn dae_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::DaeResponse>>,
    ) -> Result<Response<Self::DaeStreamStream>, Status> {
        panic!("agent must not open dae stream without negotiation");
    }

    type ProcessStreamStream = Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::ProcessRequest, Status>>
                + Send,
        >,
    >;

    async fn process_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::ProcessResponse>>,
    ) -> Result<Response<Self::ProcessStreamStream>, Status> {
        panic!("agent must not open process stream without negotiation");
    }

    type DhcpStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::DhcpRequest, Status>> + Send>,
    >;

    async fn dhcp_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::DhcpResponse>>,
    ) -> Result<Response<Self::DhcpStreamStream>, Status> {
        panic!("agent must not open dhcp stream without negotiation");
    }

    type DiskStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::DiskRequest, Status>> + Send>,
    >;

    async fn disk_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::DiskResponse>>,
    ) -> Result<Response<Self::DiskStreamStream>, Status> {
        panic!("agent must not open disk stream without negotiation");
    }

    type HardwareAssetsStreamStream = Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::HardwareAssetsRequest, Status>>
                + Send,
        >,
    >;

    async fn hardware_assets_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::HardwareAssetsResponse>>,
    ) -> Result<Response<Self::HardwareAssetsStreamStream>, Status> {
        panic!("agent must not open hardware_assets stream without negotiation");
    }

    type PortsStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::PortsRequest, Status>> + Send>,
    >;

    async fn ports_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::PortsResponse>>,
    ) -> Result<Response<Self::PortsStreamStream>, Status> {
        panic!("agent must not open ports stream without negotiation");
    }

    type PackagesStreamStream = Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::PackagesRequest, Status>>
                + Send,
        >,
    >;

    async fn packages_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::PackagesResponse>>,
    ) -> Result<Response<Self::PackagesStreamStream>, Status> {
        panic!("agent must not open packages stream without negotiation");
    }

    type UsersStreamStream = Pin<
        Box<dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::UsersRequest, Status>> + Send>,
    >;

    async fn users_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::UsersResponse>>,
    ) -> Result<Response<Self::UsersStreamStream>, Status> {
        panic!("agent must not open users stream without negotiation");
    }

    type TerminalStreamStream =
        tokio_stream::wrappers::ReceiverStream<Result<pilotd_proto::v1::SshFrame, Status>>;
    async fn terminal_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::SshFrame>>,
    ) -> Result<Response<Self::TerminalStreamStream>, Status> {
        panic!("agent must not open terminal stream without negotiation");
    }

    type ShellStreamStream =
        tokio_stream::wrappers::ReceiverStream<Result<pilotd_proto::v1::ShellFrame, Status>>;
    async fn shell_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::ShellFrame>>,
    ) -> Result<Response<Self::ShellStreamStream>, Status> {
        panic!("agent must not open shell stream without negotiation");
    }

    type SystemdStreamStream = Pin<
        Box<
            dyn tokio_stream::Stream<Item = Result<pilotd_proto::v1::SystemdRequest, Status>>
                + Send,
        >,
    >;

    async fn systemd_stream(
        &self,
        _: Request<Streaming<pilotd_proto::v1::SystemdResponse>>,
    ) -> Result<Response<Self::SystemdStreamStream>, Status> {
        panic!("agent must not open systemd stream without negotiation");
    }

    type ControlStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<HubControl, Status>> + Send>>;
    type TelemetryStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<MetricAck, Status>> + Send>>;

    async fn control_stream(
        &self,
        request: Request<Streaming<AgentControl>>,
    ) -> Result<Response<Self::ControlStreamStream>, Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(16);
        let cap = self.cap.clone();
        tokio::spawn(async move {
            while let Some(Ok(msg)) = inbound.next().await {
                if let Some(AgentCtrlBody::Hello(h)) = msg.body {
                    let cid = cap.conn_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    cap.hellos.lock().unwrap().push((
                        h.session_id,
                        h.local_first_seq,
                        h.local_last_seq,
                    ));
                    let acked = cap.forced_ack.load(Ordering::SeqCst);
                    let _ = tx
                        .send(Ok(HubControl {
                            body: Some(HubCtrlBody::HelloAck(HelloAck {
                                supports_realtime_metrics: true,
                                conn_id: format!("c-{cid}"),
                                acked_seq: acked,
                                negotiated_in_flight_batches: h.max_in_flight_batches.clamp(1, 32),
                                negotiated_in_flight_bytes: h
                                    .max_in_flight_bytes
                                    .clamp(64 * 1024, 1024 * 1024),
                                protocol_version: 1,
                                server_time_ms: 0,
                                resync_required: false,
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
                            })),
                        }))
                        .await;
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn telemetry_stream(
        &self,
        request: Request<Streaming<TelemetryFrame>>,
    ) -> Result<Response<Self::TelemetryStreamStream>, Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(64);
        let cap = self.cap.clone();
        let hold = self.hold_acks.clone();
        let stall = self.stall_acks.clone();
        tokio::spawn(async move {
            while let Some(Ok(frame)) = inbound.next().await {
                let sid = frame.session_id.clone();
                let seq = match frame.body {
                    Some(TelBody::Gap(g)) => {
                        let last = g.last_seq;
                        cap.gaps
                            .lock()
                            .unwrap()
                            .push((g.first_seq, g.last_seq, g.reason));
                        last
                    }
                    Some(TelBody::Batch(bf)) => {
                        cap.seqs.lock().unwrap().push(bf.seq);
                        bf.seq
                    }
                    Some(TelBody::Realtime(_)) | None => continue,
                };
                if stall.load(Ordering::SeqCst) {
                    hold.notified().await;
                    continue;
                }
                cap.forced_ack.fetch_max(seq, Ordering::SeqCst);
                let _ = tx
                    .send(Ok(MetricAck {
                        session_id: sid,
                        acked_seq: cap.forced_ack.load(Ordering::SeqCst),
                    }))
                    .await;
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn flow_stream(
        &self,
        _request: Request<Streaming<FlowSnapshot>>,
    ) -> Result<Response<FlowStreamAck>, Status> {
        Ok(Response::new(FlowStreamAck::default()))
    }

    async fn cpu_detail_stream(
        &self,
        _request: Request<Streaming<pilotd_proto::v1::CpuDetailSnapshot>>,
    ) -> Result<Response<pilotd_proto::v1::CpuDetailStreamAck>, Status> {
        Err(Status::unimplemented("mock uses the legacy streams"))
    }
}

#[tokio::test]
async fn transport_runner_reconnects_same_session_on_inflight_eviction() {
    let cap = Arc::new(MockCapture::default());
    let hold = Arc::new(tokio::sync::Notify::new());
    let stall = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let svc = PilotdServiceServer::new(MockHub {
        cap: cap.clone(),
        hold_acks: hold.clone(),
        stall_acks: stall.clone(),
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(svc)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });

    let dir = std::env::temp_dir().join(format!("pilotd-i15-mock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tok_file = dir.join("token");
    std::fs::write(&tok_file, "test-tok\n").unwrap();
    let uds_path = dir.join("hub.sock");

    // Note: use a small real UDS server to avoid TLS setup boilerplate.
    drop(srv);
    let uds_listener = tokio::net::UnixListener::bind(&uds_path).unwrap();
    let svc2 = PilotdServiceServer::new(MockHub {
        cap: cap.clone(),
        hold_acks: hold.clone(),
        stall_acks: stall.clone(),
    });
    let uds_srv = tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(svc2)
            .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(
                uds_listener,
            ))
            .await;
    });
    let _ = addr;

    let cfg = AgentConfig {
        systemd: Default::default(),
        process: Default::default(),
        packages: Default::default(),
        dae: Default::default(),
        node: NodeConfig {
            node_id: "n-evict".into(),
            state_dir: dir.join("state"),
        },
        hub: HubLinkConfig {
            transport: "uds".into(),
            uds_path: Some(uds_path),
            url: None,
            ca_cert: None,
            server_name: None,
            token_file: Some(tok_file),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        policy: PolicyConfig::default(),
        limits: LimitsConfig::default(),
        probe: Default::default(),
        ebpf: Default::default(),
        collector: CollectorSection::default(),
        transport: TransportBufferConfig {
            flush_window_ms: 20,
            max_samples_per_batch: 1,
            max_batch_bytes: 4096,
            ring_buffer_bytes: 64 * 1024,
            max_buffered_batches: 3,
            max_in_flight_batches: 2,
            max_in_flight_bytes: 64 * 1024,
            backfill_max_batches_per_sec: 20,
            reconnect_backoff_min_ms: 50,
            reconnect_backoff_max_ms: 200,
        },
        runtime: RuntimeConfig::default(),
    };

    let (sample_tx, sample_rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let runner = TransportRunner::start(cfg, vec![], Arc::new(Vec::new), sample_rx, cancel.clone());

    // Wait for initial connection.
    for _ in 0..50 {
        if runner.status().connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(runner.status().connected);

    // Send 5 batches while ACKs are stalled -> seq 1..2 are in-flight, batch 4 & 5 evict in-flight seq=1..2!
    for i in 1..=5 {
        sample_tx
            .send(CollectedBatch {
                delivery: pilotd_agent::scheduler::Delivery::Regular,
                peer_windows: Vec::new(),
                module_id: "sys".into(),
                collected_at_ms: i * 1_000,
                samples: vec![make_sample(i * 1_000, "sys.cpu.utilization", 0)],
                topologies: vec![],
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Release ACKs after reconnect triggers.
    tokio::time::sleep(Duration::from_millis(200)).await;
    stall.store(false, Ordering::SeqCst);
    hold.notify_waiters();

    for _ in 0..100 {
        if !cap.gaps.lock().unwrap().is_empty() && runner.status().acked_seq >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let hellos = cap.hellos.lock().unwrap().clone();
    assert!(hellos.len() >= 2, "in-flight eviction must reconnect");
    assert_eq!(
        hellos[0].0, hellos[1].0,
        "reconnect must keep exact same process session_id"
    );
    let gaps = cap.gaps.lock().unwrap().clone();
    assert!(
        !gaps.is_empty(),
        "evicted prefix gap must be declared on reconnect"
    );
    assert!(runner.status().acked_seq >= 5);
    assert!(runner.status().evicted_batches >= 2);

    cancel.cancel();
    runner.join().await;
    uds_srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peer_batches_split_without_losing_pairs_or_multiplying_coverage() {
    use pilotd_proto::v1::{LanPeerDelta, LanPeerWindow};
    let mut agg = BatchAggregator::new(&TransportBufferConfig {
        max_batch_bytes: 1024,
        ..Default::default()
    });
    let window = LanPeerWindow {
        scope: "lan".into(),
        collected_at_ms: 20_000,
        duration_ms: 5000,
        rows: (1..101)
            .map(|i| LanPeerDelta {
                ip: "10.0.0.2".into(),
                peer: format!("192.0.2.{i}"),
                upload: i,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let batches = agg.push_peers(vec![window]);
    assert!(batches.len() > 1);
    let mut bytes = 0;
    for (i, b) in batches.iter().enumerate() {
        assert!(b.encoded_len() + 36 <= 1024);
        let w = &b.peer_windows[0];
        assert_eq!(w.parts as usize, batches.len());
        assert_eq!(w.part as usize, i);
        bytes += w.rows.iter().map(|r| r.upload).sum::<u64>();
    }
    assert_eq!(bytes, 5050);
}
