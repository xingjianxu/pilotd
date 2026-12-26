use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;

use pilotd_proto::v1::{users_snapshot::Account, UsersSnapshot};
use pilotd_proto::MAX_USERS_ROWS;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::{io_error, label, Result};

fn text(path: &Path) -> Result<String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut data = String::new();
    File::open(path)
        .map_err(io_error)?
        .take(LIMIT + 1)
        .read_to_string(&mut data)
        .map_err(io_error)?;
    if data.len() as u64 > LIMIT {
        return Err("failed");
    }
    Ok(data)
}

fn parse(line: &str) -> Option<Account> {
    let mut fields = line.split(':');
    let user = fields.next()?;
    let password = fields.next()?;
    let uid = fields.next()?.parse().ok()?;
    let gid = fields.next()?.parse().ok()?;
    let home = fields.nth(1)?;
    let shell = fields.next()?;
    if fields.next().is_some()
        || user.is_empty()
        || user.len() > 256
        || user.chars().any(char::is_control)
        || home.len() > 1024
        || shell.len() > 1024
    {
        return None;
    }
    let status = if matches!(shell.rsplit('/').next(), Some("nologin" | "false")) {
        "nologin"
    } else if password.starts_with(['!', '*']) {
        "locked"
    } else {
        "unknown"
    };
    Some(Account {
        user: user.into(),
        uid,
        gid,
        home: label(home),
        shell: label(shell),
        status: status.into(),
        ..Default::default()
    })
}

pub(super) fn read(s: &mut UsersSnapshot, root: &Path) -> Result<()> {
    s.source = "passwd".into();
    let passwd = text(&root.join("etc/passwd"))?;
    let mut malformed = false;
    let mut names = HashMap::new();
    for line in passwd
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if s.accounts.len() == MAX_USERS_ROWS {
            s.truncated = true;
            break;
        }
        let Some(row) = parse(line) else {
            malformed = true;
            continue;
        };
        names.insert(row.user.clone(), s.accounts.len());
        s.accounts.push(row);
    }
    if let Ok(groups) = text(&root.join("etc/group")) {
        let mut primary = HashMap::new();
        let mut budget = 256 * 1024usize;
        for line in groups
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut fields = line.split(':');
            let name = fields.next().unwrap_or_default();
            let (Some(gid), Some(members)) = (
                fields.nth(1).and_then(|n| n.parse::<u32>().ok()),
                fields.next(),
            ) else {
                malformed = true;
                continue;
            };
            if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                malformed = true;
                continue;
            }
            primary.insert(gid, name);
            for user in members.split(',') {
                if let Some(&index) = names.get(user) {
                    let row = &mut s.accounts[index];
                    if row.gid == gid {
                        continue;
                    }
                    if row.groups.len() >= 128 || budget < name.len() + 1 {
                        s.truncated = true;
                        continue;
                    }
                    budget -= name.len() + 1;
                    row.groups.push(name.into());
                }
            }
        }
        for row in &mut s.accounts {
            if let Some(name) = primary.get(&row.gid) {
                row.primary_group = (*name).into();
            }
        }
    } else {
        s.warnings.push("groups_unavailable".into());
    }
    if malformed {
        s.warnings.push("malformed".into());
    }

    // Do not request extra privileges. Only extract lock/expiry flags when already readable.
    if let Ok(shadow) = text(&root.join("etc/shadow")) {
        for line in shadow.lines() {
            let mut fields = line.split(':');
            let Some(&index) = fields.next().and_then(|user| names.get(user)) else {
                continue;
            };
            let Some(password) = fields.next() else {
                continue;
            };
            let row = &mut s.accounts[index];
            if fields
                .nth(5)
                .and_then(|d| d.parse::<i64>().ok())
                .is_some_and(|d| d > 0 && d <= s.collected_at_secs / 86400)
            {
                row.status = "expired".into();
            } else if row.status != "nologin" {
                row.status = if password.starts_with(['!', '*']) {
                    "locked"
                } else if password.is_empty() {
                    "empty"
                } else {
                    "set"
                }
                .into();
            }
        }
    } else {
        s.warnings.push("shadow_unavailable".into());
    }
    let db = root.join("var/lib/lastlog/lastlog2.db");
    let old = root.join("var/log/lastlog");
    let modern = lastlog2(&db, &mut s.accounts);
    let legacy = legacy_log(&old, &mut s.accounts);
    if modern.is_err() && legacy.is_err() {
        s.warnings.push("lastlog_unavailable".into());
    } else if (modern.is_err() && db.exists()) || (legacy.is_err() && old.exists()) {
        s.warnings.push("lastlog_partial".into());
    }
    Ok(())
}

fn lastlog2(path: &Path, rows: &mut [Account]) -> rusqlite::Result<()> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA cache_size=-256;")?;
    let mut stmt = db.prepare(
        "SELECT Time, substr(TTY,1,64), substr(RemoteHost,1,255) FROM Lastlog2 WHERE Name=?1",
    )?;
    for row in rows {
        let record = stmt
            .query_row([&row.user], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .optional()?;
        if let Some((time, tty, host)) = record {
            if (1..=pilotd_proto::dhcp_limits::MAX_DATE_SECS).contains(&time) {
                row.last_login = Some(time);
                row.last_tty = label(&tty.unwrap_or_default());
                row.last_host = label(&host.unwrap_or_default());
                row.last_source = "lastlog2".into();
            }
        }
    }
    Ok(())
}

fn legacy_log(path: &Path, rows: &mut [Account]) -> Result<()> {
    // glibc's x86 lastlog uses a 32-bit timestamp even on x86_64.
    let file = File::open(path).map_err(io_error)?;
    let len = file.metadata().map_err(io_error)?.len();
    if len == 0 {
        return Ok(());
    }
    if !cfg!(any(target_arch = "x86_64", target_arch = "x86")) || len % 292 != 0 {
        return Err("unsupported");
    }
    for row in rows {
        let offset = u64::from(row.uid) * 292;
        if offset >= len {
            continue;
        }
        let mut buf = [0u8; 292];
        file.read_exact_at(&mut buf, offset).map_err(io_error)?;
        let time = i64::from(i32::from_ne_bytes(buf[..4].try_into().unwrap()));
        if time > row.last_login.unwrap_or(0) {
            row.last_login = Some(time);
            row.last_tty = super::records::field(&buf[4..36]);
            row.last_host = super::records::field(&buf[36..]);
            row.last_source = "lastlog".into();
        }
    }
    Ok(())
}
