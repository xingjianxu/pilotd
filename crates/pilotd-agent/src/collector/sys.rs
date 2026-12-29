use std::collections::HashMap;
use std::time::Instant;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, CpuCoreSample, DataQuality, MetricKind, MetricSample, MetricUnit,
    ModuleCapability, ModuleState, RateValue, StateValue,
};

use crate::collector::{disk_io::DiskIoCollector, metrics};
use crate::collector::{
    label, make_sample, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::source::{
    CpuTimes, HwmonAttribute, HwmonKind, HwmonSnapshot, ProcSource, ProcStatSnapshot, PsiReading,
    PsiResource, SoftirqCounts, SoftirqTotals, SourceError, SystemSources,
};

pub struct SysCollector {
    default_interval_ms: u32,
    sources: Option<SystemSources>,
    systemd_units: Vec<String>,
    systemd_exclude: Vec<String>,
    prev_stat: Option<(CpuTimes, Instant)>,
    prev_softirqs: Option<(SoftirqTotals, Instant)>,
    disk_io: DiskIoCollector,
    prev_psi: [PsiReading; 3],
    prev_psi_poll: Option<(Instant, u64)>,
    shutdown_called: bool,
}

impl SysCollector {
    pub fn new(default_interval_ms: u32) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1000),
            sources: None,
            systemd_units: Vec::new(),
            systemd_exclude: Vec::new(),
            prev_stat: None,
            prev_softirqs: None,
            disk_io: DiskIoCollector::default(),
            prev_psi: [PsiReading::default(); 3],
            prev_psi_poll: None,
            shutdown_called: false,
        }
    }

    pub fn with_systemd_exclusions(mut self, exclude: Vec<String>) -> Self {
        self.systemd_exclude = exclude;
        self
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown_called
    }
}

