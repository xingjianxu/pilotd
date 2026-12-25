use pilotd_hub::api::overview::{build_node_detail_series, build_node_view};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{LeaseConfig, LeaseManager, RealtimeStore};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, HelloReq, Label, MetricKind, MetricSample, MetricUnit,
    ModuleCapability, ModuleState, ModuleStatus, NodeStatusReport, RateValue,
};

fn lbl(key: &str, value: &str) -> Label {
    Label {
        key: key.to_string(),
        value: value.to_string(),
    }
}

#[test]
fn router_detail_and_overview_expose_conntrack_probes_per_cpu_and_per_iface() {
    let nodes = NodeRegistry::default();
    let rt = RealtimeStore::default();
    let leases = LeaseManager::new(LeaseConfig::default(), nodes.clone(), rt.clone());
    let now = 1_750_000_010_000i64;

    nodes.on_hello(
        &HelloReq {
            node_id: "rtr-1".into(),
            session_id: vec![1; 16],
            protocol_version: 1,
            agent_version: "0.1.0".into(),
            capabilities: vec![
                ModuleCapability {
                    module_id: "sys".into(),
                    state: ModuleState::Ok as i32,
                    min_interval_ms: 1000,
                    supports_details: false,
                    reason: String::new(),
                },
                ModuleCapability {
                    module_id: "conntrack".into(),
                    state: ModuleState::Ok as i32,
                    min_interval_ms: 1000,
                    supports_details: false,
                    reason: "details denied".into(),
                },
            ],
            config_version: 0,
            hostname: "router-main".into(),
            kernel_release: "7.3.0".into(),
            arch: "x86_64".into(),
            ..Default::default()
        },
        "conn-1",
        0,
    );
    nodes.on_status_report(
        "rtr-1",
        &NodeStatusReport {
            reported_at_ms: now,
            config_version: 0,
            modules: vec![
                ModuleStatus {
                    module_id: "sys".into(),
                    state: ModuleState::Ok as i32,
                    coverage: CoverageState::Full as i32,
                    active_interval_ms: 1000,
                    samples_emitted: 12,
                    errors: 0,
                    drops: 0,
                    ..Default::default()
                },
                ModuleStatus {
                    module_id: "conntrack".into(),
                    state: ModuleState::Degraded as i32,
                    coverage: CoverageState::Partial as i32,
                    active_interval_ms: 15_000,
                    samples_emitted: 2,
                    errors: 0,
                    drops: 0,
                    reason: "ctnetlink permission denied".into(),
                    ..Default::default()
                },
            ],
            buffer: None,
            active_leases: 0,
        },
    );

    let samples = vec![
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(24.5)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "sys.cpu.softirq_pct".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "cpu0")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(6.25)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "sys.softirq.net_rx_rate".into(),
            unit: MetricUnit::CountPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("cpu", "cpu0")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 1200.0,
                delta: 1200,
                peak_per_sec: 1500.0,
            })),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "sys.softirq.net_tx_rate".into(),
            unit: MetricUnit::CountPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("cpu", "cpu0")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 0.0,
                delta: 0,
                peak_per_sec: 0.0,
            })),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "wg0")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 4096.0,
                delta: 4096,
                peak_per_sec: 4096.0,
            })),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "net_if.rx_packets_rate".into(),
            unit: MetricUnit::PacketsPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "wg0")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 42.0,
                delta: 42,
                peak_per_sec: 42.0,
            })),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "net_if.pppoe.uptime_secs".into(),
            unit: MetricUnit::Seconds as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("iface", "pppoe-wan")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(3661.0)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "conntrack.count".into(),
            unit: MetricUnit::Count as i32,
            kind: MetricKind::Gauge as i32,
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(100.0)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "conntrack.max".into(),
            unit: MetricUnit::Count as i32,
            kind: MetricKind::Gauge as i32,
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(1000.0)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "conntrack.utilization_pct".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(10.0)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "probe.rtt_ms".into(),
            unit: MetricUnit::Milliseconds as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("target", "1.1.1.1:443"), lbl("protocol", "tcp")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(12.3)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "probe.loss_ppm".into(),
            unit: MetricUnit::Ppm as i32,
            kind: MetricKind::Ratio as i32,
            labels: vec![lbl("target", "1.1.1.1:443"), lbl("protocol", "tcp")],
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(0.0)),
            ..Default::default()
        },
        MetricSample {
            collected_at_ms: now - 1000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            quality: DataQuality::Gap as i32,
            coverage: CoverageState::Unknown as i32,
            value: None,
            ..Default::default()
        },
    ];
    rt.stage_samples("rtr-1", &samples, 1, now);

    let rec = nodes.get("rtr-1").unwrap();
    let (ov, _ser) = build_node_view(&rec, &rt, &leases, now);

    assert_eq!(ov.pppoe_uptime_secs, Some(3661));
    assert_eq!(ov.available_cpus, vec!["total", "cpu0"]);
    assert!(ov.available_ifaces.contains(&"wg0".to_string()));
    assert!(ov.available_ifaces.contains(&"eth0".to_string()));
    assert_eq!(ov.capabilities.len(), 2);
    assert_eq!(
        ov.modules
            .iter()
            .find(|m| m.module_id == "conntrack")
            .unwrap()
            .coverage,
        "partial"
    );

    let ct = ov.conntrack.unwrap();
    assert!(ct.capacity_available);
    assert!(!ct.stats_available);
    assert_eq!(ct.utilization_pct.value, Some(10.0));
    assert_eq!(ct.module_state, "degraded");

    assert_eq!(ov.probes.len(), 1);
    assert_eq!(ov.probes[0].rtt_ms.value, Some(12.3));
    assert_eq!(ov.probes[0].loss_ppm.value, Some(0.0));
    assert_eq!(ov.probes[0].loss_ppm.quality, "ok");

    let det = build_node_detail_series("rtr-1", Some("cpu0"), Some("wg0"), &rt);
    assert_eq!(det.cpu, "cpu0");
    assert_eq!(det.iface.as_deref(), Some("wg0"));
    assert_eq!(det.cpu_softirq_pct[0].value, Some(6.25));
    assert_eq!(det.softirq_net_rx_rate[0].value, Some(1200.0));
    assert_eq!(det.softirq_net_tx_rate[0].value, Some(0.0));
    assert_eq!(det.if_rx_bytes_rate[0].value, Some(4096.0));
    assert_eq!(det.if_rx_pps[0].value, Some(42.0));

    let det_gap = build_node_detail_series("rtr-1", Some("total"), Some("eth0"), &rt);
    assert_eq!(det_gap.if_rx_bytes_rate[0].value, None);
    assert_eq!(det_gap.if_rx_bytes_rate[0].quality, "gap");
}
