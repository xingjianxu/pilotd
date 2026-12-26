use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

use super::{io_error, label, Result};
use crate::{config::SystemdConfig, systemd};
use pilotd_proto::v1::{
    users_snapshot::{Failure, Session},
    UsersSnapshot,
};
use pilotd_proto::MAX_USERS_ROWS;

pub(super) fn field(raw: &[u8]) -> String {
    label(&String::from_utf8_lossy(
        raw.split(|b| *b == 0).next().unwrap_or_default(),
    ))
}

pub(super) fn history(
    s: &mut UsersSnapshot,
    policy: &SystemdConfig,
    deadline: Instant,
) -> Result<()> {
    let failures = s.view == "failures";
    let path = if failures {
        "/var/log/btmp"
    } else {
        "/var/log/wtmp"
    };
    let file = read_file(s, Path::new(path));
    if !failures && !s.sessions.is_empty() {
        return Ok(());
    }
    // Only one source per view. Combining both would double-count the same logins.
    let mut journal = JournalRecords::default();
    match systemd::login_events(policy, deadline, |time, key, msg| {
        journal.push(failures, time, key, msg)
    }) {
        Ok(truncated)
            if file.is_err()
                || !journal.sessions.is_empty()
                || !journal.failures.is_empty()
                || s.failures.is_empty() =>
        {
            s.source = "journal".into();
            s.sessions = journal.sessions;
            s.failures = journal.failures;
            s.truncated = truncated;
            s.warnings.push(
                if failures {
                    "journal_failures"
                } else {
                    "journal_history"
                }
                .into(),
            );
            Ok(())
        }
        Err(error) if file.is_err() => Err(if error == "denied" {
            file.unwrap_err()
        } else {
            error
        }),
        _ => {
            if failures {
                s.warnings.push("btmp_only".into());
            } else {
                s.warnings.push("wtmp_only".into());
            }
            file
        }
    }
}

pub(super) fn read_file(s: &mut UsersSnapshot, path: &Path) -> Result<()> {
    // Only decode the verified Linux x86 ABI. Never cast untrusted bytes to a struct.
    if !cfg!(any(target_arch = "x86_64", target_arch = "x86")) {
        return Err("unsupported");
    }
    const SIZE: usize = 384;
    let mut file = File::open(path).map_err(io_error)?;
    let len = file.metadata().map_err(io_error)?.len();
    if len % SIZE as u64 != 0 {
        return Err("failed");
    }
    let count = (len / SIZE as u64).min(4096) as usize;
    let mut buf = vec![0; count * SIZE];
    s.truncated = len > buf.len() as u64;
    file.seek(SeekFrom::End(-(buf.len() as i64)))
        .map_err(io_error)?;
    file.read_exact(&mut buf).map_err(io_error)?;
    s.source = match s.view.as_str() {
        "sessions" => "utmp",
        "history" => "wtmp",
        _ => "btmp",
    }
    .into();
    // Scan backwards. A new boot, shutdown or another login on the same
    // terminal prevents a subsequent logout from completing an older session.
    let mut ends = HashMap::new();
    for record in buf.as_chunks::<SIZE>().0.iter().rev() {
        let kind = i16::from_ne_bytes(record[..2].try_into().unwrap());
        let time = i64::from(i32::from_ne_bytes(record[340..344].try_into().unwrap()));
        if time <= 0 {
            continue;
        }
        let tty = field(&record[8..40]);
        let user = field(&record[44..76]);
        let host = field(&record[76..332]);
        if s.sessions.len() + s.failures.len() >= MAX_USERS_ROWS {
            s.truncated = true;
            break;
        }
        match kind {
            2 => ends.clear(),
            1 if tty == "~" => ends.clear(),
            8 if !tty.is_empty() => {
                ends.insert(tty, time);
            }
            7 if s.view == "failures" => s.failures.push(Failure {
                user,
                host,
                time,
                reason: "unknown".into(),
            }),
            7 if !user.is_empty() => {
                let logout = ends
                    .remove(&tty)
                    .filter(|&t| s.view == "history" && t >= time);
                s.sessions.push(Session {
                    user,
                    tty,
                    host,
                    login: time,
                    logout,
                    idle_secs: None,
                });
            }
            _ => {}
        }
    }
    s.sessions.sort_by_key(|r| std::cmp::Reverse(r.login));
    Ok(())
}

#[derive(Default)]
struct JournalRecords {
    sessions: Vec<Session>,
    failures: Vec<Failure>,
    closed: HashMap<(String, String), i64>,
    opened: HashMap<(String, String), usize>,
    recent_failure: HashMap<String, i64>,
}