impl Collector for SysCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "sys",
            min_interval_ms: 1000,
            default_interval_ms: self.default_interval_ms,
            supports_details: true,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        self.sources = Some(ctx.sources.clone());
        self.disk_io = DiskIoCollector::default();
        self.systemd_units = ctx.systemd_units.clone();
        self.systemd_units.sort_unstable();
        self.systemd_units.dedup();

        if let Err(err) = ctx.sources.proc_fs.probe() {
            let state = match err {
                SourceError::PermissionDenied(_) => ModuleState::PermissionDenied,
                _ => ModuleState::Unsupported,
            };
            return ModuleCapability {
                module_id: "sys".into(),
                state: state as i32,
                min_interval_ms: 1000,
                supports_details: false,
                reason: format!("procfs unavailable: {err}"),
            };
        }

        let mut degraded_reasons = Vec::new();
        if let Err(err) = ctx.sources.hwmon.probe() {
            degraded_reasons.push(format!("hwmon unavailable: {err}"));
        }

        if !self.systemd_units.is_empty() {
            if let Err(err) = ctx.sources.systemd.probe() {
                degraded_reasons.push(format!("systemd dbus unavailable: {err}"));
            }
        }

        let (state, reason) = if degraded_reasons.is_empty() {
            (ModuleState::Ok, String::new())
        } else {
            (ModuleState::Degraded, degraded_reasons.join("; "))
        };

        ModuleCapability {
            module_id: "sys".into(),
            state: state as i32,
            min_interval_ms: 1000,
            supports_details: true,
            reason,
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        if !cfg.enabled {
            self.prev_stat = None;
            self.prev_softirqs = None;
            self.disk_io = DiskIoCollector::default();
            self.prev_psi = [PsiReading::default(); 3];
            self.prev_psi_poll = None;
        }
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let sources = self
            .sources
            .as_ref()
            .ok_or_else(|| CollectorError::Failed("sys collector not initialized".into()))?;

        let mut samples = Vec::new();
        let mut degraded_reasons = Vec::new();
        let ts = ctx.collected_at_ms;
        let carry_ms = Some(ctx.expected_interval_ms.max(1));

        let cur_stat = sources.proc_fs.read_total_cpu()?;
        if let Some((prev_stat, prev_instant)) = self.prev_stat.replace((cur_stat.clone(), ctx.now))
        {
            let dt_ms = ctx.now.saturating_duration_since(prev_instant).as_millis() as u64;
            if dt_ms > 0 {
                emit_cpu_totals(&mut samples, ts, dt_ms, &prev_stat, &cur_stat);
            }
        }

        match sources.proc_fs.read_softirq_totals() {
            Ok(cur) => {
                if let Some((prev, last)) = self.prev_softirqs.replace((cur.clone(), ctx.now)) {
                    let dt_ms = ctx.now.saturating_duration_since(last).as_millis() as u64;
                    if dt_ms > 0 && prev.layout == cur.layout {
                        emit_softirq_total(
                            &mut samples,
                            ts,
                            dt_ms,
                            metrics::SYS_SOFTIRQ_NET_RX_RATE,
                            prev.net_rx,
                            cur.net_rx,
                        );
                        emit_softirq_total(
                            &mut samples,
                            ts,
                            dt_ms,
                            metrics::SYS_SOFTIRQ_NET_TX_RATE,
                            prev.net_tx,
                            cur.net_tx,
                        );
                    }
                }
            }
            Err(err) => {
                self.prev_softirqs = None;
                degraded_reasons.push(format!("softirqs unavailable: {err}"));
            }
        }

        // 3. Memory & swap from /proc/meminfo
        let mem = sources.proc_fs.read_meminfo()?;
        let used_bytes = mem.total_bytes.saturating_sub(mem.available_bytes);
        let used_pct = if mem.total_bytes > 0 {
            (used_bytes as f64 / mem.total_bytes as f64) * 100.0
        } else {
            0.0
        };
        samples.push(make_sample(
            ts,
            metrics::SYS_MEM_USED_PCT,
            MetricUnit::Percent,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(used_pct.clamp(0.0, 100.0))),
        ));
        use pilotd_proto::memory;
        let mut gauge = |id, labels, bytes: Option<u64>| {
            let (quality, coverage) = if bytes.is_some() {
                (DataQuality::Ok, CoverageState::Full)
            } else {
                (DataQuality::NoData, CoverageState::Unavailable)
            };
            samples.push(make_sample(
                ts,
                id,
                MetricUnit::Bytes,
                MetricKind::Gauge,
                labels,
                carry_ms,
                quality,
                coverage,
                bytes.map(|n| Value::GaugeValue(n as f64)),
            ));
        };
        for (id, bytes) in [
            (metrics::SYS_MEM_TOTAL_BYTES, Some(mem.total_bytes)),
            (metrics::SYS_MEM_AVAILABLE_BYTES, Some(mem.available_bytes)),
            (metrics::SYS_MEM_USED_BYTES, Some(used_bytes)),
            (metrics::SYS_SWAP_TOTAL_BYTES, mem.swap_total_bytes),
            (metrics::SYS_SWAP_USED_BYTES, mem.swap_used_bytes()),
        ] {
            gauge(id, vec![], bytes);
        }
        let layers = mem.layers().unwrap_or_default();
        for (name, bytes) in memory::LAYERS.into_iter().zip(layers) {
            gauge(memory::BREAKDOWN, vec![label("layer", name)], bytes);
        }
        for (id, bytes) in [
            (memory::COMMITTED, mem.committed),
            (memory::MAPPED, mem.mapped),
            (memory::ACTIVE, mem.active),
            (memory::INACTIVE, mem.inactive),
        ] {
            gauge(id, vec![], bytes);
        }

        // 4. Load average from /proc/loadavg
        let load = sources.proc_fs.read_loadavg()?;
        for (metric_id, val) in [
            (metrics::SYS_LOAD_1M, load.load1),
            (metrics::SYS_LOAD_5M, load.load5),
            (metrics::SYS_LOAD_15M, load.load15),
        ] {
            samples.push(make_sample(
                ts,
                metric_id,
                MetricUnit::Count,
                MetricKind::Gauge,
                vec![],
                carry_ms,
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::GaugeValue(val)),
            ));
        }

        let psi_duration_ms = self
            .prev_psi_poll
            .replace((ctx.now, ctx.expected_interval_ms))
            .map_or(1, |(previous, previous_interval)| {
                let elapsed = ctx.now.saturating_duration_since(previous).as_millis() as u64;
                elapsed
                    .min(previous_interval)
                    .min(ctx.expected_interval_ms)
                    .max(1)
            });
        collect_psi(
            sources.proc_fs.as_ref(),
            ctx.collected_at_ms,
            psi_duration_ms,
            &mut self.prev_psi,
            &mut samples,
            &mut degraded_reasons,
        );

        // Re-scan on every tick so sensors recover after driver load or hotplug.
        match sources.hwmon.read_health() {
            Ok(snapshot) => {
                if snapshot.channels.is_empty() {
                    degraded_reasons.push("hwmon has no temperature or fan sensors".into());
                }
                if snapshot.incomplete {
                    degraded_reasons.push("hwmon has unreadable or faulty attributes".into());
                }
                if snapshot.truncated {
                    degraded_reasons.push("hwmon sensor or series limit reached".into());
                }
                emit_hwmon(&mut samples, ts, carry_ms, snapshot);
            }
            Err(err) => degraded_reasons.push(format!("hwmon read failed: {err}")),
        }

        // 6. systemd unit states & restart counts over D-Bus
        // Retry a failed probe on the next tick so a late system bus can recover.
        let mut emit = |snap: crate::source::SystemdUnitSnapshot| {
            samples.push(make_sample(
                ts,
                metrics::SYS_SYSTEMD_UNIT_STATE,
                MetricUnit::State,
                MetricKind::State,
                vec![label("unit", snap.unit)],
                carry_ms,
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::StateValue(StateValue {
                    current_state: snap.active_state,
                    restart_count: snap.restart_count,
                    state_since_ms: snap.state_since_ms,
                })),
            ));
        };
        // Always resolve canonical names before applying exclusions. Preserve the
        // legacy exact-name reader on hosts without libsystemd when unrestricted.
        if !self.systemd_units.is_empty()
            && (!self.systemd_exclude.is_empty()
                || self
                    .systemd_units
                    .iter()
                    .any(|name| name.contains(['*', '?'])))
        {
            match sources
                .systemd
                .read_matching(&self.systemd_units, &self.systemd_exclude)
            {
                Ok(snapshots) => snapshots.into_iter().for_each(emit),
                Err(err) => degraded_reasons.push(format!("systemd enumeration: {err}")),
            }
        } else {
            for name in &self.systemd_units {
                match sources.systemd.read_unit(name) {
                    Ok(snapshot) => emit(snapshot),
                    Err(err) => degraded_reasons.push(format!("systemd unit {name}: {err}")),
                }
            }
        }

        self.disk_io.collect(
            sources.proc_fs.as_ref(),
            ctx,
            &mut samples,
            &mut degraded_reasons,
        );

        if degraded_reasons.is_empty() {
            Ok(CollectOutput::ok(samples))
        } else {
            Ok(CollectOutput::degraded(
                samples,
                degraded_reasons.join("; "),
            ))
        }
    }

    fn shutdown(&mut self) {
        self.shutdown_called = true;
        self.prev_stat = None;
        self.prev_softirqs = None;
        self.disk_io = DiskIoCollector::default();
        self.prev_psi = [PsiReading::default(); 3];
        self.prev_psi_poll = None;
    }
}

