use super::*;
use std::fs;

fn config() -> Value {
    json!({
        "rules": [
          {"chain": "input", "action": "drop", "protocol": "udp", "port": 8345,
           "source": "192.0.2.131/25"},
          {"chain": "output", "action": "reject", "protocol": "tcp",
           "destination": "2001:db8::/32", "port": 443}
        ],
        "forwards": [
          {"ingress": "lo", "protocol": "tcp", "listen_port": 8000,
           "destination": "192.0.2.7", "destination_port": 8080},
          {"ingress": "lo", "protocol": "tcp", "listen_port": 8000,
           "destination": "2001:db8::7", "destination_port": 8080}
        ],
        "allowlist": ["127.0.0.1", "2001:db8::10"],
        "denylist": ["127.0.0.0/8", "fc00::/7"]
    })
}

#[test]
fn rule_language_is_closed_and_preserves_order() {
    let expected = config();
    let config = serde_json::from_value::<Config>(expected.clone()).unwrap();
    config.validate().unwrap();
    let body = config.render(&"0".repeat(48));
    let whitelist = body.find("ip saddr @allow4 counter accept").unwrap();
    let denylist = body.find("ip saddr @deny4 counter drop").unwrap();
    let first_rule = body.find("ip saddr 192.0.2.128/25 udp dport 8345").unwrap();
    assert!(whitelist < denylist && denylist < first_rule);
    assert!(
        body.contains("fib daddr type local tcp dport 8000 counter dnat ip6 to [2001:db8::7]:8080")
    );
    assert!(body.contains("limit name \"drop_log\" log prefix \"pilotd-drop \"\n"));
    assert!(body.contains("udp dport 8345 counter drop\n"));

    let mut invalid = expected.clone();
    invalid["forwards"][0]["ingress"] = json!("lo\"; flush ruleset");
    assert_eq!(
        serde_json::from_value::<Config>(invalid)
            .unwrap()
            .validate(),
        Err(INVALID)
    );
    let mut invalid = expected.clone();
    invalid["rules"][0]["command"] = json!("flush ruleset");
    assert!(serde_json::from_value::<Config>(invalid).is_err());
    let mut invalid = expected.clone();
    invalid["rules"][0]["source"] = json!("192.0.2.0/64");
    assert!(serde_json::from_value::<Config>(invalid).is_err());
    let mut invalid = expected;
    invalid["rules"][0]["protocol"] = json!("any");
    assert_eq!(
        serde_json::from_value::<Config>(invalid)
            .unwrap()
            .validate(),
        Err(INVALID)
    );
    assert!(serde_json::from_value::<Action>(
        json!({"action": "restore", "path": "/etc/nftables.conf"})
    )
    .is_err());
}

#[test]
fn changing_sampled_counters_preserves_rules_fingerprint() {
    let raw = json!({"nftables": [
        {"metainfo": {"version":"test"}},
        {"table": {"family": "inet", "name": "pilotd", "handle": 7}},
        {"rule": {"handle": 9, "expr": [{"counter": {"packets": 10, "bytes": 100}}, {"drop": null}]}}
    ]});
    let mut changed = raw.clone();
    changed["nftables"][2]["rule"]["expr"][0]["counter"]["packets"] = json!(60);
    changed["nftables"][2]["rule"]["expr"][0]["counter"]["bytes"] = json!(600);
    assert_eq!(
        parse_observation(raw.clone()).unwrap().fingerprint.rules,
        parse_observation(changed.clone())
            .unwrap()
            .fingerprint
            .rules
    );
    changed["nftables"][2]["rule"]["expr"][1] = json!({"accept": null});
    assert_ne!(
        parse_observation(raw).unwrap().fingerprint.rules,
        parse_observation(changed).unwrap().fingerprint.rules
    );
}

#[test]
fn staged_rollback_record_survives_restart_and_excludes_other_writers() {
    let dir = std::env::temp_dir().join(format!("firewall-manager-{}", token().unwrap()));
    let mut manager = Manager::new(dir.clone());
    assert!(Manager::new(dir.clone()).store.is_err());
    {
        let store = manager.store.as_mut().unwrap();
        let mut next = store.state.clone();
        let candidate = installation(serde_json::from_value(config()).unwrap()).unwrap();
        next.pending = Some(Pending {
            recreate: false,
            candidate,
            rollback_marker: token().unwrap(),
            confirm_by: now() + 60,
            from_backup: false,
        });
        store.save(next).unwrap();
    }
    drop(manager);

    let manager = Manager::new(dir.clone());
    assert!(manager.trial.is_none());
    let pending = manager
        .store
        .as_ref()
        .unwrap()
        .state
        .pending
        .as_ref()
        .unwrap();
    assert_eq!(pending.candidate.config.forwards.len(), 2);
    assert!(pending.candidate.fingerprint.is_none());
    drop(manager);
    fs::remove_dir_all(dir).unwrap();
}
