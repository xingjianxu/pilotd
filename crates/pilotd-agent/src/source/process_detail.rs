//! Bounded, connection-local inspection of a known process instance.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::AgentConfig;
use crate::source::process::{ProcessDir, ProcessStat};

const MAX_TARGETS: usize = 8;
const MAX_THREADS: usize = 128;
const MAX_FDS: usize = 256;
const DETAIL_READ_LIMIT: usize = 64 * 1024;
const BASELINE_TTL: Duration = Duration::from_secs(15);
const ENTRY_SCAN_LIMIT: Duration = Duration::from_millis(100);
const INSPECTION_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
struct Instance {
    id: u32,
    start_ticks: u64,
}

impl From<&ProcessStat> for Instance {
    fn from(stat: &ProcessStat) -> Self {
        Self {
            id: stat.pid,
            start_ticks: stat.start_ticks,
        }
    }
}

#[derive(Default)]
pub(crate) struct Details {
    targets: HashMap<Instance, TargetBaseline>,
    limits: Arc<InspectionLimits>,
}

#[derive(Default)]
pub(crate) struct InspectionLimits {
    slots: Mutex<[Option<Instant>; 2]>,
}

#[derive(Default)]
struct TargetBaseline {
    resources: Option<CounterSample>,
    threads: Option<ThreadSample>,
    resource_frame: Option<RecentFrame>,
    thread_frame: Option<RecentFrame>,
}

struct RecentFrame {
    sampled: Instant,
    unit: Option<String>,
    bytes: Vec<u8>,
}

impl TargetBaseline {
    fn frame(&mut self, kind: &str) -> &mut Option<RecentFrame> {
        if kind == "detail" {
            &mut self.resource_frame
        } else {
            &mut self.thread_frame
        }
    }
}

struct CounterSample {
    sampled: Instant,
    user_ticks: u64,
    system_ticks: u64,
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
}

struct ThreadSample {
    sampled: Instant,
    ticks: HashMap<Instance, u64>,
}

impl Details {
    pub(crate) fn with_limits(limits: Arc<InspectionLimits>) -> Self {
        Self {
            targets: HashMap::new(),
            limits,
        }
    }

    pub(crate) fn next_expiry(&self) -> Option<Instant> {
        self.targets
            .values()
            .flat_map(|target| {
                [
                    target.resources.as_ref().map(|value| value.sampled),
                    target.threads.as_ref().map(|value| value.sampled),
                ]
                .into_iter()
                .flatten()
            })
            .min()
            .map(|sampled| sampled + BASELINE_TTL)
    }

    pub(crate) fn expire(&mut self) {
        self.expire_at(Instant::now());
    }

    fn expire_at(&mut self, now: Instant) {
        self.targets.retain(|_, baseline| {
            if baseline
                .resources
                .as_ref()
                .is_some_and(|value| now.duration_since(value.sampled) >= BASELINE_TTL)
            {
                baseline.resources = None;
                baseline.resource_frame = None;
            }
            if baseline
                .threads
                .as_ref()
                .is_some_and(|value| now.duration_since(value.sampled) >= BASELINE_TTL)
            {
                baseline.threads = None;
                baseline.thread_frame = None;
            }
            baseline.resources.is_some() || baseline.threads.is_some()
        });
    }

    pub(crate) fn sample(
        &mut self,
        cfg: &AgentConfig,
        pid: u32,
        start_ticks: u64,
        kind: &str,
    ) -> Result<Vec<u8>, &'static str> {
        if !cfg.process.allow_list {
            return Err("denied");
        }
        match kind {
            "detail" | "threads" => {}
            "memory" if cfg.process.allow_memory_inspect => {}
            "fds" if cfg.process.allow_fd_summary => {}
            "memory" | "fds" => return Err("denied"),
            _ => return Err("invalid_request"),
        }

        if pid == 0 || pid > i32::MAX as u32 {
            return Err("invalid_request");
        }
        let target = Instance {
            id: pid,
            start_ticks,
        };
        let now = Instant::now();
        let sampled_at_ms = wall_time_ms();
        self.expire_at(now);

        let dir = ProcessDir::open(pid).map_err(proc_error)?;
        let stat = verify_instance(&dir, target)?;
        if dir.ids().map_err(proc_error)?.tgid != pid {
            return Err("not_found");
        }
        let placement = dir.placement(&cfg.systemd);
        if !cfg.systemd.exclude.is_empty()
            && placement.as_ref().map_or(true, |value| value.excluded)
        {
            return Err("denied");
        }
        let unit = placement.ok().and_then(|value| value.unit);

