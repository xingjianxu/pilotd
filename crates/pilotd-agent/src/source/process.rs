//! Opt-in, bounded process snapshots from Linux procfs.
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::procfs::parse_proc_meminfo;
use crate::config::{ProcessConfig, SystemdConfig};

const MAX_SCAN_PIDS: usize = 8_192;
const MAX_SCAN_TIME: Duration = Duration::from_millis(200);
const MAX_BASELINE_AGE: Duration = Duration::from_secs(30);
const MAX_ROWS: usize = 2_000;
const MAX_SNAPSHOT_BYTES: usize = 512 * 1024 - 1024;
const MAX_STAT_BYTES: usize = 4096;
const MAX_STATUS_BYTES: usize = 32 * 1024;
const MAX_CGROUP_BYTES: usize = 16 * 1024;
const MAX_PASSWD_BYTES: usize = 256 * 1024;
const MAX_MOUNTINFO_BYTES: usize = 256 * 1024;
const PF_KTHREAD: u64 = 0x0020_0000;

#[derive(Debug)]
pub(crate) struct ProcessDir {
    pid: u32,
    dir: File,
}

impl AsFd for ProcessDir {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.dir.as_fd()
    }
}

impl ProcessDir {
    pub(crate) fn open(pid: u32) -> io::Result<Self> {
        Self::open_under(Path::new("/proc"), pid)
    }

    fn open_under(root: &Path, pid: u32) -> io::Result<Self> {
        if pid == 0 || i32::try_from(pid).is_err() {
            return Err(invalid_data());
        }
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root.join(pid.to_string()))?;
        Ok(Self { pid, dir })
    }

    pub(crate) fn read(&self, file: &CStr, max_bytes: usize) -> io::Result<Vec<u8>> {
        let file = open_at(self.dir.as_fd(), file, libc::O_NONBLOCK)?;
        read_bounded(file, max_bytes)
    }

    #[allow(dead_code, reason = "used by detailed process inspection")]
    pub(crate) fn open_child_dir(&self, name: &CStr) -> io::Result<File> {
        open_at(self.dir.as_fd(), name, libc::O_DIRECTORY)
    }

    #[allow(dead_code, reason = "used by per-thread inspection")]
    pub(crate) fn open_thread(&self, tid: u32) -> io::Result<Self> {
        if tid == 0 || i32::try_from(tid).is_err() {
            return Err(invalid_data());
        }
        let name = CString::new(tid.to_string()).map_err(|_| invalid_data())?;
        let task = self.open_child_dir(c"task")?;
        let dir = open_at(task.as_fd(), &name, libc::O_DIRECTORY)?;
        Ok(Self { pid: tid, dir })
    }

    pub(crate) fn stat(&self) -> io::Result<ProcessStat> {
        let stat = parse_stat(&self.read(c"stat", MAX_STAT_BYTES)?).ok_or_else(invalid_data)?;
        if stat.pid != self.pid {
            return Err(invalid_data());
        }
        Ok(stat)
    }

    pub(crate) fn ids(&self) -> io::Result<ProcessIds> {
        let raw = self.read(c"status", MAX_STATUS_BYTES)?;
        parse_ids(&raw).ok_or_else(invalid_data)
    }

    pub(crate) fn placement(&self, cfg: &SystemdConfig) -> io::Result<Placement> {
        let raw = self.read(c"cgroup", MAX_CGROUP_BYTES)?;
        parse_placement(&raw, cfg).ok_or_else(invalid_data)
    }
}

fn open_at(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    let bytes = name.to_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || matches!(bytes, b"." | b"..") {
        return Err(invalid_data());
    }
    // The parent fd stays open through openat, and the child name is one component.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | flags,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // On success openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn invalid_data() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn read_bounded(file: File, cap: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(invalid_data());
    }
    Ok(bytes)
}

