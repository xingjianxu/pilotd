use std::collections::{HashMap, HashSet};
use std::time::Instant;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, MetricKind, MetricUnit, ModuleCapability, ModuleState, RateValue,
    StateValue,
};

use crate::collector::metrics;
use crate::collector::{
    label, make_sample, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::source::{NetIfCounterReading, SourceError, SystemSources};

#[derive(Debug, Clone)]
struct Baseline {
    reading: NetIfCounterReading,
    at: Instant,
}

pub struct NetIfCollector {
    default_interval_ms: u32,
    sources: Option<SystemSources>,
    baselines: HashMap<String, Baseline>,
    shutdown_called: bool,
}

impl NetIfCollector {
    pub fn new(default_interval_ms: u32) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1000),
            sources: None,
            baselines: HashMap::new(),
            shutdown_called: false,
        }
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown_called
    }
}

fn counter_regressed(prev: &NetIfCounterReading, cur: &NetIfCounterReading) -> bool {
    prev.ifindex != cur.ifindex
        || cur.rx_bytes < prev.rx_bytes
        || cur.tx_bytes < prev.tx_bytes
        || cur.rx_packets < prev.rx_packets
        || cur.tx_packets < prev.tx_packets
        || cur.rx_dropped < prev.rx_dropped
        || cur.tx_dropped < prev.tx_dropped
        || cur.rx_errors < prev.rx_errors
        || cur.tx_errors < prev.tx_errors
}

impl Collector for NetIfCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "net_if",
            min_interval_ms: 1000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        self.sources = Some(ctx.sources.clone());
        match ctx.sources.net_if.probe() {
            Ok(()) => ModuleCapability {
                module_id: "net_if".into(),
                state: ModuleState::Ok as i32,
                min_interval_ms: 1000,
                supports_details: false,
                reason: String::new(),
            },
            Err(err) => {
                let state = match err {
                    SourceError::PermissionDenied(_) => ModuleState::PermissionDenied,
                    _ => ModuleState::Unsupported,
                };
                ModuleCapability {
                    module_id: "net_if".into(),
                    state: state as i32,
                    min_interval_ms: 1000,
                    supports_details: false,
                    reason: format!("net_if source unavailable: {err}"),
                }
            }
        }
    }

    fn reconfigure(&mut self, _cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let sources = self
            .sources
            .as_ref()
            .ok_or_else(|| CollectorError::Failed("net_if collector not initialized".into()))?;

        let readings = sources.net_if.read_interfaces()?;
        let ts = ctx.collected_at_ms;
        let carry_ms = Some(ctx.expected_interval_ms.max(1));

        let seen: HashSet<&str> = readings.iter().map(|r| r.name.as_str()).collect();
        self.baselines.retain(|k, _| seen.contains(k.as_str()));

        let mut samples = Vec::new();
        for cur in readings {
            let iface_lbl = vec![label("iface", &cur.name)];

            samples.push(make_sample(
                ts,
                metrics::NET_IF_OPERSTATE,
                MetricUnit::State,
                MetricKind::State,
                iface_lbl.clone(),
                carry_ms,
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::StateValue(StateValue {
                    current_state: cur.operstate.clone(),
                    restart_count: 0,
                    state_since_ms: ts,
                })),
            ));

            if let Some(prev) = self.baselines.get(&cur.name) {
                let dt_ms = ctx.now.saturating_duration_since(prev.at).as_millis() as u64;
                if dt_ms == 0 {
                    continue;
                }
                if counter_regressed(&prev.reading, &cur) {
                    // Counter reset or interface replacement (ifindex changed): rebuild baseline,
                    // mark explicit counter reset without producing negative rates or spikes.
                    for metric_id in [
                        metrics::NET_IF_RX_BYTES_RATE,
                        metrics::NET_IF_TX_BYTES_RATE,
                        metrics::NET_IF_RX_PACKETS_RATE,
                        metrics::NET_IF_TX_PACKETS_RATE,
                    ] {
                        samples.push(make_sample(
                            ts,
                            metric_id,
                            if metric_id.contains("bytes") {
                                MetricUnit::BytesPerSec
                            } else {
                                MetricUnit::PacketsPerSec
                            },
                            MetricKind::Rate,
                            iface_lbl.clone(),
                            Some(dt_ms),
                            DataQuality::CounterReset,
                            CoverageState::Partial,
                            None,
                        ));
                    }
                    self.baselines.insert(
                        cur.name.clone(),
                        Baseline {
                            reading: cur,
                            at: ctx.now,
                        },
                    );
                    continue;
                }

                let dt_sec = (dt_ms as f64) / 1000.0;
                let rx_b = cur.rx_bytes - prev.reading.rx_bytes;
                let tx_b = cur.tx_bytes - prev.reading.tx_bytes;
                let rx_p = cur.rx_packets - prev.reading.rx_packets;
                let tx_p = cur.tx_packets - prev.reading.tx_packets;
                let rx_d = cur.rx_dropped - prev.reading.rx_dropped;
                let tx_d = cur.tx_dropped - prev.reading.tx_dropped;
                let rx_e = cur.rx_errors - prev.reading.rx_errors;
                let tx_e = cur.tx_errors - prev.reading.tx_errors;

                for (metric_id, unit, delta) in [
                    (metrics::NET_IF_RX_BYTES_RATE, MetricUnit::BytesPerSec, rx_b),
                    (metrics::NET_IF_TX_BYTES_RATE, MetricUnit::BytesPerSec, tx_b),
                    (
                        metrics::NET_IF_RX_PACKETS_RATE,
                        MetricUnit::PacketsPerSec,
                        rx_p,
                    ),
                    (
                        metrics::NET_IF_TX_PACKETS_RATE,
                        MetricUnit::PacketsPerSec,
                        tx_p,
                    ),
                ] {
                    let rate = (delta as f64) / dt_sec;
                    samples.push(make_sample(
                        ts,
                        metric_id,
                        unit,
                        MetricKind::Rate,
                        iface_lbl.clone(),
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

                for (metric_id, delta) in [
                    (metrics::NET_IF_RX_DROPPED, rx_d),
                    (metrics::NET_IF_TX_DROPPED, tx_d),
                    (metrics::NET_IF_RX_ERRORS, rx_e),
                    (metrics::NET_IF_TX_ERRORS, tx_e),
                ] {
                    samples.push(make_sample(
                        ts,
                        metric_id,
                        MetricUnit::Packets,
                        MetricKind::CounterDelta,
                        iface_lbl.clone(),
                        Some(dt_ms),
                        DataQuality::Ok,
                        CoverageState::Full,
                        Some(Value::CounterDelta(delta)),
                    ));
                }
            }

            self.baselines.insert(
                cur.name.clone(),
                Baseline {
                    reading: cur,
                    at: ctx.now,
                },
            );
        }

        Ok(CollectOutput::ok(samples))
    }

    fn shutdown(&mut self) {
        self.shutdown_called = true;
        self.baselines.clear();
    }
}