const PSI_METRICS: [&str; 3] = [
    "sys.psi.avg10_pct",
    "sys.psi.avg60_pct",
    "sys.psi.avg300_pct",
];

fn collect_psi(
    source: &dyn ProcSource,
    ts: i64,
    duration_ms: u64,
    previous: &mut [PsiReading; 3],
    samples: &mut Vec<MetricSample>,
    degraded_reasons: &mut Vec<String>,
) {
    for (resource, previous) in PsiResource::ALL.into_iter().zip(previous) {
        let reading = source.read_psi(resource);
        let current = reading.as_ref().copied().unwrap_or_default();
        let prior = std::mem::replace(previous, current);
        let mut incomplete = false;
        for (stall, windows, prior_windows) in [
            ("some", current.some, prior.some),
            ("full", current.full, prior.full),
        ] {
            // At system scope the CPU full line is undefined and may contain compatibility zeros.
            if stall == "full" && matches!(resource, PsiResource::Cpu) {
                continue;
            }
            for (metric, (value, previous_value)) in PSI_METRICS
                .into_iter()
                .zip(windows.into_iter().zip(prior_windows))
            {
                incomplete |= value.is_none();
                if value.is_none() && previous_value.is_none() {
                    continue;
                }
                let (quality, coverage, duration) = if value.is_some() {
                    (
                        DataQuality::Ok,
                        CoverageState::Full,
                        // Avoid giving new or recovered series coverage across a missing poll.
                        Some(if previous_value.is_some() {
                            duration_ms
                        } else {
                            1
                        }),
                    )
                } else {
                    (DataQuality::NoData, CoverageState::Unavailable, None)
                };
                samples.push(make_sample(
                    ts,
                    metric,
                    MetricUnit::Percent,
                    MetricKind::Gauge,
                    vec![label("resource", resource.name()), label("stall", stall)],
                    duration,
                    quality,
                    coverage,
                    value.map(Value::GaugeValue),
                ));
            }
        }
        match reading {
            Err(err) => degraded_reasons.push(format!("PSI {}: {err}", resource.name())),
            Ok(_) if incomplete => {
                degraded_reasons.push(format!("PSI {} incomplete", resource.name()));
            }
            Ok(_) => {}
        }
    }
}

