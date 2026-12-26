use pilotd_agent::config::PolicyConfig;
use pilotd_agent::source::dhcp::read_snapshot;
use pilotd_agent::source::lan_clients::{read_dhcp_leases_if_authorized, LeaseReadResult};
use std::fs;

#[test]
fn query_authorization_is_independent_and_lease_file_is_read_only() {
    let path = std::env::temp_dir().join(format!("dhcp-query-{}", std::process::id()));
    let mut policy = PolicyConfig {
        allow_dhcp_query: false,
        dhcp_lease_file: Some(path.clone()),
        ..Default::default()
    };
    assert_eq!(read_snapshot(&policy, 3, 100).error, "denied");
    policy.allow_dhcp_leases = false;
    policy.allow_dhcp_query = true;
    assert_eq!(read_snapshot(&policy, 4, 100).error, "not_found");
    let contents = "101 02:AA:bb:00:00:01 192.0.2.1 laptop 01:02:aa:bb:00:00:01
0 02:00:00:00:00:02 192.0.2.2 * *
100 02:00:00:00:00:03 192.0.2.3 just-expired *
1 02:00:00:00:00:04 192.0.2.4 expired *
duid 00:01:00:01
200 123456 2001:db8::2 v6 00:01:00:01
200 bad-mac 192.0.2.7 invalid *
8640000000001 02:00:00:00:00:05 192.0.2.5 too-far *
malformed line
";
    fs::write(&path, contents).unwrap();
    let reply = read_snapshot(&policy, 6, 100);
    assert_eq!(reply.request_id, 6);
    assert_eq!(reply.collected_at_secs, 100);
    assert!(reply.error.is_empty());
    assert!(!reply.truncated);
    assert_eq!(reply.malformed_lines, 3);
    assert_eq!(reply.leases.len(), 2);
    let laptop = &reply.leases[0];
    assert_eq!(laptop.ip, [192, 0, 2, 1]);
    assert_eq!(laptop.mac, [2, 170, 187, 0, 0, 1]);
    assert_eq!(laptop.client_id, "01:02:aa:bb:00:00:01");
    assert_eq!(laptop.expires_at_secs, 101);
    let permanent = &reply.leases[1];
    assert_eq!(permanent.expires_at_secs, 0);
    assert!(permanent.hostname.is_empty() && permanent.client_id.is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), contents);

    // Both consumers expire a lease at the same instant, independently of query permission.
    policy.allow_dhcp_query = false;
    assert_eq!(read_snapshot(&policy, 7, 101).error, "denied");
    let LeaseReadResult::Authorized(active) =
        read_dhcp_leases_if_authorized(true, Some(&path), "lan", 101)
    else {
        panic!("hostname association should still be available");
    };
    assert!(!active.iter().any(|lease| lease.hostname == "laptop"));
    assert!(active.iter().any(|lease| lease.ip == "192.0.2.2"));

    fs::remove_file(path).unwrap();
}

#[test]
fn large_snapshots_are_explicitly_incomplete() {
    let path = std::env::temp_dir().join(format!("dhcp-large-{}", std::process::id()));
    let policy = PolicyConfig {
        allow_dhcp_query: true,
        dhcp_lease_file: Some(path.clone()),
        ..Default::default()
    };
    let mut large = String::new();
    for i in 0..4097 {
        use std::fmt::Write;
        writeln!(
            large,
            "0 02:00:00:00:{:02x}:{:02x} 10.0.{}.{} test *",
            i / 256,
            i % 256,
            i / 256,
            i % 256
        )
        .unwrap();
    }
    fs::write(&path, large).unwrap();
    let capped = read_snapshot(&policy, 7, 100);
    assert_eq!(capped.leases.len(), 4096);
    assert!(capped.truncated);
    let host = "中".repeat(100);
    let client = "ab".repeat(300);
    let line = format!("0 02:00:00:00:00:01 192.0.2.1 {host} {client}\n");
    fs::write(&path, line.repeat(4096)).unwrap();
    let capped = read_snapshot(&policy, 8, 100);
    assert!(capped.truncated && (1..4096).contains(&capped.leases.len()));
    assert_eq!(capped.leases[0].hostname.len(), 255);
    assert_eq!(capped.leases[0].client_id.len(), 512);
    assert!(prost::Message::encoded_len(&capped) <= pilotd_proto::dhcp_limits::MAX_RESPONSE_BYTES);
    fs::remove_file(path).unwrap();
}