impl JournalRecords {
    // Scan newest first. A PID is only comparable within the same boot.
    fn push(&mut self, failures: bool, time: i64, key: String, msg: &str) -> bool {
        if failures {
            if let Some(row) = failure(msg, time) {
                // PAM and sshd often log the same attempt. Keep the specific SSH result.
                if (msg.starts_with("pam_") || msg.starts_with("Invalid user "))
                    && self
                        .recent_failure
                        .get(&key)
                        .is_some_and(|t| (0..=5).contains(&(t - time)))
                {
                    return true;
                }
                if msg.starts_with("Failed ") {
                    self.recent_failure.insert(key, time);
                }
                self.failures.push(row);
            }
        } else if msg.starts_with("pam_") {
            if let Some((_, name)) = msg.split_once("session closed for user ") {
                let user = label(name.split(['(', ' ']).next().unwrap_or_default());
                self.closed.insert((key, user), time);
            } else if let Some((_, name)) = msg.split_once("session opened for user ") {
                let user = label(name.split(['(', ' ']).next().unwrap_or_default());
                if user.is_empty() {
                    return true;
                }
                let id = (key, user.clone());
                let logout = self.closed.remove(&id).filter(|&t| t >= time);
                self.opened.insert(id, self.sessions.len());
                self.sessions.push(Session {
                    user,
                    login: time,
                    logout,
                    ..Default::default()
                });
            }
        } else if msg.starts_with("Accepted ") {
            if let Some((user, host)) = ssh_identity(msg) {
                let id = (key, user.clone());
                if let Some(index) = self
                    .opened
                    .remove(&id)
                    .filter(|&i| (0..=60).contains(&(self.sessions[i].login - time)))
                {
                    self.sessions[index].host = host;
                } else {
                    let logout = self.closed.remove(&id).filter(|&t| t >= time);
                    self.sessions.push(Session {
                        user,
                        host,
                        login: time,
                        logout,
                        ..Default::default()
                    });
                }
            }
        }
        self.sessions.len() + self.failures.len() < MAX_USERS_ROWS
    }
}

fn ssh_identity(msg: &str) -> Option<(String, String)> {
    let (_, rest) = msg.split_once(" for ")?;
    let rest = rest.strip_prefix("invalid user ").unwrap_or(rest);
    let (user, from) = rest.split_once(" from ")?;
    if user.is_empty() || user.contains(char::is_whitespace) {
        return None;
    }
    Some((label(user), label(from.split_whitespace().next()?)))
}

fn failure(msg: &str, time: i64) -> Option<Failure> {
    let (user, host, reason) = if msg.starts_with("Failed ") {
        let (user, host) = ssh_identity(msg)?;
        let reason = if msg.contains(" for invalid user ") {
            "invalid_user"
        } else if msg.starts_with("Failed password ") {
            "password"
        } else if msg.starts_with("Failed publickey ") {
            "publickey"
        } else {
            "ssh"
        };
        (user, host, reason)
    } else if let Some(rest) = msg.strip_prefix("Invalid user ") {
        let (user, from) = rest.split_once(" from ")?;
        if user.is_empty() || user.contains(char::is_whitespace) {
            return None;
        }
        (
            label(user),
            label(from.split_whitespace().next()?),
            "invalid_user",
        )
    } else if msg.starts_with("pam_") && msg.contains("authentication failure") {
        let attr = |key: &str| {
            label(
                msg.split_whitespace()
                    .find_map(|v| v.strip_prefix(key))
                    .unwrap_or_default(),
            )
        };
        (attr("user="), attr("rhost="), "pam")
    } else if msg.starts_with("FAILED LOGIN") {
        let quoted = |key: &str| {
            msg.split_once(key)
                .and_then(|(_, v)| v.split_once('\''))
                .map(|(v, _)| label(v))
                .unwrap_or_default()
        };
        (quoted(" FOR '"), quoted(" FROM '"), "local")
    } else {
        return None;
    };
    Some(Failure {
        user,
        host,
        reason: reason.into(),
        time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_pairs_one_session_per_boot_pid_user_and_never_returns_key_material() {
        let mut j = JournalRecords::default();
        j.push(
            false,
            180,
            "b:7".into(),
            "pam_unix(sshd:session): session closed for user alice",
        );
        j.push(
            false,
            170,
            "b:7".into(),
            "pam_unix(sshd:session): session opened for user alice(uid=1000) by (uid=0)",
        );
        j.push(
            false,
            169,
            "b:7".into(),
            "Accepted publickey for alice from 2001:db8::1 port 10 ssh2: TESTSECRET",
        );
        j.push(
            false,
            150,
            "b:9".into(),
            "pam_unix(sshd:session): session closed for user alice",
        );
        j.push(
            false,
            140,
            "a:9".into(),
            "Accepted password for alice from 192.0.2.2 port 11",
        );
        assert_eq!(j.sessions.len(), 2);
        assert_eq!(j.sessions[0].logout, Some(180));
        assert_eq!(j.sessions[0].host, "2001:db8::1");
        assert_eq!(j.sessions[1].logout, None);
        assert!(j.sessions.iter().all(|r| !prost::Message::encode_to_vec(r)
            .windows(10)
            .any(|w| w == b"TESTSECRET")));
    }

    #[test]
    fn failure_fields_and_duplicate_pam_events() {
        let mut j = JournalRecords::default();
        j.push(
            true,
            100,
            "a:1".into(),
            "Failed password for invalid user test from 192.0.2.3 port 123 ssh2",
        );
        j.push(
            true,
            98,
            "a:1".into(),
            "pam_unix(sshd:auth): authentication failure; user=test rhost=192.0.2.3",
        );
        j.push(
            true,
            94,
            "a:2".into(),
            "pam_unix(login:auth): authentication failure; user=u rhost=host",
        );
        j.push(
            true,
            90,
            "a:3".into(),
            "Accepted password for alice from 192.0.2.2 port 11",
        );
        j.push(
            true,
            80,
            "a:4".into(),
            "Invalid user test from 192.0.2.10 port 23456",
        );
        assert_eq!(j.failures.len(), 3);
        assert_eq!(j.failures[0].reason, "invalid_user");
        assert_eq!(j.failures[0].user, "test");
        assert_eq!(j.failures[1].host, "host");
        assert!(j.sessions.is_empty());
    }
}