fn emit_hwmon(
    samples: &mut Vec<MetricSample>,
    ts: i64,
    carry_ms: Option<u64>,
    snapshot: HwmonSnapshot,
) {
    for channel in snapshot.channels {
        let mut labels = vec![label("chip", channel.chip), label("sensor", channel.sensor)];
        if let Some(device) = channel.device {
            labels.push(label("device", device));
        }
        if let Some(channel) = channel.channel {
            labels.push(label("channel", channel));
        }
        let emit = |samples: &mut Vec<MetricSample>, metric, unit, labels, value: Option<i64>| {
            let (coverage, quality) = if value.is_some() {
                (CoverageState::Full, DataQuality::Ok)
            } else {
                (CoverageState::Unavailable, DataQuality::NoData)
            };
            let (kind, value) = if unit == MetricUnit::Millicelsius {
                (MetricKind::Temperature, value.map(Value::TempMillicelsius))
            } else {
                (
                    MetricKind::Gauge,
                    value.map(|value| Value::GaugeValue(value as f64)),
                )
            };
            // A driver alarm belongs only to the bucket in which it was observed.
            let duration = if metric == metrics::SYS_HWMON_ALARM {
                None
            } else {
                carry_ms
            };
            samples.push(make_sample(
                ts, metric, unit, kind, labels, duration, quality, coverage, value,
            ));
        };
        let (unit, input_metric, limit_metric) = match channel.kind {
            HwmonKind::Temperature => (
                MetricUnit::Millicelsius,
                metrics::SYS_TEMP_MILLICELSIUS,
                metrics::SYS_HWMON_TEMP_LIMIT_MILLICELSIUS,
            ),
            HwmonKind::Fan => (
                MetricUnit::Count,
                metrics::SYS_HWMON_FAN_RPM,
                metrics::SYS_HWMON_FAN_LIMIT_RPM,
            ),
        };
        emit(samples, input_metric, unit, labels.clone(), channel.value);
        for (attribute, value) in channel.attributes {
            let mut labels = labels.clone();
            let alarm_limit = match attribute {
                HwmonAttribute::Limit(limit) => {
                    labels.push(label("limit", limit));
                    emit(samples, limit_metric, unit, labels, value);
                    continue;
                }
                HwmonAttribute::Alarm(limit) => limit,
                HwmonAttribute::Fault => "fault",
            };
            labels.push(label("limit", alarm_limit));
            labels.push(label("kind", channel.kind.label()));
            emit(
                samples,
                metrics::SYS_HWMON_ALARM,
                MetricUnit::Count,
                labels,
                value,
            );
        }
    }
}

fn cpu_counters_reset(prev: &CpuTimes, cur: &CpuTimes) -> bool {
    cur.user < prev.user
        || cur.nice < prev.nice
        || cur.system < prev.system
        || cur.idle < prev.idle
        || cur.iowait < prev.iowait
        || cur.irq < prev.irq
        || cur.softirq < prev.softirq
        || cur.steal < prev.steal
}

