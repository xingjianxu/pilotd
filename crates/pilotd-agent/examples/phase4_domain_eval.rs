use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, DomainAttrCollector, EffectiveModuleConfig, InitContext,
};
use pilotd_agent::source::domain_attr::{
    new_shared_domain_obs_queue, parse_dns_response, parse_tls_client_hello,
    DomainTrafficObservation, EvidenceScope, InsufficientEvidenceFlags, TlsHelloOutcome,
};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{CoverageState, ModuleState, TrafficDirection};
use serde_json::json;

fn build_dns_a_cname_response(qname: &str, cname: &str, ip: [u8; 4], ttl: u32) -> Vec<u8> {
    let mut pkt = vec![
        0x12, 0x34, 0x81, 0x80, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
    ];
    let write_name = |buf: &mut Vec<u8>, name: &str| {
        for lbl in name.split('.') {
            buf.push(lbl.len() as u8);
            buf.extend_from_slice(lbl.as_bytes());
        }
        buf.push(0);
    };
    write_name(&mut pkt, qname);
    pkt.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
    pkt.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x05, 0x00, 0x01]);
    pkt.extend_from_slice(&ttl.to_be_bytes());
    let mut rdata = Vec::new();
    write_name(&mut rdata, cname);
    pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&rdata);
    write_name(&mut pkt, cname);
    pkt.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]);
    pkt.extend_from_slice(&ttl.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&ip);
    pkt
}

fn build_tls_client_hello(sni: Option<&str>, include_ech: bool) -> Vec<u8> {
    let mut exts = Vec::new();
    if let Some(name) = sni {
        let mut sni_data = Vec::new();
        let entry_len = 1 + 2 + name.len();
        sni_data.extend_from_slice(&(entry_len as u16).to_be_bytes());
        sni_data.push(0x00);
        sni_data.extend_from_slice(&(name.len() as u16).to_be_bytes());
        sni_data.extend_from_slice(name.as_bytes());
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&(sni_data.len() as u16).to_be_bytes());
        exts.extend_from_slice(&sni_data);
    }
    if include_ech {
        exts.extend_from_slice(&0xfe0du16.to_be_bytes());
        exts.extend_from_slice(&4u16.to_be_bytes());
        exts.extend_from_slice(&[0x00, 0x01, 0x02, 0x03]);
    }
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0xAA; 32]);
    body.push(0x00);
    body.extend_from_slice(&2u16.to_be_bytes());
    body.extend_from_slice(&[0x13, 0x01]);
    body.push(1);
    body.push(0);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    let hs_len = body.len();
    let mut hs = vec![
        0x01,
        ((hs_len >> 16) & 0xff) as u8,
        ((hs_len >> 8) & 0xff) as u8,
        (hs_len & 0xff) as u8,
    ];
    hs.extend_from_slice(&body);
    let mut rec = vec![0x16, 0x03, 0x01];
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

fn label_of<'a>(sample: &'a pilotd_proto::v1::MetricSample, key: &str) -> &'a str {
    sample
        .labels
        .iter()
        .find(|l| l.key == key)
        .map(|l| l.value.as_str())
        .unwrap_or("")
}

fn read_cpu_ms() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some(pos) = stat.rfind(')') else {
        return 0.0;
    };
    let fields: Vec<&str> = stat[pos + 2..].split_whitespace().collect();
    if fields.len() < 13 {
        return 0.0;
    }
    let utime: f64 = fields[11].parse().unwrap_or(0.0);
    let stime: f64 = fields[12].parse().unwrap_or(0.0);
    (utime + stime) * 10.0 // 100 Hz CLK_TCK on Linux x86_64
}

fn read_rss_kib() -> (u64, u64) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return (0, 0);
    };
    let mut rss = 0u64;
    let mut hwm = 0u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    (rss, hwm)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn make_sources() -> SystemSources {
    SystemSources::from_paths(
        "/proc".into(),
        "/sys".into(),
        "/run/dbus/system_bus_socket".into(),
        false,
    )
}