        let payload = match kind {
            "detail" | "threads" => {
                if self.targets.len() >= MAX_TARGETS && !self.targets.contains_key(&target) {
                    return Err("busy");
                }
                let baseline = self.targets.entry(target).or_default();
                let minimum = Duration::from_millis(cfg.process.min_interval_ms);
                if let Some(last) = baseline.frame(kind) {
                    if last.unit == unit && now.duration_since(last.sampled) < minimum {
                        // Other viewers reuse this sample without repeating the I/O.
                        return Ok(last.bytes.clone());
                    }
                }
                if kind == "detail" {
                    resources(&dir, &stat, &mut baseline.resources, now)
                } else {
                    sample_threads(&dir, &mut baseline.threads, now)?
                }
            }
            "memory" => {
                self.limits.reserve(true, false, now)?;
                detailed_memory(&dir)?
            }
            "fds" => {
                self.limits.reserve(false, true, now)?;
                fd_summary(&dir, pid == std::process::id())?
            }
            _ => unreachable!("inspection kind previously validated"),
        };

        verify_instance(&dir, target)?;
        let confirmed = dir.placement(&cfg.systemd);
        if !cfg.systemd.exclude.is_empty()
            && confirmed.as_ref().map_or(true, |value| value.excluded)
        {
            return Err("denied");
        }
        // Avoid reporting an outdated service name when a process moved during a read.
        let confirmed_unit = confirmed.ok().and_then(|value| value.unit);
        let unit = unit.filter(|name| Some(name) == confirmed_unit.as_ref());
        let can_view_logs = unit
            .as_deref()
            .is_some_and(|name| cfg.systemd.can_log(name));

        let bytes = serde_json::to_vec(&json!({
            "pid": pid,
            "start_ticks": start_ticks.to_string(),
            "sampled_at_ms": sampled_at_ms,
            "min_interval_ms": cfg.process.min_interval_ms.max(1000),
            "unit": unit,
            "can_view_logs": can_view_logs,
            "data": payload,
        }))
        .map_err(|_| "failed")?;
        if let Some(baseline) = self.targets.get_mut(&target) {
            if matches!(kind, "detail" | "threads") {
                *baseline.frame(kind) = Some(RecentFrame {
                    sampled: now,
                    unit,
                    bytes: bytes.clone(),
                });
            }
        }
        Ok(bytes)
    }
}

fn verify_instance(dir: &ProcessDir, target: Instance) -> Result<ProcessStat, &'static str> {
    let stat = dir.stat().map_err(proc_error)?;
    if Instance::from(&stat) != target {
        return Err("stale_target");
    }
    Ok(stat)
}

impl InspectionLimits {
    // Self-diagnostics and single-PID reads share per-kind slots. A combined
    // inspection must reserve both or neither, even across reconnects.
    pub(crate) fn reserve(
        &self,
        memory: bool,
        fds: bool,
        now: Instant,
    ) -> Result<(), &'static str> {
        let mut slots = self.slots.lock().map_err(|_| "failed")?;
        let requested = [memory, fds];
        if slots.iter().zip(requested).any(|(last, want)| {
            want && last.is_some_and(|at| now.saturating_duration_since(at) < INSPECTION_COOLDOWN)
        }) {
            return Err("cooldown");
        }
        for (last, want) in slots.iter_mut().zip(requested) {
            if want {
                *last = Some(now);
            }
        }
        Ok(())
    }
}

fn proc_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::NotFound => "not_found",
        _ if error.raw_os_error() == Some(libc::ESRCH) => "not_found",
        _ => "failed",
    }
}

fn wall_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn clock_ticks_per_second() -> Option<f64> {
    // SAFETY: sysconf with _SC_CLK_TCK takes no pointer arguments.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (ticks > 0).then_some(ticks as f64)
}

fn units_per_second(current: u64, previous: u64, elapsed: Duration) -> Option<f64> {
    if elapsed.is_zero() || elapsed > BASELINE_TTL {
        return None;
    }
    Some(current.checked_sub(previous)? as f64 / elapsed.as_secs_f64())
}

fn count(lines: &str, name: &str) -> Option<u64> {
    lines.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        if field != name {
            return None;
        }
        value.split_ascii_whitespace().next()?.parse().ok()
    })
}

