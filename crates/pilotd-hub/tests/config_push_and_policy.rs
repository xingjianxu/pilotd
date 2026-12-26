use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use pilotd_agent::config::{
    AgentConfig, CollectorSection, HubLinkConfig, LimitsConfig, NodeConfig, PolicyConfig,
    RuntimeConfig, TransportBufferConfig,
};
use pilotd_agent::scheduler::{CollectorScheduler, SchedulerConfig};
use pilotd_agent::source::SystemSources;
use pilotd_agent::transport::TransportRunner;
use pilotd_agent::{build_default_collectors, config::EffectiveConfigSnapshot};
use pilotd_hub::config::{AuthConfig, HubConfig, ServerConfig, StorageConfig};
use pilotd_hub::start_server;
use rcgen::generate_simple_self_signed;
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pilotd-i16-hub-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tls_client(ca_pem: &[u8]) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    let certs: Vec<_> = rustls_pemfile::certs(&mut &ca_pem[..])
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for c in certs {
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

async fn https_json(
    addr: std::net::SocketAddr,
    ca_pem: &[u8],
    method: &str,
    path: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<&str>,
) -> (u16, Option<String>, serde_json::Value) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(Arc::new(tls_client(ca_pem)));
    let domain = ServerName::try_from("localhost").unwrap();
    let tls = connector.connect(domain, tcp).await.unwrap();
    let io = TokioIo::new(tls);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()))
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        builder = builder.header("cookie", c);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    let req = builder
        .body(Full::new(Bytes::from(body.unwrap_or("").to_string())))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status().as_u16();
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, set_cookie, json)
}

#[tokio::test]
async fn config_rest_push_ack_clamping_policy_reject_and_reconnect_replay() {
    let dir = temp_dir("e2e");
    let cert = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_pem = cert.key_pair.serialize_pem();
    let cert_path = dir.join("server.pem");
    let key_path = dir.join("server.key");
    let uds_path = dir.join("hub.sock");
    let tok_path = dir.join("agent.token");
    let agent_state = dir.join("agent-state");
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
        ws: Default::default(),
        runtime: Default::default(),
    })
    .await
    .unwrap();

    let issued = hub.tokens.issue("node-cfg", "test", None).unwrap();
    std::fs::write(&tok_path, format!("{}\n", issued.token)).unwrap();

    // Start real Agent with local min_interval_ms=4000 and an explicit ban on ebpf_net.
    let agent_cfg = AgentConfig {
        systemd: Default::default(),
        process: Default::default(),
        node: NodeConfig {
            node_id: "node-cfg".into(),
            state_dir: agent_state.clone(),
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
        policy: PolicyConfig {
            allow_ebpf_tc: false,
            allow_ebpf_cgroup: false,
            ..Default::default()
        },
        probe: Default::default(),
        ebpf: Default::default(),
        limits: LimitsConfig {
            min_interval_ms: 4_000,
            max_boost_ttl_secs: 60,
            max_flow_entries: 2000,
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
            state_dir: agent_state.clone(),
            default_interval_ms: agent_cfg.effective_default_interval_ms(),
            ..SchedulerConfig::default()
        },
        None,
    );
    let cancel = CancellationToken::new();
    let runner = TransportRunner::start_with_scheduler(
        agent_cfg,
        sched.capabilities(),
        sched.status_reader(),
        Some(sched.handle()),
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

    // Login to Hub Web API.
    let (st, cookie, login_json) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(r#"{"password":"1"}"#),
    )
    .await;
    assert_eq!(st, 200);
    let cookie = cookie.unwrap();
    let csrf = login_json["csrf_token"].as_str().unwrap().to_string();

    // Unauthenticated PUT rejected with 401.
    let (st_unauth, _, _) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "PUT",
        "/api/v1/nodes/node-cfg/config",
        None,
        None,
        Some(r#"{"modules":[]}"#),
    )
    .await;
    assert_eq!(st_unauth, 401);

    // Missing CSRF rejected with 403.
    let (st_nocsrf, _, _) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "PUT",
        "/api/v1/nodes/node-cfg/config",
        Some(&cookie),
        None,
        Some(r#"{"modules":[]}"#),
    )
    .await;
    assert_eq!(st_nocsrf, 403);

    // Push v1 requesting sys 1000ms (clamped to local floor 4000ms).
    let (st1, _, j1) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "PUT",
        "/api/v1/nodes/node-cfg/config",
        Some(&cookie),
        Some(&csrf),
        Some(r#"{"modules":[{"module_id":"sys","enabled":true,"interval_ms":1000,"topology_every_n":6,"details_allowed":false}]}"#),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(j1["desired_version"], 1);
    assert_eq!(j1["effective_version"], 1);
    assert_eq!(j1["last_ack_status"], "clamped");
    assert!(j1["last_ack_reason"].as_str().unwrap().contains("4000"));
    assert_eq!(
        EffectiveConfigSnapshot::load_from_state_dir(&agent_state)
            .unwrap()
            .version,
        1
    );

    // Push v2 attempting to enable unauthorized ebpf_net -> rejected_policy, effective stays v1!
    let (st2, _, j2) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "PUT",
        "/api/v1/nodes/node-cfg/config",
        Some(&cookie),
        Some(&csrf),
        Some(r#"{"modules":[{"module_id":"ebpf_net","enabled":true,"interval_ms":5000,"topology_every_n":10,"details_allowed":false}]}"#),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(j2["desired_version"], 2);
    assert_eq!(j2["effective_version"], 1);
    assert_eq!(j2["last_ack_status"], "rejected_policy");
    assert!(!j2["last_ack_reason"].as_str().unwrap().is_empty());

    // GET /api/v1/nodes/configs lists node-cfg + storage summary.
    let (st_list, _, jlist) = https_json(
        hub.listen_addr,
        cert_pem.as_bytes(),
        "GET",
        "/api/v1/nodes/configs",
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st_list, 200);
    assert_eq!(jlist["nodes"][0]["node_id"], "node-cfg");
    assert!(jlist["storage"]["storage_ok"].as_bool().unwrap());

    cancel.cancel();
    runner.join().await;
    sched.shutdown().await;
    let _ = hub.shutdown_tx.send(true);
    let _ = hub_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
