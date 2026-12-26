//! Transient, fixed-source queries. Never accept a path or command from the Hub.
mod accounts;
mod records;

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use pilotd_proto::v1::{UsersRequest, UsersResponse, UsersSnapshot};
use pilotd_proto::MAX_USERS_BYTES;
use prost::Message;

use crate::config::{PolicyConfig, SystemdConfig};
use crate::systemd;

type Result<T> = std::result::Result<T, &'static str>;

fn io_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "failed",
    }
}

fn label(s: &str) -> String {
    s[..s.floor_char_boundary(s.len().min(1024))]
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

pub(crate) fn read_snapshot(
    policy: &PolicyConfig,
    logs: &SystemdConfig,
    socket: &Path,
    request: UsersRequest,
    now: i64,
) -> UsersResponse {
    let mut response = UsersResponse {
        request_id: request.request_id,
        ..Default::default()
    };
    if !policy.allow_users_query {
        response.error = "denied".into();
        return response;
    }
    let mut s = UsersSnapshot {
        view: request.view.clone(),
        collected_at_secs: now,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let result = match request.view.as_str() {
        "accounts" => accounts::read(&mut s, Path::new("/")),
        "sessions" => systemd::login_sessions(socket, deadline, &mut s).or_else(|_| {
            s.sessions.clear();
            s.warnings.push("logind_unavailable".into());
            records::read_file(&mut s, Path::new("/run/utmp"))
        }),
        "history" | "failures" => records::history(&mut s, logs, deadline),
        _ => Err("failed"),
    };
    if let Err(e) = result {
        response.error = e.into();
    } else {
        // Reserve space for the outer envelope. Time-ordered views keep the newest rows.
        while s.encoded_len() + 32 > MAX_USERS_BYTES {
            s.truncated = true;
            let trim = |n: usize| n.saturating_sub((n / 10).max(1));
            s.accounts.truncate(trim(s.accounts.len()));
            s.sessions.truncate(trim(s.sessions.len()));
            s.failures.truncate(trim(s.failures.len()));
        }
        response.snapshot = Some(s);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("users-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn local_accounts_status_groups_and_lastlog_sources() {
        let root = root();
        for dir in ["etc", "var/log", "var/lib/lastlog"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut s = UsersSnapshot {
            collected_at_secs: 8640000,
            ..Default::default()
        };
        assert_eq!(accounts::read(&mut s, &root), Err("not_found"));
        fs::write(root.join("etc/passwd"),"alice:x:1:42:TESTSECRET:/home/alice:/bin/sh\nbob:x:2:42::/:/bin/false\nmalformed\nold:x:3:42::/:/bin/bash\n").unwrap();
        fs::write(root.join("etc/group"), "users:x:42:alice\nsudo:x:5:alice\n").unwrap();
        fs::write(
            root.join("etc/shadow"),
            "alice:!TESTSECRET:1::::::\nold:TESTSECRET:1:::::90:\n",
        )
        .unwrap();
        let db = rusqlite::Connection::open(root.join("var/lib/lastlog/lastlog2.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE Lastlog2(Name TEXT PRIMARY KEY, Time INTEGER, TTY TEXT, RemoteHost TEXT);
            INSERT INTO Lastlog2 VALUES('alice', 1234, 'pts/1', '192.0.2.1')",
        )
        .unwrap();
        drop(db);
        let mut legacy = [0u8; 292 * 3];
        legacy[292..296].copy_from_slice(&1000i32.to_ne_bytes());
        legacy[584..588].copy_from_slice(&1100i32.to_ne_bytes());
        fs::write(root.join("var/log/lastlog"), legacy).unwrap();
        accounts::read(&mut s, &root).unwrap();
        assert_eq!(s.accounts.len(), 3);
        assert!(s.warnings.iter().any(|w| w == "malformed"));
        let a = &s.accounts[0];
        assert_eq!(a.primary_group, "users");
        assert_eq!(a.groups, ["sudo"]);
        assert_eq!(a.last_login, Some(1234));
        assert_eq!(a.last_source, "lastlog2");
        assert_eq!(a.status, "locked");
        assert_eq!(s.accounts[1].status, "nologin");
        if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
            assert_eq!(s.accounts[1].last_source, "lastlog");
            assert_eq!(s.accounts[1].last_login, Some(1100));
        }
        assert_eq!(s.accounts[2].status, "expired");
        assert!(!s.encode_to_vec().windows(10).any(|w| w == b"TESTSECRET"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accounts_are_bounded_and_missing_sources_are_explicit() {
        let root = root();
        fs::create_dir(root.join("etc")).unwrap();
        let entries = (0..=pilotd_proto::MAX_USERS_ROWS)
            .map(|i| format!("user{i}:x:{i}:1::/:/bin/sh\n"))
            .collect::<String>();
        fs::write(root.join("etc/passwd"), entries).unwrap();
        let mut s = UsersSnapshot::default();
        accounts::read(&mut s, &root).unwrap();
        assert!(s.truncated);
        assert!(s.warnings.iter().any(|w| w == "lastlog_unavailable"));
        assert!(!root.join("var/lib/lastlog/lastlog2.db").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn binary_records_are_paired_without_crossing_boot_or_reusing_logout() {
        let root = root();
        let path = root.join("wtmp");
        let mut data = Vec::new();
        for (kind, time) in [(7i16, 10i32), (2, 20), (8, 30), (7, 40), (8, 50), (7, 60)] {
            let mut record = [0u8; 384];
            record[0..2].copy_from_slice(&kind.to_ne_bytes());
            record[8] = if kind == 2 { b'~' } else { b't' };
            record[44..47].copy_from_slice(b"bob");
            record[340..344].copy_from_slice(&time.to_ne_bytes());
            data.extend(record);
        }
        fs::write(&path, data).unwrap();
        let mut s = UsersSnapshot {
            view: "history".into(),
            ..Default::default()
        };
        records::read_file(&mut s, &path).unwrap();
        assert_eq!(
            s.sessions.iter().map(|r| r.logout).collect::<Vec<_>>(),
            [None, Some(50), None]
        );
        let mut s = UsersSnapshot {
            view: "failures".into(),
            ..Default::default()
        };
        records::read_file(&mut s, &path).unwrap();
        assert_eq!(s.failures.len(), 3);
        fs::write(&path, [1, 2]).unwrap();
        assert_eq!(records::read_file(&mut s, &path), Err("failed"));
        fs::remove_dir_all(root).unwrap();
    }
}
