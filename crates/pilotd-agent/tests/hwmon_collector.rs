use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pilotd_agent::collector::{metrics, CollectContext, Collector, InitContext, SysCollector};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::{metric_sample::Value, DataQuality, MetricSample, ModuleState};
use pilotd_proto::validate::validate_metric_sample;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pilotd-hwmon-{}", rand::random::<u64>()));
        fs::create_dir_all(root.join("sys/block")).unwrap();
        fs::create_dir_all(root.join("proc/pressure")).unwrap();
        for resource in ["cpu", "memory", "io"] {
            fs::write(
                root.join("proc/pressure").join(resource),
                "some avg10=0 avg60=0 avg300=0\nfull avg10=0 avg60=0 avg300=0\n",
            )
            .unwrap();
        }
        for (name, value) in [
            ("stat", "cpu 2 0 3 4 0 0 0 0\n"),
            ("softirqs", "CPU0\nNET_RX: 0\nNET_TX: 0\n"),
            ("meminfo", "MemTotal: 8192 kB\nMemAvailable: 4096 kB\n"),
            ("loadavg", "0.00 0.00 0.00 1/1 1\n"),
        ] {
            fs::write(root.join("proc").join(name), value).unwrap();
        }
        fs::create_dir_all(root.join("sys/class/hwmon")).unwrap();
        Self(root)
    }

    fn chip(&self, hwmon: &str, device: &str, attributes: &[(&str, &str)]) -> PathBuf {
        let dir = self
            .0
            .join("sys/devices")
            .join(device)
            .join("hwmon")
            .join(hwmon);
        fs::create_dir_all(&dir).unwrap();
        for (file, value) in attributes {
            fs::write(dir.join(file), value).unwrap();
        }
        symlink(&dir, self.class_link(hwmon)).unwrap();
        dir
    }

    fn class_link(&self, hwmon: &str) -> PathBuf {
        self.0.join("sys/class/hwmon").join(hwmon)
    }

    fn collector(&self) -> (SysCollector, ModuleState) {
        let mut collector = SysCollector::new(15_000);
        let capability = collector.init(&InitContext {
            sources: SystemSources::from_paths(
                self.0.join("proc"),
                self.0.join("sys"),
                self.0.join("no-dbus"),
                false,
            ),
            cap_eff_mask: 0,
            systemd_units: Vec::new(),
        });
        (collector, ModuleState::try_from(capability.state).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample<'a>(samples: &'a [MetricSample], id: &str, labels: &[(&str, &str)]) -> &'a MetricSample {
    samples
        .iter()
        .find(|sample| {
            sample.metric_id == id
                && labels.iter().all(|(k, v)| {
                    sample
                        .labels
                        .iter()
                        .any(|label| label.key == *k && label.value == *v)
                })
        })
        .unwrap_or_else(|| panic!("missing sample {id} with {labels:?}"))
}

