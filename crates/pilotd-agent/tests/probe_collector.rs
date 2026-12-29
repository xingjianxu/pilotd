use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, EffectiveModuleConfig, InitContext, ProbeCollector,
};
use pilotd_agent::config::PolicyConfig;
use pilotd_agent::scheduler::{CollectedBatch, CollectorScheduler, SchedulerConfig};
use pilotd_agent::source::probe::{DnsResolver, ProbeBudget, ResolveFuture, TokioDnsResolver};
use pilotd_agent::source::{
    HwmonReading, HwmonSource, LoadAvg, MemInfo, NetIfCounterReading, NetIfSource,
    NoopTopologySource, ProcSource, ProcStatSnapshot, SoftirqCounts, SourceError, SystemSources,
    SystemdSource, SystemdUnitSnapshot,
};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    ConfigAckStatus, ConfigPush, DataQuality, MetricSample, ModuleConfig, ModuleState,
};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{mpsc, oneshot};

struct DummyProc;
impl ProcSource for DummyProc {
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

struct DummyHwmon;
impl HwmonSource for DummyHwmon {
    fn probe(&self) -> Result<usize, SourceError> {
        Ok(0)
    }
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        Ok(vec![])
    }
}

struct DummySystemd;
impl SystemdSource for DummySystemd {
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_unit(&self, _unit: &str) -> Result<SystemdUnitSnapshot, SourceError> {
        Err(SourceError::Unavailable("none".into()))
    }
}

struct DummyNet;
impl NetIfSource for DummyNet {
    fn source_name(&self) -> &'static str {
        "dummy"
    }
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError> {
        Ok(vec![])
    }
}

fn dummy_init_ctx() -> InitContext {
    InitContext {
        sources: SystemSources {
            proc_fs: Arc::new(DummyProc),
            hwmon: Arc::new(DummyHwmon),
            systemd: Arc::new(DummySystemd),
            net_if: Arc::new(DummyNet),
            topology: Arc::new(NoopTopologySource),
        },
        cap_eff_mask: 0,
        systemd_units: vec![],
    }
}

struct StaticResolver {
    map: HashMap<String, Vec<IpAddr>>,
}

impl DnsResolver for StaticResolver {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> ResolveFuture<'a> {
        let res = self
            .map
            .get(host)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no mock dns record"));
        Box::pin(async move { res })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn find_sample<'a>(
    samples: &'a [MetricSample],
    metric_id: &str,
    target: &str,
) -> Option<&'a MetricSample> {
    samples.iter().find(|s| {
        s.metric_id == metric_id
            && s.labels
                .iter()
                .any(|l| l.key == "target" && l.value == target)
    })
}

fn build_dns_response(query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 12 {
        return None;
    }
    let mut resp = query.to_vec();
    resp[2] = 0x81;
    resp[3] = 0x80;
    resp[6] = 0x00;
    resp[7] = 0x01;
    // Append A record answer pointing to 192.0.2.1 (compressed pointer 0xc00c)
    resp.extend_from_slice(&[
        0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04, 192, 0, 2, 1,
    ]);
    Some(resp)
}

