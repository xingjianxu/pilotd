use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_agent::collector::metrics;
use pilotd_agent::collector::{
    CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta, EffectiveModuleConfig,
    InitContext, NetIfCollector, SysCollector,
};
use pilotd_agent::config::{EffectiveConfigSnapshot, LimitsConfig, ModuleSnapshotConfig};
use pilotd_agent::scheduler::{CollectorScheduler, SchedulerConfig};
use pilotd_agent::source::{
    CpuTimes, HwmonReading, HwmonSource, LoadAvg, MemInfo, NetIfCounterReading, NetIfSource,
    NetlinkNetSource, ProcSource, ProcStatSnapshot, PsiReading, PsiResource, SoftirqCounts,
    SourceError, SystemSources, SystemdSource, SystemdUnitSnapshot,
};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{DataQuality, MetricSample, ModuleCapability, ModuleState};
use pilotd_proto::validate::validate_metric_sample;

struct MockProc {
    stats: Mutex<VecDeque<ProcStatSnapshot>>,
    softirqs: Mutex<VecDeque<SoftirqCounts>>,
    mem: MemInfo,
    load: LoadAvg,
    cap_eff: u64,
}

impl ProcSource for MockProc {
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_stat(&self) -> Result<ProcStatSnapshot, SourceError> {
        let mut q = self.stats.lock().unwrap();
        if q.len() > 1 {
            Ok(q.pop_front().unwrap())
        } else {
            Ok(q.front().unwrap().clone())
        }
    }
    fn read_softirqs(&self) -> Result<SoftirqCounts, SourceError> {
        let mut q = self.softirqs.lock().unwrap();
        if q.len() > 1 {
            Ok(q.pop_front().unwrap())
        } else {
            Ok(q.front().unwrap().clone())
        }
    }
    fn read_meminfo(&self) -> Result<MemInfo, SourceError> {
        Ok(self.mem.clone())
    }
    fn read_loadavg(&self) -> Result<LoadAvg, SourceError> {
        Ok(self.load.clone())
    }
    fn read_psi(&self, _resource: PsiResource) -> Result<PsiReading, SourceError> {
        Ok(PsiReading {
            some: [Some(0.0); 3],
            full: [Some(0.0); 3],
        })
    }
    fn read_cap_eff_mask(&self) -> Result<u64, SourceError> {
        Ok(self.cap_eff)
    }
}

struct MockHwmon {
    result: Result<Vec<HwmonReading>, String>,
}

impl HwmonSource for MockHwmon {
    fn probe(&self) -> Result<usize, SourceError> {
        match &self.result {
            Ok(v) if !v.is_empty() => Ok(v.len()),
            Ok(_) => Err(SourceError::Unavailable("no sensors".into())),
            Err(m) => Err(SourceError::Unavailable(m.clone())),
        }
    }
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        match &self.result {
            Ok(v) => Ok(v.clone()),
            Err(m) => Err(SourceError::Unavailable(m.clone())),
        }
    }
}

struct MockSystemd {
    available: bool,
    units: Vec<SystemdUnitSnapshot>,
}

impl SystemdSource for MockSystemd {
    fn probe(&self) -> Result<(), SourceError> {
        if self.available {
            Ok(())
        } else {
            Err(SourceError::Unavailable("dbus socket missing".into()))
        }
    }
    fn read_unit(&self, unit: &str) -> Result<SystemdUnitSnapshot, SourceError> {
        if !self.available {
            return Err(SourceError::Unavailable("dbus socket missing".into()));
        }
        self.units
            .iter()
            .find(|u| u.unit == unit)
            .cloned()
            .ok_or_else(|| SourceError::Unavailable(format!("unit {unit} not found")))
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
        let mut q = self.frames.lock().unwrap();
        if q.len() > 1 {
            Ok(q.pop_front().unwrap())
        } else {
            Ok(q.front().cloned().unwrap_or_default())
        }
    }
}

fn find_sample<'a>(
    samples: &'a [MetricSample],
    metric_id: &str,
    label_key: Option<(&str, &str)>,
) -> Option<&'a MetricSample> {
    samples.iter().find(|s| {
        s.metric_id == metric_id
            && match label_key {
                Some((k, v)) => s.labels.iter().any(|l| l.key == k && l.value == v),
                None => true,
            }
    })
}

