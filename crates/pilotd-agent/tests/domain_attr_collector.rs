use std::net::{IpAddr, Ipv4Addr};
use std::time::Instant;

use pilotd_agent::collector::{
    metrics, CollectContext, Collector, DomainAttrCollector, EffectiveModuleConfig, InitContext,
};
use pilotd_agent::config::{validate_module_policy, PolicyConfig};
use pilotd_agent::source::domain_attr::{
    new_shared_domain_obs_queue, parse_dns_response, parse_tls_client_hello,
    DomainTrafficObservation, EvidenceScope, InsufficientEvidenceFlags, TlsHelloOutcome,
};
use pilotd_agent::source::SystemSources;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{CoverageState, DataQuality, ModuleState, TrafficDirection};

fn build_dns_a_cname_response(qname: &str, cname: &str, ip: [u8; 4], ttl: u32) -> Vec<u8> {
    let mut pkt = vec![
        0x12, 0x34, // id
        0x81, 0x80, // QR=1, NOERROR
        0x00, 0x01, // QDCOUNT=1
        0x00, 0x02, // ANCOUNT=2
        0x00, 0x00, 0x00, 0x00,
    ];
    let write_name = |buf: &mut Vec<u8>, name: &str| {
        for lbl in name.split('.') {
            buf.push(lbl.len() as u8);
            buf.extend_from_slice(lbl.as_bytes());
        }
        buf.push(0);
    };
    write_name(&mut pkt, qname);
    pkt.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // QTYPE=A, QCLASS=IN

    // Answer 1: qname CNAME cname (using compression pointer to offset 12)
    pkt.extend_from_slice(&[0xC0, 0x0C]);
    pkt.extend_from_slice(&[0x00, 0x05, 0x00, 0x01]); // CNAME, IN
    pkt.extend_from_slice(&ttl.to_be_bytes());
    let mut rdata = Vec::new();
    write_name(&mut rdata, cname);
    pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&rdata);

    // Answer 2: cname A ip
    write_name(&mut pkt, cname);
    pkt.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // A, IN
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
        sni_data.push(0x00); // host_name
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
    body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2 legacy
    body.extend_from_slice(&[0xAA; 32]); // random
    body.push(0x00); // session_id len
    body.extend_from_slice(&2u16.to_be_bytes());
    body.extend_from_slice(&[0x13, 0x01]); // cipher suite
    body.push(1);
    body.push(0); // compression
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

#[test]
fn dns_cname_and_tls_sni_ech_parsers() {
    let dns_pkt = build_dns_a_cname_response(
        "Video.Example.COM",
        "cdn.example.net",
        [93, 184, 216, 34],
        60,
    );
    let ev = parse_dns_response(&dns_pkt).unwrap();
    assert_eq!(ev.query_domain, "video.example.com");
    assert_eq!(
        ev.answers,
        vec![(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 60)]
    );

    let sni_rec = build_tls_client_hello(Some("Docs.Example.ORG."), false);
    assert_eq!(
        parse_tls_client_hello(&sni_rec),
        TlsHelloOutcome::Sni("docs.example.org".into())
    );

    let ech_rec = build_tls_client_hello(Some("public-outer.example"), true);
    assert_eq!(
        parse_tls_client_hello(&ech_rec),
        TlsHelloOutcome::EncryptedClientHello
    );
}