fn cpu_percentages(prev: &CpuTimes, cur: &CpuTimes) -> Option<[f64; 3]> {
    let total = cur.total().checked_sub(prev.total())?;
    if total == 0 || cpu_counters_reset(prev, cur) {
        return None;
    }

    let idle = cur.idle_all().saturating_sub(prev.idle_all());
    let pct = |value: u64| ((value as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
    Some([
        pct(total.saturating_sub(idle)),
        pct(cur.softirq - prev.softirq),
        pct(cur.iowait - prev.iowait),
    ])
}

fn emit_cpu_totals(
    samples: &mut Vec<MetricSample>,
    ts: i64,
    dt_ms: u64,
    prev: &CpuTimes,
    cur: &CpuTimes,
) {
    let Some(values) = cpu_percentages(prev, cur) else {
        if cpu_counters_reset(prev, cur) {
            samples.push(make_sample(
                ts,
                metrics::SYS_CPU_UTILIZATION,
                MetricUnit::Percent,
                MetricKind::Gauge,
                vec![label("cpu", "total")],
                Some(dt_ms),
                DataQuality::CounterReset,
                CoverageState::Partial,
                None,
            ));
        }
        return;
    };
    for (metric, value) in [
        metrics::SYS_CPU_UTILIZATION,
        metrics::SYS_CPU_SOFTIRQ_PCT,
        metrics::SYS_CPU_IOWAIT_PCT,
    ]
    .into_iter()
    .zip(values)
    {
        samples.push(make_sample(
            ts,
            metric,
            MetricUnit::Percent,
            MetricKind::Gauge,
            vec![label("cpu", "total")],
            Some(dt_ms),
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(value)),
        ));
    }
}

fn emit_softirq_total(
    samples: &mut Vec<MetricSample>,
    ts: i64,
    dt_ms: u64,
    metric: &str,
    prev: u64,
    current: u64,
) {
    let (quality, coverage, value) = match current.checked_sub(prev) {
        Some(delta) => {
            let rate = delta as f64 * 1000.0 / dt_ms as f64;
            (
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::RateValue(RateValue {
                    value_per_sec: rate,
                    delta,
                    peak_per_sec: rate,
                })),
            )
        }
        None => (DataQuality::CounterReset, CoverageState::Partial, None),
    };
    samples.push(make_sample(
        ts,
        metric,
        MetricUnit::CountPerSec,
        MetricKind::Rate,
        vec![label("cpu", "total")],
        Some(dt_ms),
        quality,
        coverage,
        value,
    ));
}

#[derive(Default)]
pub(crate) struct CpuDetailCollector {
    prev_cpu: Option<ProcStatSnapshot>,
    prev_softirq: Option<(SoftirqCounts, Instant)>,
}

impl CpuDetailCollector {
    pub fn collect(
        &mut self,
        source: &dyn ProcSource,
        now: Instant,
    ) -> Result<Vec<CpuCoreSample>, SourceError> {
        let current = match source.read_stat() {
            Ok(stat) => stat,
            Err(err) => {
                *self = Self::default();
                return Err(err);
            }
        };
        let softirq = source.read_softirqs().ok();
        let last_cpu = self.prev_cpu.as_ref().map(|snapshot| {
            snapshot
                .per_cpu
                .iter()
                .map(|(cpu, times)| (cpu.as_str(), times))
                .collect::<HashMap<_, _>>()
        });
        let rates = match (&self.prev_softirq, &softirq) {
            (Some((prev, then)), Some(cur)) => {
                let secs = now.saturating_duration_since(*then).as_secs_f64();
                let previous: HashMap<_, _> = prev
                    .cpu_names
                    .iter()
                    .enumerate()
                    .map(|(i, cpu)| (cpu.as_str(), i))
                    .collect();
                cur.cpu_names
                    .iter()
                    .enumerate()
                    .filter_map(|(i, cpu)| {
                        let j = *previous.get(cpu.as_str())?;
                        if secs <= 0.0 {
                            return None;
                        }
                        let rx = cur.net_rx[i]
                            .checked_sub(prev.net_rx[j])
                            .map(|n| n as f64 / secs);
                        let tx = cur.net_tx[i]
                            .checked_sub(prev.net_tx[j])
                            .map(|n| n as f64 / secs);
                        Some((cpu.as_str(), (rx, tx)))
                    })
                    .collect::<HashMap<_, _>>()
            }
            _ => HashMap::new(),
        };

        let mut cores: Vec<_> = current
            .per_cpu
            .iter()
            .filter_map(|(name, times)| {
                let cpu = name.strip_prefix("cpu")?.parse().ok()?;
                let [utilization_pct, softirq_pct, iowait_pct] = last_cpu
                    .as_ref()
                    .and_then(|prev| cpu_percentages(prev.get(name.as_str())?, times))
                    .map(|values| values.map(Some))
                    .unwrap_or([None; 3]);
                let (net_rx_per_sec, net_tx_per_sec) =
                    rates.get(name.as_str()).copied().unwrap_or_default();
                Some(CpuCoreSample {
                    cpu,
                    utilization_pct,
                    softirq_pct,
                    iowait_pct,
                    net_rx_per_sec,
                    net_tx_per_sec,
                })
            })
            .collect();
        cores.sort_unstable_by_key(|core| core.cpu);
        cores.truncate(pilotd_proto::MAX_CPU_DETAIL_CORES);
        self.prev_cpu = Some(current);
        self.prev_softirq = softirq.map(|snapshot| (snapshot, now));
        Ok(cores)
    }
}

