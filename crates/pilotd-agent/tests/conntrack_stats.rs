use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, ConntrackCollector, InitContext,
};
use pilotd_agent::source::conntrack::{ConntrackCapacity, ConntrackCpuStats, ConntrackStatsSource};
use pilotd_agent::source::{
    HwmonReading, HwmonSource, LoadAvg, MemInfo, NetIfCounterReading, NetIfSource,
    NoopTopologySource, ProcSource, ProcStatSnapshot, SoftirqCounts, SourceError, SystemSources,
    SystemdSource, SystemdUnitSnapshot,
};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{DataQuality, MetricSample, ModuleState};

struct StubProc;
impl ProcSource for StubProc {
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
struct StubHwmon;
impl HwmonSource for StubHwmon {
    fn probe(&self) -> Result<usize, SourceError> {
        Ok(0)
    }
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        Ok(vec![])
    }
}
struct StubSystemd;
impl SystemdSource for StubSystemd {
    fn probe(&self) -> Result<(), SourceError> {
        Ok(())
    }
    fn read_unit(&self, _u: &str) -> Result<SystemdUnitSnapshot, SourceError> {
        Err(SourceError::Unavailable("unused".into()))
    }
}
struct StubNet;
impl NetIfSource for StubNet {
    fn source_name(&self) -> &'static str {
        "stub"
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
            proc_fs: Arc::new(StubProc),
            hwmon: Arc::new(StubHwmon),
            systemd: Arc::new(StubSystemd),
            net_if: Arc::new(StubNet),
            topology: Arc::new(NoopTopologySource),
        },
        cap_eff_mask: 0,
        systemd_units: vec![],
    }
}

struct MockCtSource {
    caps: Mutex<VecDeque<Result<ConntrackCapacity, SourceError>>>,
    stats: Mutex<VecDeque<Result<Vec<ConntrackCpuStats>, SourceError>>>,
    cap_calls: AtomicUsize,
    stats_calls: AtomicUsize,
}

impl MockCtSource {
    fn new(
        caps: Vec<Result<ConntrackCapacity, SourceError>>,
        stats: Vec<Result<Vec<ConntrackCpuStats>, SourceError>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            caps: Mutex::new(caps.into()),
            stats: Mutex::new(stats.into()),
            cap_calls: AtomicUsize::new(0),
            stats_calls: AtomicUsize::new(0),
        })
    }
}

impl ConntrackStatsSource for MockCtSource {
    fn read_capacity(&self) -> Result<ConntrackCapacity, SourceError> {
        self.cap_calls.fetch_add(1, Ordering::SeqCst);
        let mut q = self.caps.lock().unwrap();
        if q.len() > 1 {
            q.pop_front().unwrap()
        } else {
            match q.front() {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(SourceError::PermissionDenied(s))) => {
                    Err(SourceError::PermissionDenied(s.clone()))
                }
                Some(Err(SourceError::Unavailable(s))) => Err(SourceError::Unavailable(s.clone())),
                _ => Err(SourceError::Unavailable("empty".into())),
            }
        }
    }

    fn read_cpu_stats(&self) -> Result<Vec<ConntrackCpuStats>, SourceError> {
        self.stats_calls.fetch_add(1, Ordering::SeqCst);
        let mut q = self.stats.lock().unwrap();
        if q.len() > 1 {
            q.pop_front().unwrap()
        } else {
            match q.front() {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(SourceError::PermissionDenied(s))) => {
                    Err(SourceError::PermissionDenied(s.clone()))
                }
                Some(Err(SourceError::Unavailable(s))) => Err(SourceError::Unavailable(s.clone())),
                _ => Err(SourceError::Unavailable("empty".into())),
            }
        }
    }
}

fn find<'a>(samples: &'a [MetricSample], id: &str) -> &'a MetricSample {
    samples.iter().find(|s| s.metric_id == id).unwrap()
}

fn ctx(ts: i64) -> CollectContext {
    CollectContext {
        collected_at_ms: ts,
        now: Instant::now(),
        expected_interval_ms: 15_000,
        include_details: false,
    }
}