fn run_accuracy_eval() -> serde_json::Value {
    let sources = make_sources();
    let init_ctx = InitContext {
        cap_eff_mask: 0,
        systemd_units: vec![],
        sources,
    };
    let queue = new_shared_domain_obs_queue();
    let mut col =
        DomainAttrCollector::new("router-a".into(), 3_000, true, true, queue.clone()).with_top_n(4);
    col.init(&init_ctx);
    col.reconfigure(&EffectiveModuleConfig {
        enabled: true,
        interval_ms: 3_000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: vec![],
    })
    .unwrap();

    let t0 = 1_700_000_000_000i64;
    let scope_a = EvidenceScope {
        node_id: "router-a".into(),
        network_scope: "br-lan".into(),
        client_ip: "192.168.1.10".into(),
        observation_point: "lan_ingress".into(),
    };
    let scope_other_client = EvidenceScope {
        node_id: "router-a".into(),
        network_scope: "br-lan".into(),
        client_ip: "192.168.1.99".into(),
        observation_point: "lan_ingress".into(),
    };
    let scope_other_node = EvidenceScope {
        node_id: "router-b".into(),
        network_scope: "br-lan".into(),
        client_ip: "192.168.1.10".into(),
        observation_point: "lan_ingress".into(),
    };

    // Ground-truth DNS CNAME + A response
    let dns_pkt =
        build_dns_a_cname_response("api.alpha.example", "edge.alpha.cdn", [10, 0, 1, 1], 120);
    let dns_ev = parse_dns_response(&dns_pkt).expect("valid dns");
    col.record_dns_evidence(&scope_a, &dns_ev, t0);

    // Ground-truth TLS ClientHello SNI
    let tls_pkt = build_tls_client_hello(Some("video.beta.example"), false);
    let TlsHelloOutcome::Sni(beta_sni) = parse_tls_client_hello(&tls_pkt) else {
        panic!("expected SNI");
    };
    col.record_tls_sni_evidence(
        &scope_a,
        IpAddr::V4(Ipv4Addr::new(10, 0, 1, 2)),
        &beta_sni,
        t0,
        120,
    );

    // Shared IP: two distinct domains mapped to 10.0.1.3 -> must become unknown/shared_ip
    let s1 = build_dns_a_cname_response("one.shared.example", "a.cdn", [10, 0, 1, 3], 120);
    let s2 = build_dns_a_cname_response("two.shared.example", "b.cdn", [10, 0, 1, 3], 120);
    col.record_dns_evidence(&scope_a, &parse_dns_response(&s1).unwrap(), t0);
    col.record_dns_evidence(&scope_a, &parse_dns_response(&s2).unwrap(), t0);

    // Expired TTL evidence: TTL=10s, traffic observed at t0 + 60s
    let exp_pkt = build_dns_a_cname_response("stale.example", "stale.cdn", [10, 0, 1, 4], 10);
    col.record_dns_evidence(&scope_a, &parse_dns_response(&exp_pkt).unwrap(), t0);

    // Long-tail recognized domains to trigger Top-N=4 -> `other`
    for (i, ip_last) in [(1, 10u8), (2, 11), (3, 12), (4, 13)] {
        let name = format!("tail{i}.example");
        let pkt = build_dns_a_cname_response(&name, &format!("c{i}.cdn"), [10, 0, 2, ip_last], 120);
        col.record_dns_evidence(&scope_a, &parse_dns_response(&pkt).unwrap(), t0);
    }

    // Cross-client and cross-node evidence must NOT leak into scope_a (10.0.1.5)
    let iso_pkt = build_dns_a_cname_response("leak.example", "leak.cdn", [10, 0, 1, 5], 120);
    let iso_ev = parse_dns_response(&iso_pkt).unwrap();
    col.record_dns_evidence(&scope_other_client, &iso_ev, t0);
    col.record_dns_evidence(&scope_other_node, &iso_ev, t0);

    // Parse ECH ClientHello extension 0xfe0d
    let ech_pkt = build_tls_client_hello(Some("public-front.example"), true);
    let ech_detected = matches!(
        parse_tls_client_hello(&ech_pkt),
        TlsHelloOutcome::EncryptedClientHello
    );
    assert!(ech_detected, "ECH 0xfe0d must be detected");

    let t_obs = t0 + 60_000;
    let push = |ip: [u8; 4], bytes: u64, flags: InsufficientEvidenceFlags, cov: CoverageState| {
        queue.lock().unwrap().push(DomainTrafficObservation {
            collected_at_ms: t_obs,
            scope: scope_a.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::from(ip)),
            direction: TrafficDirection::Upload,
            bytes_delta: bytes,
            metering_coverage: cov,
            flags,
        });
    };

    let none_flags = InsufficientEvidenceFlags::default();
    push([10, 0, 1, 1], 4_000, none_flags, CoverageState::Full); // api.alpha.example (correct dns_answer)
    push([10, 0, 1, 2], 3_000, none_flags, CoverageState::Full); // video.beta.example (correct tls_sni)
    push([10, 0, 1, 3], 1_000, none_flags, CoverageState::Full); // shared_ip -> unknown
    push([10, 0, 1, 4], 800, none_flags, CoverageState::Full); // expired -> unknown
    push([10, 0, 1, 5], 600, none_flags, CoverageState::Full); // isolation test -> unknown (no_evidence)
    push(
        [10, 0, 1, 1],
        700,
        InsufficientEvidenceFlags {
            encrypted_dns: true,
            ..none_flags
        },
        CoverageState::Partial,
    ); // encrypted_dns -> unknown
    push(
        [10, 0, 1, 2],
        500,
        InsufficientEvidenceFlags {
            ech_detected,
            ..none_flags
        },
        CoverageState::Partial,
    ); // ech -> unknown
    push(
        [10, 0, 1, 1],
        400,
        InsufficientEvidenceFlags {
            quic_unobservable: true,
            ..none_flags
        },
        CoverageState::Partial,
    ); // quic -> unknown
    push(
        [10, 0, 1, 2],
        300,
        InsufficientEvidenceFlags {
            proxy_reuse: true,
            ..none_flags
        },
        CoverageState::Partial,
    ); // proxy_reuse -> unknown
       // Long-tail recognized (1..=4 -> top-N=4 keeps alpha, beta, tail1, tail2; tail3+tail4 -> other)
    push([10, 0, 2, 10], 1_500, none_flags, CoverageState::Full); // tail1
    push([10, 0, 2, 11], 1_200, none_flags, CoverageState::Full); // tail2
    push([10, 0, 2, 12], 500, none_flags, CoverageState::Full); // tail3 -> other
    push([10, 0, 2, 13], 400, none_flags, CoverageState::Full); // tail4 -> other

    let expected_correct = BTreeMap::from([
        ("api.alpha.example", "dns_answer"),
        ("video.beta.example", "tls_sni"),
        ("tail1.example", "dns_answer"),
        ("tail2.example", "dns_answer"),
    ]);

    let out = col
        .collect(&CollectContext {
            collected_at_ms: t_obs,
            expected_interval_ms: 3_000,
            now: Instant::now(),
            include_details: false,
        })
        .unwrap();

    let mut total_bytes = 0u64;
    let mut correct_bytes = 0u64;
    let mut misattributed_bytes = 0u64;
    let mut other_bytes = 0u64;
    let mut unknown_bytes = 0u64;
    let mut unknown_by_reason: BTreeMap<String, u64> = BTreeMap::new();
    let mut ratio_num = 0u64;
    let mut ratio_den = 0u64;

    for s in &out.samples {
        if s.metric_id == metrics::DOMAIN_ATTR_TRAFFIC_BYTES_DELTA {
            let Some(Value::CounterDelta(b)) = s.value else {
                continue;
            };
            total_bytes += b;
            let domain = label_of(s, "domain");
            let ev = label_of(s, "evidence");
            if domain == "unknown" {
                unknown_bytes += b;
                *unknown_by_reason.entry(ev.to_string()).or_insert(0) += b;
            } else if domain == "other" {
                other_bytes += b;
            } else if expected_correct.get(domain) == Some(&ev) {
                correct_bytes += b;
            } else {
                misattributed_bytes += b;
            }
        } else if s.metric_id == metrics::DOMAIN_ATTR_ATTRIBUTION_COVERAGE {
            if let Some(Value::RatioValue(r)) = &s.value {
                ratio_num = r.numerator;
                ratio_den = r.denominator;
            }
        }
    }

    let attributed_bytes = correct_bytes + other_bytes + misattributed_bytes;
    let isolation_leaks = if unknown_by_reason.get("no_evidence").copied().unwrap_or(0) == 600 {
        0
    } else {
        1
    };

    json!({
        "total_bytes": total_bytes,
        "correct_bytes": correct_bytes,
        "misattributed_bytes": misattributed_bytes,
        "other_bytes": other_bytes,
        "attributed_bytes": attributed_bytes,
        "unknown_bytes": unknown_bytes,
        "unknown_share_pct": (unknown_bytes as f64 / total_bytes as f64) * 100.0,
        "attribution_coverage_ratio": (attributed_bytes as f64) / (total_bytes as f64),
        "reported_ratio_num": ratio_num,
        "reported_ratio_den": ratio_den,
        "correct_rate_of_attributed": (correct_bytes as f64) / ((correct_bytes + misattributed_bytes) as f64),
        "unknown_by_reason": unknown_by_reason,
        "isolation_leaks": isolation_leaks,
        "ech_extension_0xfe0d_detected": ech_detected,
        "module_state": format!("{:?}", out.state),
        "coverage_state": format!("{:?}", out.coverage),
    })
}

