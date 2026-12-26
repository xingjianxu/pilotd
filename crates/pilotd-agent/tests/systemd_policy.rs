use pilotd_agent::{config::AgentConfig, systemd::execute};
use pilotd_proto::v1::{SystemdOperation as Op, SystemdRequest};

fn config(extra: &str) -> AgentConfig {
    toml::from_str(&format!(
        r#"[node]
node_id = "systemd-policy-test"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
[collector]
systemd_units = ["observed.service"]
dbus_socket = "/nonexistent/pilotd-systemd-test"
{extra}"#
    ))
    .unwrap()
}

fn reject(cfg: &AgentConfig, op: Op, unit: &str) {
    let reply = execute(
        cfg,
        &SystemdRequest {
            request_id: 42,
            operation: op.into(),
            unit: unit.into(),
            ..Default::default()
        },
    );
    assert_eq!(reply.request_id, 42);
    assert!(
        matches!(reply.error.as_str(), "invalid" | "denied"),
        "{op:?} {unit}: {}",
        reply.error
    );
    assert!(reply.services.is_empty() && reply.entries.is_empty());
}

#[test]
fn monitoring_does_not_grant_access_and_lists_are_independent() {
    let original = config("[systemd]\ncontrol_allowlist = []\nlog_allowlist = []");
    original.validate(true).unwrap();
    let limited = config(
        r#"[systemd]
control_allowlist = ["managed.service"]
log_allowlist = ["read@one.service"]"#,
    );
    limited.validate(true).unwrap();
    for op in [Op::Start, Op::Stop, Op::Logs, Op::Follow] {
        reject(&original, op, "observed.service");
        reject(&limited, op, "observed.service");
        for unit in [
            "../managed.service",
            "managed.service\0",
            "*.service",
            "user.socket",
            "read@two.service",
        ] {
            reject(&limited, op, unit);
        }
    }
    for op in [Op::Start, Op::Stop] {
        reject(&limited, op, "read@one.service");
    }
    for op in [Op::Logs, Op::Follow] {
        reject(&limited, op, "managed.service");
    }
}

#[test]
fn reject_invalid_policy_at_startup() {
    for unit in [
        "",
        "foo[ab].service",
        "foo*.socket",
        "bad name.service",
        "foo.target",
        "/tmp/x.service",
        "web.service\nfoo.service",
    ] {
        for key in ["control_allowlist", "log_allowlist", "exclude"] {
            let cfg = config(&format!("[systemd]\n{key} = [{unit:?}]"));
            assert!(cfg.validate(true).is_err(), "accepted {key}={unit:?}");
        }
    }
}

#[test]
fn defaults_and_explicit_empty_lists_are_distinct() {
    for extra in ["", "[collector]\n[systemd]"] {
        let cfg: AgentConfig = toml::from_str(&format!(
            "[node]\nnode_id='default'\n[hub]\ntransport='uds'\nuds_path='/run/hub.sock'\n{extra}"
        ))
        .unwrap();
        cfg.validate(true).unwrap();
        assert_eq!(cfg.collector.systemd_units, ["*.service"]);
        for name in [
            "sshd.service",
            "worker@a.service",
            r"escaped\x2dname.service",
        ] {
            assert!(cfg.systemd.can_control(name) && cfg.systemd.can_log(name));
        }
        for name in ["*.service", "worker@.service", "foo.socket", "/foo.service"] {
            assert!(!cfg.systemd.can_control(name) && !cfg.systemd.can_log(name));
        }
    }
    let mut cfg = config("[systemd]\ncontrol_allowlist=[]");
    assert_eq!(cfg.collector.systemd_units, ["observed.service"]);
    assert!(!cfg.systemd.can_control("observed.service"));
    assert!(cfg.systemd.can_log("observed.service"));
    cfg.collector.systemd_units = vec!["foo.socket".into()];
    assert!(cfg.validate(true).is_err());
}

#[test]
fn exclusion_wins_over_both_allowlists_and_direct_requests() {
    let cfg = config(
        r#"[systemd]
exclude = ["hidden.service", "db-*.service", "job@?.service", "web*part*end.service"]
control_allowlist = ["*", "hidden.service"]
log_allowlist = ["*.service"]"#,
    );
    cfg.validate(true).unwrap();
    for name in [
        "hidden.service",
        "db-.service",
        "db-a.service",
        "job@1.service",
        "webpartpartend.service",
    ] {
        assert!(cfg.systemd.excluded(name));
        for op in [Op::Start, Op::Stop, Op::Logs, Op::Follow] {
            reject(&cfg, op, name);
        }
    }
    for name in [
        "unhidden.service",
        "DB-a.service",
        "job@12.service",
        "webend.service",
    ] {
        assert!(cfg.systemd.can_control(name) && cfg.systemd.can_log(name));
    }
    let cfg = config("[systemd]\ncontrol_allowlist=['api-*']\nlog_allowlist=['api-?.service']");
    cfg.validate(true).unwrap();
    assert!(cfg.systemd.can_control("api-test.service"));
    assert!(!cfg.systemd.can_log("api-test.service"));
    assert!(cfg.systemd.can_log("api-1.service"));
}

#[test]
fn system_journal_requires_valid_request_and_local_permission() {
    use pilotd_proto::v1::SystemLogFilter;
    let cfg = config("");
    assert!(cfg.systemd.system_logs_enabled);
    for op in [Op::SystemLogs, Op::SystemFollow] {
        let request = SystemdRequest {
            request_id: 1,
            operation: op.into(),
            system_filter: Some(SystemLogFilter::default()),
            ..Default::default()
        };
        for policy in ["system_logs_enabled=false", "log_allowlist=[]"] {
            let disabled = config(&format!("[systemd]\n{policy}"));
            let reply = execute(&disabled, &request);
            assert_eq!(reply.error, "denied");
            assert!(reply.entries.is_empty());
        }
        for invalid in [
            SystemdRequest {
                unit: "x.service".into(),
                ..request.clone()
            },
            SystemdRequest {
                cursor: "bad cursor".into(),
                ..request.clone()
            },
            SystemdRequest {
                system_filter: None,
                ..request.clone()
            },
            SystemdRequest {
                system_filter: Some(SystemLogFilter {
                    category: "all".into(),
                    max_priority: None,
                }),
                ..request.clone()
            },
            SystemdRequest {
                system_filter: Some(SystemLogFilter {
                    category: "".into(),
                    max_priority: Some(8),
                }),
                ..request.clone()
            },
            SystemdRequest {
                operation: Op::List.into(),
                ..request.clone()
            },
        ] {
            assert_eq!(execute(&cfg, &invalid).error, "invalid");
        }
    }
}
