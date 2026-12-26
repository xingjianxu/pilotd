use std::collections::BTreeMap;
use std::time::Instant;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit, RateValue,
};

use super::{label, make_sample, CollectContext};
use crate::source::disk_io::{DiskIdentity, DiskIoCounters, DiskKey};
use crate::source::ProcSource;

const SECTOR_BYTES: u64 = 512;

struct Metric(&'static str, MetricUnit, MetricKind);

const INTERVAL_METRICS: [Metric; 8] = [
    Metric(
        "sys.disk_io.read_bytes_rate",
        MetricUnit::BytesPerSec,
        MetricKind::Rate,
    ),
    Metric(
        "sys.disk_io.write_bytes_rate",
        MetricUnit::BytesPerSec,
        MetricKind::Rate,
    ),
    Metric(
        "sys.disk_io.read_ops_rate",
        MetricUnit::CountPerSec,
        MetricKind::Rate,
    ),
    Metric(
        "sys.disk_io.write_ops_rate",
        MetricUnit::CountPerSec,
        MetricKind::Rate,
    ),
    Metric(
        "sys.disk_io.read_await_ms",
        MetricUnit::Milliseconds,
        MetricKind::Gauge,
    ),
    Metric(
        "sys.disk_io.write_await_ms",
        MetricUnit::Milliseconds,
        MetricKind::Gauge,
    ),
    Metric(
        "sys.disk_io.busy_pct",
        MetricUnit::Percent,
        MetricKind::Gauge,
    ),
    Metric(
        "sys.disk_io.queue_depth",
        MetricUnit::Count,
        MetricKind::Gauge,
    ),
];
const IN_FLIGHT: Metric = Metric(
    "sys.disk_io.in_flight",
    MetricUnit::Count,
    MetricKind::Gauge,
);

#[derive(Default)]
pub(super) struct DiskIoCollector {
    previous: BTreeMap<DiskKey, (DiskIdentity, DiskIoCounters)>,
    last: Option<Instant>,
}

impl DiskIoCollector {
    pub(super) fn collect(
        &mut self,
        source: &dyn ProcSource,
        ctx: &CollectContext,
        samples: &mut Vec<MetricSample>,
        degraded: &mut Vec<String>,
    ) {
        let mut previous = std::mem::take(&mut self.previous);
        let interval = self.last.replace(ctx.now).map_or(0, |last| {
            ctx.now.saturating_duration_since(last).as_millis() as u64
        });
        let disks = match source.read_disk_io() {
            Ok(Some(snapshot)) => {
                if snapshot.incomplete {
                    degraded.push("disk I/O: some block device statistics unavailable".into());
                }
                if snapshot.truncated {
                    degraded.push("disk I/O: block device limit reached".into());
                }
                snapshot.disks
            }
            Ok(None) => Vec::new(),
            Err(err) => {
                degraded.push(format!("disk I/O unavailable: {err}"));
                Vec::new()
            }
        };

        for reading in disks {
            let counters = reading.counters;
            let (quality, values) = match previous.remove(&reading.key) {
                Some((identity, before)) if reading.identity == identity && interval > 0 => {
                    interval_values(&before, &counters, interval)
                }
                Some((identity, _)) if reading.identity != identity => (
                    DataQuality::CounterReset,
                    [const { None }; INTERVAL_METRICS.len()],
                ),
                _ => (
                    DataQuality::NoData,
                    [const { None }; INTERVAL_METRICS.len()],
                ),
            };
            for (metric, value) in INTERVAL_METRICS.iter().zip(values) {
                metric.emit(samples, ctx, &reading.key, quality, interval, value);
            }
            IN_FLIGHT.emit(
                samples,
                ctx,
                &reading.key,
                DataQuality::Ok,
                if interval > 0 {
                    interval.min(ctx.expected_interval_ms)
                } else {
                    ctx.expected_interval_ms
                },
                Some(Value::GaugeValue(counters.in_flight as f64)),
            );
            self.previous
                .insert(reading.key, (reading.identity, counters));
        }

        // End the last visible value when a device vanishes or its reading fails.
        for key in previous.keys() {
            for metric in INTERVAL_METRICS.iter().chain(std::iter::once(&IN_FLIGHT)) {
                metric.emit(samples, ctx, key, DataQuality::NoData, 0, None);
            }
        }
    }
}

impl Metric {
    fn emit(
        &self,
        samples: &mut Vec<MetricSample>,
        ctx: &CollectContext,
        key: &DiskKey,
        quality: DataQuality,
        interval: u64,
        value: Option<Value>,
    ) {
        let quality = if value.is_none() && quality == DataQuality::Ok {
            DataQuality::NoData
        } else {
            quality
        };
        let coverage = if value.is_some() {
            CoverageState::Full
        } else {
            CoverageState::Unavailable
        };
        samples.push(make_sample(
            ctx.collected_at_ms,
            self.0,
            self.1,
            self.2,
            vec![
                label("device", key.name.as_str()),
                label("devno", format!("{}:{}", key.major, key.minor)),
            ],
            (interval > 0).then_some(interval),
            quality,
            coverage,
            value,
        ));
    }
}

fn interval_values(
    before: &DiskIoCounters,
    after: &DiskIoCounters,
    interval_ms: u64,
) -> (DataQuality, [Option<Value>; INTERVAL_METRICS.len()]) {
    let Some(delta) = counter_deltas(before, after) else {
        return (
            DataQuality::CounterReset,
            [const { None }; INTERVAL_METRICS.len()],
        );
    };
    let [reads, read_sectors, read_ms, writes, write_sectors, write_ms, busy_ms, weighted_ms] =
        delta;
    let duration = interval_ms as f64;
    let rate = |delta: u64| {
        let per_sec = delta as f64 * 1000.0 / duration;
        Value::RateValue(RateValue {
            value_per_sec: per_sec,
            delta,
            peak_per_sec: per_sec,
        })
    };
    let await_ms = |ms: u64, ops: u64| (ops > 0).then(|| Value::GaugeValue(ms as f64 / ops as f64));
    (
        DataQuality::Ok,
        [
            read_sectors.checked_mul(SECTOR_BYTES).map(rate),
            write_sectors.checked_mul(SECTOR_BYTES).map(rate),
            Some(rate(reads)),
            Some(rate(writes)),
            await_ms(read_ms, reads),
            await_ms(write_ms, writes),
            Some(Value::GaugeValue(
                (busy_ms as f64 * 100.0 / duration).min(100.0),
            )),
            Some(Value::GaugeValue(weighted_ms as f64 / duration)),
        ],
    )
}

fn counter_deltas(before: &DiskIoCounters, after: &DiskIoCounters) -> Option<[u64; 8]> {
    Some([
        after.reads.checked_sub(before.reads)?,
        after.read_sectors.checked_sub(before.read_sectors)?,
        after.read_ms.checked_sub(before.read_ms)?,
        after.writes.checked_sub(before.writes)?,
        after.write_sectors.checked_sub(before.write_sectors)?,
        after.write_ms.checked_sub(before.write_ms)?,
        after.busy_ms.checked_sub(before.busy_ms)?,
        after.weighted_ms.checked_sub(before.weighted_ms)?,
    ])
}