fn bench_mode(label: &str, mode: &str) -> serde_json::Value {
    let sources = make_sources();
    let init_ctx = InitContext {
        cap_eff_mask: 0,
        systemd_units: vec![],
        sources,
    };
    let queue = new_shared_domain_obs_queue();
    let allow = mode != "disabled";
    let mut col =
        DomainAttrCollector::new("router-bench".into(), 3_000, allow, true, queue.clone());
    col.init(&init_ctx);
    col.reconfigure(&EffectiveModuleConfig {
        enabled: allow,
        interval_ms: 3_000,
        topology_every_n: 10,
        include_details: false,
        probe_targets: vec![],
    })
    .unwrap();

    let scope = EvidenceScope {
        node_id: "router-bench".into(),
        network_scope: "br-lan".into(),
        client_ip: "192.168.10.5".into(),
        observation_point: "lan_ingress".into(),
    };
    let t0 = 1_700_000_000_000i64;
    if mode == "enabled" || mode == "revoked" {
        for i in 0..64u8 {
            let pkt = build_dns_a_cname_response(
                &format!("svc-{i}.example"),
                &format!("edge-{i}.cdn"),
                [10, 10, 0, i],
                300,
            );
            col.record_dns_evidence(&scope, &parse_dns_response(&pkt).unwrap(), t0);
        }
    }
    if mode == "revoked" {
        col.revoke_authorization();
    }

    let rounds = 400usize;
    let obs_per_round = 200usize;
    let mut lat_us = Vec::with_capacity(rounds);
    let mut total_samples = 0u64;
    let mut last_state = ModuleState::Unspecified;
    let mut map_used = 0u64;
    let mut map_max = 0u64;
    let mut map_evictions = 0u64;
    let mut ring_drops = 0u64;

    let cpu_before = read_cpu_ms();
    let wall_start = Instant::now();

    for r in 0..rounds {
        {
            let mut q = queue.lock().unwrap();
            for j in 0..obs_per_round {
                let ip_last = (j % 80) as u8;
                q.push(DomainTrafficObservation {
                    collected_at_ms: t0 + (r as i64) * 1_000,
                    scope: scope.clone(),
                    dst_ip: IpAddr::V4(Ipv4Addr::new(10, 10, 0, ip_last)),
                    direction: if j % 2 == 0 {
                        TrafficDirection::Upload
                    } else {
                        TrafficDirection::Download
                    },
                    bytes_delta: 1400,
                    metering_coverage: CoverageState::Full,
                    flags: InsufficientEvidenceFlags::default(),
                });
            }
        }
        let bt = Instant::now();
        let out = col
            .collect(&CollectContext {
                collected_at_ms: t0 + (r as i64) * 1_000,
                expected_interval_ms: 3_000,
                now: bt,
                include_details: false,
            })
            .unwrap();
        lat_us.push(bt.elapsed().as_secs_f64() * 1_000_000.0);
        total_samples += out.samples.len() as u64;
        last_state = out.state;
        map_used = out.map_entries_used;
        map_max = out.map_entries_max;
        map_evictions = out.map_evictions;
        ring_drops = out.kernel_ring_drops;
    }

    let wall_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
    let cpu_ms = (read_cpu_ms() - cpu_before).max(0.0);
    let (rss_kib, hwm_kib) = read_rss_kib();
    lat_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let total_obs = (rounds * obs_per_round) as f64;

    json!({
        "mode": label,
        "rounds": rounds,
        "obs_per_round": obs_per_round,
        "total_obs": total_obs as u64,
        "wall_ms": wall_ms,
        "cpu_ms": cpu_ms,
        "throughput_obs_per_sec": total_obs / (wall_ms / 1000.0),
        "batch_latency_us_p50": percentile(&lat_us, 0.50),
        "batch_latency_us_p95": percentile(&lat_us, 0.95),
        "batch_latency_us_p99": percentile(&lat_us, 0.99),
        "vm_rss_kib": rss_kib,
        "vm_hwm_kib": hwm_kib,
        "samples_emitted": total_samples,
        "cache_entries_after": col.cached_evidence_len(),
        "map_entries_used": map_used,
        "map_entries_max": map_max,
        "map_evictions": map_evictions,
        "kernel_ring_drops": ring_drops,
        "module_state": format!("{last_state:?}"),
    })
}

fn main() {
    let accuracy = run_accuracy_eval();
    let disabled = bench_mode("disabled", "disabled");
    let enabled = bench_mode("enabled", "enabled");
    let revoked = bench_mode("revoked", "revoked");
    let result = json!({
        "accuracy": accuracy,
        "benchmarks": {
            "disabled": disabled,
            "enabled": enabled,
            "revoked": revoked,
        }
    });
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
}
