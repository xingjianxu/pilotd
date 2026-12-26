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
    let original = config("");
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
        "*",
        "*.service",
        "foo.target",
        "/tmp/x.service",
        "web.service\nfoo.service",
    ] {
        for key in ["control_allowlist", "log_allowlist"] {
            let cfg = config(&format!("[systemd]\n{key} = [{unit:?}]"));
            assert!(cfg.validate(true).is_err(), "accepted {key}={unit:?}");
        }
    }
}