#[test]
fn per_cpu_exception_deltas_regression_missing_and_zero_max() {
    let src = MockCtSource::new(
        vec![
            Ok(ConntrackCapacity {
                count: 512,
                max: 2048,
            }),
            Ok(ConntrackCapacity {
                count: 640,
                max: 2048,
            }),
            // Zero denominator must emit NO_DATA for utilization_pct instead of fake 0%.
            Ok(ConntrackCapacity { count: 10, max: 0 }),
        ],
        vec![
            // init() baseline
            Ok(vec![
                ConntrackCpuStats {
                    cpu_id: 0,
                    insert_failed: Some(10),
                    drop: Some(5),
                    early_drop: None,
                },
                ConntrackCpuStats {
                    cpu_id: 1,
                    insert_failed: Some(20),
                    drop: Some(3),
                    early_drop: None,
                },
            ]),
            // Tick 1: CPU0 +2 insert_failed, +1 drop; CPU1 +3 insert_failed, +4 drop; early_drop missing -> NO_DATA
            Ok(vec![
                ConntrackCpuStats {
                    cpu_id: 0,
                    insert_failed: Some(12),
                    drop: Some(6),
                    early_drop: None,
                },
                ConntrackCpuStats {
                    cpu_id: 1,
                    insert_failed: Some(23),
                    drop: Some(7),
                    early_drop: None,
                },
            ]),
            // Tick 2: CPU0 insert_failed regresses (12 -> 1) -> COUNTER_RESET, drop continues (+2)
            Ok(vec![
                ConntrackCpuStats {
                    cpu_id: 0,
                    insert_failed: Some(1),
                    drop: Some(8),
                    early_drop: Some(0),
                },
                ConntrackCpuStats {
                    cpu_id: 1,
                    insert_failed: Some(25),
                    drop: Some(7),
                    early_drop: Some(0),
                },
            ]),
        ],
    );

    let mut c = ConntrackCollector::new(15_000, src.clone());
    assert!(c.meta().min_interval_ms >= 5_000);
    let cap = c.init(&dummy_init_ctx());
    assert_eq!(cap.state, ModuleState::Ok as i32);
    assert_eq!(src.cap_calls.load(Ordering::SeqCst), 1);
    assert_eq!(src.stats_calls.load(Ordering::SeqCst), 1);

    // Tick 1
    let o1 = c.collect(&ctx(15_000)).unwrap();
    assert_eq!(src.cap_calls.load(Ordering::SeqCst), 2);
    assert_eq!(src.stats_calls.load(Ordering::SeqCst), 2);
    match &find(&o1.samples, metrics::CONNTRACK_UTILIZATION_PCT).value {
        Some(Value::GaugeValue(v)) => assert!((*v - 31.25).abs() < 1e-6),
        other => panic!("unexpected util: {other:?}"),
    }
    assert_eq!(
        find(&o1.samples, metrics::CONNTRACK_INSERT_FAILED).value,
        Some(Value::CounterDelta(5))
    );
    assert_eq!(
        find(&o1.samples, metrics::CONNTRACK_DROP).value,
        Some(Value::CounterDelta(5))
    );
    let early1 = find(&o1.samples, metrics::CONNTRACK_EARLY_DROP);
    assert_eq!(early1.quality, DataQuality::NoData as i32);
    assert!(early1.value.is_none());

    // Tick 2: regression rebuilds baseline without negative/zero fabrication; zero max emits NO_DATA util.
    let o2 = c.collect(&ctx(30_000)).unwrap();
    assert_eq!(o2.state, ModuleState::Degraded);
    let util2 = find(&o2.samples, metrics::CONNTRACK_UTILIZATION_PCT);
    assert_eq!(util2.quality, DataQuality::NoData as i32);
    assert!(util2.value.is_none());
    let ins2 = find(&o2.samples, metrics::CONNTRACK_INSERT_FAILED);
    assert_eq!(ins2.quality, DataQuality::CounterReset as i32);
    assert!(ins2.value.is_none());
    assert_eq!(
        find(&o2.samples, metrics::CONNTRACK_DROP).value,
        Some(Value::CounterDelta(2))
    );
}

#[test]
fn independent_degradation_for_capacity_and_stats() {
    // Capacity readable, ctnetlink stats permission denied.
    let src_stats_denied = MockCtSource::new(
        vec![Ok(ConntrackCapacity {
            count: 42,
            max: 1000,
        })],
        vec![Err(SourceError::PermissionDenied("EPERM".into()))],
    );
    let mut c1 = ConntrackCollector::new(15_000, src_stats_denied);
    let cap1 = c1.init(&dummy_init_ctx());
    assert_eq!(cap1.state, ModuleState::Degraded as i32);
    assert!(cap1.reason.contains("stats:"));
    let o1 = c1.collect(&ctx(15_000)).unwrap();
    assert_eq!(
        find(&o1.samples, metrics::CONNTRACK_COUNT).value,
        Some(Value::GaugeValue(42.0))
    );
    assert_eq!(
        find(&o1.samples, metrics::CONNTRACK_DROP).quality,
        DataQuality::NoData as i32
    );

    // Capacity missing (kernel unsupported), ctnetlink stats readable.
    let src_cap_missing = MockCtSource::new(
        vec![Err(SourceError::Unavailable("ENOENT".into()))],
        vec![
            Ok(vec![ConntrackCpuStats {
                cpu_id: 0,
                insert_failed: Some(1),
                drop: Some(2),
                early_drop: Some(3),
            }]),
            Ok(vec![ConntrackCpuStats {
                cpu_id: 0,
                insert_failed: Some(4),
                drop: Some(2),
                early_drop: Some(5),
            }]),
        ],
    );
    let mut c2 = ConntrackCollector::new(15_000, src_cap_missing);
    let cap2 = c2.init(&dummy_init_ctx());
    assert_eq!(cap2.state, ModuleState::Degraded as i32);
    assert!(cap2.reason.contains("capacity:"));
    let o2 = c2.collect(&ctx(15_000)).unwrap();
    assert_eq!(
        find(&o2.samples, metrics::CONNTRACK_COUNT).quality,
        DataQuality::NoData as i32
    );
    assert_eq!(
        find(&o2.samples, metrics::CONNTRACK_INSERT_FAILED).value,
        Some(Value::CounterDelta(3))
    );
    assert_eq!(
        find(&o2.samples, metrics::CONNTRACK_EARLY_DROP).value,
        Some(Value::CounterDelta(2))
    );
}
