use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use aya::maps::PerCpuHashMap;
use aya::programs::{tc, SchedClassifier, TcAttachType};
use aya::util::nr_cpus;
use aya::{Ebpf, Pod};
use pilotd_ebpf_common_p0::{
    FlowKey, FlowStats, HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS,
    MAX_FLOW_KEYS,
};

#[derive(Clone, Copy)]
#[repr(transparent)]
struct PodKey(FlowKey);
unsafe impl Pod for PodKey {}

#[derive(Clone, Copy)]
#[repr(transparent)]
struct PodStats(FlowStats);
unsafe impl Pod for PodStats {}

fn hook_name(id: u8) -> &'static str {
    match id {
        HOOK_LAN_INGRESS => "lan_ingress",
        HOOK_LAN_EGRESS => "lan_egress",
        HOOK_WAN_INGRESS => "wan_ingress",
        HOOK_WAN_EGRESS => "wan_egress",
        _ => "unknown",
    }
}

fn fmt_ip(ver: u8, bytes: [u8; 16]) -> String {
    if ver == 4 {
        Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]).to_string()
    } else {
        Ipv6Addr::from(bytes).to_string()
    }
}

fn read_rss_kb() -> (u64, u64) {
    let (mut rss, mut hwm) = (0u64, 0u64);
    if let Ok(s) = fs::read_to_string("/proc/self/status") {
        for line in s.lines() {
            if let Some(v) = line.strip_prefix("VmRSS:") {
                rss = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("VmHWM:") {
                hwm = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            }
        }
    }
    (rss, hwm)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut obj_path: Option<PathBuf> = None;
    let mut lan_if: Option<String> = None;
    let mut wan_if: Option<String> = None;
    let mut run_ms: u64 = 3000;
    let mut ready_file: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--obj" => { i += 1; obj_path = Some(PathBuf::from(&args[i])); }
            "--lan" => { i += 1; lan_if = Some(args[i].clone()); }
            "--wan" => { i += 1; wan_if = Some(args[i].clone()); }
            "--run-ms" => { i += 1; run_ms = args[i].parse()?; }
            "--ready-file" => { i += 1; ready_file = Some(PathBuf::from(&args[i])); }
            other => return Err(format!("unknown arg: {other}").into()),
        }
        i += 1;
    }

    let obj = fs::read(obj_path.ok_or("--obj required")?)?;
    let lan = lan_if.ok_or("--lan required")?;
    let wan = wan_if.ok_or("--wan required")?;

    let t0 = Instant::now();
    let mut bpf = Ebpf::load(&obj)?;
    let _ = tc::qdisc_add_clsact(&lan);
    let _ = tc::qdisc_add_clsact(&wan);

    let mut links = Vec::new();
    for (prog_name, iface, dir) in [
        ("lan_ingress", lan.as_str(), TcAttachType::Ingress),
        ("lan_egress", lan.as_str(), TcAttachType::Egress),
        ("wan_ingress", wan.as_str(), TcAttachType::Ingress),
        ("wan_egress", wan.as_str(), TcAttachType::Egress),
    ] {
        let prog: &mut SchedClassifier = bpf.program_mut(prog_name).unwrap().try_into()?;
        prog.load()?;
        let link_id = prog.attach(iface, dir)?;
        links.push((prog_name.to_string(), link_id));
    }
    let attach_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if let Some(rf) = ready_file {
        fs::write(rf, "READY\n")?;
    }
    eprintln!("ATTACHED lan={} wan={} in {:.2}ms", lan, wan, attach_ms);

    std::thread::sleep(Duration::from_millis(run_ms));

    let map: PerCpuHashMap<_, PodKey, PodStats> =
        PerCpuHashMap::try_from(bpf.map("FLOW_MAP").unwrap())?;
    let mut rows = Vec::new();
    for item in map.iter() {
        let (k, per_cpu) = item?;
        let mut packets = 0u64;
        let mut bytes = 0u64;
        for cpu_val in per_cpu.iter() {
            packets += cpu_val.0.packets;
            bytes += cpu_val.0.bytes;
        }
        rows.push(serde_json::json!({
            "hook": hook_name(k.0.hook_id),
            "ip_version": k.0.ip_version,
            "proto": k.0.proto,
            "vlan_tagged": k.0.vlan_tagged == 1,
            "mark": format!("0x{:x}", k.0.mark),
            "src": fmt_ip(k.0.ip_version, k.0.src_ip),
            "dst": fmt_ip(k.0.ip_version, k.0.dst_ip),
            "packets": packets,
            "bytes": bytes,
        }));
    }

    let possible_cpus = nr_cpus().unwrap_or(1);
    let key_sz = std::mem::size_of::<FlowKey>();
    let val_sz = std::mem::size_of::<FlowStats>();
    // Per-CPU hash map estimate: entries * (key + val * possible_cpus + ~32B bucket overhead)
    let est_map_bytes = (MAX_FLOW_KEYS as usize) * (key_sz + val_sz * possible_cpus + 32);
    let (rss_kb, vm_hwm_kb) = read_rss_kb();

    // Explicitly drop BPF links so only our attached programs are detached
    drop(links);
    drop(bpf);

    println!(
        "{}",
        serde_json::json!({
            "attach_ms": (attach_ms * 100.0).round() / 100.0,
            "possible_cpus": possible_cpus,
            "max_entries": MAX_FLOW_KEYS,
            "key_bytes": key_sz,
            "value_bytes_per_cpu": val_sz,
            "est_map_bytes": est_map_bytes,
            "est_map_mib": ((est_map_bytes as f64 / 1048576.0) * 100.0).round() / 100.0,
            "rss_kb": rss_kb,
            "vm_hwm_kb": vm_hwm_kb,
            "entries": rows,
        })
    );
    Ok(())
}
