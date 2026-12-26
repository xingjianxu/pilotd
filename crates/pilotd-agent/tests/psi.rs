use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pilotd_agent::collector::{CollectContext, Collector, InitContext, SysCollector};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit};
use pilotd_proto::validate::validate_metric_sample;

struct ProcFixture(PathBuf);

impl ProcFixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pilotd-psi-{}", rand::random::<u64>()));
        fs::create_dir_all(root.join("pressure")).unwrap();
        let fixture = Self(root);
        fixture.write("stat", "cpu 10 0 5 30 0 0 0 0\n");
        fixture.write("meminfo", "MemTotal: 1024 kB\nMemAvailable: 512 kB\n");
        fixture.write("loadavg", "0.15 0.56 1.34 1/2 3\n");
        fixture.write("softirqs", "CPU0\nNET_TX: 8\nNET_RX: 26\n");
        fixture
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }
}

impl Drop for ProcFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read<'a>(
    samples: &'a [MetricSample],
    metric: &str,
    resource: &str,
    stall: &str,
) -> Option<&'a MetricSample> {
    samples.iter().find(|sample| {
        sample.metric_id == metric
            && sample
                .labels
                .iter()
                .any(|l| l.key == "resource" && l.value == resource)
            && sample
                .labels
                .iter()
                .any(|l| l.key == "stall" && l.value == stall)
    })
}

#[test]
fn sys_collects_psi_without_padding_and_preserves_unaffected_sources() {
    let fixture = ProcFixture::new();
    fixture.write(
        "pressure/cpu",
        "some avg10=0.00 avg60=1.42 avg300=2.31 total=8678\n",
    );
    fixture.write(
        "pressure/memory",
        "some avg10=1.00 avg60=2.00 avg300=3.00 total=66\nfull avg10=0.40 avg60=0.50 avg300=0.75 total=2\n",
    );
    fixture.write(
        "pressure/io",
        "some avg10=0.80 avg60=invalid avg300=14.56 total=28\nfull avg10=0.00 avg60=0.05 avg300=0.10 total=3\n",
    );

    let mut sys = SysCollector::new(15_000);
    sys.init(&InitContext {
        sources: SystemSources::from_paths(
            fixture.0.clone(),
            fixture.0.join("sysfs"),
            fixture.0.join("dbus.sock"),
            false,
        ),
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    let t0 = Instant::now();
    let mut collect = |index| {
        sys.collect(&CollectContext {
            now: t0 + Duration::from_secs(index),
            collected_at_ms: 1_700_000_000_000 + 1000 * index as i64,
            expected_interval_ms: 1000,
            include_details: false,
        })
        .unwrap()
    };
    let first = collect(0);
    assert_eq!(
        first
            .samples
            .iter()
            .filter(|s| s.metric_id.starts_with("sys.psi."))
            .count(),
        14,
    );
    assert!(first.reason.contains("PSI io incomplete"));
    let idle = read(&first.samples, "sys.psi.avg10_pct", "cpu", "some").unwrap();
    assert_eq!(idle.value, Some(Value::GaugeValue(0.0)));
    assert_eq!(idle.quality, DataQuality::Ok as i32);
    assert_eq!(idle.kind, MetricKind::Gauge as i32);
    assert_eq!(idle.unit, MetricUnit::Percent as i32);
    assert_eq!(idle.covered_duration_ms, Some(1));
    assert!(read(&first.samples, "sys.psi.avg60_pct", "io", "some").is_none());
    for sample in &first.samples {
        validate_metric_sample(sample).unwrap();
    }

    fs::remove_file(fixture.0.join("pressure/memory")).unwrap();
    fixture.write(
        "pressure/cpu",
        "some avg10=2.15 avg60=1.60 avg300=2.58 total=8679\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
    );
    let failed = collect(1);
    assert!(failed.reason.contains("PSI memory"));
    assert!(read(&failed.samples, "sys.psi.avg10_pct", "cpu", "full").is_none());
    assert_eq!(
        read(&failed.samples, "sys.psi.avg300_pct", "io", "some")
            .unwrap()
            .value,
        Some(Value::GaugeValue(14.56)),
    );
    assert!(failed
        .samples
        .iter()
        .any(|s| s.metric_id == "sys.mem.used_pct"));
    let cpu = read(&failed.samples, "sys.psi.avg10_pct", "cpu", "some").unwrap();
    assert_eq!(cpu.covered_duration_ms, Some(1000));
    let unavailable = read(&failed.samples, "sys.psi.avg300_pct", "memory", "full").unwrap();
    assert_eq!(unavailable.quality, DataQuality::NoData as i32);
    assert_eq!(unavailable.coverage, CoverageState::Unavailable as i32);
    assert_eq!(unavailable.value, None);
    validate_metric_sample(unavailable).unwrap();

    let still_failed = collect(2);
    assert!(read(
        &still_failed.samples,
        "sys.psi.avg300_pct",
        "memory",
        "full"
    )
    .is_none());

    fixture.write(
        "pressure/memory",
        "some avg10=1.00 avg60=2.00 avg300=3.00 total=68\nfull avg10=0.60 avg60=0.80 avg300=0.95 total=5\n",
    );
    let recovered = collect(3);
    assert!(!recovered.reason.contains("PSI memory"));
    let recovered_full = read(&recovered.samples, "sys.psi.avg300_pct", "memory", "full").unwrap();
    assert_eq!(recovered_full.value, Some(Value::GaugeValue(0.95)));
    assert_eq!(recovered_full.covered_duration_ms, Some(1));
}
