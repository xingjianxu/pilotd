use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hyper_util::rt::TokioIo;
use pilotd_proto_p0::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto_p0::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto_p0::v1::pilotd_service_client::PilotdServiceClient;
use pilotd_proto_p0::v1::{
    AgentControl, ControlPing, FlowSnapshot, HelloReq, TelemetryFrame,
};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Mutex};
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Uri};
use tonic::Request;
use tower::service_fn;

#[derive(Clone)]
struct Args {
    runtime: String,
    transport: String,
    url: String,
    uds_path: Option<PathBuf>,
    ca_path: Option<PathBuf>,
    server_name: Option<String>,
    node_id: String,
    token: String,
    duration_secs: u64,
    telemetry_interval_ms: u64,
    ping_interval_ms: u64,
    snapshot_bytes: usize,
    snapshot_hz: u64,
    keepalive_secs: u64,
    keepalive_timeout_secs: u64,
    reconnect_max: u64,
    warmup_secs: u64,
}

fn parse_args() -> Result<Args, Box<dyn std::error::Error>> {
    let raw: Vec<String> = std::env::args().collect();
    let mut a = Args {
        runtime: "current-thread".into(),
        transport: "tls".into(),
        url: "https://127.0.0.1:8443".into(),
        uds_path: None,
        ca_path: None,
        server_name: None,
        node_id: "node-1".into(),
        token: String::new(),
        duration_secs: 5,
        telemetry_interval_ms: 1000,
        ping_interval_ms: 200,
        snapshot_bytes: 0,
        snapshot_hz: 0,
        keepalive_secs: 20,
        keepalive_timeout_secs: 45,
        reconnect_max: 0,
        warmup_secs: 0,
    };
    let mut i = 1;
    while i < raw.len() {
        match raw[i].as_str() {
            "--runtime" => { i += 1; a.runtime = raw[i].clone(); }
            "--transport" => { i += 1; a.transport = raw[i].clone(); }
            "--url" => { i += 1; a.url = raw[i].clone(); }
            "--uds" => { i += 1; a.uds_path = Some(PathBuf::from(&raw[i])); }
            "--ca" => { i += 1; a.ca_path = Some(PathBuf::from(&raw[i])); }
            "--server-name" => { i += 1; a.server_name = Some(raw[i].clone()); }
            "--node-id" => { i += 1; a.node_id = raw[i].clone(); }
            "--token" => { i += 1; a.token = raw[i].clone(); }
            "--duration-secs" => { i += 1; a.duration_secs = raw[i].parse()?; }
            "--telemetry-interval-ms" => { i += 1; a.telemetry_interval_ms = raw[i].parse()?; }
            "--ping-interval-ms" => { i += 1; a.ping_interval_ms = raw[i].parse()?; }
            "--snapshot-bytes" => { i += 1; a.snapshot_bytes = raw[i].parse()?; }
            "--snapshot-hz" => { i += 1; a.snapshot_hz = raw[i].parse()?; }
            "--keepalive-secs" => { i += 1; a.keepalive_secs = raw[i].parse()?; }
            "--keepalive-timeout-secs" => { i += 1; a.keepalive_timeout_secs = raw[i].parse()?; }
            "--reconnect-max" => { i += 1; a.reconnect_max = raw[i].parse()?; }
            "--warmup-secs" => { i += 1; a.warmup_secs = raw[i].parse()?; }
            other => return Err(format!("unknown arg: {other}").into()),
        }
        i += 1;
    }
    Ok(a)
}

#[derive(Default)]
struct ProcStats {
    rss_kb: u64,
    vm_hwm_kb: u64,
    vol_ctxt: u64,
    nonvol_ctxt: u64,
    cpu_ticks: u64,
}