fn kib_as_bytes(lines: &str, name: &str) -> Option<u64> {
    lines.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        if field != name {
            return None;
        }
        let mut columns = value.split_ascii_whitespace();
        let size = columns.next()?.parse::<u64>().ok()?;
        (columns.next()? == "kB").then_some(())?;
        size.checked_mul(1024)
    })
}

fn read_text(dir: &ProcessDir, name: &std::ffi::CStr) -> Result<String, &'static str> {
    let data = dir.read(name, DETAIL_READ_LIMIT).map_err(proc_error)?;
    // Parse ASCII metric names from otherwise arbitrary process text.
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn resources(
    dir: &ProcessDir,
    stat: &ProcessStat,
    previous: &mut Option<CounterSample>,
    now: Instant,
) -> Value {
    let status = read_text(dir, c"status");
    let status_text = status.as_deref().unwrap_or_default();
    let proc_io = read_text(dir, c"io");
    let io_text = proc_io.as_deref().unwrap_or_default();
    let sample = CounterSample {
        sampled: now,
        user_ticks: stat.user_ticks,
        system_ticks: stat.system_ticks,
        read_bytes: count(io_text, "read_bytes"),
        write_bytes: count(io_text, "write_bytes"),
    };
    let ticks_per_second = clock_ticks_per_second();
    let cpu_ms = |ticks: u64| Some(ticks as f64 * 1000.0 / ticks_per_second?);
    let cpu_rate = |current: u64, earlier: u64, elapsed| {
        Some(units_per_second(current, earlier, elapsed)? * 100.0 / ticks_per_second?)
    };
    let cpu_user_pct = previous.as_ref().and_then(|last| {
        cpu_rate(
            sample.user_ticks,
            last.user_ticks,
            now.duration_since(last.sampled),
        )
    });
    let cpu_system_pct = previous.as_ref().and_then(|last| {
        cpu_rate(
            sample.system_ticks,
            last.system_ticks,
            now.duration_since(last.sampled),
        )
    });
    let read_bps = previous.as_ref().and_then(|last| {
        units_per_second(
            sample.read_bytes?,
            last.read_bytes?,
            now.duration_since(last.sampled),
        )
    });
    let write_bps = previous.as_ref().and_then(|last| {
        units_per_second(
            sample.write_bytes?,
            last.write_bytes?,
            now.duration_since(last.sampled),
        )
    });
    let payload = json!({
        "cpu_user_pct": cpu_user_pct,
        "cpu_system_pct": cpu_system_pct,
        "cpu_pct": cpu_user_pct.zip(cpu_system_pct).map(|(user,system)| user + system),
        "cpu_user_ms": cpu_ms(stat.user_ticks),
        "cpu_system_ms": cpu_ms(stat.system_ticks),
        "rss_bytes": kib_as_bytes(status_text, "VmRSS"),
        "peak_rss_bytes": kib_as_bytes(status_text, "VmHWM"),
        "anonymous_bytes": kib_as_bytes(status_text, "RssAnon"),
        "file_bytes": kib_as_bytes(status_text, "RssFile"),
        "shared_memory_bytes": kib_as_bytes(status_text, "RssShmem"),
        "swap_bytes": kib_as_bytes(status_text, "VmSwap"),
        "minor_faults": stat.minflt.to_string(),
        "major_faults": stat.majflt.to_string(),
        "voluntary_context_switches": count(status_text, "voluntary_ctxt_switches").map(|value| value.to_string()),
        "involuntary_context_switches": count(status_text, "nonvoluntary_ctxt_switches").map(|value| value.to_string()),
        "read_bytes": sample.read_bytes.map(|value| value.to_string()),
        "write_bytes": sample.write_bytes.map(|value| value.to_string()),
        "logical_read_bytes": count(io_text, "rchar").map(|value| value.to_string()),
        "logical_write_bytes": count(io_text, "wchar").map(|value| value.to_string()),
        "read_bps": read_bps,
        "write_bps": write_bps,
        "io_error": proc_io.err(),
    });
    *previous = Some(sample);
    payload
}

