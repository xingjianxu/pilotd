#[cfg(feature = "ebpf")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use pilotd_agent::collector::{
        metrics, CollectContext, Collector, EbpfNetCollector, EffectiveModuleConfig,
    };
    use pilotd_agent::source::ebpf::{TcAttachPlan, UnavailableTcBackend};
    use pilotd_agent::source::ebpf_cgroup::aya_cgroup_backend::AyaCgroupBackend;
    use pilotd_agent::source::ebpf_cgroup::CgroupAttachPlan;
    use pilotd_proto::v1::metric_sample::Value;
    use pilotd_proto::v1::ObservationPoint;

    let args: Vec<String> = std::env::args().collect();
    let mut obj_path: Option<PathBuf> = None;
    let mut cgroups: Vec<String> = Vec::new();
    let mut run_ms: u64 = 2500;
    let mut ready_file: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--obj" => {
                i += 1;
                obj_path = Some(PathBuf::from(&args[i]));
            }
            "--cgroup" => {
                i += 1;
                cgroups.push(args[i].clone());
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

    let obj = obj_path.ok_or("--obj required")?;
    let mut collector = EbpfNetCollector::new(
        1000,
        false,
        TcAttachPlan {
            obj_path: Some(obj.clone()),
            lan_ifaces: Vec::new(),
            wan_ifaces: Vec::new(),
            max_map_entries: 1024,
            max_map_bytes: 4 * 1024 * 1024,
        },
        None,
        Box::new(UnavailableTcBackend::new("tc disabled for cgroup test")),
    )
    .with_cgroup(
        true,
        CgroupAttachPlan {
            obj_path: Some(obj),
            cgroup_paths: cgroups,
            max_entries_per_cgroup: 1024,
        },
        Box::new(AyaCgroupBackend::new()),
    );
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

    let o0 = collector.collect(&CollectContext {
        collected_at_ms: now_ms(),
        now: Instant::now(),
        expected_interval_ms: 1000,
        include_details: false,
    })?;
    if collector.cgroup_attached_count() == 0 {
        return Err(format!(
            "no cgroup attached: state={:?} reason={}",
            o0.state, o0.reason
        )
        .into());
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
        if s.metric_id == metrics::EBPF_CGROUP_TRAFFIC_BYTES {
            if let Some(Value::TrafficDelta(td)) = s.value.as_ref() {
                let obs = match ObservationPoint::try_from(td.observation_point) {
                    Ok(ObservationPoint::CgroupIngress) => "cgroup_ingress",
                    Ok(ObservationPoint::CgroupEgress) => "cgroup_egress",
                    _ => "unknown",
                };
                rows.push(serde_json::json!({
                    "cgroup": td.cgroup_path,
                    "obs": obs,
                    "bytes_delta": td.bytes_delta,
                    "packets_delta": td.packets_delta,
                }));
            }
        }
    }

    let attached = collector.cgroup_attached_count();
    collector.shutdown();
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "state": format!("{:?}", o1.state),
            "coverage": format!("{:?}", o1.coverage),
            "reason": o1.reason,
            "attached_count": attached,
            "deltas": rows,
        }))?
    );
    Ok(())
}

#[cfg(not(feature = "ebpf"))]
fn main() {
    eprintln!("rebuild with --features ebpf");
    std::process::exit(2);
}