fn cpu_times(user: u64, system: u64, idle: u64, iowait: u64, softirq: u64) -> CpuTimes {
    CpuTimes {
        user,
        nice: 0,
        system,
        idle,
        iowait,
        irq: 0,
        softirq,
        steal: 0,
    }
}

fn resume_after_pause(
    collector: &mut impl Collector,
    start: Instant,
    start_ms: i64,
) -> (Vec<MetricSample>, Vec<MetricSample>) {
    let mut config = EffectiveModuleConfig {
        enabled: false,
        interval_ms: 2_000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: Vec::new(),
    };
    collector.reconfigure(&config).unwrap();
    config.enabled = true;
    collector.reconfigure(&config).unwrap();
    let mut poll = |elapsed_ms| {
        collector
            .collect(&CollectContext {
                collected_at_ms: start_ms + elapsed_ms as i64,
                now: start + Duration::from_millis(elapsed_ms),
                expected_interval_ms: 2_000,
                include_details: false,
            })
            .unwrap()
            .samples
    };
    (poll(60_000), poll(62_000))
}

#[test]
fn sys_collector_computes_accurate_cpu_softirq_mem_load_temp_and_systemd() {
    let stat1 = ProcStatSnapshot {
        total: cpu_times(100, 50, 800, 30, 20), // total=1000
        per_cpu: vec![
            ("cpu0".into(), cpu_times(60, 20, 400, 10, 10)), // total=500
            ("cpu1".into(), cpu_times(40, 30, 400, 20, 10)), // total=500
        ],
    };
    // +200 total ticks: busy=user(30)+sys(10)+softirq(20)=60, idle=130, iowait=10 -> util=30%, softirq=10%, iowait=5%
    // cpu0 +100 ticks: user+20, sys+10, softirq+20, idle+50 -> util=50%, softirq=20%
    // cpu1 +100 ticks: user+10, sys+0, softirq+0, idle+80, iowait+10 -> util=10%, softirq=0%
    let stat2 = ProcStatSnapshot {
        total: cpu_times(130, 60, 930, 40, 40),
        per_cpu: vec![
            ("cpu0".into(), cpu_times(80, 30, 450, 10, 30)),
            ("cpu1".into(), cpu_times(50, 30, 480, 30, 10)),
        ],
    };

    let soft1 = SoftirqCounts {
        cpu_names: vec!["cpu0".into(), "cpu1".into()],
        net_rx: vec![1000, 500],
        net_tx: vec![100, 200],
    };
    // Over 2.0s: cpu0 NET_RX +400 (200/s), cpu1 NET_RX +200 (100/s), total 300/s
    //            cpu0 NET_TX +20  (10/s),  cpu1 NET_TX +40  (20/s),  total 30/s
    let soft2 = SoftirqCounts {
        cpu_names: vec!["cpu0".into(), "cpu1".into()],
        net_rx: vec![1400, 700],
        net_tx: vec![120, 240],
    };
    let resumed_stat = |user, idle| ProcStatSnapshot {
        total: cpu_times(user, 60, idle, 40, 40),
        per_cpu: vec![],
    };
    let resumed_softirqs = |tx| SoftirqCounts {
        cpu_names: vec!["cpu0".into(), "cpu1".into()],
        net_rx: vec![5_000, 5_000],
        net_tx: vec![5_000, tx],
    };

    let sources = SystemSources {
        proc_fs: Arc::new(MockProc {
            stats: Mutex::new(VecDeque::from([
                stat1,
                stat2,
                resumed_stat(1_000, 10_000),
                resumed_stat(1_020, 10_080),
            ])),
            softirqs: Mutex::new(VecDeque::from([
                soft1,
                soft2,
                resumed_softirqs(5_000),
                resumed_softirqs(5_100),
            ])),
            mem: MemInfo {
                total_bytes: 8_000_000_000,
                available_bytes: 2_000_000_000,
                free_bytes: Some(1_000_000_000),
                swap_total_bytes: Some(1_000_000_000),
                swap_free_bytes: Some(750_000_000),
                ..MemInfo::default()
            },
            load: LoadAvg {
                load1: 0.75,
                load5: 1.25,
                load15: 1.50,
            },
            cap_eff: 0,
        }),
        hwmon: Arc::new(MockHwmon {
            result: Ok(vec![HwmonReading {
                chip: "coretemp".into(),
                sensor: "Package id 0".into(),
                temp_millicelsius: 47250,
            }]),
        }),
        systemd: Arc::new(MockSystemd {
            available: true,
            units: vec![SystemdUnitSnapshot {
                unit: "pilotd-agent.service".into(),
                active_state: "active".into(),
                restart_count: 2,
                state_since_ms: 1_700_000_000_000,
            }],
        }),
        net_if: Arc::new(ReplayNetIf {
            frames: Mutex::new(VecDeque::new()),
        }),
        topology: Arc::new(pilotd_agent::source::NoopTopologySource),
    };

    let mut collector = SysCollector::new(15_000);
    let cap = collector.init(&InitContext {
        sources,
        cap_eff_mask: 0,
        systemd_units: vec!["pilotd-agent.service".into()],
    });
    assert_eq!(cap.state, ModuleState::Ok as i32);

    let t0 = Instant::now();
    // First tick: establishes CPU/softirq baseline; emits instantaneous mem/load/temp/systemd.
    let out1 = collector
        .collect(&CollectContext {
            collected_at_ms: 1_700_000_010_000,
            now: t0,
            expected_interval_ms: 15_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(out1.state, ModuleState::Ok);
    assert!(find_sample(&out1.samples, metrics::SYS_CPU_UTILIZATION, None).is_none());

    // Second tick (+2s): emits CPU %, SoftIRQ %, NET_RX/NET_TX rates + instantaneous gauges.
    let out2 = collector
        .collect(&CollectContext {
            collected_at_ms: 1_700_000_012_000,
            now: t0 + Duration::from_secs(2),
            expected_interval_ms: 15_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(out2.state, ModuleState::Ok);
    for s in &out2.samples {
        validate_metric_sample(s).unwrap();
    }

    let cpu_total = find_sample(
        &out2.samples,
        metrics::SYS_CPU_UTILIZATION,
        Some(("cpu", "total")),
    )
    .unwrap();
    assert_eq!(cpu_total.covered_duration_ms, Some(2000));
    match cpu_total.value {
        Some(Value::GaugeValue(v)) => assert!((v - 30.0).abs() < 1e-6, "got {v}"),
        _ => panic!("expected gauge"),
    }

    assert!(out2.samples.iter().all(|sample| {
        sample
            .labels
            .iter()
            .all(|label| label.key != "cpu" || label.value == "total")
    }));
    assert!(find_sample(
        &out2.samples,
        metrics::SYS_CPU_IOWAIT_PCT,
        Some(("cpu", "total")),
    )
    .is_some());

    let net_tx_total = find_sample(
        &out2.samples,
        metrics::SYS_SOFTIRQ_NET_TX_RATE,
        Some(("cpu", "total")),
    )
    .unwrap();
    match &net_tx_total.value {
        Some(Value::RateValue(r)) => {
            assert_eq!(r.delta, 60);
            assert!((r.value_per_sec - 30.0).abs() < 1e-6);
        }
        _ => panic!("expected rate"),
    }

    let layer = |name| {
        find_sample(
            &out2.samples,
            pilotd_proto::memory::BREAKDOWN,
            Some(("layer", name)),
        )
        .unwrap()
    };
    assert_eq!(
        layer("apps").value,
        Some(Value::GaugeValue(7_000_000_000.0))
    );
    assert_eq!(layer("slab").quality, DataQuality::NoData as i32);
    assert_eq!(layer("slab").value, None);
    let mem_used_pct = find_sample(&out2.samples, metrics::SYS_MEM_USED_PCT, None).unwrap();
    match mem_used_pct.value {
        Some(Value::GaugeValue(v)) => assert!((v - 75.0).abs() < 1e-6),
        _ => panic!("expected gauge"),
    }

    let temp = find_sample(
        &out2.samples,
        metrics::SYS_TEMP_MILLICELSIUS,
        Some(("chip", "coretemp")),
    )
    .unwrap();
    assert_eq!(temp.value, Some(Value::TempMillicelsius(47250)));

    let unit = find_sample(
        &out2.samples,
        metrics::SYS_SYSTEMD_UNIT_STATE,
        Some(("unit", "pilotd-agent.service")),
    )
    .unwrap();
    match &unit.value {
        Some(Value::StateValue(sv)) => {
            assert_eq!(sv.current_state, "active");
            assert_eq!(sv.restart_count, 2);
            assert_eq!(sv.state_since_ms, 1_700_000_000_000);
        }
        _ => panic!("expected state value"),
    }

    let (first, resumed) = resume_after_pause(&mut collector, t0, 1_700_000_010_000);
    for metric in [
        metrics::SYS_CPU_UTILIZATION,
        metrics::SYS_SOFTIRQ_NET_TX_RATE,
    ] {
        assert!(find_sample(&first, metric, None).is_none());
    }

    let cpu = find_sample(&resumed, metrics::SYS_CPU_UTILIZATION, None).unwrap();
    assert_eq!(cpu.value, Some(Value::GaugeValue(20.0)));
    assert_eq!(cpu.covered_duration_ms, Some(2_000));
    let net_tx = find_sample(&resumed, metrics::SYS_SOFTIRQ_NET_TX_RATE, None).unwrap();
    assert_eq!(net_tx.covered_duration_ms, Some(2_000));
    assert!(matches!(&net_tx.value, Some(Value::RateValue(rate)) if rate.delta == 100));
}

#[test]
fn net_if_collector_handles_known_traffic_real_zero_counter_reset_and_device_replacement() {
    let mk = |ifindex, rx_b, tx_b, rx_p, tx_p, rx_d, tx_d, rx_e, tx_e| NetIfCounterReading {
        ifindex,
        name: "eth0".into(),
        operstate: "up".into(),
        mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
        rx_bytes: rx_b,
        tx_bytes: tx_b,
        rx_packets: rx_p,
        tx_packets: tx_p,
        rx_dropped: rx_d,
        tx_dropped: tx_d,
        rx_errors: rx_e,
        tx_errors: tx_e,
        ..Default::default()
    };

    let frames = VecDeque::from([
        vec![mk(2, 10_000, 20_000, 100, 200, 1, 2, 0, 0)], // t0 baseline
        vec![mk(2, 14_000, 26_000, 140, 260, 3, 2, 1, 0)], // t1 +2s: rx 2000B/s, tx 3000B/s, rx_pps 20, tx_pps 30, rx_drop 2, rx_err 1
        vec![mk(2, 14_000, 26_000, 140, 260, 3, 2, 1, 0)], // t2 +4s: real zero traffic
        vec![mk(2, 500, 100, 5, 1, 0, 0, 0, 0)],           // t3 +6s: counter reset!
        vec![mk(2, 2_500, 1_100, 25, 11, 0, 0, 0, 0)], // t4 +8s: normal after reset (+1000B/s rx, +500B/s tx)
        vec![mk(9, 99_999, 88_888, 999, 888, 0, 0, 0, 0)], // t5 +10s: device replaced (ifindex 2 -> 9)!
        vec![mk(9, 109_999, 98_888, 1099, 988, 0, 0, 0, 0)], // t6 +60s: monitoring resumes
        vec![mk(9, 110_399, 99_088, 1103, 990, 0, 0, 0, 0)], // t7 +62s: traffic after resuming
    ]);

    let sources = SystemSources {
        proc_fs: Arc::new(MockProc {
            stats: Mutex::new(VecDeque::new()),
            softirqs: Mutex::new(VecDeque::new()),
            mem: MemInfo {
                total_bytes: 1,
                available_bytes: 1,
                free_bytes: Some(1),
                swap_total_bytes: Some(0),
                swap_free_bytes: Some(0),
                ..MemInfo::default()
            },
            load: LoadAvg {
                load1: 0.0,
                load5: 0.0,
                load15: 0.0,
            },
            cap_eff: 0,
        }),
        hwmon: Arc::new(MockHwmon {
            result: Err("none".into()),
        }),
        systemd: Arc::new(MockSystemd {
            available: false,
            units: vec![],
        }),
        net_if: Arc::new(ReplayNetIf {
            frames: Mutex::new(frames),
        }),
        topology: Arc::new(pilotd_agent::source::NoopTopologySource),
    };

    let mut collector = NetIfCollector::new(5_000);
    let cap = collector.init(&InitContext {
        sources,
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    assert_eq!(cap.state, ModuleState::Ok as i32);

    let t0 = Instant::now();
    // t0: baseline only -> no rate emitted
    let o0 = collector
        .collect(&CollectContext {
            collected_at_ms: 1000,
            now: t0,
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    assert!(find_sample(&o0.samples, metrics::NET_IF_RX_BYTES_RATE, None).is_none());

    // t1: known traffic
    let o1 = collector
        .collect(&CollectContext {
            collected_at_ms: 3000,
            now: t0 + Duration::from_secs(2),
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    for s in &o1.samples {
        validate_metric_sample(s).unwrap();
    }
    let rx_rate = find_sample(
        &o1.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "eth0")),
    )
    .unwrap();
    match &rx_rate.value {
        Some(Value::RateValue(r)) => {
            assert_eq!(r.delta, 4000);
            assert!((r.value_per_sec - 2000.0).abs() < 1e-6);
        }
        _ => panic!("expected rx rate"),
    }
    let rx_drop = find_sample(
        &o1.samples,
        metrics::NET_IF_RX_DROPPED,
        Some(("iface", "eth0")),
    )
    .unwrap();
    assert_eq!(rx_drop.value, Some(Value::CounterDelta(2)));
    let rx_err = find_sample(
        &o1.samples,
        metrics::NET_IF_RX_ERRORS,
        Some(("iface", "eth0")),
    )
    .unwrap();
    assert_eq!(rx_err.value, Some(Value::CounterDelta(1)));

    // t2: real zero traffic -> DATA_QUALITY_OK with explicit 0.0
    let o2 = collector
        .collect(&CollectContext {
            collected_at_ms: 5000,
            now: t0 + Duration::from_secs(4),
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    let rx_zero = find_sample(
        &o2.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "eth0")),
    )
    .unwrap();
    assert_eq!(rx_zero.quality, DataQuality::Ok as i32);
    match &rx_zero.value {
        Some(Value::RateValue(r)) => {
            assert_eq!(r.delta, 0);
            assert_eq!(r.value_per_sec, 0.0);
        }
        _ => panic!("expected explicit 0 rate"),
    }

    // t3: counter reset -> DATA_QUALITY_COUNTER_RESET, no negative or wrap spike
    let o3 = collector
        .collect(&CollectContext {
            collected_at_ms: 7000,
            now: t0 + Duration::from_secs(6),
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    for s in &o3.samples {
        validate_metric_sample(s).unwrap();
    }
    let rx_reset = find_sample(
        &o3.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "eth0")),
    )
    .unwrap();
    assert_eq!(rx_reset.quality, DataQuality::CounterReset as i32);
    assert!(rx_reset.value.is_none());

    // t4: recovered baseline
    let o4 = collector
        .collect(&CollectContext {
            collected_at_ms: 9000,
            now: t0 + Duration::from_secs(8),
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    let rx_rec = find_sample(
        &o4.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "eth0")),
    )
    .unwrap();
    match &rx_rec.value {
        Some(Value::RateValue(r)) => {
            assert_eq!(r.delta, 2000);
            assert!((r.value_per_sec - 1000.0).abs() < 1e-6);
        }
        _ => panic!("expected recovered rate"),
    }

    // t5: device replacement (ifindex 2 -> 9) -> DATA_QUALITY_COUNTER_RESET, no spike!
    let o5 = collector
        .collect(&CollectContext {
            collected_at_ms: 11000,
            now: t0 + Duration::from_secs(10),
            expected_interval_ms: 2000,
            include_details: false,
        })
        .unwrap();
    let rx_repl = find_sample(
        &o5.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "eth0")),
    )
    .unwrap();
    assert_eq!(rx_repl.quality, DataQuality::CounterReset as i32);
    assert!(rx_repl.value.is_none());

    let (first, resumed) = resume_after_pause(&mut collector, t0, 1000);
    assert!(find_sample(&first, metrics::NET_IF_RX_BYTES_RATE, None).is_none());
    assert!(find_sample(&first, metrics::NET_IF_OPERSTATE, None).is_some());

    let rx_rate = find_sample(&resumed, metrics::NET_IF_RX_BYTES_RATE, None).unwrap();
    assert_eq!(rx_rate.covered_duration_ms, Some(2_000));
    assert!(matches!(&rx_rate.value, Some(Value::RateValue(rate)) if rate.delta == 400));
}

#[test]
fn real_netlink_observes_loopback_udp_traffic() {
    let sources = SystemSources {
        proc_fs: Arc::new(MockProc {
            stats: Mutex::new(VecDeque::new()),
            softirqs: Mutex::new(VecDeque::new()),
            mem: MemInfo {
                total_bytes: 1,
                available_bytes: 1,
                free_bytes: Some(1),
                swap_total_bytes: Some(0),
                swap_free_bytes: Some(0),
                ..MemInfo::default()
            },
            load: LoadAvg {
                load1: 0.0,
                load5: 0.0,
                load15: 0.0,
            },
            cap_eff: 0,
        }),
        hwmon: Arc::new(MockHwmon {
            result: Err("none".into()),
        }),
        systemd: Arc::new(MockSystemd {
            available: false,
            units: vec![],
        }),
        net_if: Arc::new(NetlinkNetSource::new()),
        topology: Arc::new(pilotd_agent::source::NoopTopologySource),
    };

    let mut collector = NetIfCollector::new(1000);
    let cap = collector.init(&InitContext {
        sources,
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    assert_eq!(cap.state, ModuleState::Ok as i32);

    let t0 = Instant::now();
    collector
        .collect(&CollectContext {
            collected_at_ms: 1000,
            now: t0,
            expected_interval_ms: 1000,
            include_details: false,
        })
        .unwrap();

    // Send 16 x 1024B UDP packets across loopback
    let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dst = recv_sock.local_addr().unwrap();
    let send_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let payload = [0x5Au8; 1024];
    let mut recv_buf = [0u8; 2048];
    for _ in 0..16 {
        send_sock.send_to(&payload, dst).unwrap();
        let (n, _) = recv_sock.recv_from(&mut recv_buf).unwrap();
        assert_eq!(n, 1024);
    }

    let out = collector
        .collect(&CollectContext {
            collected_at_ms: 2000,
            now: t0 + Duration::from_secs(1),
            expected_interval_ms: 1000,
            include_details: false,
        })
        .unwrap();
    let lo_rx = find_sample(
        &out.samples,
        metrics::NET_IF_RX_BYTES_RATE,
        Some(("iface", "lo")),
    )
    .unwrap();
    let lo_rx_pkts = find_sample(
        &out.samples,
        metrics::NET_IF_RX_PACKETS_RATE,
        Some(("iface", "lo")),
    )
    .unwrap();
    match (&lo_rx.value, &lo_rx_pkts.value) {
        (Some(Value::RateValue(rb)), Some(Value::RateValue(rp))) => {
            assert!(
                rb.delta >= 16 * 1024,
                "expected >=16384 bytes, got {}",
                rb.delta
            );
            assert!(rp.delta >= 16, "expected >=16 packets, got {}", rp.delta);
        }
        _ => panic!("expected loopback rates"),
    }
}

struct PrivilegedDummyCollector {
    shutdown_flag: Arc<AtomicBool>,
}

impl Collector for PrivilegedDummyCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "conntrack",
            min_interval_ms: 1000,
            default_interval_ms: 5000,
            supports_details: true,
            required_caps: 1u64 << 12, // CAP_NET_ADMIN
        }
    }
    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: "conntrack".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 1000,
            supports_details: true,
            reason: String::new(),
        }
    }
    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }
    fn collect(&mut self, _ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        Ok(CollectOutput::ok(vec![]))
    }
    fn shutdown(&mut self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
    }
}

struct OptionalUnprivilegedModule {
    shutdown_flag: Arc<AtomicBool>,
}

impl Collector for OptionalUnprivilegedModule {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "probe",
            min_interval_ms: 2000,
            default_interval_ms: 5000,
            supports_details: false,
            required_caps: 0,
        }
    }
    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: "probe".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 2000,
            supports_details: false,
            reason: String::new(),
        }
    }
    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }
    fn collect(&mut self, _ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        Ok(CollectOutput::ok(vec![]))
    }
    fn shutdown(&mut self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn scheduler_degrades_independently_clamps_intervals_and_defaults_to_sys_netif_without_snapshot(
) {
    let sources = SystemSources {
        proc_fs: Arc::new(MockProc {
            stats: Mutex::new(VecDeque::from([ProcStatSnapshot {
                total: cpu_times(10, 10, 80, 0, 0),
                per_cpu: vec![("cpu0".into(), cpu_times(10, 10, 80, 0, 0))],
            }])),
            softirqs: Mutex::new(VecDeque::from([SoftirqCounts {
                cpu_names: vec!["cpu0".into()],
                net_rx: vec![10],
                net_tx: vec![5],
            }])),
            mem: MemInfo {
                total_bytes: 1024 * 1024,
                available_bytes: 512 * 1024,
                free_bytes: Some(256 * 1024),
                swap_total_bytes: Some(0),
                swap_free_bytes: Some(0),
                ..MemInfo::default()
            },
            load: LoadAvg {
                load1: 0.1,
                load5: 0.2,
                load15: 0.3,
            },
            cap_eff: 0, // Zero capabilities!
        }),
        hwmon: Arc::new(MockHwmon {
            result: Err("no hwmon sensors".into()),
        }),
        systemd: Arc::new(MockSystemd {
            available: false,
            units: vec![],
        }),
        net_if: Arc::new(ReplayNetIf {
            frames: Mutex::new(VecDeque::from([vec![NetIfCounterReading {
                ifindex: 1,
                name: "lo".into(),
                operstate: "unknown".into(),
                mac: vec![],
                rx_bytes: 100,
                tx_bytes: 100,
                rx_packets: 1,
                tx_packets: 1,
                rx_dropped: 0,
                tx_dropped: 0,
                rx_errors: 0,
                tx_errors: 0,
                ..Default::default()
            }]])),
        }),
        topology: Arc::new(pilotd_agent::source::NoopTopologySource),
    };

    let priv_shutdown = Arc::new(AtomicBool::new(false));
    let probe_shutdown = Arc::new(AtomicBool::new(false));
    let collectors: Vec<Box<dyn Collector>> = vec![
        Box::new(SysCollector::new(15_000)),
        Box::new(NetIfCollector::new(15_000)),
        Box::new(PrivilegedDummyCollector {
            shutdown_flag: priv_shutdown.clone(),
        }),
        Box::new(OptionalUnprivilegedModule {
            shutdown_flag: probe_shutdown.clone(),
        }),
    ];

    let cfg = SchedulerConfig {
        limits: LimitsConfig {
            min_interval_ms: 1500,
            max_boost_ttl_secs: 60,
            max_flow_entries: 2000,
        },
        default_interval_ms: 15_000,
        systemd_units: vec!["pilotd-agent.service".into()],
        ..SchedulerConfig::default()
    };

    // No offline snapshot => only low-freq sys and net_if enabled!
    let (scheduler, mut rx) = CollectorScheduler::start(collectors, sources, cfg, None);

    // Wait for initial tick from sys and net_if
    let mut seen_sys = false;
    let mut seen_net = false;
    let deadline = tokio::time::sleep(Duration::from_secs(3));
    tokio::pin!(deadline);
    while !(seen_sys && seen_net) {
        tokio::select! {
            _ = &mut deadline => panic!("timed out waiting for sys and net_if samples"),
            Some(batch) = rx.recv() => {
                if batch.module_id == "sys" { seen_sys = true; }
                if batch.module_id == "net_if" { seen_net = true; }
            }
        }
    }

    let statuses = scheduler.module_statuses();
    let by_id = |id: &str| statuses.iter().find(|s| s.module_id == id).unwrap();

    // sys is Degraded (missing hwmon & dbus) yet still emits metrics
    assert_eq!(by_id("sys").state, ModuleState::Degraded as i32);
    assert!(by_id("sys").samples_emitted > 0);
    assert!(by_id("sys").reason.contains("hwmon"));
    assert!(by_id("sys").reason.contains("dbus"));

    // net_if is Ok and unaffected
    assert_eq!(by_id("net_if").state, ModuleState::Ok as i32);
    assert!(by_id("net_if").samples_emitted > 0);

    // conntrack rejected due to missing CAP_NET_ADMIN without blocking startup
    assert_eq!(
        by_id("conntrack").state,
        ModuleState::PermissionDenied as i32
    );
    assert!(priv_shutdown.load(Ordering::SeqCst));

    // probe is disabled by default when no valid offline snapshot exists
    assert_eq!(by_id("probe").state, ModuleState::Disabled as i32);

    // Hardware protection lower bound clamps requested 200ms -> max(meta 1000, limits 1500) = 1500ms
    let clamped = scheduler.update_schedule("sys", true, 200, true).unwrap();
    assert_eq!(clamped.interval_ms, 1500);
    assert!(!clamped.include_details);

    scheduler.shutdown().await;
    assert!(probe_shutdown.load(Ordering::SeqCst));
}

struct SlowFirstTick {
    started: Option<tokio::sync::oneshot::Sender<()>>,
    release: std::sync::mpsc::Receiver<()>,
    attempts: Arc<AtomicUsize>,
}

impl Collector for SlowFirstTick {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "sys",
            min_interval_ms: 20,
            default_interval_ms: 20,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, _ctx: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: "sys".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: 20,
            ..Default::default()
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(started) = self.started.take() {
            let _ = started.send(());
            let _ = self.release.recv_timeout(Duration::from_secs(5));
        }
        Ok(CollectOutput::ok(vec![MetricSample {
            metric_id: metrics::SYS_MEM_USED_PCT.into(),
            collected_at_ms: ctx.collected_at_ms,
            value: Some(Value::GaugeValue(attempt as f64)),
            ..Default::default()
        }]))
    }

    fn shutdown(&mut self) {}
}