fn directory_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn sample_threads(
    dir: &ProcessDir,
    previous: &mut Option<ThreadSample>,
    now: Instant,
) -> Result<Value, &'static str> {
    let task_dir = dir.open_child_dir(c"task").map_err(proc_error)?;
    let items = fs::read_dir(directory_path(&task_dir)).map_err(proc_error)?;
    let ticks_per_second = clock_ticks_per_second();
    let mut seen = HashMap::new();
    let mut threads = Vec::new();
    let mut truncated = false;
    let mut unavailable = 0;
    for (index, item) in items.enumerate() {
        if index >= MAX_THREADS || now.elapsed() >= ENTRY_SCAN_LIMIT {
            truncated = true;
            break;
        }
        let tid = item
            .as_ref()
            .ok()
            .and_then(|item| item.file_name().to_str()?.parse::<u32>().ok());
        let Some(tid) = tid else {
            unavailable += 1;
            continue;
        };
        let Ok(thread) = dir.open_thread(tid) else {
            unavailable += 1;
            continue;
        };
        let Ok(stat) = thread.stat() else {
            unavailable += 1;
            continue;
        };
        if stat.pid != tid {
            unavailable += 1;
            continue;
        }
        let identity = Instance::from(&stat);
        let ticks = stat.user_ticks.saturating_add(stat.system_ticks);
        let cpu_pct = previous.as_ref().and_then(|last| {
            let rate = units_per_second(
                ticks,
                *last.ticks.get(&identity)?,
                now.duration_since(last.sampled),
            )?;
            Some(rate * 100.0 / ticks_per_second?)
        });
        seen.insert(identity, ticks);
        let status = read_text(&thread, c"status").unwrap_or_default();
        threads.push(json!({
            "tid": tid,
            "start_ticks": stat.start_ticks.to_string(),
            "name": stat.name,
            "state": stat.state,
            "cpu_pct": cpu_pct,
            "cpu_ms": ticks_per_second.map(|hz| ticks as f64 * 1000.0 / hz),
            "last_cpu": stat.last_cpu,
            "nice": stat.nice,
            "priority": stat.priority,
            "allowed_cpus": allowed_cpus(&status),
        }));
    }
    *previous = Some(ThreadSample {
        sampled: now,
        ticks: seen,
    });
    Ok(json!({ "threads": threads, "truncated": truncated, "unavailable": unavailable }))
}

fn allowed_cpus(status: &str) -> Option<&str> {
    let cpus = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?
        .trim();
    (cpus.len() <= 256
        && cpus
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b",-".contains(&byte)))
    .then_some(cpus)
}

fn detailed_memory(dir: &ProcessDir) -> Result<Value, &'static str> {
    let smaps = read_text(dir, c"smaps_rollup")?;
    Ok(json!({
        "rss_bytes": kib_as_bytes(&smaps, "Rss"),
        "pss_bytes": kib_as_bytes(&smaps, "Pss"),
        "private_clean_bytes": kib_as_bytes(&smaps, "Private_Clean"),
        "private_dirty_bytes": kib_as_bytes(&smaps, "Private_Dirty"),
        "shared_clean_bytes": kib_as_bytes(&smaps, "Shared_Clean"),
        "shared_dirty_bytes": kib_as_bytes(&smaps, "Shared_Dirty"),
        "swap_bytes": kib_as_bytes(&smaps, "Swap"),
        "swap_pss_bytes": kib_as_bytes(&smaps, "SwapPss"),
    }))
}