#[test]
fn isolation_ttl_shared_ip_insufficient_evidence_and_long_tail_other() {
    let queue = new_shared_domain_obs_queue();
    let mut collector =
        DomainAttrCollector::new("node-a".into(), 3_000, true, true, queue.clone()).with_top_n(2);
    let now = 1_760_000_000_000_i64;

    let scope_c1 = EvidenceScope {
        node_id: "node-a".into(),
        network_scope: "br-lan".into(),
        client_ip: "10.0.0.1".into(),
        observation_point: "lan_ingress".into(),
    };
    let scope_c2 = EvidenceScope {
        client_ip: "10.0.0.2".into(),
        ..scope_c1.clone()
    };
    let scope_other_obs = EvidenceScope {
        observation_point: "wan_egress".into(),
        ..scope_c1.clone()
    };
    let scope_other_node = EvidenceScope {
        node_id: "node-b".into(),
        ..scope_c1.clone()
    };

    // Valid DNS evidence for top-1, top-2, tail-3 on scope_c1.
    let ev1 = parse_dns_response(&build_dns_a_cname_response(
        "alpha.test",
        "alpha-cdn.test",
        [1, 1, 1, 1],
        60,
    ))
    .unwrap();
    collector.record_dns_evidence(&scope_c1, &ev1, now);
    collector.record_tls_sni_evidence(
        &scope_c1,
        IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)),
        "beta.test",
        now,
        60,
    );
    collector.record_tls_sni_evidence(
        &scope_c1,
        IpAddr::V4(Ipv4Addr::new(3, 3, 3, 3)),
        "tail.test",
        now,
        60,
    );
    // Shared IP on 4.4.4.4 (two distinct domains -> ambiguous -> unknown).
    collector.record_tls_sni_evidence(
        &scope_c1,
        IpAddr::V4(Ipv4Addr::new(4, 4, 4, 4)),
        "shared1.test",
        now,
        60,
    );
    collector.record_tls_sni_evidence(
        &scope_c1,
        IpAddr::V4(Ipv4Addr::new(4, 4, 4, 4)),
        "shared2.test",
        now,
        60,
    );
    // Short-TTL entry already expired at now + 10_000.
    collector.record_tls_sni_evidence(
        &scope_c1,
        IpAddr::V4(Ipv4Addr::new(5, 5, 5, 5)),
        "expiring.test",
        now - 5_000,
        2,
    );

    queue.lock().unwrap().extend([
        // Top 1: alpha.test (5000 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            direction: TrafficDirection::Upload,
            bytes_delta: 5_000,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Top 2: beta.test (3000 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)),
            direction: TrafficDirection::Upload,
            bytes_delta: 3_000,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Long tail -> merged into "other" (1000 B, Estimated)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(3, 3, 3, 3)),
            direction: TrafficDirection::Upload,
            bytes_delta: 1_000,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Shared IP -> unknown (400 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(4, 4, 4, 4)),
            direction: TrafficDirection::Upload,
            bytes_delta: 400,
            metering_coverage: CoverageState::Partial,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Expired -> unknown (300 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(5, 5, 5, 5)),
            direction: TrafficDirection::Upload,
            bytes_delta: 300,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // ECH -> unknown (200 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)),
            direction: TrafficDirection::Upload,
            bytes_delta: 200,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags {
                ech_detected: true,
                ..Default::default()
            },
        },
        // Encrypted DNS -> unknown (100 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c1.clone(),
            dst_ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            direction: TrafficDirection::Upload,
            bytes_delta: 100,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags {
                encrypted_dns: true,
                ..Default::default()
            },
        },
        // Different client IP MUST NOT reuse scope_c1 evidence -> unknown (500 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_c2,
            dst_ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            direction: TrafficDirection::Upload,
            bytes_delta: 500,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Different observation point MUST NOT reuse scope_c1 evidence -> unknown (600 B)
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_other_obs,
            dst_ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            direction: TrafficDirection::Upload,
            bytes_delta: 600,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
        // Different node ignored completely
        DomainTrafficObservation {
            collected_at_ms: now + 1_000,
            scope: scope_other_node,
            dst_ip: IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            direction: TrafficDirection::Upload,
            bytes_delta: 9_999,
            metering_coverage: CoverageState::Full,
            flags: InsufficientEvidenceFlags::default(),
        },
    ]);

    let out = collector
        .collect(&CollectContext {
            collected_at_ms: now + 1_000,
            now: Instant::now(),
            expected_interval_ms: 3_000,
            include_details: false,
        })
        .unwrap();

    assert_eq!(out.state, ModuleState::Degraded);
    assert_eq!(out.coverage, CoverageState::Partial);

    let traffic: Vec<_> = out
        .samples
        .iter()
        .filter(|s| s.metric_id == metrics::DOMAIN_ATTR_TRAFFIC_BYTES_DELTA)
        .collect();

    let find_domain = |d: &str, ev: &str| -> Option<&pilotd_proto::v1::MetricSample> {
        traffic
            .iter()
            .copied()
            .find(|s| label_of(s, "domain") == d && label_of(s, "evidence") == ev)
    };

    assert!(find_domain("alpha.test", "dns_answer").is_some());
    assert!(find_domain("beta.test", "tls_sni").is_some());
    let other = find_domain("other", "merged").expect("long tail merged into other");
    assert_eq!(other.quality, DataQuality::Estimated as i32);
    assert_eq!(other.value, Some(Value::CounterDelta(1_000)));
    assert!(find_domain("unknown", "shared_ip").is_some());
    assert!(find_domain("unknown", "expired").is_some());
    assert!(find_domain("unknown", "ech").is_some());
    assert!(find_domain("unknown", "encrypted_dns").is_some());
    assert!(find_domain("unknown", "no_evidence").is_some());

    // lan_ingress coverage: attributed = 5000 + 3000 + 1000 = 9000, observed = 9000 + 400 + 300 + 200 + 100 + 500 = 10500.
    let lan_cov = out
        .samples
        .iter()
        .find(|s| {
            s.metric_id == metrics::DOMAIN_ATTR_ATTRIBUTION_COVERAGE
                && label_of(s, "obs") == "lan_ingress"
        })
        .unwrap();
    match &lan_cov.value {
        Some(Value::RatioValue(rv)) => {
            assert_eq!(rv.numerator, 9_000);
            assert_eq!(rv.denominator, 10_500);
        }
        other => panic!("expected RatioValue, got {other:?}"),
    }
}