#[derive(Debug)]
#[allow(dead_code, reason = "extended counters are used by process inspection")]
pub(crate) struct ProcessStat {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) name: String,
    pub(crate) state: String,
    pub(crate) kernel_thread: bool,
    pub(crate) start_ticks: u64,
    pub(crate) user_ticks: u64,
    pub(crate) system_ticks: u64,
    pub(crate) minflt: u64,
    pub(crate) majflt: u64,
    pub(crate) rss_pages: Option<u64>,
    pub(crate) virt_bytes: u64,
    pub(crate) threads: u32,
    pub(crate) nice: i64,
    pub(crate) priority: i64,
    pub(crate) last_cpu: Option<u32>,
}

pub(crate) fn parse_stat(bytes: &[u8]) -> Option<ProcessStat> {
    // comm is bounded by the first '(' and last ')'. It can contain whitespace,
    // non-UTF-8 bytes and any number of parentheses.
    let first = bytes.iter().position(|&byte| byte == b'(')?;
    let last = bytes.iter().rposition(|&byte| byte == b')')?;
    let pid = std::str::from_utf8(bytes.get(..first)?)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let name = clean_label(bytes.get(first + 1..last)?, 64).unwrap_or_else(|| "—".into());
    let tail = std::str::from_utf8(bytes.get(last + 1..)?).ok()?;
    let mut fields = [""; 37];
    for (slot, value) in fields.iter_mut().zip(tail.split_ascii_whitespace()) {
        *slot = value;
    }
    if fields[0].len() != 1 || !fields[0].as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let counters = |index: usize| fields[index].parse::<u64>().ok();
    let flags = counters(6)?;
    Some(ProcessStat {
        pid,
        ppid: fields[1].parse().ok()?,
        name,
        state: fields[0].into(),
        kernel_thread: flags & PF_KTHREAD != 0,
        minflt: counters(7)?,
        majflt: counters(9)?,
        user_ticks: counters(11)?,
        system_ticks: counters(12)?,
        priority: fields[15].parse().ok()?,
        nice: fields[16].parse().ok()?,
        threads: fields[17].parse().ok()?,
        start_ticks: counters(19)?,
        virt_bytes: counters(20)?,
        rss_pages: counters(21),
        last_cpu: fields[36].parse().ok(),
    })
}

fn clean_label(bytes: &[u8], limit: usize) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    for ch in text.chars() {
        let ch =
            if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                ch
            };
        if out.len() + ch.len_utf8() > limit {
            break;
        }
        out.push(ch);
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Debug)]
#[allow(
    dead_code,
    reason = "effective credentials are used by process operations"
)]
pub(crate) struct ProcessIds {
    pub(crate) uid: u32,
    pub(crate) euid: u32,
    pub(crate) suid: u32,
    pub(crate) fsuid: u32,
    pub(crate) gid: u32,
    pub(crate) egid: u32,
    pub(crate) sgid: u32,
    pub(crate) fsgid: u32,
    pub(crate) tgid: u32,
}

fn parse_ids(bytes: &[u8]) -> Option<ProcessIds> {
    let text = String::from_utf8_lossy(bytes);
    let mut uids = None;
    let mut gids = None;
    let mut tgid = None;
    fn parse_four(line: &str) -> Option<[u32; 4]> {
        let mut fields = line.split_ascii_whitespace();
        let mut ids = [0; 4];
        for id in &mut ids {
            *id = fields.next()?.parse().ok()?;
        }
        fields.next().is_none().then_some(ids)
    }
    for line in text.lines() {
        if let Some(line) = line.strip_prefix("Uid:") {
            if uids.replace(parse_four(line)?).is_some() {
                return None;
            }
        } else if let Some(line) = line.strip_prefix("Gid:") {
            if gids.replace(parse_four(line)?).is_some() {
                return None;
            }
        } else if let Some(line) = line.strip_prefix("Tgid:") {
            if tgid.replace(line.trim().parse().ok()?).is_some() {
                return None;
            }
        }
    }
    let [uid, euid, suid, fsuid] = uids?;
    let [gid, egid, sgid, fsgid] = gids?;
    Some(ProcessIds {
        uid,
        euid,
        suid,
        fsuid,
        gid,
        egid,
        sgid,
        fsgid,
        tgid: tgid?,
    })
}