fn read_proc_stats() -> ProcStats {
    let mut s = ProcStats::default();
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("VmRSS:") {
                s.rss_kb = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("VmHWM:") {
                s.vm_hwm_kb = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                s.vol_ctxt = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
                s.nonvol_ctxt = v.trim().parse().unwrap_or(0);
            }
        }
    }
    if let Ok(stat) = fs::read_to_string("/proc/self/stat") {
        if let Some(end) = stat.rfind(')') {
            let fields: Vec<&str> = stat[end + 2..].split_whitespace().collect();
            if fields.len() > 12 {
                let utime: u64 = fields[11].parse().unwrap_or(0);
                let stime: u64 = fields[12].parse().unwrap_or(0);
                s.cpu_ticks = utime + stime;
            }
        }
    }
    s
}

fn count_listening_sockets() -> usize {
    let mut my_inodes: HashSet<String> = HashSet::new();
    if let Ok(entries) = fs::read_dir("/proc/self/fd") {
        for e in entries.flatten() {
            if let Ok(target) = fs::read_link(e.path()) {
                let s = target.to_string_lossy();
                if let Some(rest) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    my_inodes.insert(rest.to_string());
                }
            }
        }
    }
    let mut listening = 0usize;
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() > 9 && cols[3] == "0A" && my_inodes.contains(cols[9]) {
                    listening += 1;
                }
            }
        }
    }
    if let Ok(content) = fs::read_to_string("/proc/net/unix") {
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() > 6 && cols[5] == "01" && cols[3] == "00010000" && my_inodes.contains(cols[6]) {
                listening += 1;
            }
        }
    }
    listening
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn attach_auth<T>(mut req: Request<T>, node_id: &str, token: &str) -> Result<Request<T>, Box<dyn std::error::Error>> {
    let n = MetadataValue::try_from(node_id)?;
    let a = MetadataValue::try_from(format!("Bearer {token}"))?;
    req.metadata_mut().insert("x-node-id", n);
    req.metadata_mut().insert("authorization", a);
    Ok(req)
}