#[test]
fn unauthorized_policy_rejection_and_revocation_cleanup() {
    let policy = PolicyConfig {
        allow_domain_tracking: false,
        ..Default::default()
    };
    assert!(validate_module_policy("domain_attr", true, false, &policy).is_err());
    assert!(validate_module_policy("domain_attr", false, true, &policy).is_err());

    let queue = new_shared_domain_obs_queue();
    let mut unauth = DomainAttrCollector::new("node-a".into(), 3_000, false, true, queue.clone());
    let cap = unauth.init(&InitContext {
        sources: SystemSources::from_paths(
            "/proc".into(),
            "/sys".into(),
            "/nonexistent".into(),
            false,
        ),
        cap_eff_mask: 0,
        systemd_units: vec![],
    });
    assert_eq!(cap.state, ModuleState::Unauthorized as i32);

    // Hub reconfigure cannot escalate past allow_domain_tracking=false.
    unauth
        .reconfigure(&EffectiveModuleConfig {
            enabled: true,
            interval_ms: 3_000,
            topology_every_n: 10,
            include_details: false,
            probe_targets: vec![],
        })
        .unwrap();
    let out = unauth
        .collect(&CollectContext {
            collected_at_ms: 1_000,
            now: Instant::now(),
            expected_interval_ms: 3_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(out.state, ModuleState::Unauthorized);
    assert!(out.samples.is_empty());

    // Authorized collector stores evidence, then revoking frees cache & queue immediately.
    let mut auth = DomainAttrCollector::new("node-a".into(), 3_000, true, true, queue.clone());
    let scope = EvidenceScope {
        node_id: "node-a".into(),
        network_scope: "br-lan".into(),
        client_ip: "10.0.0.5".into(),
        observation_point: "lan_ingress".into(),
    };
    auth.record_tls_sni_evidence(
        &scope,
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        "example.com",
        1_000,
        60,
    );
    queue.lock().unwrap().push(DomainTrafficObservation {
        collected_at_ms: 2_000,
        scope,
        dst_ip: IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        direction: TrafficDirection::Upload,
        bytes_delta: 123,
        metering_coverage: CoverageState::Full,
        flags: InsufficientEvidenceFlags::default(),
    });
    assert_eq!(auth.cached_evidence_len(), 1);
    assert_eq!(queue.lock().unwrap().len(), 1);

    auth.revoke_authorization();
    assert_eq!(auth.cached_evidence_len(), 0);
    assert_eq!(queue.lock().unwrap().len(), 0);
    let out_after = auth
        .collect(&CollectContext {
            collected_at_ms: 3_000,
            now: Instant::now(),
            expected_interval_ms: 3_000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(out_after.state, ModuleState::Unauthorized);
    assert!(out_after.samples.is_empty());
}

#[test]
fn truncated_client_hello_before_session_id_is_ignored() {
    let mut hello = vec![22, 3, 3, 0, 38, 1, 0, 0, 34];
    hello.resize(43, 0);
    assert_eq!(
        parse_tls_client_hello(&hello),
        TlsHelloOutcome::NotApplicable
    );
}

#[test]
fn no_evidence_does_not_mean_missing_bytes() {
    let queue = new_shared_domain_obs_queue();
    let mut collector = DomainAttrCollector::new("node-a".into(), 3000, true, true, queue.clone());
    queue.lock().unwrap().push(DomainTrafficObservation {
        scope: EvidenceScope {
            node_id: "node-a".into(),
            network_scope: "lan0".into(),
            client_ip: "192.0.2.1".into(),
            observation_point: "lan".into(),
        },
        collected_at_ms: 1000,
        dst_ip: "192.0.2.2".parse().unwrap(),
        direction: TrafficDirection::Download,
        bytes_delta: 1024,
        metering_coverage: CoverageState::Full,
        flags: Default::default(),
    });
    let out = collector
        .collect(&CollectContext {
            collected_at_ms: 2000,
            now: Instant::now(),
            expected_interval_ms: 3000,
            include_details: false,
        })
        .unwrap();
    assert_eq!(out.state, ModuleState::Ok);
    assert_eq!(out.coverage, CoverageState::Full);
    assert!(out
        .samples
        .iter()
        .all(|s| s.coverage == CoverageState::Full as i32));
    assert!(out.samples.iter().any(
        |s| matches!(&s.value,Some(Value::RatioValue(r)) if r.numerator==0 && r.denominator==1024)
    ));
}