#[derive(Debug)]
#[allow(dead_code, reason = "managed also guards process operations")]
pub(crate) struct Placement {
    pub(crate) unit: Option<String>,
    pub(crate) excluded: bool,
    pub(crate) managed: bool,
}

fn parse_placement(bytes: &[u8], cfg: &SystemdConfig) -> Option<Placement> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut cgroup_v2 = None;
    let mut systemd_v1 = None;
    for record in text.lines() {
        let mut fields = record.splitn(3, ':');
        let hierarchy = fields.next()?.parse::<u32>().ok()?;
        let controllers = fields.next()?;
        let path = fields.next()?;
        if hierarchy == 0 && controllers.is_empty() {
            if cgroup_v2.replace(path).is_some() {
                return None;
            }
        } else if controllers.split(',').any(|name| name == "name=systemd")
            && systemd_v1.replace(path).is_some()
        {
            return None;
        }
    }
    let primary = path_placement(systemd_v1.or(cgroup_v2)?, cfg)?;
    if let (Some(_), Some(unified)) = (systemd_v1, cgroup_v2) {
        // Hybrid systems can carry service names in either hierarchy.
        if unified != "/" {
            let secondary = path_placement(unified, cfg)?;
            return Some(Placement {
                unit: primary.unit.or(secondary.unit),
                excluded: primary.excluded || secondary.excluded,
                managed: primary.managed || secondary.managed,
            });
        }
    }
    Some(primary)
}

fn path_placement(path: &str, cfg: &SystemdConfig) -> Option<Placement> {
    if path == "/" && !cfg.exclude.is_empty() {
        // A cgroup namespace may present its root without a service component.
        return None;
    }
    let segments = path
        .strip_prefix('/')?
        .split('/')
        .filter(|part| !part.is_empty());
    let mut still_in_slices = true;
    let mut unit = None;
    let mut managed = false;
    let mut excluded = false;
    for part in segments {
        if matches!(part, "." | "..") || part.chars().any(char::is_control) {
            return None;
        }
        if part.ends_with(".service") {
            if !crate::systemd::service_name(part, false) {
                return None;
            }
            excluded |= cfg.excluded(part);
            managed = true;
            // Ignore delegated descendants when choosing the system manager's unit.
            if still_in_slices {
                unit = Some(part.to_owned());
            }
        }
        still_in_slices &= part.ends_with(".slice");
    }
    Some(Placement {
        unit,
        excluded,
        managed,
    })
}

#[derive(Clone, Copy)]
struct IoCounters {
    read: u64,
    write: u64,
}

fn parse_io(bytes: &[u8]) -> Option<IoCounters> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut read = None;
    let mut write = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("read_bytes:") {
            read = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("write_bytes:") {
            write = value.trim().parse().ok();
        }
    }
    Some(IoCounters {
        read: read?,
        write: write?,
    })
}

struct Baseline {
    interval_origin: Instant,
    start_ticks: u64,
    user_ticks: u64,
    system_ticks: u64,
    io: Option<IoCounters>,
}

#[derive(Default)]
pub(crate) struct Scanner {
    previous: HashMap<u32, Baseline>,
    interval_ms: u64,
}

#[derive(Serialize)]
struct ProcessRow {
    pid: u32,
    ppid: u32,
    name: String,
    user: String,
    uid: Option<u32>,
    state: String,
    start_ticks: String,
    cpu_pct: Option<f64>,
    rss_bytes: Option<u64>,
    virt_bytes: u64,
    threads: u32,
    nice: i64,
    priority: i64,
    last_cpu: Option<u32>,
    cpu_ms: u64,
    elapsed_ms: Option<u64>,
    unit: Option<String>,
    read_bps: Option<f64>,
    write_bps: Option<f64>,
    kernel_thread: bool,
    is_agent: bool,
}