#[test]
fn tcp_and_dns_probes_collect_metrics_with_completion_ts() {
    let tcp_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_addr = tcp_listener.local_addr().unwrap();
    let tcp_hits = Arc::new(AtomicUsize::new(0));
    let tcp_hits_c = tcp_hits.clone();
    std::thread::spawn(move || {
        for stream in tcp_listener.incoming().flatten() {
            tcp_hits_c.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });

    let dns_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dns_addr = dns_sock.local_addr().unwrap();
    let dns_hits = Arc::new(AtomicUsize::new(0));
    let dns_hits_c = dns_hits.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok((n, peer)) = dns_sock.recv_from(&mut buf) {
            dns_hits_c.fetch_add(1, Ordering::SeqCst);
            if let Some(resp) = build_dns_response(&buf[..n]) {
                let _ = dns_sock.send_to(&resp, peer);
            }
        }
    });

    let tcp_target = format!("tcp://127.0.0.1:{}", tcp_addr.port());
    let dns_target = format!("dns://127.0.0.1:{}/example.test", dns_addr.port());

    let mut collector = ProbeCollector::with_resolver(
        1_000,
        vec![
            "icmp://127.0.0.1".into(),
            tcp_target.clone(),
            dns_target.clone(),
        ],
        ProbeBudget {
            max_concurrency: 2,
            timeout_ms: 300,
            count_per_cycle: 3,
            max_targets: 8,
        },
        Arc::new(StaticResolver {
            map: HashMap::new(),
        }),
        Some(false),
    );

    let cap = collector.init(&dummy_init_ctx());
    // ICMP lacks CAP_NET_RAW, but TCP/DNS remain active -> Degraded (not blocked).
    assert_eq!(cap.state, ModuleState::Degraded as i32);
    assert!(cap.reason.contains("CAP_NET_RAW"));

    collector
        .reconfigure(&EffectiveModuleConfig {
            enabled: true,
            interval_ms: 1_000,
            topology_every_n: 10,
            include_details: false,
            probe_targets: vec![tcp_target.clone(), dns_target.clone()],
        })
        .unwrap();

    let start_ms = now_ms();
    let out = collector
        .collect(&CollectContext {
            collected_at_ms: 1, // deliberately stale to confirm completion timestamp is used
            now: Instant::now(),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();
    let end_ms = now_ms();

    let tcp_rtt = find_sample(&out.samples, metrics::PROBE_RTT_MS, &tcp_target).unwrap();
    assert!(tcp_rtt.collected_at_ms >= start_ms && tcp_rtt.collected_at_ms <= end_ms + 5);
    assert_eq!(tcp_rtt.quality, DataQuality::Ok as i32);

    let tcp_loss = find_sample(&out.samples, metrics::PROBE_LOSS_PPM, &tcp_target).unwrap();
    match tcp_loss.value.as_ref() {
        Some(Value::RatioValue(r)) => {
            assert_eq!(r.denominator, 3);
            assert_eq!(r.numerator, 0);
            assert_eq!(r.loss_ppm, Some(0));
        }
        other => panic!("unexpected tcp loss value: {other:?}"),
    }

    let dns_dur = find_sample(&out.samples, metrics::PROBE_DNS_DURATION_MS, &dns_target).unwrap();
    assert_eq!(dns_dur.quality, DataQuality::Ok as i32);
    assert!(tcp_hits.load(Ordering::SeqCst) >= 3);
    assert!(dns_hits.load(Ordering::SeqCst) >= 3);

    collector.shutdown();
}

#[test]
fn dns_rebinding_outside_allowlist_sends_zero_packets() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (forbidden_port, forbidden_hits, _task) = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((_s, _)) = listener.accept().await else {
                    break;
                };
                hits_c.fetch_add(1, Ordering::SeqCst);
            }
        });
        (port, hits, task)
    });

    // Only allow 192.0.2.0/24 on `forbidden_port`, but DNS resolves `rebind.test` to 127.0.0.1.
    let mut map = HashMap::new();
    map.insert(
        "rebind.test".to_string(),
        vec!["127.0.0.1".parse().unwrap()],
    );
    let target = format!("tcp://rebind.test:{forbidden_port}");
    let mut collector = ProbeCollector::with_resolver(
        1_000,
        vec![format!("tcp://192.0.2.0/24:{forbidden_port}")],
        ProbeBudget {
            max_concurrency: 2,
            timeout_ms: 200,
            count_per_cycle: 2,
            max_targets: 4,
        },
        Arc::new(StaticResolver { map }),
        Some(false),
    );
    let _ = collector.init(&dummy_init_ctx());
    collector
        .reconfigure(&EffectiveModuleConfig {
            enabled: true,
            interval_ms: 1_000,
            topology_every_n: 10,
            include_details: false,
            probe_targets: vec![target.clone()],
        })
        .unwrap();

    let out = collector
        .collect(&CollectContext {
            collected_at_ms: now_ms(),
            now: Instant::now(),
            expected_interval_ms: 1_000,
            include_details: false,
        })
        .unwrap();

    assert_eq!(forbidden_hits.load(Ordering::SeqCst), 0);
    assert!(out.reason.contains("outside local policy allowlist"));
    let rtt = find_sample(&out.samples, metrics::PROBE_RTT_MS, &target).unwrap();
    assert_eq!(rtt.quality, DataQuality::NoData as i32);
    assert!(rtt.value.is_none());

    // Reject unauthorized port directly at reconfigure time.
    let bad_port = format!("tcp://192.0.2.10:{}", forbidden_port.saturating_add(1));
    assert!(collector
        .reconfigure(&EffectiveModuleConfig {
            enabled: true,
            interval_ms: 1_000,
            topology_every_n: 10,
            include_details: false,
            probe_targets: vec![bad_port],
        })
        .is_err());

    collector.shutdown();
    drop(_task);
}