async fn connect_channel(args: &Args) -> Result<Channel, Box<dyn std::error::Error>> {
    let ka = Duration::from_secs(args.keepalive_secs);
    let ka_to = Duration::from_secs(args.keepalive_timeout_secs);
    if args.transport == "uds" {
        let path = args.uds_path.clone().ok_or("--uds required")?;
        let ep = Endpoint::try_from("http://[::]:50051")?
            .http2_keep_alive_interval(ka)
            .keep_alive_timeout(ka_to)
            .keep_alive_while_idle(true)
            .connect_timeout(Duration::from_secs(5));
        let ch = ep
            .connect_with_connector(service_fn(move |_: Uri| {
                let p = path.clone();
                async move {
                    let s = UnixStream::connect(p).await?;
                    Ok::<_, std::io::Error>(TokioIo::new(s))
                }
            }))
            .await?;
        Ok(ch)
    } else {
        let ca_path = args.ca_path.as_ref().ok_or("--ca required for tls")?;
        let pem = fs::read(ca_path)?;
        let mut tls = ClientTlsConfig::new().ca_certificate(Certificate::from_pem(pem));
        if let Some(sn) = &args.server_name {
            tls = tls.domain_name(sn.clone());
        }
        let ep = Endpoint::from_shared(args.url.clone())?
            .tls_config(tls)?
            .http2_keep_alive_interval(ka)
            .keep_alive_timeout(ka_to)
            .keep_alive_while_idle(true)
            .connect_timeout(Duration::from_secs(5));
        let ch = ep.connect().await?;
        Ok(ch)
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

async fn run_once(args: &Args, session_id: &[u8]) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let t0 = Instant::now();
    let ch = connect_channel(args).await?;
    let mut client = PilotdServiceClient::new(ch.clone());

    let (ctrl_tx, ctrl_rx) = mpsc::channel::<AgentControl>(32);
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: args.node_id.clone(),
                session_id: session_id.to_vec(),
                protocol_version: 1,
            })),
        })
        .await?;
    let ctrl_req = attach_auth(Request::new(ReceiverStream::new(ctrl_rx)), &args.node_id, &args.token)?;
    let mut ctrl_in = client.control_stream(ctrl_req).await?.into_inner();
    let hello_ack = ctrl_in.message().await?.ok_or("control stream closed before hello_ack")?;
    match hello_ack.body {
        Some(HubCtrlBody::HelloAck(_)) => {}
        _ => return Err("unexpected first control message".into()),
    }
    let handshake_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let (tel_tx, tel_rx) = mpsc::channel::<TelemetryFrame>(64);
    let tel_req = attach_auth(Request::new(ReceiverStream::new(tel_rx)), &args.node_id, &args.token)?;
    let mut tel_in = client.telemetry_stream(tel_req).await?.into_inner();

    let listening_sockets = count_listening_sockets();

    let rtts = Arc::new(Mutex::new(Vec::<f64>::new()));
    let rtts_rx = rtts.clone();
    let ctrl_reader = tokio::spawn(async move {
        while let Ok(Some(msg)) = ctrl_in.message().await {
            if let Some(HubCtrlBody::Pong(p)) = msg.body {
                let rtt = (now_ns() - p.sent_ns) as f64 / 1_000_000.0;
                if rtt >= 0.0 {
                    rtts_rx.lock().await.push(rtt);
                }
            }
        }
    });

    let tel_acked = Arc::new(AtomicU64::new(0));
    let tel_acked_rx = tel_acked.clone();
    let tel_reader = tokio::spawn(async move {
        while let Ok(Some(ack)) = tel_in.message().await {
            tel_acked_rx.store(ack.acked_seq, Ordering::Relaxed);
        }
    });

    let flow_sent = Arc::new(AtomicU64::new(0));
    let flow_bytes_sent = Arc::new(AtomicU64::new(0));
    let flow_dropped = Arc::new(AtomicU64::new(0));
    let flow_task = if args.snapshot_bytes > 0 && args.snapshot_hz > 0 {
        let mut fc = PilotdServiceClient::new(ch.clone());
        let (ftx, frx) = mpsc::channel::<FlowSnapshot>(2);
        let freq = attach_auth(Request::new(ReceiverStream::new(frx)), &args.node_id, &args.token)?;
        let resp_task = tokio::spawn(async move { fc.flow_stream(freq).await });

        let payload = vec![0x5Au8; args.snapshot_bytes];
        let interval = Duration::from_micros((1_000_000 / args.snapshot_hz).max(1));
        let dur = Duration::from_secs(args.duration_secs);
        let fs = flow_sent.clone();
        let fb = flow_bytes_sent.clone();
        let fd = flow_dropped.clone();
        let sender = tokio::spawn(async move {
            let start = Instant::now();
            let mut ticker = tokio::time::interval(interval);
            let mut seq = 0u64;
            while start.elapsed() < dur {
                ticker.tick().await;
                seq += 1;
                let snap = FlowSnapshot {
                    snapshot_id: seq,
                    sent_ns: now_ns(),
                    entry_count: 2000,
                    payload: payload.clone(),
                };
                match ftx.try_send(snap) {
                    Ok(()) => {
                        fs.fetch_add(1, Ordering::Relaxed);
                        fb.fetch_add(payload.len() as u64, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        fd.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
            drop(ftx);
            let _ = resp_task.await;
        });
        Some(sender)
    } else {
        None
    };

    if args.warmup_secs > 0 {
        tokio::time::sleep(Duration::from_secs(args.warmup_secs)).await;
    }
    let stats_start = read_proc_stats();
    let wall_start = Instant::now();

    let dur = Duration::from_secs(args.duration_secs);
    let mut ping_ticker = tokio::time::interval(Duration::from_millis(args.ping_interval_ms.max(10)));
    let mut tel_ticker = tokio::time::interval(Duration::from_millis(args.telemetry_interval_ms.max(50)));
    let mut ping_id = 0u64;
    let mut tel_seq = 0u64;
    let mut peak_rss_kb = stats_start.rss_kb;
    let sample_payload = vec![0xA5u8; 256];

    loop {
        if wall_start.elapsed() >= dur {
            break;
        }
        tokio::select! {
            _ = ping_ticker.tick() => {
                ping_id += 1;
                let _ = ctrl_tx.try_send(AgentControl {
                    body: Some(AgentCtrlBody::Ping(ControlPing {
                        id: ping_id,
                        sent_ns: now_ns(),
                    })),
                });
            }
            _ = tel_ticker.tick() => {
                tel_seq += 1;
                let _ = tel_tx.try_send(TelemetryFrame {
                    session_id: session_id.to_vec(),
                    seq: tel_seq,
                    collected_at_ms: now_ms(),
                    payload: sample_payload.clone(),
                });
                let cur = read_proc_stats().rss_kb;
                if cur > peak_rss_kb {
                    peak_rss_kb = cur;
                }
            }
        }
    }

    let stats_end = read_proc_stats();
    let wall_ms = wall_start.elapsed().as_secs_f64() * 1000.0;

    drop(ctrl_tx);
    drop(tel_tx);
    if let Some(ft) = flow_task {
        let _ = ft.await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), ctrl_reader).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), tel_reader).await;

    let mut rtt_vals = rtts.lock().await.clone();
    rtt_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let ticks_per_sec = 100.0f64;
    let cpu_ms = (stats_end.cpu_ticks.saturating_sub(stats_start.cpu_ticks) as f64 / ticks_per_sec) * 1000.0;
    let vol_delta = stats_end.vol_ctxt.saturating_sub(stats_start.vol_ctxt);
    let nonvol_delta = stats_end.nonvol_ctxt.saturating_sub(stats_start.nonvol_ctxt);
    let wakeups_per_sec = (vol_delta + nonvol_delta) as f64 / (wall_ms / 1000.0).max(0.001);

    Ok(serde_json::json!({
        "runtime": args.runtime,
        "transport": args.transport,
        "handshake_ms": (handshake_ms * 100.0).round() / 100.0,
        "listening_sockets": listening_sockets,
        "wall_ms": (wall_ms * 10.0).round() / 10.0,
        "cpu_ms": (cpu_ms * 10.0).round() / 10.0,
        "cpu_pct_single_core": ((cpu_ms / wall_ms.max(1.0)) * 10000.0).round() / 100.0,
        "rss_kb_start": stats_start.rss_kb,
        "rss_kb_peak": peak_rss_kb.max(stats_end.rss_kb),
        "rss_kb_end": stats_end.rss_kb,
        "vm_hwm_kb": stats_end.vm_hwm_kb,
        "vol_ctxt_delta": vol_delta,
        "nonvol_ctxt_delta": nonvol_delta,
        "wakeups_per_sec": (wakeups_per_sec * 10.0).round() / 10.0,
        "telemetry_sent": tel_seq,
        "telemetry_acked": tel_acked.load(Ordering::Relaxed),
        "flow_sent": flow_sent.load(Ordering::Relaxed),
        "flow_bytes_sent": flow_bytes_sent.load(Ordering::Relaxed),
        "flow_dropped_latest": flow_dropped.load(Ordering::Relaxed),
        "control_pings_sent": ping_id,
        "control_pongs_recv": rtt_vals.len(),
        "control_rtt_ms": {
            "min": (percentile(&rtt_vals, 0.0) * 100.0).round() / 100.0,
            "p50": (percentile(&rtt_vals, 0.50) * 100.0).round() / 100.0,
            "p95": (percentile(&rtt_vals, 0.95) * 100.0).round() / 100.0,
            "p99": (percentile(&rtt_vals, 0.99) * 100.0).round() / 100.0,
            "max": (percentile(&rtt_vals, 1.0) * 100.0).round() / 100.0,
        }
    }))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args = parse_args()?;
    let rt = if args.runtime == "multi-thread" {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
    };

    rt.block_on(async move {
        let session_id = [0x11u8; 16];
        let mut attempts = 0u64;
        let max_attempts = args.reconnect_max + 1;
        loop {
            attempts += 1;
            match run_once(&args, &session_id).await {
                Ok(mut val) => {
                    val["attempts"] = serde_json::json!(attempts);
                    println!("{}", serde_json::to_string(&val)?);
                    return Ok(());
                }
                Err(e) => {
                    if attempts >= max_attempts {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    })
}