#[derive(Serialize)]
struct Snapshot {
    rows: Vec<ProcessRow>,
    sampled_at_ms: u64,
    scan_ms: u64,
    scan_cpu_ms: Option<f64>,
    scanned: usize,
    truncated: bool,
    incomplete: bool,
    mem_total_bytes: Option<u64>,
    cpu_count: Option<u32>,
    min_interval_ms: u64,
    io_available: bool,
}

impl Scanner {
    pub(crate) fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    pub(crate) fn scan(
        &mut self,
        cfg: &ProcessConfig,
        systemd: &SystemdConfig,
        io: bool,
    ) -> Result<Vec<u8>, &'static str> {
        if !cfg.allow_list {
            self.previous.clear();
            self.interval_ms = 0;
            return Err("denied");
        }
        self.scan_under(Path::new("/proc"), cfg, systemd, io && cfg.allow_io_table)
            .map_err(|error| match error.kind() {
                io::ErrorKind::PermissionDenied => "permission_denied",
                _ => "failed",
            })
    }

    fn scan_under(
        &mut self,
        root: &Path,
        cfg: &ProcessConfig,
        systemd: &SystemdConfig,
        extra_io: bool,
    ) -> io::Result<Vec<u8>> {
        let started = Instant::now();
        let cpu_started = sample_clock(libc::CLOCK_THREAD_CPUTIME_ID);
        let sampled_at_ms = duration_ms(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let ticks = read_sysconf(libc::_SC_CLK_TCK).ok_or_else(invalid_data)?;
        let page_size = read_sysconf(libc::_SC_PAGESIZE);
        let cpu_count =
            read_sysconf(libc::_SC_NPROCESSORS_ONLN).and_then(|n| u32::try_from(n).ok());
        let uptime = sample_clock(libc::CLOCK_BOOTTIME).map(duration_ms);
        let uid_names = load_user_names();
        let agent_pid = fs::read_link(root.join("self"))
            .ok()
            .and_then(|link| link.to_str()?.parse::<u32>().ok());
        let mut incomplete = !proc_visibility_complete(root);
        let mut rows = Vec::new();
        let mut current = HashMap::new();
        for (index, entry) in fs::read_dir(root)?.enumerate() {
            if index >= MAX_SCAN_PIDS || started.elapsed() >= MAX_SCAN_TIME {
                incomplete = true;
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    incomplete = true;
                    continue;
                }
            };
            let file_name = entry.file_name();
            let Some(pid) = file_name
                .to_str()
                .and_then(|value| value.parse::<u32>().ok())
            else {
                continue;
            };
            let observation = match read_process(root, pid, systemd, extra_io) {
                Ok(None) => continue,
                Ok(Some(observation)) => observation,
                Err(error) if is_gone(&error) => continue,
                Err(_) => {
                    incomplete = true;
                    continue;
                }
            };
            let (stat, ids, unit, io) = observation;
            let baseline = Baseline {
                interval_origin: Instant::now(),
                start_ticks: stat.start_ticks,
                user_ticks: stat.user_ticks,
                system_ticks: stat.system_ticks,
                io,
            };
            let (cpu_pct, read_bps, write_bps) = self
                .previous
                .get(&pid)
                .map(|prev| rates(prev, &baseline, ticks))
                .unwrap_or_default();
            current.insert(pid, baseline);
            let uid = ids.map(|identity| identity.uid);
            rows.push(ProcessRow {
                pid,
                ppid: stat.ppid,
                name: stat.name,
                user: uid.map_or_else(
                    || "—".into(),
                    |uid| {
                        uid_names
                            .get(&uid)
                            .cloned()
                            .unwrap_or_else(|| uid.to_string())
                    },
                ),
                uid,
                state: stat.state,
                start_ticks: stat.start_ticks.to_string(),
                cpu_pct,
                rss_bytes: stat
                    .rss_pages
                    .zip(page_size)
                    .and_then(|(pages, size)| pages.checked_mul(size)),
                virt_bytes: stat.virt_bytes,
                threads: stat.threads,
                nice: stat.nice,
                priority: stat.priority,
                last_cpu: stat.last_cpu,
                cpu_ms: ticks_ms(stat.user_ticks.saturating_add(stat.system_ticks), ticks),
                elapsed_ms: uptime.and_then(|up| up.checked_sub(ticks_ms(stat.start_ticks, ticks))),
                unit,
                read_bps,
                write_bps,
                kernel_thread: stat.kernel_thread,
                is_agent: agent_pid == Some(pid),
            });
        }
        if !systemd.exclude.is_empty() {
            for row in &mut rows {
                if !current.contains_key(&row.ppid) {
                    row.ppid = 0;
                }
            }
        }
        self.previous = current;
        let scanned = rows.len();
        rows.sort_unstable_by(|a, b| {
            // NaN cannot be generated by rates. Missing values sort after real zero.
            b.cpu_pct
                .unwrap_or(-1.0)
                .total_cmp(&a.cpu_pct.unwrap_or(-1.0))
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
                .then_with(|| a.pid.cmp(&b.pid))
        });
        rows.truncate(cfg.max_rows.clamp(1, MAX_ROWS));
        let mem_total_bytes = File::open(root.join("meminfo"))
            .and_then(|file| read_bounded(file, 16 * 1024))
            .ok()
            .and_then(|raw| parse_proc_meminfo(std::str::from_utf8(&raw).ok()?).ok())
            .map(|mem| mem.total_bytes);
        let scan_cpu_ms = cpu_started
            .zip(sample_clock(libc::CLOCK_THREAD_CPUTIME_ID))
            .and_then(|(first, last)| last.checked_sub(first))
            .map(|elapsed| elapsed.as_secs_f64() * 1000.0);
        let cpu_interval_ms = scan_cpu_ms.map_or(0, |ms| (ms * 50.0).ceil() as u64);
        self.interval_ms = cfg.min_interval_ms.max(cpu_interval_ms.min(10_000));
        encode_snapshot(Snapshot {
            truncated: rows.len() < scanned,
            rows,
            sampled_at_ms,
            scan_ms: duration_ms(started.elapsed()),
            scan_cpu_ms,
            scanned,
            incomplete,
            mem_total_bytes,
            cpu_count,
            min_interval_ms: self.interval_ms,
            io_available: cfg.allow_io_table,
        })
    }
}