fn fd_summary(dir: &ProcessDir, own: bool) -> Result<Value, &'static str> {
    let fd_dir = dir.open_child_dir(c"fd").map_err(proc_error)?;
    let items = fs::read_dir(directory_path(&fd_dir)).map_err(proc_error)?;
    let now = Instant::now();
    let mut classes = [0_u32; 5];
    let mut truncated = false;
    for (index, entry) in items.enumerate() {
        if index >= MAX_FDS || now.elapsed() >= ENTRY_SCAN_LIMIT {
            truncated = true;
            break;
        }
        let class = entry
            .ok()
            .and_then(|entry| fs::read_link(entry.path()).ok());
        // Only count categories. Never follow the symlink or send its target.
        let category = class.as_ref().map_or(4, |path| {
            let bytes = path.as_os_str().as_encoded_bytes();
            if bytes.starts_with(b"socket:[") {
                0
            } else if bytes.starts_with(b"pipe:[") {
                1
            } else if bytes.starts_with(b"anon_inode:") {
                2
            } else {
                3
            }
        });
        classes[category] += 1;
    }
    // When reading our own FD table, the PID directory, FD directory and
    // read_dir handle are all open in the very table we just enumerated.
    if own && !truncated {
        classes[3] = classes[3].saturating_sub(3);
    }
    let limits = read_text(dir, c"limits").unwrap_or_default();
    let soft_limit = limits
        .lines()
        .find_map(|line| line.strip_prefix("Max open files"))
        .and_then(|line| line.split_ascii_whitespace().next());
    Ok(json!({
        "count": classes.iter().sum::<u32>(),
        "sockets": classes[0],
        "pipes": classes[1],
        "anonymous": classes[2],
        "files_or_devices": classes[3],
        "unknown": classes[4],
        "soft_limit": soft_limit,
        "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_have_no_first_value_or_negative_counter_difference() {
        assert_eq!(units_per_second(6, 5, Duration::from_secs(2)), Some(0.5));
        assert_eq!(units_per_second(0, 5, Duration::from_secs(1)), None);
        assert_eq!(units_per_second(6, 5, Duration::from_secs(16)), None);
        assert_eq!(units_per_second(6, 5, Duration::ZERO), None);
    }

    #[test]
    fn actual_proc_reads_stay_bound_to_one_instance() {
        let pid = std::process::id();
        let dir = ProcessDir::open(pid).unwrap();
        let stat = dir.stat().unwrap();
        let instance = Instance::from(&stat);
        let wrong = Instance {
            start_ticks: instance.start_ticks + 1,
            ..instance
        };
        assert!(matches!(verify_instance(&dir, wrong), Err("stale_target")));
        assert!(verify_instance(&dir, instance).is_ok());
        let now = Instant::now();
        let baseline = resources(&dir, &stat, &mut None, now);
        assert!(baseline["rss_bytes"].as_u64().unwrap() > 0);
        assert!(baseline["cpu_pct"].is_null());
        let threads = sample_threads(&dir, &mut None, now).unwrap();
        assert!(threads["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["tid"] == pid));
        let memory = detailed_memory(&dir).unwrap();
        assert!(memory["pss_bytes"].as_u64().unwrap() > 0);
        let fds = fd_summary(&dir, true).unwrap();
        assert!(fds["count"].as_u64().unwrap() <= MAX_FDS as u64);
    }

    #[test]
    fn inspection_slots_cool_down_without_extending_on_rejection() {
        let now = Instant::now();
        let last = InspectionLimits::default();
        assert!(last.reserve(true, false, now).is_ok());
        assert_eq!(
            last.reserve(true, false, now + Duration::from_secs(1)),
            Err("cooldown")
        );
        assert!(last.reserve(true, false, now + INSPECTION_COOLDOWN).is_ok());
    }

    #[test]
    fn snapshot_requests_reject_stale_targets_and_share_inspection_cooldowns() {
        let mut config: AgentConfig = toml::from_str(
            r#"
[node]
node_id = "test-process-inspection"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
"#,
        )
        .unwrap();
        let pid = std::process::id();
        let start = ProcessDir::open(pid).unwrap().stat().unwrap().start_ticks;
        let limits = Arc::new(InspectionLimits::default());
        let mut first = Details::with_limits(limits.clone());
        config.process.allow_list = false;
        config.process.allow_memory_inspect = false;
        assert_eq!(first.sample(&config, pid, start, "detail"), Err("denied"));

        config.process.allow_list = true;
        assert_eq!(first.sample(&config, pid, start, "memory"), Err("denied"));
        assert_eq!(
            first.sample(&config, pid, start + 1, "detail"),
            Err("stale_target")
        );
        let frame = first.sample(&config, pid, start, "detail").unwrap();
        assert_eq!(first.sample(&config, pid, start, "detail"), Ok(frame));
        first.expire_at(first.next_expiry().unwrap());
        assert!(first.next_expiry().is_none());

        assert!(first.sample(&config, pid, start, "fds").is_ok());
        config.process.allow_memory_inspect = true;
        assert_eq!(
            crate::source::diagnostics::Diagnostics::inspect(&config, &limits),
            Err("busy")
        );
        assert!(first.sample(&config, pid, start, "memory").is_ok());
        let mut next_connection = Details::with_limits(limits);
        assert_eq!(
            next_connection.sample(&config, pid, start, "fds"),
            Err("cooldown")
        );
        assert!(next_connection
            .sample(&config, pid, start, "detail")
            .is_ok());
    }

    #[test]
    fn context_switch_counters_and_memory_units_are_parsed_separately() {
        let status = "RssFile: 43 kB\nvoluntary_ctxt_switches: 27\nnonvoluntary_ctxt_switches: 2\n";
        assert_eq!(kib_as_bytes(status, "RssFile"), Some(43 * 1024));
        assert_eq!(kib_as_bytes(status, "voluntary_ctxt_switches"), None);
        assert_eq!(count(status, "voluntary_ctxt_switches"), Some(27));
        assert_eq!(count(status, "nonvoluntary_ctxt_switches"), Some(2));
    }
}
