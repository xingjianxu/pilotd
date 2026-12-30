//! Public native API discovery. Never use an upstream link or redirect as a target.
use std::path::Path;

use pilotd_proto::dae::{LocalProcess, Overview};

use crate::config::{DaeConfig, SystemdConfig};
use crate::source::process::ProcessDir;

use super::{Client, Deserialize, Duration, Instant, OpenOptions, OpenOptionsExt, Read};

#[derive(Deserialize)]
struct Discovery {
    name: String,
    api_major: u32,
    auth: Auth,
}

#[derive(Deserialize)]
struct Auth {
    mode: String,
    #[serde(default)]
    anonymous_loopback: bool,
}

pub(super) fn requires_token(client: &Client) -> Result<bool, &'static str> {
    let deadline = (Instant::now() + Duration::from_millis(350)).min(client.deadline);
    let result = client.get_until::<Discovery>("/api", deadline);
    match result {
        Ok(api) if api.name == "daeuniverse/native" => {
            if api.api_major != 1 || api.auth.mode != "token" {
                return Err("unsupported");
            }
            // dae returns a reduced discovery document to anonymous callers
            // when the rest of the API requires a token.
            Ok(!api.auth.anonymous_loopback)
        }
        _ => Err("not_found"),
    }
}

// Only offer the PID-file fallback on the standard endpoint, with permission
// to view processes. A PID file never grants access to an API or to a token.
pub(super) fn process_overview(config: &DaeConfig, code: &str) -> Option<Overview> {
    let policy = config.process_policy.as_ref()?;
    let api_status = match code {
        "not_found" | "unavailable" | "timeout" => "unconfigured",
        "permission_denied" | "denied" => "permission_denied",
        "unsupported" => "unsupported",
        _ => return None,
    };
    let mut process = running(Path::new("/run/dae.pid"), Path::new("/proc"), policy)?;
    process.api_status = api_status.into();
    Some(Overview {
        process: Some(process),
        ..Overview::default()
    })
}

fn running(pid_file: &Path, proc_root: &Path, policy: &SystemdConfig) -> Option<LocalProcess> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(pid_file)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut pid = String::new();
    file.take(16).read_to_string(&mut pid).ok()?;
    if pid.len() == 16 {
        return None;
    }
    let pid = pid.trim().parse::<u32>().ok()?;
    let dir = ProcessDir::open_under(proc_root, pid).ok()?;
    let stat = dir.stat().ok()?;
    if stat.name != "dae"
        || stat.kernel_thread
        || matches!(stat.state.as_str(), "Z" | "X" | "x")
        || stat.threads == 0
        || (!policy.exclude.is_empty() && dir.placement(policy).ok()?.excluded)
    {
        return None;
    }
    Some(LocalProcess {
        pid,
        uptime_seconds: stat.uptime_seconds(),
        rss_bytes: stat.resident_bytes(),
        threads: stat.threads,
        api_status: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn require_a_live_matching_pid_for_the_process_hint() {
        let root = std::env::temp_dir().join(format!("dae-pid-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("dae.pid");
        let stat = root.join("123/stat");
        let policy = SystemdConfig::default();
        fs::create_dir(root.join("123")).unwrap();
        for value in ["", "0", "../123", "1234567890123456", "124", "123"] {
            fs::write(&file, value).unwrap();
            assert!(running(&file, &root, &policy).is_none());
        }
        for (label, state) in [("daemon", "R"), ("dae", "Z"), ("dae", "S")] {
            fs::write(
                &stat,
                format!(
                    "123 ({label}) {state} 1 2 3 4 5 0 7 8 9 10 11 12 13 14 15 16 17 18 1 20 21"
                ),
            )
            .unwrap();
            let result = running(&file, &root, &policy);
            if state == "S" {
                let process = result.unwrap();
                assert_eq!(process.threads, 17);
                assert_eq!(process.pid, 123);
                assert!(process.rss_bytes.is_some_and(|n| n > 0));
            } else {
                assert!(result.is_none());
            }
        }
        let restricted = SystemdConfig {
            exclude: vec!["hidden.service".to_owned()],
            ..policy
        };
        assert!(running(&file, &root, &restricted).is_none());
        fs::write(root.join("123/cgroup"), "0::/system.slice/hidden.service\n").unwrap();
        assert!(running(&file, &root, &restricted).is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