type Observation = (
    ProcessStat,
    Option<ProcessIds>,
    Option<String>,
    Option<IoCounters>,
);

fn read_process(
    root: &Path,
    pid: u32,
    cfg: &SystemdConfig,
    extra_io: bool,
) -> io::Result<Option<Observation>> {
    let dir = if root == Path::new("/proc") {
        ProcessDir::open(pid)?
    } else {
        ProcessDir::open_under(root, pid)?
    };
    let stat = dir.stat()?;
    let unit = match dir.placement(cfg) {
        Ok(placement) if placement.excluded => return Ok(None),
        Ok(placement) => placement.unit,
        Err(_) if cfg.exclude.is_empty() => None,
        Err(error) => return Err(error),
    };
    let ids = dir.ids().ok().filter(|identity| identity.tgid == pid);
    let io = if extra_io {
        dir.read(c"io", 4096)
            .ok()
            .and_then(|bytes| parse_io(&bytes))
    } else {
        None
    };
    if !cfg.exclude.is_empty() && dir.placement(cfg)?.excluded {
        return Ok(None);
    }
    Ok(Some((stat, ids, unit, io)))
}

fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

fn rates(
    previous: &Baseline,
    current: &Baseline,
    ticks: u64,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    let elapsed = current
        .interval_origin
        .saturating_duration_since(previous.interval_origin);
    if current.start_ticks != previous.start_ticks
        || elapsed < Duration::from_millis(1)
        || elapsed > MAX_BASELINE_AGE
    {
        return (None, None, None);
    }
    let seconds = elapsed.as_secs_f64();
    let cpu = current
        .user_ticks
        .checked_sub(previous.user_ticks)
        .zip(current.system_ticks.checked_sub(previous.system_ticks))
        .map(|(user, system)| ((user as f64 + system as f64) / ticks as f64) / seconds * 100.0);
    let (read, write) = current
        .io
        .zip(previous.io)
        .map(|(last, first)| {
            (
                last.read
                    .checked_sub(first.read)
                    .map(|bytes| bytes as f64 / seconds),
                last.write
                    .checked_sub(first.write)
                    .map(|bytes| bytes as f64 / seconds),
            )
        })
        .unwrap_or_default();
    (cpu, read, write)
}

