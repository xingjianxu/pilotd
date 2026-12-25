use std::collections::HashMap;
use std::time::Instant;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit, ModuleCapability,
    ModuleState, RateValue, StateValue,
};

use crate::collector::metrics;
use crate::collector::{
    label, make_sample, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::source::{CpuTimes, ProcStatSnapshot, SoftirqCounts, SourceError, SystemSources};

pub struct SysCollector {
    default_interval_ms: u32,
    sources: Option<SystemSources>,
    systemd_units: Vec<String>,
    hwmon_available: bool,
    hwmon_reason: Option<String>,
    systemd_available: bool,
    systemd_reason: Option<String>,
    prev_stat: Option<(ProcStatSnapshot, Instant)>,
    prev_softirqs: Option<(SoftirqCounts, Instant)>,
    shutdown_called: bool,
}

impl SysCollector {
    pub fn new(default_interval_ms: u32) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1000),
            sources: None,
            systemd_units: Vec::new(),
            hwmon_available: false,
            hwmon_reason: None,
            systemd_available: false,
            systemd_reason: None,
            prev_stat: None,
            prev_softirqs: None,
            shutdown_called: false,
        }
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
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        self.sources = Some(ctx.sources.clone());
        self.systemd_units = ctx.systemd_units.clone();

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
        match ctx.sources.hwmon.probe() {
            Ok(_) => {
                self.hwmon_available = true;
                self.hwmon_reason = None;
            }
            Err(err) => {
                self.hwmon_available = false;
                let msg = format!("hwmon unavailable: {err}");
                self.hwmon_reason = Some(msg.clone());
                degraded_reasons.push(msg);
            }
        }

        if !self.systemd_units.is_empty() {
            match ctx.sources.systemd.probe() {
                Ok(_) => {
                    self.systemd_available = true;
                    self.systemd_reason = None;
                }
                Err(err) => {
                    self.systemd_available = false;
                    let msg = format!("systemd dbus unavailable: {err}");
                    self.systemd_reason = Some(msg.clone());
                    degraded_reasons.push(msg);
                }
            }
        } else {
            self.systemd_available = false;
            self.systemd_reason = None;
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
            supports_details: false,
            reason,
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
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

        // 1. CPU & SoftIRQ CPU time percentage from /proc/stat
        let cur_stat = sources.proc_fs.read_stat()?;
        if let Some((prev_stat, prev_instant)) = self.prev_stat.take() {
            let dt_ms = ctx.now.saturating_duration_since(prev_instant).as_millis() as u64;
            if dt_ms > 0 {
                emit_cpu_deltas(
                    &mut samples,
                    ts,
                    dt_ms,
                    "total",
                    &prev_stat.total,
                    &cur_stat.total,
                    true,
                );
                let prev_cores: HashMap<&str, &CpuTimes> = prev_stat
                    .per_cpu
                    .iter()
                    .map(|(k, v)| (k.as_str(), v))
                    .collect();
                for (cpu_name, cur_cpu) in &cur_stat.per_cpu {
                    if let Some(prev_cpu) = prev_cores.get(cpu_name.as_str()) {
                        emit_cpu_deltas(
                            &mut samples,
                            ts,
                            dt_ms,
                            cpu_name,
                            prev_cpu,
                            cur_cpu,
                            false,
                        );
                    }
                }
            }
        }
        self.prev_stat = Some((cur_stat, ctx.now));

        // 2. NET_RX / NET_TX softirq counts/sec from /proc/softirqs (never used for CPU %)
        match sources.proc_fs.read_softirqs() {
            Ok(cur_soft) => {
                if let Some((prev_soft, prev_instant)) = self.prev_softirqs.take() {
                    let dt_ms = ctx.now.saturating_duration_since(prev_instant).as_millis() as u64;
                    if dt_ms > 0 {
                        emit_softirq_rates(&mut samples, ts, dt_ms, &prev_soft, &cur_soft);
                    }
                }
                self.prev_softirqs = Some((cur_soft, ctx.now));
            }
            Err(err) => {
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
        let swap_used_bytes = mem.swap_total_bytes.saturating_sub(mem.swap_free_bytes);

        samples.push(make_sample(
            ts,
            metrics::SYS_MEM_TOTAL_BYTES,
            MetricUnit::Bytes,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(mem.total_bytes as f64)),
        ));
        samples.push(make_sample(
            ts,
            metrics::SYS_MEM_AVAILABLE_BYTES,
            MetricUnit::Bytes,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(mem.available_bytes as f64)),
        ));
        samples.push(make_sample(
            ts,
            metrics::SYS_MEM_USED_BYTES,
            MetricUnit::Bytes,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(used_bytes as f64)),
        ));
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
        samples.push(make_sample(
            ts,
            metrics::SYS_SWAP_TOTAL_BYTES,
            MetricUnit::Bytes,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(mem.swap_total_bytes as f64)),
        ));
        samples.push(make_sample(
            ts,
            metrics::SYS_SWAP_USED_BYTES,
            MetricUnit::Bytes,
            MetricKind::Gauge,
            vec![],
            carry_ms,
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(swap_used_bytes as f64)),
        ));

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

        // 5. Temperatures from hwmon (millicelsius integer)
        if self.hwmon_available {
            match sources.hwmon.read_temps() {
                Ok(readings) if !readings.is_empty() => {
                    for r in readings {
                        samples.push(make_sample(
                            ts,
                            metrics::SYS_TEMP_MILLICELSIUS,
                            MetricUnit::Millicelsius,
                            MetricKind::Temperature,
                            vec![label("chip", r.chip), label("sensor", r.sensor)],
                            carry_ms,
                            DataQuality::Ok,
                            CoverageState::Full,
                            Some(Value::TempMillicelsius(r.temp_millicelsius)),
                        ));
                    }
                }
                Ok(_) => {
                    degraded_reasons.push("hwmon has no readable sensors".into());
                }
                Err(err) => {
                    degraded_reasons.push(format!("hwmon read failed: {err}"));
                }
            }
        } else if let Some(ref reason) = self.hwmon_reason {
            degraded_reasons.push(reason.clone());
        }

        // 6. systemd unit states & restart counts over D-Bus
        if !self.systemd_units.is_empty() {
            if self.systemd_available {
                for unit in &self.systemd_units {
                    match sources.systemd.read_unit(unit) {
                        Ok(snap) => {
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
                        }
                        Err(err) => {
                            degraded_reasons.push(format!("systemd unit {unit}: {err}"));
                        }
                    }
                }
            } else if let Some(ref reason) = self.systemd_reason {
                degraded_reasons.push(reason.clone());
            }
        }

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
    }
}

