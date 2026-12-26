use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pilotd_agent::collector::{
    CollectContext, CollectOutput, Collector, EffectiveModuleConfig, InitContext, SysCollector,
};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{DataQuality, MetricSample};
use pilotd_proto::validate::validate_metric_sample;

const INITIAL: &str = "100 0 1200 1000 200 0 3200 3000 2 500 700";
const BUSY: &str = "104 0 1220 1040 210 0 3450 3040 0 1000 3200 0 0 0 0 0 0";

struct Fixture {
    root: PathBuf,
    collector: SysCollector,
    start: Instant,
}

impl Fixture {
    fn new(test_name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("pilotd-disk-io-{test_name}-{}", std::process::id()));
        let proc = root.join("proc");
        let sys = root.join("sys");
        fs::create_dir_all(&proc).unwrap();
        fs::create_dir_all(sys.join("block")).unwrap();
        fs::write(proc.join("stat"), "cpu 100 0 100 100 0 0 0 0\n").unwrap();
        fs::write(
            proc.join("meminfo"),
            "MemTotal: 1024 kB\nMemAvailable: 512 kB\n",
        )
        .unwrap();
        fs::write(proc.join("softirqs"), " CPU0\nNET_RX: 100\nNET_TX: 100\n").unwrap();
        fs::write(proc.join("loadavg"), "0.10 0.20 0.30 1/10 123\n").unwrap();
        let mut collector = SysCollector::new(1000);
        collector.init(&InitContext {
            sources: SystemSources::from_paths(proc, sys, root.join("dbus"), false),
            cap_eff_mask: 0,
            systemd_units: vec![],
        });
        Self {
            root,
            collector,
            start: Instant::now(),
        }
    }

    fn disk(&self, name: &str, minor: u32, size: u64, diskseq: Option<u64>, stat: &str) -> PathBuf {
        let disk = self.root.join("sys/block").join(name);
        fs::create_dir_all(&disk).unwrap();
        write(&disk, "dev", format!("8:{minor}"));
        write(&disk, "size", size.to_string());
        if let Some(seq) = diskseq {
            write(&disk, "diskseq", seq.to_string());
        }
        write(&disk, "stat", stat);
        disk
    }

    fn tick(&mut self, ms: u64) -> CollectOutput {
        let output = self
            .collector
            .collect(&CollectContext {
                now: self.start + Duration::from_millis(ms),
                collected_at_ms: 1_700_000_000_000 + ms as i64,
                expected_interval_ms: 1000,
                include_details: false,
            })
            .unwrap();
        for sample in disk_samples(&output) {
            validate_metric_sample(sample).unwrap();
        }
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, field: &str, value: impl AsRef<[u8]>) {
    fs::write(path.join(field), value).unwrap();
}

fn disk_samples(output: &CollectOutput) -> impl Iterator<Item = &MetricSample> {
    output
        .samples
        .iter()
        .filter(|sample| sample.metric_id.starts_with("sys.disk_io."))
}

fn metric<'a>(output: &'a CollectOutput, device: &str, name: &str) -> &'a MetricSample {
    disk_samples(output)
        .find(|s| {
            s.metric_id.strip_prefix("sys.disk_io.") == Some(name)
                && s.labels
                    .iter()
                    .any(|l| l.key == "device" && l.value == device)
        })
        .unwrap()
}

fn assert_rate(output: &CollectOutput, id: &str, delta: u64, rate: f64) {
    let sample = metric(output, "sda", id);
    let Some(Value::RateValue(value)) = &sample.value else {
        panic!("expected rate for {id}")
    };
    assert_eq!(sample.covered_duration_ms, Some(2500));
    assert_eq!(sample.quality, DataQuality::Ok as i32);
    assert_eq!((value.delta, value.value_per_sec), (delta, rate));
}

#[test]
fn disk_io_reports_completed_ops_with_monotonic_coverage_and_preserves_zero() {
    let mut fixture = Fixture::new("rates");
    let disk = fixture.disk("sda", 0, 1024, Some(42), INITIAL);
    let first = fixture.tick(0);
    assert_eq!(
        metric(&first, "sda", "in_flight").covered_duration_ms,
        Some(1)
    );
    assert_eq!(disk_samples(&first).count(), 9);
    assert_eq!(metric(&first, "sda", "read_bytes_rate").value, None);
    assert_eq!(
        metric(&first, "sda", "in_flight").value,
        Some(Value::GaugeValue(2.0))
    );
    write(&disk, "stat", BUSY);
    let busy = fixture.tick(2500);
    assert_rate(&busy, "read_bytes_rate", 20 * 512, 4096.0);
    assert_rate(&busy, "write_bytes_rate", 250 * 512, 51200.0);
    assert_rate(&busy, "read_ops_rate", 4, 1.6);
    assert_rate(&busy, "write_ops_rate", 10, 4.0);
    for (key, value) in [
        ("busy_pct", 20.0),
        ("queue_depth", 1.0),
        ("in_flight", 0.0),
        ("read_await_ms", 10.0),
        ("write_await_ms", 4.0),
    ] {
        assert_eq!(
            metric(&busy, "sda", key).value,
            Some(Value::GaugeValue(value))
        );
    }
    let idle = fixture.tick(5000);
    assert_rate(&idle, "read_bytes_rate", 0, 0.0);
    assert_eq!(metric(&idle, "sda", "read_await_ms").value, None);
    assert_eq!(
        metric(&idle, "sda", "busy_pct").value,
        Some(Value::GaugeValue(0.0))
    );
}

