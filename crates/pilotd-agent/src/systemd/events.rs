//! Selection for the host journal. MESSAGE_ID and UNIT alone are not trusted.
use crate::config::SystemdConfig;

// systemd/sd-messages.h. Use stable IDs instead of localized manager messages.
const STARTUP: &str = "b07a249cd024414a82dd00cd181378ff";
const SHUTDOWN: &str = "98268866d1d54a499c4e98921d93bc40";
const OOMD: &str = "d989611b15e44c9dbf31e3c81256e4ed";
const OOM: &str = "fe6faa94e7774663a0da52717891d8ef";
const SERVICE_EVENTS: &[&str] = &[
    "7d4958e842da4a758f6c1cdc7b36dcc5", // starting
    "39f53479d3a045ac8e11786248231fbf", // started
    "de5b426a63be47a7b6ac3eaac82e2f6f", // stopping
    "9d1aaa27d60140bd96365438aad20286", // stopped
    "5eb03494b6584870a536b337290809b3", // restart scheduled
    "be02cf6855d2428ba40df7e9d022f03d", // failed
    "d9b373ed55a64feb8242e02dbe79a49c", // failure result
];
pub(super) const LOGIN_PROCESSES: &[&str] = &["sshd", "sshd-session", "sshd-auth", "login"];

pub(super) fn candidates() -> impl Iterator<Item = String> {
    (0..=4)
        .map(|n| format!("PRIORITY={n}"))
        .chain(
            [STARTUP, SHUTDOWN, OOMD, OOM]
                .into_iter()
                .chain(SERVICE_EVENTS.iter().copied())
                .map(|id| format!("MESSAGE_ID={id}")),
        )
        .chain(LOGIN_PROCESSES.iter().map(|name| format!("_COMM={name}")))
        .chain(["_TRANSPORT=kernel".into()])
}

#[derive(Default)]
pub(super) struct Origin {
    pub unit: String,
    pub target: String,
    pub manager: bool,
    pub kernel: bool,
    pub comm: String,
    pub id: String,
}

impl Origin {
    pub fn classify(
        &self,
        policy: &SystemdConfig,
        priority: u32,
        message: &str,
    ) -> Option<(&'static str, &str)> {
        let unit = self.unit.as_str();
        let target = self.target.as_str();
        // PID 1 reports on behalf of other units. Check both identities before
        // admitting even high-priority entries to the aggregate view.
        if [unit, target]
            .iter()
            .any(|s| s.ends_with(".service") && !policy.can_log(s))
        {
            return None;
        }
        let source = if self.kernel {
            "kernel"
        } else if !target.is_empty() {
            target
        } else if !unit.is_empty() {
            unit
        } else if !self.comm.is_empty() {
            &self.comm
        } else {
            "system"
        };
        let category = if self.kernel
            && [
                "Out of memory:",
                "Memory cgroup out of memory:",
                "oom-kill:",
                "invoked oom-killer",
                "Killed process ",
            ]
            .iter()
            .any(|s| message.contains(s))
            || (self.manager || unit == "systemd-oomd.service")
                && matches!(self.id.as_str(), OOM | OOMD)
        {
            "oom"
        } else if self.manager && matches!(self.id.as_str(), STARTUP | SHUTDOWN)
            || unit == "systemd-logind.service" && self.id == SHUTDOWN
        {
            "host"
        } else if self.manager
            && target.ends_with(".service")
            && SERVICE_EVENTS.contains(&self.id.as_str())
        {
            "service"
        } else if LOGIN_PROCESSES.contains(&self.comm.as_str()) && login_message(message) {
            "login"
        } else if priority <= 4 {
            "alert"
        } else {
            return None;
        };
        Some((category, source))
    }
}

fn login_message(message: &str) -> bool {
    message.starts_with("Accepted ")
        || message.starts_with("Failed ")
        || message.starts_with("Invalid user ")
        || message.starts_with("FAILED LOGIN")
        || message.starts_with("LOGIN ON ")
        || message.starts_with("ROOT LOGIN ")
        || (message.starts_with("pam_")
            && (message.contains("authentication failure")
                || message.contains("session opened for user")
                || message.contains("session closed for user")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trusted_sources_promote_informational_events() {
        let policy = SystemdConfig::default();
        let mut origin = Origin {
            id: STARTUP.into(),
            ..Default::default()
        };
        assert_eq!(origin.classify(&policy, 6, "Accepted password"), None);
        assert_eq!(
            origin.classify(&policy, 4, "warning"),
            Some(("alert", "system"))
        );
        origin.manager = true;
        for id in [STARTUP, SHUTDOWN, OOM, OOMD] {
            origin.id = id.into();
            assert_eq!(
                origin.classify(&policy, 6, "").unwrap().0,
                if matches!(id, STARTUP | SHUTDOWN) {
                    "host"
                } else {
                    "oom"
                }
            );
        }
        origin.target = "worker.service".into();
        for id in SERVICE_EVENTS {
            origin.id = id.to_string();
            assert_eq!(
                origin.classify(&policy, 6, ""),
                Some(("service", "worker.service"))
            );
        }
        origin = Origin {
            kernel: true,
            ..Default::default()
        };
        assert_eq!(
            origin.classify(&policy, 6, "Out of memory: Killed process 123"),
            Some(("oom", "kernel"))
        );
        assert_eq!(origin.classify(&policy, 6, "device ready"), None);
        for (name, message) in [
            ("sshd-session", "Accepted publickey for user"),
            ("sshd", "Failed password"),
            (
                "login",
                "pam_unix(login:session): session opened for user x",
            ),
            ("login", "FAILED LOGIN 1"),
            (
                "sshd-session",
                "pam_unix(sshd:session): session closed for user x",
            ),
        ] {
            origin = Origin {
                comm: name.into(),
                ..Default::default()
            };
            assert_eq!(origin.classify(&policy, 6, message), Some(("login", name)));
        }
    }

    #[test]
    fn restrictions_also_apply_to_critical_and_manager_entries() {
        let policy = SystemdConfig {
            exclude: vec!["hidden*".into()],
            log_allowlist: vec!["hidden*".into()],
            ..Default::default()
        };
        for name in ["hidden.service", "private.service"] {
            for origin in [
                Origin {
                    unit: name.into(),
                    ..Default::default()
                },
                Origin {
                    manager: true,
                    target: name.into(),
                    ..Default::default()
                },
            ] {
                assert!(origin.classify(&policy, 0, "alarm").is_none());
            }
        }
    }
}