fn emit_cpu_deltas(
    samples: &mut Vec<MetricSample>,
    ts: i64,
    dt_ms: u64,
    cpu_label: &str,
    prev: &CpuTimes,
    cur: &CpuTimes,
    include_iowait: bool,
) {
    let cur_total = cur.total();
    let prev_total = prev.total();
    if cur_total < prev_total
        || cur.idle < prev.idle
        || cur.softirq < prev.softirq
        || cur.iowait < prev.iowait
    {
        samples.push(make_sample(
            ts,
            metrics::SYS_CPU_UTILIZATION,
            MetricUnit::Percent,
            MetricKind::Gauge,
            vec![label("cpu", cpu_label)],
            Some(dt_ms),
            DataQuality::CounterReset,
            CoverageState::Partial,
            None,
        ));
        return;
    }
    let total_delta = cur_total - prev_total;
    if total_delta == 0 {
        return;
    }
    let idle_delta = cur.idle_all().saturating_sub(prev.idle_all());
    let busy_delta = total_delta.saturating_sub(idle_delta);
    let softirq_delta = cur.softirq - prev.softirq;
    let iowait_delta = cur.iowait - prev.iowait;

    let util_pct = ((busy_delta as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0);
    let softirq_pct = ((softirq_delta as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0);

    samples.push(make_sample(
        ts,
        metrics::SYS_CPU_UTILIZATION,
        MetricUnit::Percent,
        MetricKind::Gauge,
        vec![label("cpu", cpu_label)],
        Some(dt_ms),
        DataQuality::Ok,
        CoverageState::Full,
        Some(Value::GaugeValue(util_pct)),
    ));
    samples.push(make_sample(
        ts,
        metrics::SYS_CPU_SOFTIRQ_PCT,
        MetricUnit::Percent,
        MetricKind::Gauge,
        vec![label("cpu", cpu_label)],
        Some(dt_ms),
        DataQuality::Ok,
        CoverageState::Full,
        Some(Value::GaugeValue(softirq_pct)),
    ));
    if include_iowait {
        let iowait_pct = ((iowait_delta as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0);
        samples.push(make_sample(
            ts,
            metrics::SYS_CPU_IOWAIT_PCT,
            MetricUnit::Percent,
            MetricKind::Gauge,
            vec![label("cpu", cpu_label)],
            Some(dt_ms),
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::GaugeValue(iowait_pct)),
        ));
    }
}

fn emit_softirq_rates(
    samples: &mut Vec<MetricSample>,
    ts: i64,
    dt_ms: u64,
    prev: &SoftirqCounts,
    cur: &SoftirqCounts,
) {
    let dt_sec = (dt_ms as f64) / 1000.0;
    if dt_sec <= 0.0 || prev.cpu_names != cur.cpu_names {
        return;
    }

    let mut total_rx_delta = 0u64;
    let mut total_tx_delta = 0u64;
    let mut any_rx_reset = false;
    let mut any_tx_reset = false;

    for (idx, cpu_name) in cur.cpu_names.iter().enumerate() {
        let p_rx = prev.net_rx[idx];
        let c_rx = cur.net_rx[idx];
        if c_rx < p_rx {
            any_rx_reset = true;
            samples.push(make_sample(
                ts,
                metrics::SYS_SOFTIRQ_NET_RX_RATE,
                MetricUnit::CountPerSec,
                MetricKind::Rate,
                vec![label("cpu", cpu_name)],
                Some(dt_ms),
                DataQuality::CounterReset,
                CoverageState::Partial,
                None,
            ));
        } else {
            let delta = c_rx - p_rx;
            total_rx_delta = total_rx_delta.saturating_add(delta);
            let rate = (delta as f64) / dt_sec;
            samples.push(make_sample(
                ts,
                metrics::SYS_SOFTIRQ_NET_RX_RATE,
                MetricUnit::CountPerSec,
                MetricKind::Rate,
                vec![label("cpu", cpu_name)],
                Some(dt_ms),
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::RateValue(RateValue {
                    value_per_sec: rate,
                    delta,
                    peak_per_sec: rate,
                })),
            ));
        }

        let p_tx = prev.net_tx[idx];
        let c_tx = cur.net_tx[idx];
        if c_tx < p_tx {
            any_tx_reset = true;
            samples.push(make_sample(
                ts,
                metrics::SYS_SOFTIRQ_NET_TX_RATE,
                MetricUnit::CountPerSec,
                MetricKind::Rate,
                vec![label("cpu", cpu_name)],
                Some(dt_ms),
                DataQuality::CounterReset,
                CoverageState::Partial,
                None,
            ));
        } else {
            let delta = c_tx - p_tx;
            total_tx_delta = total_tx_delta.saturating_add(delta);
            let rate = (delta as f64) / dt_sec;
            samples.push(make_sample(
                ts,
                metrics::SYS_SOFTIRQ_NET_TX_RATE,
                MetricUnit::CountPerSec,
                MetricKind::Rate,
                vec![label("cpu", cpu_name)],
                Some(dt_ms),
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::RateValue(RateValue {
                    value_per_sec: rate,
                    delta,
                    peak_per_sec: rate,
                })),
            ));
        }
    }

    if any_rx_reset {
        samples.push(make_sample(
            ts,
            metrics::SYS_SOFTIRQ_NET_RX_RATE,
            MetricUnit::CountPerSec,
            MetricKind::Rate,
            vec![label("cpu", "total")],
            Some(dt_ms),
            DataQuality::CounterReset,
            CoverageState::Partial,
            None,
        ));
    } else {
        let rate = (total_rx_delta as f64) / dt_sec;
        samples.push(make_sample(
            ts,
            metrics::SYS_SOFTIRQ_NET_RX_RATE,
            MetricUnit::CountPerSec,
            MetricKind::Rate,
            vec![label("cpu", "total")],
            Some(dt_ms),
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::RateValue(RateValue {
                value_per_sec: rate,
                delta: total_rx_delta,
                peak_per_sec: rate,
            })),
        ));
    }

    if any_tx_reset {
        samples.push(make_sample(
            ts,
            metrics::SYS_SOFTIRQ_NET_TX_RATE,
            MetricUnit::CountPerSec,
            MetricKind::Rate,
            vec![label("cpu", "total")],
            Some(dt_ms),
            DataQuality::CounterReset,
            CoverageState::Partial,
            None,
        ));
    } else {
        let rate = (total_tx_delta as f64) / dt_sec;
        samples.push(make_sample(
            ts,
            metrics::SYS_SOFTIRQ_NET_TX_RATE,
            MetricUnit::CountPerSec,
            MetricKind::Rate,
            vec![label("cpu", "total")],
            Some(dt_ms),
            DataQuality::Ok,
            CoverageState::Full,
            Some(Value::RateValue(RateValue {
                value_per_sec: rate,
                delta: total_tx_delta,
                peak_per_sec: rate,
            })),
        ));
    }
}