#[test]
fn disk_io_rebuilds_baseline_after_reset_device_change_disappearance_and_disable() {
    let mut fixture = Fixture::new("recovery");
    let disk = fixture.disk("sda", 0, 1024, Some(1), BUSY);
    fixture.tick(0);
    write(&disk, "stat", INITIAL);
    let reset = fixture.tick(1000);
    assert_eq!(
        metric(&reset, "sda", "read_bytes_rate").quality,
        DataQuality::CounterReset as i32
    );
    assert_eq!(metric(&reset, "sda", "read_bytes_rate").value, None);
    write(&disk, "diskseq", "2");
    write(&disk, "stat", BUSY);
    let replaced = fixture.tick(2000);
    assert_eq!(
        metric(&replaced, "sda", "in_flight").covered_duration_ms,
        Some(1)
    );
    assert_eq!(
        metric(&replaced, "sda", "write_ops_rate").quality,
        DataQuality::CounterReset as i32
    );
    assert_eq!(metric(&replaced, "sda", "write_ops_rate").value, None);

    fs::remove_dir_all(&disk).unwrap();
    let missing = fixture.tick(3000);
    assert_eq!(
        metric(&missing, "sda", "in_flight").quality,
        DataQuality::NoData as i32
    );
    assert_eq!(metric(&missing, "sda", "in_flight").value, None);
    assert_eq!(disk_samples(&fixture.tick(4000)).count(), 0);
    fixture.disk("sda", 0, 1024, None, INITIAL);
    let restored = fixture.tick(5000);
    assert_eq!(
        metric(&restored, "sda", "in_flight").covered_duration_ms,
        Some(1)
    );
    assert_eq!(metric(&restored, "sda", "read_ops_rate").value, None);
    write(&disk, "stat", BUSY);
    assert!(metric(&fixture.tick(6000), "sda", "read_ops_rate")
        .value
        .is_some());

    let block = fixture.root.join("sys/block");
    let hidden = fixture.root.join("sys/hidden");
    fs::rename(&block, &hidden).unwrap();
    let unavailable = fixture.tick(7000);
    assert!(unavailable.reason.contains("disk I/O unavailable"));
    assert_eq!(metric(&unavailable, "sda", "in_flight").value, None);
    fs::rename(&hidden, &block).unwrap();
    let available = fixture.tick(8000);
    assert_eq!(metric(&available, "sda", "read_ops_rate").value, None);
    assert!(metric(&fixture.tick(9000), "sda", "read_ops_rate")
        .value
        .is_some());

    fixture
        .collector
        .reconfigure(&EffectiveModuleConfig {
            enabled: false,
            interval_ms: 1000,
            topology_every_n: 0,
            include_details: false,
            probe_targets: vec![],
        })
        .unwrap();
    assert_eq!(
        metric(&fixture.tick(18000), "sda", "read_ops_rate").value,
        None
    );
}

#[test]
fn disk_io_skips_partitions_empty_and_bad_devices_and_limits_series() {
    let mut fixture = Fixture::new("device-limit");
    let disk = fixture.disk("sda", 0, 1024, None, INITIAL);
    fs::create_dir_all(disk.join("sda1")).unwrap();
    write(&disk.join("sda1"), "stat", BUSY);
    fixture.disk("empty", 1, 0, None, BUSY);
    fixture.disk("bad", 2, 1024, None, "1 2 3");
    let first = fixture.tick(0);
    assert!(first
        .reason
        .contains("disk I/O: some block device statistics unavailable"));
    assert_eq!(disk_samples(&first).count(), 9);
    for i in 0..19 {
        fixture.disk(&format!("loop{i}"), i + 8, 1024, None, BUSY);
    }
    let limited = fixture.tick(1000);
    assert!(limited
        .reason
        .contains("disk I/O: block device limit reached"));
    assert_eq!(disk_samples(&limited).count(), 16 * 9);
    assert!(metric(&limited, "sda", "read_bytes_rate").value.is_some());
}