#[test]
fn sys_recovers_and_emits_independent_channels_and_sysfs_alarm_flags() {
    let fixture = Fixture::new();
    let (mut collector, state) = fixture.collector();
    assert_eq!(state, ModuleState::Degraded);
    let now = Instant::now();
    let mut tick = |seconds| {
        let out = collector
            .collect(&CollectContext {
                now: now + Duration::from_secs(seconds),
                collected_at_ms: 1000 + seconds as i64 * 1000,
                expected_interval_ms: 1000,
                include_details: false,
            })
            .unwrap();
        for sample in &out.samples {
            validate_metric_sample(sample).unwrap();
        }
        out
    };
    let empty = tick(0);
    assert!(empty.reason.contains("hwmon"));
    assert!(empty
        .samples
        .iter()
        .all(|sample| sample.metric_id != metrics::SYS_TEMP_MILLICELSIUS));

    let first = fixture.chip(
        "hwmon4",
        "platform/pci-1",
        &[
            ("name", "test"),
            ("temp1_input", "-1250"),
            ("temp1_label", "Package"),
            ("temp1_crit", "65000"),
            ("temp1_crit_alarm", "0"),
            ("fan1_input", "0"),
            ("fan1_min", "400"),
            ("fan1_min_alarm", "1"),
            ("fan1_fault", "0"),
        ],
    );
    fixture.chip(
        "hwmon8",
        "platform/pci-2",
        &[
            ("name", "test"),
            ("temp1_input", "40000"),
            ("temp1_label", "Package"),
            ("temp1_fault", "1"),
            ("temp1_crit_alarm", "unreadable"),
        ],
    );
    let both = tick(1);
    assert_eq!(both.state, ModuleState::Degraded);
    let samples = &both.samples;
    assert!(samples
        .iter()
        .filter(|s| s.metric_id == metrics::SYS_HWMON_ALARM)
        .all(|s| s.covered_duration_ms.is_none()));
    let first_temp = sample(
        samples,
        metrics::SYS_TEMP_MILLICELSIUS,
        &[
            ("chip", "test"),
            ("sensor", "Package"),
            ("device", "platform/pci-1"),
            ("channel", "temp1"),
        ],
    );
    assert_eq!(first_temp.covered_duration_ms, Some(1000));
    assert_eq!(first_temp.value, Some(Value::TempMillicelsius(-1250)));
    let second_temp = sample(
        samples,
        metrics::SYS_TEMP_MILLICELSIUS,
        &[("device", "platform/pci-2")],
    );
    assert_eq!(second_temp.quality, DataQuality::NoData as i32);
    assert_eq!(second_temp.value, None);
    assert_eq!(
        sample(
            samples,
            metrics::SYS_HWMON_TEMP_LIMIT_MILLICELSIUS,
            &[("limit", "crit")]
        )
        .value,
        Some(Value::TempMillicelsius(65000))
    );
    assert_eq!(
        sample(samples, metrics::SYS_HWMON_FAN_RPM, &[("channel", "fan1")]).value,
        Some(Value::GaugeValue(0.0))
    );
    assert_eq!(
        sample(
            samples,
            metrics::SYS_HWMON_FAN_LIMIT_RPM,
            &[("limit", "min")]
        )
        .value,
        Some(Value::GaugeValue(400.0))
    );
    assert_eq!(
        sample(
            samples,
            metrics::SYS_HWMON_ALARM,
            &[("kind", "fan"), ("limit", "min")]
        )
        .value,
        Some(Value::GaugeValue(1.0))
    );
    assert_eq!(
        sample(
            samples,
            metrics::SYS_HWMON_ALARM,
            &[("device", "platform/pci-2"), ("limit", "fault")]
        )
        .value,
        Some(Value::GaugeValue(1.0))
    );
    assert_eq!(
        sample(
            samples,
            metrics::SYS_HWMON_ALARM,
            &[("device", "platform/pci-2"), ("limit", "crit")]
        )
        .value,
        None
    );

    // The class index can change when a device is rediscovered.
    fs::remove_file(fixture.class_link("hwmon8")).unwrap();
    let renamed = first.parent().unwrap().join("hwmon17");
    fs::rename(&first, &renamed).unwrap();
    fs::remove_file(fixture.class_link("hwmon4")).unwrap();
    symlink(&renamed, fixture.class_link("hwmon17")).unwrap();
    let remaining = tick(2);
    assert_eq!(remaining.state, ModuleState::Ok);
    let temperature = sample(
        &remaining.samples,
        metrics::SYS_TEMP_MILLICELSIUS,
        &[("device", "platform/pci-1")],
    );
    assert_eq!(temperature.labels, first_temp.labels);
    assert!(remaining.samples.iter().all(|sample| {
        sample
            .labels
            .iter()
            .all(|label| label.value != "platform/pci-2")
    }));
}

#[test]
fn sys_reports_bounded_sensor_and_attribute_coverage() {
    let fixture = Fixture::new();
    let chip = fixture.chip("hwmon1", "platform/test", &[("name", "test")]);
    for channel in 1..=120 {
        write_channel(&chip, channel);
    }
    let (mut collector, state) = fixture.collector();
    assert_eq!(state, ModuleState::Ok);
    let output = collector
        .collect(&CollectContext {
            now: Instant::now(),
            collected_at_ms: 1000,
            expected_interval_ms: 1000,
            include_details: false,
        })
        .unwrap();
    let count = output
        .samples
        .iter()
        .filter(|sample| {
            sample.metric_id == metrics::SYS_TEMP_MILLICELSIUS
                || sample.metric_id.starts_with("sys.hwmon.")
        })
        .count();
    assert_eq!(count, 160);
    assert_eq!(output.state, ModuleState::Degraded);
    assert!(output
        .reason
        .contains("hwmon sensor or series limit reached"));
}

fn write_channel(chip: &Path, channel: u16) {
    for (suffix, value) in [("input", "10000"), ("crit", "60000"), ("crit_alarm", "0")] {
        fs::write(chip.join(format!("temp{channel}_{suffix}")), value).unwrap();
    }
}
