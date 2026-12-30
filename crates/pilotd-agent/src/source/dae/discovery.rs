//! Public native API discovery. Never use an upstream link or redirect as a target.
use std::{fs, path::Path};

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

pub(super) fn check(client: &Client, has_token: bool) -> Result<(), &'static str> {
    let deadline = (Instant::now() + Duration::from_millis(350)).min(client.deadline);
    let result = client.get_until::<Discovery>("/api", deadline);
    match result {
        Ok(api) if api.name == "daeuniverse/native" => {
            if api.api_major != 1 || api.auth.mode != "token" {
                return Err("unsupported");
            }
            // dae returns a reduced discovery document to anonymous callers
            // when the rest of the API requires a token.
            if !has_token && !api.auth.anonymous_loopback {
                return Err("permission_denied");
            }
            Ok(())
        }
        _ if running(Path::new("/run/dae.pid"), Path::new("/proc")) => Err("unconfigured"),
        _ => Err("not_found"),
    }
}

// The standard daemon writes its PID under /var/run (/run on Arch). Check the
// current process before attributing a failed discovery to a running daemon.
// This hint only changes the explanation, never the endpoint or permissions.
fn running(pid_file: &Path, proc_root: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(pid_file)
    else {
        return false;
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut pid = String::new();
    if file.take(16).read_to_string(&mut pid).is_err() || pid.len() == 16 {
        return false;
    }
    let Ok(pid) = pid.trim().parse::<u32>() else {
        return false;
    };
    pid > 0
        && fs::read(proc_root.join(pid.to_string()).join("comm")).is_ok_and(|name| name == b"dae\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_a_live_matching_pid_for_the_process_hint() {
        let root = std::env::temp_dir().join(format!("dae-pid-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("dae.pid");
        let comm = root.join("123/comm");
        fs::create_dir(root.join("123")).unwrap();
        for value in ["", "0", "../123", "1234567890123456", "124", "123"] {
            fs::write(&file, value).unwrap();
            assert!(!running(&file, &root));
        }
        fs::write(&comm, "daemon\n").unwrap();
        assert!(!running(&file, &root));
        fs::write(&comm, "dae\n").unwrap();
        assert!(running(&file, &root));
        fs::write(&file, "124").unwrap();
        assert!(!running(&file, &root));
        fs::remove_dir_all(root).unwrap();
    }
}