#[tokio::test]
async fn scheduled_probe_reports_all_waves_after_blocking_collectors_deadline() {
    // Bind a UDP socket that never replies so DNS probes time out deterministically.
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();

    let targets: Vec<String> = (0..4)
        .map(|i| format!("dns://127.0.0.1:{port}/t{i}.test"))
        .collect();
    let collector = ProbeCollector::with_resolver(
        1_000,
        targets.clone(),
        ProbeBudget {
            max_concurrency: 2,
            timeout_ms: 120,
            count_per_cycle: 1,
            max_targets: 4,
        },
        Arc::new(StaticResolver {
            map: HashMap::new(),
        }),
        Some(false),
    );
    let start = Instant::now();
    let (scheduler, mut samples) = start_probe(collector, targets.clone());
    let batch = tokio::time::timeout(Duration::from_secs(2), samples.recv())
        .await
        .unwrap()
        .unwrap();
    let elapsed = start.elapsed();

    // Two 120 ms waves exceed the scheduler's 100 ms timeout for blocking collectors.
    assert!(elapsed >= Duration::from_millis(180), "elapsed={elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(1_500),
        "elapsed={elapsed:?}"
    );

    for t in &targets {
        let loss = find_sample(&batch.samples, metrics::PROBE_LOSS_PPM, t).unwrap();
        match loss.value.as_ref() {
            Some(Value::RatioValue(r)) => {
                assert_eq!(r.numerator, 1);
                assert_eq!(r.denominator, 1);
                assert_eq!(r.loss_ppm, Some(1_000_000));
            }
            other => panic!("unexpected loss value: {other:?}"),
        }
        let dns_dur = find_sample(&batch.samples, metrics::PROBE_DNS_DURATION_MS, t).unwrap();
        assert_eq!(dns_dur.quality, DataQuality::NoData as i32);
    }

    assert_eq!(scheduler.module_statuses()[0].errors, 0);
    scheduler.shutdown().await;
}

fn start_probe(
    collector: ProbeCollector,
    targets: Vec<String>,
) -> (CollectorScheduler, mpsc::Receiver<CollectedBatch>) {
    CollectorScheduler::start(
        vec![Box::new(collector)],
        dummy_init_ctx().sources,
        SchedulerConfig {
            collect_timeout_ms: 100,
            policy: PolicyConfig {
                probe_targets: targets,
                ..PolicyConfig::default()
            },
            ..SchedulerConfig::default()
        },
        None,
    )
}

struct PendingResolver(mpsc::UnboundedSender<(String, oneshot::Receiver<()>)>);

impl DnsResolver for PendingResolver {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> ResolveFuture<'a> {
        Box::pin(async move {
            let (alive, stopped) = oneshot::channel();
            self.0.send((host.to_owned(), stopped)).unwrap();
            let result = std::future::pending().await;
            drop(alive);
            result
        })
    }
}

#[tokio::test]
async fn changing_targets_disabling_and_shutting_down_cancel_probe_futures() {
    let hosts = ["old.test", "queued.test", "new.test", "last.test"];
    let targets = hosts.map(|host| format!("tcp://{host}:80"));
    let (started, mut activity) = mpsc::unbounded_channel();
    let collector = ProbeCollector::with_resolver(
        30_000,
        targets.to_vec(),
        ProbeBudget {
            max_concurrency: 1,
            timeout_ms: 5_000,
            ..ProbeBudget::default()
        },
        Arc::new(PendingResolver(started)),
        Some(false),
    );
    let (scheduler, mut samples) = start_probe(collector, targets.to_vec());
    let apply = |version, enabled, probe_targets| {
        let ack = scheduler.apply_config_push(&ConfigPush {
            version,
            modules: vec![ModuleConfig {
                module_id: "probe".into(),
                enabled,
                interval_ms: 30_000,
                probe_targets,
                ..Default::default()
            }],
        });
        assert_eq!(ack.status(), ConfigAckStatus::Applied);
    };

    let deadline = Duration::from_secs(3);
    let stop = |stopped: oneshot::Receiver<()>| async move {
        assert!(tokio::time::timeout(deadline, stopped)
            .await
            .unwrap()
            .is_err());
    };
    apply(1, true, targets[..2].to_vec());
    let (first, first_stopped) = tokio::time::timeout(deadline, activity.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, hosts[0]);
    apply(2, true, vec![targets[2].clone()]);
    stop(first_stopped).await;
    let (new, new_stopped) = tokio::time::timeout(deadline, activity.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new, hosts[2]);

    apply(3, false, vec![]);
    stop(new_stopped).await;
    assert_eq!(
        scheduler.module_statuses()[0].state(),
        ModuleState::Disabled
    );
    assert_eq!(scheduler.module_statuses()[0].errors, 0);
    assert!(samples.try_recv().is_err());

    apply(4, true, vec![targets[3].clone()]);
    let (last, last_stopped) = tokio::time::timeout(deadline, activity.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last, hosts[3]);
    tokio::time::timeout(deadline, scheduler.shutdown())
        .await
        .unwrap();
    stop(last_stopped).await;
    assert!(activity.recv().await.is_none());
}

#[tokio::test]
async fn system_resolver_runs_in_its_own_executor() {
    let resolver = TokioDnsResolver::new(1);
    let addresses = resolver.resolve("127.0.0.1", 80).await.unwrap();
    assert_eq!(addresses, vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)]);
}
