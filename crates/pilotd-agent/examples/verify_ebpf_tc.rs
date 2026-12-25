#[cfg(feature = "ebpf")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use pilotd_agent::collector::{
        metrics, CollectContext, Collector, EbpfNetCollector, EffectiveModuleConfig,
    };
    use pilotd_agent::source::ebpf::aya_backend::AyaTcBackend;
    use pilotd_agent::source::ebpf::TcAttachPlan;
    use pilotd_proto::v1::metric_sample::Value;
    use pilotd_proto::v1::ObservationPoint;

    let args: Vec<String> = std::env::args().collect();
    let mut obj_path: Option<PathBuf> = None;
    let mut lan: Option<String> = None;
    let mut wan: Option<String> = None;
    let mut run_ms: u64 = 3500;
    let mut ready_file: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--obj" => {
                i += 1;
                obj_path = Some(PathBuf::from(&args[i]));
            }
            "--lan" => {
                i += 1;
                lan = Some(args[i].clone());
            }
            "--wan" => {
                i += 1;
                wan = Some(args[i].clone());
            }
            "--run-ms" => {
                i += 1;
                run_ms = args[i].parse()?;
            }
            "--ready-file" => {
                i += 1;
                ready_file = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unknown arg: {other}").into()),
        }
        i += 1;
    }

    let plan = TcAttachPlan {
        obj_path: Some(obj_path.ok_or("--obj required")?),
        lan_ifaces: vec![lan.ok_or("--lan required")?],
        wan_ifaces: vec![wan.ok_or("--wan required")?],
        max_map_entries: 4096,
        max_map_bytes: 16 * 1024 * 1024,
    };
    let mut collector =
        EbpfNetCollector::new(1000, true, plan, None, Box::new(AyaTcBackend::new()));
    collector.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 1000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: Vec::new(),
    })?;

    let now_ms = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    };

    // Baseline attach + initial snapshot
    let o0 = collector.collect(&CollectContext {
        collected_at_ms: now_ms(),
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    })?;
    if !collector.is_attached() {
        return Err(format!("attach failed: state={:?} reason={}", o0.state, o0.reason).into());
    }
    if let Some(rf) = ready_file {
        fs::write(rf, "READY\n")?;
    }

    std::thread::sleep(Duration::from_millis(run_ms));

    let o1 = collector.collect(&CollectContext {
        collected_at_ms: now_ms(),
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    })?;

    let mut rows = Vec::new();
    for s in &o1.samples {
        if s.metric_id == metrics::EBPF_TC_TRAFFIC_BYTES {
            if let Some(Value::TrafficDelta(td)) = s.value.as_ref() {
                let obs = match ObservationPoint::try_from(td.observation_point) {
                    Ok(ObservationPoint::LanIngress) => "lan_ingress",
                    Ok(ObservationPoint::LanEgress) => "lan_egress",
                    Ok(ObservationPoint::WanIngress) => "wan_ingress",
                    Ok(ObservationPoint::WanEgress) => "wan_egress",
                    _ => "unknown",
                };
                let client_ip = match td.client_ip.len() {
                    4 => std::net::Ipv4Addr::from(
                        <[u8; 4]>::try_from(td.client_ip.as_slice()).unwrap(),
                    )
                    .to_string(),
                    16 => std::net::Ipv6Addr::from(
                        <[u8; 16]>::try_from(td.client_ip.as_slice()).unwrap(),
                    )
                    .to_string(),
                    _ => String::new(),
                };
                rows.push(serde_json::json!({
                    "obs": obs,
                    "iface": td.iface,
                    "client_ip": client_ip,
                    "fwmark": td.fwmark,
                    "ctmark": td.ctmark,
                    "bytes_delta": td.bytes_delta,
                    "packets_delta": td.packets_delta,
                    "vlan_tagged": td.vlan_tagged,
                }));
            }
        }
    }

    let budget = collector.map_budget();
    let out = serde_json::json!({
        "state": format!("{:?}", o1.state),
        "coverage": format!("{:?}", o1.coverage),
        "reason": o1.reason,
        "possible_cpus": budget.possible_cpus,
        "map_entries_max": o1.map_entries_max,
        "map_entries_used": o1.map_entries_used,
        "map_estimated_bytes": budget.estimated_bytes,
        "deltas": rows,
    });

    collector.shutdown();
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

#[cfg(not(feature = "ebpf"))]
fn main() {
    eprintln!("rebuild with --features ebpf to run real kernel TC verification");
    std::process::exit(2);
}