fn encode_snapshot(mut snapshot: Snapshot) -> io::Result<Vec<u8>> {
    loop {
        let bytes = serde_json::to_vec(&snapshot)?;
        if bytes.len() <= MAX_SNAPSHOT_BYTES {
            return Ok(bytes);
        }
        if snapshot.rows.is_empty() {
            return Err(invalid_data());
        }
        let new_len =
            (snapshot.rows.len() * MAX_SNAPSHOT_BYTES / bytes.len()).min(snapshot.rows.len() - 1);
        snapshot.rows.truncate(new_len);
        snapshot.truncated = true;
    }
}

fn load_user_names() -> HashMap<u32, String> {
    File::open("/etc/passwd")
        .and_then(|file| read_bounded(file, MAX_PASSWD_BYTES))
        .map(|raw| {
            raw.split(|&byte| byte == b'\n')
                .filter_map(|line| {
                    let mut parts = line.split(|&byte| byte == b':');
                    let user = clean_label(parts.next()?, 64)?;
                    let uid = std::str::from_utf8(parts.nth(1)?).ok()?.parse().ok()?;
                    Some((uid, user))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn proc_visibility_complete(root: &Path) -> bool {
    File::open(root.join("self/mountinfo"))
        .and_then(|file| read_bounded(file, MAX_MOUNTINFO_BYTES))
        .ok()
        .and_then(|raw| {
            let data = std::str::from_utf8(&raw).ok()?;
            let mut options = data.lines().filter_map(|line| {
                let (mount, fs) = line.split_once(" - ")?;
                if mount.split_ascii_whitespace().nth(4)? != root.to_str()? {
                    return None;
                }
                let mut fs = fs.split_ascii_whitespace();
                if fs.next()? != "proc" {
                    return Some(false);
                }
                Some(!fs.nth(1)?.split(',').any(|opt| {
                    opt.strip_prefix("hidepid=")
                        .is_some_and(|value| !matches!(value, "0" | "off"))
                }))
            });
            let first = options.next()?;
            Some(first && options.all(|visible| visible))
        })
        .unwrap_or(false)
}

fn read_sysconf(key: libc::c_int) -> Option<u64> {
    // sysconf accepts these static selectors and writes no user memory.
    let value = unsafe { libc::sysconf(key) };
    u64::try_from(value).ok().filter(|&number| number != 0)
}

fn sample_clock(clock_id: libc::clockid_t) -> Option<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // time is writable and lives until clock_gettime returns.
    let rc = unsafe { libc::clock_gettime(clock_id, &mut time) };
    if rc != 0 {
        return None;
    }
    Some(Duration::new(
        u64::try_from(time.tv_sec).ok()?,
        u32::try_from(time.tv_nsec).ok()?,
    ))
}

fn ticks_ms(ticks: u64, ticks_per_second: u64) -> u64 {
    ((u128::from(ticks) * 1_000) / u128::from(ticks_per_second)).min(u128::from(u64::MAX)) as u64
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
