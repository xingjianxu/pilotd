use std::ffi::{c_char, c_void, CStr};
use std::fs::{self, File};
use std::io;
use std::ptr::{null, null_mut};
use std::time::Instant;

use super::events::{self, Origin};
use crate::config::SystemdConfig;
use pilotd_proto::v1::{JournalEntry, SystemLogFilter, SystemdResponse};
use prost::Message as _;

use super::native::{self, Api, SdJournal};
use super::{check_errno, Result, JOURNAL_BUDGET, MAX_CURSOR};

const PAGE_ENTRIES: usize = 200;
const MESSAGE_LIMIT: usize = 4096;
const SD_JOURNAL_LOCAL_ONLY: libc::c_int = 1 << 0;
const SD_JOURNAL_SYSTEM: libc::c_int = 1 << 2;

struct Journal {
    api: &'static Api,
    raw: *mut SdJournal,
}

impl Drop for Journal {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.api.sd_journal_close)(self.raw) };
        }
    }
}

impl Journal {
    fn open() -> Result<Self> {
        let api = native::api()?;
        let mut journal = Self {
            api,
            raw: null_mut(),
        };
        unsafe {
            check_errno((api.sd_journal_open)(
                &mut journal.raw,
                SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM,
            ))?;
            // sd_journal_open skips inaccessible files. Distinguish that case from an empty journal.
            if check_errno((api.sd_journal_has_runtime_files)(journal.raw))? == 0
                && check_errno((api.sd_journal_has_persistent_files)(journal.raw))? == 0
            {
                check_local_journal_permissions()?;
            }
            check_errno((api.sd_journal_set_data_threshold)(
                journal.raw,
                MESSAGE_LIMIT + b"MESSAGE=".len() + 1,
            ))?;
        }
        Ok(journal)
    }

    fn for_unit(unit: &str) -> Result<Self> {
        let mut journal = Self::open()?;
        let api = journal.api;
        journal.add_match(&format!("_SYSTEMD_UNIT={unit}"))?;
        unsafe { check_errno((api.sd_journal_add_disjunction)(journal.raw))? };
        // UNIT is user-controlled unless the entry came from the system manager.
        journal.add_match(&format!("UNIT={unit}"))?;
        journal.add_match("_PID=1")?;
        journal.add_match("_UID=0")?;
        Ok(journal)
    }

    fn add_match(&mut self, field: &str) -> Result<()> {
        let status = unsafe {
            (self.api.sd_journal_add_match)(self.raw, field.as_ptr().cast(), field.len())
        };
        check_errno(status)?;
        Ok(())
    }

    fn seek(&mut self, cursor: &CStr) -> Result<()> {
        if cursor.is_empty() {
            unsafe { check_errno((self.api.sd_journal_seek_tail)(self.raw))? };
            return Ok(());
        }
        let status = unsafe { (self.api.sd_journal_seek_cursor)(self.raw, cursor.as_ptr()) };
        if status == -libc::EINVAL {
            return Err("invalid");
        }
        check_errno(status)?;
        // Lookup the exact cursor, since libsystemd can otherwise seek to a neighboring entry
        // after rotation or when passed a cursor from a different unit.
        if !self.step(true)? {
            return Err("cursor_expired");
        }
        if check_errno(unsafe { (self.api.sd_journal_test_cursor)(self.raw, cursor.as_ptr()) })?
            == 0
        {
            return Err("cursor_expired");
        }
        Ok(())
    }

    fn step(&mut self, forward: bool) -> Result<bool> {
        let step = if forward {
            self.api.sd_journal_next
        } else {
            self.api.sd_journal_previous
        };
        Ok(check_errno(unsafe { step(self.raw) })? > 0)
    }

    fn data(&mut self, field: &CStr) -> Result<&[u8]> {
        let mut data: *const c_void = null();
        let mut size = 0usize;
        let status = unsafe {
            (self.api.sd_journal_get_data)(self.raw, field.as_ptr(), &mut data, &mut size)
        };
        match -status {
            libc::ENOENT => return Ok(&[]),
            libc::E2BIG | libc::ENOBUFS => return Ok(b"[truncated]"),
            _ => check_errno(status)?,
        };
        if data.is_null() {
            return Err("failed");
        }
        // The payload borrowed from the journal includes the field name and '='.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
        bytes.get(field.to_bytes().len() + 1..).ok_or("failed")
    }

    fn field(&mut self, name: &CStr) -> Result<String> {
        let data = self.data(name)?;
        if data.len() > 255 || data == b"[truncated]" {
            return Err("failed");
        }
        Ok(std::str::from_utf8(data).map_err(|_| "failed")?.to_owned())
    }