#[tokio::test]
async fn scheduler_discards_timed_out_tick_and_applies_pending_config_before_retry() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let attempts = Arc::new(AtomicUsize::new(0));
    let collector = SlowFirstTick {
        started: Some(started_tx),
        release: release_rx,
        attempts: attempts.clone(),
    };
    let root = std::env::temp_dir().join("pilotd-slow-tick");
    let sources = SystemSources::from_paths(root.clone(), root.clone(), root, false);
    let (scheduler, mut samples) = CollectorScheduler::start(
        vec![Box::new(collector)],
        sources,
        SchedulerConfig {
            limits: LimitsConfig {
                min_interval_ms: 20,
                ..LimitsConfig::default()
            },
            default_interval_ms: 20,
            collect_timeout_ms: 100,
            ..SchedulerConfig::default()
        },
        None,
    );
    let deadline = Duration::from_secs(2);
    tokio::time::timeout(deadline, started_rx)
        .await
        .unwrap()
        .unwrap();
    let status = || scheduler.module_statuses().pop().unwrap();
    let wait_for_state = |state| async move {
        tokio::time::timeout(deadline, async {
            while status().state() != state {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    };

    wait_for_state(ModuleState::Error).await;
    // Hold the collector across another full timeout and several tick deadlines.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(status().errors, 1);

    scheduler.update_schedule("sys", false, 20, false).unwrap();
    release_tx.send(()).unwrap();
    wait_for_state(ModuleState::Disabled).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        samples.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));

    scheduler.update_schedule("sys", true, 20, false).unwrap();
    let batch = tokio::time::timeout(deadline, samples.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.samples[0].value, Some(Value::GaugeValue(2.0)));
    assert_eq!(status().errors, 1);
    scheduler.shutdown().await;
}

