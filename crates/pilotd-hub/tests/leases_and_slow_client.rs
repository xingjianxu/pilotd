use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use pilotd_agent::build_default_collectors;
use pilotd_agent::collector::mock_flow::build_mock_flow_snapshot;
use pilotd_agent::collector::{
    CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta, EffectiveModuleConfig,
    InitContext,
};
use pilotd_agent::config::{
    AgentConfig, CollectorSection, HubLinkConfig, LimitsConfig, NodeConfig, PolicyConfig,
    RuntimeConfig, TransportBufferConfig,
};
use pilotd_agent::scheduler::{CollectorScheduler, SchedulerConfig};
use pilotd_agent::source::SystemSources;
use pilotd_agent::transport::TransportRunner;
use pilotd_hub::config::{AuthConfig, HubConfig, ServerConfig, StorageConfig, WsConfig};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{LeaseConfig, LeaseDemand, LeaseManager, RealtimeStore};
use pilotd_hub::start_server;
use pilotd_proto::v1::{BoostLease, CoverageState, HelloReq, ModuleCapability, ModuleState};
use rcgen::generate_simple_self_signed;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_util::sync::CancellationToken;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pilotd-i17-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tls_client(ca_pem: &[u8]) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut &ca_pem[..]).map(|r| r.unwrap()) {
        roots.add(c).unwrap();
    }
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

async fn login_cookie(addr: std::net::SocketAddr, ca_pem: &[u8]) -> String {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(Arc::new(tls_client(ca_pem)));
    let tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("host", format!("127.0.0.1:{}", addr.port()))
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(r#"{"password":"1"}"#)))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let cookie = resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let _ = resp.into_body().collect().await;
    cookie
}

async fn connect_ws(
    addr: std::net::SocketAddr,
    ca_pem: &[u8],
    cookie: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(Arc::new(tls_client(ca_pem)));
    let tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let uri = format!("wss://127.0.0.1:{}/api/v1/ws", addr.port());
    let mut req = uri.into_client_request().unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    req.headers_mut().insert(
        "origin",
        format!("https://127.0.0.1:{}", addr.port())
            .parse()
            .unwrap(),
    );
    let (ws, _) = tokio_tungstenite::client_async(req, tls).await.unwrap();
    ws
}

struct SlowCollector {
    calls: Arc<AtomicUsize>,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    sleep_ms: u64,
}

impl Collector for SlowCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "sys",
            min_interval_ms: 100,
            default_interval_ms: 1000,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: "sys".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 100,
            supports_details: false,
            reason: String::new(),
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }

    fn collect(&mut self, _ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(self.sleep_ms));
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(CollectOutput {
            peer_windows: Vec::new(),
            samples: Vec::new(),
            topologies: Vec::new(),
            state: ModuleState::Ok,
            coverage: CoverageState::Full,
            reason: String::new(),
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            kernel_ring_drops: 0,
        })
    }

    fn shutdown(&mut self) {}
}