    fn origin(&mut self) -> Result<Origin> {
        let manager = self.data(c"_PID")? == b"1" && self.data(c"_UID")? == b"0";
        let unit = self.field(c"_SYSTEMD_UNIT")?;
        let target = if manager || unit == "systemd-oomd.service" {
            self.field(c"UNIT")?
        } else {
            String::new()
        };
        Ok(Origin {
            manager,
            unit,
            target,
            kernel: self.data(c"_TRANSPORT")? == b"kernel",
            comm: String::from_utf8_lossy(self.data(c"_COMM")?)
                .chars()
                .take(63)
                .collect(),
            id: String::from_utf8_lossy(self.data(c"MESSAGE_ID")?)
                .chars()
                .take(33)
                .collect(),
        })
    }

    fn entry(&mut self) -> Result<JournalEntry> {
        let mut micros: u64 = 0;
        let mut cursor: *mut c_char = null_mut();
        unsafe {
            check_errno((self.api.sd_journal_get_realtime_usec)(
                self.raw,
                &mut micros,
            ))?;
            check_errno((self.api.sd_journal_get_cursor)(self.raw, &mut cursor))?;
        }
        if cursor.is_null() {
            return Err("failed");
        }
        let owned_cursor = unsafe {
            let text = CStr::from_ptr(cursor);
            let parsed = text
                .to_str()
                .ok()
                .filter(|s| s.len() <= MAX_CURSOR && !s.is_empty())
                .map(str::to_owned);
            libc::free(cursor.cast());
            parsed
        }
        .ok_or("failed")?;
        let priority = self
            .data(c"PRIORITY")?
            .first()
            .filter(|byte| matches!(byte, b'0'..=b'7'))
            .map(|byte| u32::from(byte - b'0'))
            .unwrap_or(6);
        let bytes = self.data(c"MESSAGE")?;
        let message = String::from_utf8_lossy(&bytes[..bytes.len().min(MESSAGE_LIMIT)]);
        let cut = bytes.len() > MESSAGE_LIMIT || message.len() > MESSAGE_LIMIT;
        let message = if cut {
            let end = message.floor_char_boundary(MESSAGE_LIMIT - '…'.len_utf8());
            format!("{}…", &message[..end])
        } else {
            message.into_owned()
        };
        Ok(JournalEntry {
            cursor: owned_cursor,
            timestamp_ms: (micros / 1_000) as i64,
            priority,
            message,
            ..Default::default()
        })
    }
}

pub(super) fn read(
    unit: &str,
    cursor: &CStr,
    forward: bool,
    deadline: Instant,
) -> Result<(Vec<JournalEntry>, bool)> {
    let mut journal = Journal::for_unit(unit)?;
    journal.seek(cursor)?;
    let mut entries = Vec::new();
    let mut remaining = JOURNAL_BUDGET - 64;
    let mut has_more = false;
    while journal.step(forward)? {
        if Instant::now() >= deadline {
            return Err("timeout");
        }
        if entries.len() == PAGE_ENTRIES {
            has_more = true;
            break;
        }
        let entry = journal.entry()?;
        // Include room for the outer protobuf tag and length prefix.
        let Some(bytes) = remaining.checked_sub(entry.encoded_len() + 8) else {
            has_more = true;
            break;
        };
        remaining = bytes;
        entries.push(entry);
    }
    if !forward {
        entries.reverse();
    }
    Ok((entries, has_more))
}