#[test]
fn offline_config_snapshot_ignores_corrupt_or_zero_version_files() {
    let dir = std::env::temp_dir().join(format!("pilotd-snap-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("effective-config.json");

    assert!(EffectiveConfigSnapshot::load_from_state_dir(&dir).is_none());

    std::fs::write(&path, "{not-json").unwrap();
    assert!(EffectiveConfigSnapshot::load_from_state_dir(&dir).is_none());

    let zero_snap = EffectiveConfigSnapshot {
        version: 0,
        modules: [(
            "sys".into(),
            ModuleSnapshotConfig {
                enabled: true,
                realtime_interval_ms: 0,
                interval_ms: 5000,
                topology_every_n: 10,
                details_allowed: false,
                probe_targets: vec![],
            },
        )]
        .into_iter()
        .collect(),
        last_ack_status: String::new(),
        last_ack_reason: String::new(),
    };
    std::fs::write(&path, serde_json::to_string(&zero_snap).unwrap()).unwrap();
    assert!(EffectiveConfigSnapshot::load_from_state_dir(&dir).is_none());

    let valid_snap = EffectiveConfigSnapshot {
        version: 3,
        modules: zero_snap.modules,
        last_ack_status: "applied".into(),
        last_ack_reason: String::new(),
    };
    std::fs::write(&path, serde_json::to_string(&valid_snap).unwrap()).unwrap();
    let loaded = EffectiveConfigSnapshot::load_from_state_dir(&dir).unwrap();
    assert_eq!(loaded.version, 3);

    let _ = std::fs::remove_dir_all(&dir);
}