#[cfg(test)]
mod cpu_detail_tests {
    use super::*;
    use crate::source::FsProcSource;
    use std::{fs, time::Duration};

    #[test]
    fn cpu_detail_baseline_is_scoped_to_a_lease_and_recovers_from_cpu_changes() {
        let root = std::env::temp_dir().join(format!("pilotd-cpu-detail-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let source = FsProcSource::new(root.clone());
        let start = Instant::now();
        let write = |cpus: &str, softirqs: &str| {
            fs::write(
                root.join("stat"),
                format!("cpu 100 0 100 100 0 0 0 0\n{cpus}"),
            )
            .unwrap();
            fs::write(root.join("softirqs"), softirqs).unwrap();
        };
        write(
            "cpu0 100 0 100 100 0 0 0 0\ncpu1 100 0 100 100 0 0 0 0\n",
            " CPU0 CPU1\nNET_RX: 100 100\nNET_TX: 100 100\n",
        );
        let mut collector = CpuDetailCollector::default();
        let first = collector.collect(&source, start).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].utilization_pct, None);
        assert_eq!(first[0].net_rx_per_sec, None);

        write(
            "cpu0 120 0 100 170 5 0 5 0\ncpu1 120 0 100 170 0 0 0 0\n",
            " CPU0 CPU1\nNET_RX: 140 110\nNET_TX: 120 110\n",
        );
        let stable = collector
            .collect(&source, start + Duration::from_secs(1))
            .unwrap();
        assert_eq!(stable[0].utilization_pct, Some(25.0));
        assert_eq!(stable[0].iowait_pct, Some(5.0));
        assert_eq!(stable[0].net_rx_per_sec, Some(40.0));

        write(
            "cpu0 1 0 1 1 0 0 0 0\ncpu2 400 0 400 400 0 0 0 0\n",
            " CPU0 CPU2\nNET_RX: 2 900\nNET_TX: 130 900\n",
        );
        let changed = collector
            .collect(&source, start + Duration::from_secs(2))
            .unwrap();
        assert_eq!(
            changed.iter().map(|core| core.cpu).collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert_eq!(changed[0].utilization_pct, None);
        assert_eq!(changed[0].net_rx_per_sec, None);
        assert_eq!(changed[0].net_tx_per_sec, Some(10.0));
        assert_eq!(changed[1].utilization_pct, None);
        assert_eq!(changed[1].net_tx_per_sec, None);

        let mut next_lease = CpuDetailCollector::default();
        let reentered = next_lease
            .collect(&source, start + Duration::from_secs(30))
            .unwrap();
        assert!(reentered
            .iter()
            .all(|core| core.utilization_pct.is_none() && core.net_tx_per_sec.is_none()));
        write("cpu0 corrupt counters\n", " CPU0\nNET_RX: 9\nNET_TX: 3\n");
        assert!(source.read_stat().is_err());
        assert_eq!(source.read_total_cpu().unwrap().user, 100);
        assert_eq!(source.read_softirq_totals().unwrap().net_rx, 9);
        fs::remove_dir_all(root).unwrap();
    }
}