#[tokio::test]
async fn lease_coalescing_monotonic_expiry_policy_and_no_concurrent_collect() {
    let nodes = NodeRegistry::default();
    let rt = RealtimeStore::new(100, 1000);
    let mgr = LeaseManager::new(
        LeaseConfig {
            default_ttl_ms: 15_000,
            renew_interval_ms: 10_000,
            max_ttl_ms: 60_000,
        },
        nodes.clone(),
        rt.clone(),
    );

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel(16);
    nodes.on_hello(
        &HelloReq {
            node_id: "n1".into(),
            session_id: vec![1u8; 16],
            ..HelloReq::default()
        },
        "c1",
        0,
    );
    nodes.register_control_sender("n1", "c1", ctrl_tx);

    let s1 = mgr.next_subscriber_id();
    let s2 = mgr.next_subscriber_id();
    let t0 = tokio::time::Instant::now();

    mgr.set_subscription_at(
        s1,
        vec![
            LeaseDemand {
                node_id: "n1".into(),
                module_id: "sys".into(),
                interval_ms: 3000,
                include_details: false,
            },
            LeaseDemand {
                node_id: "n1".into(),
                module_id: "conntrack".into(),
                interval_ms: 2000,
                include_details: true,
            },
        ],
        t0,
    );
    mgr.set_subscription_at(
        s2,
        vec![
            LeaseDemand {
                node_id: "n1".into(),
                module_id: "sys".into(),
                interval_ms: 1000,
                include_details: false,
            },
            LeaseDemand {
                node_id: "n1".into(),
                module_id: "conntrack".into(),
                interval_ms: 4000,
                include_details: false,
            },
        ],
        t0,
    );

    let active = mgr.active_for_node("n1");
    assert_eq!(active.len(), 2);
    let ct = active.iter().find(|l| l.module_id == "conntrack").unwrap();
    let sys = active.iter().find(|l| l.module_id == "sys").unwrap();
    assert_eq!(sys.requested_interval_ms, 1000);
    assert_eq!(sys.subscriber_count, 2);
    assert_eq!(ct.requested_interval_ms, 2000);
    assert!(ct.requested_include_details);

    // Seed a flow snapshot and verify dropping the only details subscriber clears it.
    let snap = build_mock_flow_snapshot(&[1u8; 16], 1, 10);
    assert!(rt.update_flow_snapshot("n1", snap));
    mgr.set_subscription_at(s1, Vec::new(), t0 + Duration::from_secs(1));
    assert!(rt.latest_flow_snapshot("n1").is_none());
    let active_after = mgr.active_for_node("n1");
    assert_eq!(active_after.len(), 2);
    let ct2 = active_after
        .iter()
        .find(|l| l.module_id == "conntrack")
        .unwrap();
    assert!(!ct2.requested_include_details);
    assert_eq!(ct2.requested_interval_ms, 4000);

    // Drop control channel and verify monotonic expiry clears leases past 15s TTL.
    while ctrl_rx.try_recv().is_ok() {}
    drop(ctrl_rx);
    mgr.renew_and_expire(t0 + Duration::from_secs(17));
    assert!(mgr.active_for_node("n1").is_empty());

    // Agent-side policy, TTL cap, interval clamp, monotonic expiry, and non-concurrent worker.
    let dir = temp_dir("agent-sched");
    let calls = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let (sched, _rx) = CollectorScheduler::start(
        vec![Box::new(SlowCollector {
            calls: calls.clone(),
            in_flight,
            max_in_flight: max_in_flight.clone(),
            sleep_ms: 180,
        })],
        SystemSources::from_paths("/proc".into(), "/sys".into(), dir.join("no-dbus"), false),
        SchedulerConfig {
            limits: LimitsConfig {
                min_interval_ms: 2_000,
                max_boost_ttl_secs: 60,
                max_flow_entries: 500,
            },
            policy: PolicyConfig {
                allow_conntrack_details: false,
                ..Default::default()
            },
            state_dir: dir.clone(),
            default_interval_ms: 15_000,
            ..SchedulerConfig::default()
        },
        None,
    );
    let h = sched.handle();

    let deny_ct = h.apply_boost_lease_at(
        &BoostLease {
            lease_id: "l-ct".into(),
            module_id: "conntrack".into(),
            interval_ms: 1000,
            ttl_ms: 15_000,
            include_details: true,
        },
        t0,
    );
    assert!(!deny_ct.accepted);
    assert!(deny_ct.reason.contains("allow_conntrack_details"));

    let deny_unknown = h.apply_boost_lease_at(
        &BoostLease {
            lease_id: "l-ebpf".into(),
            module_id: "ebpf_net".into(),
            interval_ms: 1000,
            ttl_ms: 15_000,
            include_details: false,
        },
        t0,
    );
    assert!(!deny_unknown.accepted);

    let clamped = h.apply_boost_lease_at(
        &BoostLease {
            lease_id: "l-sys".into(),
            module_id: "sys".into(),
            interval_ms: 500,
            ttl_ms: 120_000,
            include_details: false,
        },
        t0,
    );
    assert!(clamped.accepted);
    assert_eq!(clamped.effective_interval_ms, 2_000);
    assert_eq!(clamped.effective_ttl_ms, 60_000);
    assert_eq!(h.active_leases_count(), 1);
    assert_eq!(h.expire_due_leases_at(t0 + Duration::from_secs(59)), 0);
    assert_eq!(h.expire_due_leases_at(t0 + Duration::from_secs(60)), 1);
    assert_eq!(h.active_leases_count(), 0);

    tokio::time::sleep(Duration::from_millis(320)).await;
    assert!(calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);

    sched.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn end_to_end_boost_flow_history_disconnect_and_slow_client_protection() {
    let dir = temp_dir("e2e");
    let cert = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_pem = cert.key_pair.serialize_pem();
    let cert_path = dir.join("server.pem");
    let key_path = dir.join("server.key");
    let uds_path = dir.join("hub.sock");
    let tok_path = dir.join("agent.token");
    std::fs::write(&cert_path, &cert_pem).unwrap();
    std::fs::write(&key_path, &key_pem).unwrap();

    let (hub, hub_task) = start_server(HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: Some(uds_path.clone()),
            uds_mode: "0660".into(),
            tls_cert: cert_path,
            tls_key: key_path,
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("hub-data"),
            commit_interval_ms: 100,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: WsConfig {
            max_client_pending_bytes: 1024 * 1024,
            slow_client_write_timeout_ms: 350,
            global_memory_budget_bytes: 8 * 1024 * 1024,
            lease_ttl_ms: 15_000,
            lease_renew_interval_ms: 10_000,
            max_lease_ttl_ms: 60_000,
        },
        runtime: Default::default(),
    })
    .await
    .unwrap();

    let issued = hub.tokens.issue("node-17", "test", None).unwrap();
    std::fs::write(&tok_path, format!("{}\n", issued.token)).unwrap();

    let agent_cfg = AgentConfig {
        systemd: Default::default(),
        process: Default::default(),
        node: NodeConfig {
            node_id: "node-17".into(),
            state_dir: dir.join("agent-state"),
        },
        hub: HubLinkConfig {
            transport: "uds".into(),
            uds_path: Some(uds_path),
            url: None,
            ca_cert: None,
            server_name: None,
            token_file: Some(tok_path),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        probe: Default::default(),
        ebpf: Default::default(),
        policy: PolicyConfig {
            allow_conntrack_details: true,
            ..PolicyConfig::default()
        },
        limits: LimitsConfig {
            min_interval_ms: 1_000,
            max_boost_ttl_secs: 60,
            max_flow_entries: 640,
        },
        collector: CollectorSection {
            default_interval_ms: Some(15_000),
            dbus_socket: Some(dir.join("no-dbus")),
            use_netlink: Some(false),
            ..CollectorSection::default()
        },
        transport: TransportBufferConfig::default(),
        runtime: RuntimeConfig::default(),
    };
    let sources = SystemSources::from_paths(
        agent_cfg.proc_root(),
        agent_cfg.sys_root(),
        agent_cfg.dbus_socket(),
        false,
    );
    let (sched, sample_rx) = CollectorScheduler::start(
        build_default_collectors(&agent_cfg),
        sources,
        SchedulerConfig {
            limits: agent_cfg.limits.clone(),
            policy: agent_cfg.policy.clone(),
            state_dir: dir.join("agent-state"),
            default_interval_ms: 15_000,
            ..SchedulerConfig::default()
        },
        None,
    );
    let sched_handle = sched.handle();
    let cancel = CancellationToken::new();
    let runner = TransportRunner::start_with_scheduler(
        agent_cfg,
        sched.capabilities(),
        sched.status_reader(),
        Some(sched_handle.clone()),
        sample_rx,
        cancel.clone(),
    );

    for _ in 0..80 {
        if runner.status().connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(runner.status().connected);

    let cookie = login_cookie(hub.listen_addr, cert_pem.as_bytes()).await;
    let mut ws = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;

    let sub_detail = serde_json::json!({
        "type": "subscribe",
        "node_ids": ["node-17"],
        "modules": ["sys", "net_if"],
        "view": "detail",
        "requests": [
            {"node_id": "node-17", "module_id": "sys", "interval_ms": 1000, "include_details": false},
            {"node_id": "node-17", "module_id": "conntrack", "interval_ms": 1000, "include_details": true}
        ]
    });
    ws.send(WsMsg::Text(sub_detail.to_string().into()))
        .await
        .unwrap();

    let mut saw_flow = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_flow {
        if let Ok(Some(Ok(WsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(500), ws.next()).await
        {
            if txt.contains("\"type\":\"flow_snapshot\"") {
                saw_flow = true;
            }
        }
    }
    assert!(saw_flow, "expected live FlowSnapshot from mock conntrack");
    assert_eq!(sched_handle.active_leases_count(), 2);
    assert!(hub.realtime.peak_memory_bytes() > 0);

    // Switch to history view -> releases leases and clears flow snapshot!
    let sub_hist = serde_json::json!({
        "type": "subscribe",
        "node_ids": ["node-17"],
        "modules": [],
        "view": "history",
        "requests": []
    });
    ws.send(WsMsg::Text(sub_hist.to_string().into()))
        .await
        .unwrap();
    for _ in 0..40 {
        if hub.leases.all_active_count() == 0 && sched_handle.active_leases_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(hub.leases.all_active_count(), 0);
    assert_eq!(sched_handle.active_leases_count(), 0);
    assert!(hub.realtime.latest_flow_snapshot("node-17").is_none());
    ws.close(None).await.ok();

    // Slow WS client test: subscribe to details and NEVER read while flooding large snapshots.
    let mut slow_ws = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;
    slow_ws
        .send(WsMsg::Text(sub_detail.to_string().into()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    for seq in 10_000u64..10_120u64 {
        let big = build_mock_flow_snapshot(&[7u8; 16], seq, 640);
        let _ = hub.realtime.update_flow_snapshot("node-17", big);
        tokio::time::sleep(Duration::from_millis(10)).await;
        if hub.realtime.slow_client_disconnects() >= 1 && hub.leases.all_active_count() == 0 {
            break;
        }
    }
    let mut disconnected = false;
    for _ in 0..40 {
        if hub.realtime.slow_client_disconnects() >= 1 && hub.leases.all_active_count() == 0 {
            disconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        disconnected,
        "expected slow client disconnect and lease cleanup (disconnects={}, leases={}, replacements={})",
        hub.realtime.slow_client_disconnects(),
        hub.leases.all_active_count(),
        hub.realtime.flow_snapshot_replacements()
    );
    drop(slow_ws);

    // Agent disconnect clears leases immediately on both sides.
    let mut ws2 = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;
    ws2.send(WsMsg::Text(sub_detail.to_string().into()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    cancel.cancel();
    runner.join().await;
    assert_eq!(sched_handle.active_leases_count(), 0);
    for _ in 0..40 {
        if hub.leases.active_for_node("node-17").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(hub.leases.active_for_node("node-17").is_empty());

    sched.shutdown().await;
    let _ = hub.shutdown_tx.send(true);
    let _ = hub_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