// Scan cursors include rejected candidates. A selective filter must not cause
// repeated scans of the same range, even if a whole page has no visible rows.
pub(super) fn read_system(
    policy: &SystemdConfig,
    filter: &SystemLogFilter,
    cursor: &CStr,
    follow: bool,
    deadline: Instant,
    response: &mut SystemdResponse,
) -> Result<()> {
    const MAX_SCANNED: usize = 4096;
    let mut journal = Journal::open()?;
    for (index, field) in events::candidates().enumerate() {
        if index != 0 {
            unsafe { check_errno((journal.api.sd_journal_add_disjunction)(journal.raw))? };
        }
        journal.add_match(&field)?;
    }
    journal.seek(cursor)?;
    let forward = follow && !cursor.is_empty();
    let mut remaining = JOURNAL_BUDGET - 2 * MAX_CURSOR - 64;
    let mut scanned = 0;
    while journal.step(forward)? {
        if scanned == MAX_SCANNED
            || response.entries.len() == PAGE_ENTRIES
            || Instant::now() >= deadline
        {
            if scanned == 0 {
                return Err("timeout");
            }
            response.has_more = true;
            break;
        }
        let mut entry = journal.entry()?;
        let origin = journal.origin()?;
        if scanned == 0 && !forward {
            response.newest_cursor.clone_from(&entry.cursor);
        }
        scanned += 1;
        let classification = origin
            .classify(policy, entry.priority, &entry.message)
            .filter(|(kind, _)| filter.accepts(kind, entry.priority));
        if let Some((category, source)) = classification {
            entry.category = category.into();
            entry.source = source.into();
            let Some(bytes) = remaining.checked_sub(entry.encoded_len() + 8) else {
                response.has_more = true;
                break;
            };
            remaining = bytes;
            response.scan_cursor.clone_from(&entry.cursor);
            response.entries.push(entry);
        } else {
            response.scan_cursor = entry.cursor;
        }
    }
    if !forward {
        response.entries.reverse();
    }
    Ok(())
}

fn check_local_journal_permissions() -> Result<()> {
    let Ok(machine) = fs::read_to_string("/etc/machine-id") else {
        return Ok(());
    };
    let machine = machine.trim();
    if machine.len() != 32 || !machine.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(());
    }
    for base in ["/run/log/journal", "/var/log/journal"] {
        let files = match fs::read_dir(format!("{base}/{machine}")) {
            Ok(files) => files,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                return Err("permission_denied");
            }
            Err(_) => continue,
        };
        for entry in files.take(256).flatten() {
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            if (name == b"system.journal" || name.starts_with(b"system@"))
                && File::open(entry.path())
                    .is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied)
            {
                return Err("permission_denied");
            }
        }
    }
    Ok(())
}

/// Restrict the index scan to local login processes. Only parsed fields leave the callback.
pub(crate) fn login_events(
    policy: &SystemdConfig,
    deadline: Instant,
    mut visit: impl FnMut(i64, String, &str) -> bool,
) -> Result<bool> {
    if !policy.system_logs_enabled || policy.log_allowlist.is_empty() {
        return Err("denied");
    }
    let mut journal = Journal::open()?;
    journal.add_match("_UID=0")?;
    for name in events::LOGIN_PROCESSES {
        journal.add_match(&format!("_COMM={name}"))?;
    }
    journal.seek(c"")?;
    for _ in 0..4096 {
        if Instant::now() >= deadline {
            return Ok(true);
        }
        if !journal.step(false)? {
            return Ok(false);
        }
        let origin = journal.origin()?;
        let entry = journal.entry()?;
        if !origin
            .classify(policy, entry.priority, &entry.message)
            .is_some_and(|(kind, _)| kind == "login")
        {
            continue;
        }
        let key = format!(
            "{}:{}",
            journal.field(c"_BOOT_ID")?,
            journal.field(c"_PID")?
        );
        if !visit(entry.timestamp_ms / 1000, key, &entry.message) {
            return Ok(true);
        }
    }
    Ok(true)
}

/// Feed only local kernel messages to the on-demand firewall aggregator.
/// No cursor, raw message or other field is retained after the callback.
pub(crate) fn firewall_events(
    since_secs: u64,
    until_secs: u64,
    mut visit: impl FnMut(&str),
) -> Result<bool> {
    let deadline = Instant::now() + std::time::Duration::from_millis(350);
    let mut journal = Journal::open()?;
    let api = journal.api;
    unsafe {
        if check_errno((api.sd_journal_has_runtime_files)(journal.raw))? == 0
            && check_errno((api.sd_journal_has_persistent_files)(journal.raw))? == 0
        {
            return Err("unavailable");
        }
    }
    journal.add_match("_TRANSPORT=kernel")?;
    journal.seek(c"")?;
    let mut partial = false;
    for _ in 0..4096 {
        if Instant::now() >= deadline {
            return Ok(true);
        }
        if !journal.step(false)? {
            return Ok(partial);
        }
        let mut micros = 0;
        check_errno(unsafe { (api.sd_journal_get_realtime_usec)(journal.raw, &mut micros) })?;
        let secs = micros / 1_000_000;
        if secs < since_secs {
            return Ok(partial);
        }
        let data = journal.data(c"MESSAGE")?;
        if secs > until_secs || data.len() > MESSAGE_LIMIT || data == b"[truncated]" {
            partial = true;
            continue;
        }
        if let Ok(msg) = std::str::from_utf8(data) {
            visit(msg);
        }
    }
    Ok(true)
}
