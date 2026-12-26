//! On-demand observations of the running Agent. No external PID is accepted.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::config::AgentConfig;
use crate::scheduler::SchedulerHandle;
use crate::source::process::parse_stat;
use crate::transport::runner::TransportStatus;
use crate::version::BuildInfo;

const SELF_PROC: &str = "/proc/self";
const THREAD_CAP: usize = 128;
const FD_CAP: usize = 4096;
const FD_SUMMARY_CAP: usize = 256;
const SLOW_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Diagnostics {
    previous: Option<Baseline>,
    previous_threads: Option<ThreadBaseline>,
    previous_traffic: Option<TrafficBaseline>,
    slow: Option<(Instant, SlowFields)>,
}

#[derive(Clone, Copy)]
struct Usage {
    user_seconds: f64,
    system_seconds: f64,
    minor_faults: u64,
    major_faults: u64,
    voluntary_switches: u64,
    involuntary_switches: u64,
}

#[derive(Clone, Copy, Default, Serialize)]
struct IoCounts {
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
    rchar: Option<u64>,
    wchar: Option<u64>,
}

struct Baseline {
    at: Instant,
    usage: Usage,
    io: IoCounts,
}

#[derive(Serialize)]
struct Resources {
    cpu_pct: Option<f64>,
    user_pct: Option<f64>,
    system_pct: Option<f64>,
    cpu_seconds: f64,
    rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
    anon_bytes: Option<u64>,
    file_bytes: Option<u64>,
    shmem_bytes: Option<u64>,
    swap_bytes: Option<u64>,
    virt_bytes: Option<u64>,
    threads: Option<u64>,
    minor_faults: u64,
    major_faults: u64,
    voluntary_switches: u64,
    involuntary_switches: u64,
    minor_faults_per_sec: Option<f64>,
    major_faults_per_sec: Option<f64>,
    voluntary_switches_per_sec: Option<f64>,
    involuntary_switches_per_sec: Option<f64>,
    io_totals: IoCounts,
    read_bps: Option<f64>,
    write_bps: Option<f64>,
}

#[derive(Clone, Default, Serialize)]
struct SlowFields {
    fd_count: Option<usize>,
    fd_count_partial: bool,
    fd_soft_limit: Option<u64>,
    cgroup: Option<CgroupUsage>,
}

#[derive(Clone, Serialize)]
struct CgroupUsage {
    memory_bytes: Option<u64>,
    memory_max_bytes: Option<u64>,
    memory_unlimited: bool,
    memory_high_events: Option<u64>,
    memory_oom_events: Option<u64>,
    memory_oom_kills: Option<u64>,
    cpu_quota_cores: Option<f64>,
    cpu_unlimited: bool,
    cpu_throttled_count: Option<u64>,
    cpu_throttled_us: Option<u64>,
}

struct ThreadBaseline {
    at: Instant,
    counters: HashMap<u32, (u64, u64)>,
}

#[derive(Serialize)]
struct ThreadSample {
    tid: u32,
    name: String,
    state: String,
    cpu_pct: Option<f64>,
    cpu_seconds: f64,
}

#[derive(Serialize)]
struct ThreadList {
    rows: Vec<ThreadSample>,
    partial: bool,
}

#[derive(Clone, Copy)]
struct TrafficBaseline {
    window: Instant,
    sampled: Instant,
    bytes: u64,
    backfill_bytes: u64,
}

#[derive(Default, Serialize)]
struct FdSummary {
    files: usize,
    sockets: usize,
    pipes: usize,
    anon_inodes: usize,
    other: usize,
    unavailable: usize,
    partial: bool,
}

impl Diagnostics {
    // Expand a shared sample without re-reading counters or changing its rates.
    pub(crate) fn add_threads(&mut self, frame: &mut Value) {
        let rows = clock_ticks()
            .and_then(|hz| self.threads(Path::new(SELF_PROC), Instant::now(), hz).ok());
        frame["threads"] = serde_json::json!(rows);
    }

    pub(crate) fn sample(
        &mut self,
        cfg: &AgentConfig,
        status: &TransportStatus,
        scheduler: Option<&SchedulerHandle>,
        threads: bool,
    ) -> Result<Value, &'static str> {
        if !cfg.process.allow_agent_diagnostics {
            return Err("denied");
        }
        let start = Instant::now();
        let continuity =
            Duration::from_millis(cfg.process.min_interval_ms.saturating_mul(2).max(5000));
        let age = self
            .previous
            .as_ref()
            .map(|sample| start.saturating_duration_since(sample.at));
        let elapsed = age
            .filter(|elapsed| !elapsed.is_zero() && *elapsed <= continuity)
            .map(|elapsed| elapsed.as_secs_f64());
        let process = Path::new(SELF_PROC);
        let process_status = read_text(&process.join("status"), 16_384).map_err(source_error)?;
        let stat = parse_stat(&read_bytes(&process.join("stat"), 4096).map_err(source_error)?)
            .ok_or("failed")?;
        let hz = clock_ticks().ok_or("failed")?;
        let usage = self_usage().map_err(source_error)?;
        let io = read_text(&process.join("io"), 4096)
            .map(|text| parse_io(&text))
            .unwrap_or_default();
        let resources = self.resources(&process_status, usage, io, elapsed);
        if self
            .previous_threads
            .as_ref()
            .is_some_and(|previous| start.saturating_duration_since(previous.at) > continuity)
        {
            self.previous_threads = None;
        }
        let thread_rows = if threads {
            match self.threads(process, start, hz) {
                Ok(list) => Some(list),
                Err(_) => {
                    self.previous_threads = None;
                    None
                }
            }
        } else {
            None
        };
        self.previous = Some(Baseline {
            at: start,
            usage,
            io,
        });

        if !self
            .slow
            .as_ref()
            .is_some_and(|(at, _)| start.duration_since(*at) < SLOW_INTERVAL)
        {
            let fd = fd_count(&process.join("fd")).ok();
            let slow = SlowFields {
                fd_count: fd.map(|(count, _)| count),
                fd_count_partial: fd.is_some_and(|(_, partial)| partial),
                fd_soft_limit: fd_limit(),
                cgroup: cgroup_usage(process),
            };
            self.slow = Some((start, slow));
        }

        let mut transport = self.transport(cfg, status, start, elapsed);
        transport["active_leases"] = serde_json::json!(scheduler.map(|s| s.active_leases_count()));
        let modules = scheduler
            .map(SchedulerHandle::diagnostics)
            .unwrap_or_default();
        let build = BuildInfo::current();
        let sampled_at_ms = wall_ms();
        let uptime_ms = process_uptime_ms(stat.start_ticks, hz);
        Ok(serde_json::json!({
            "sampled_at_ms": sampled_at_ms,
            "sampling_ms": start.elapsed().as_secs_f64() * 1000.0,
            "min_interval_ms": cfg.process.min_interval_ms,
            "interval_ms": age.map(|value| value.as_millis() as u64),
            "pid": std::process::id(),
            "start_ticks": stat.start_ticks.to_string(),
            "started_at_ms": uptime_ms.map(|ms| sampled_at_ms.saturating_sub(ms)),
            "uptime_ms": uptime_ms,
            "version": build.version,
            "git_sha": build.git_sha,
            "config_version": scheduler.map(SchedulerHandle::config_version),
            "resource": resources,
            "slow": self.slow.as_ref().map(|(_, slow)| slow),
            "threads": thread_rows,
            "transport": transport,
            "modules": modules,
            "can_inspect_memory": cfg.process.allow_memory_inspect,
            "can_inspect_fds": cfg.process.allow_fd_summary,
        }))
    }

    pub(crate) fn inspect(
        cfg: &AgentConfig,
        limits: &crate::source::process_detail::InspectionLimits,
    ) -> Result<Value, &'static str> {
        if !cfg.process.allow_agent_diagnostics
            || (!cfg.process.allow_memory_inspect && !cfg.process.allow_fd_summary)
        {
            return Err("denied");
        }
        let now = Instant::now();
        limits
            .reserve(
                cfg.process.allow_memory_inspect,
                cfg.process.allow_fd_summary,
                now,
            )
            .map_err(|e| if e == "cooldown" { "busy" } else { e })?;
        let proc = Path::new(SELF_PROC);
        let memory = cfg.process.allow_memory_inspect.then(|| {
            read_text(&proc.join("smaps_rollup"), 16_384)
                .map(|text| {
                    serde_json::json!({
                        "pss_bytes": status_bytes(&text, "Pss"),
                        "private_clean_bytes": status_bytes(&text, "Private_Clean"),
                        "private_dirty_bytes": status_bytes(&text, "Private_Dirty"),
                        "shared_clean_bytes": status_bytes(&text, "Shared_Clean"),
                        "shared_dirty_bytes": status_bytes(&text, "Shared_Dirty"),
                        "swap_pss_bytes": status_bytes(&text, "SwapPss"),
                    })
                })
                .map_err(source_error)
        });
        let fds = cfg
            .process
            .allow_fd_summary
            .then(|| fd_summary(&proc.join("fd")).map_err(source_error));
        Ok(serde_json::json!({
            "sampled_at_ms": wall_ms(),
            "sampling_ms": now.elapsed().as_secs_f64() * 1000.0,
            "memory_error": memory.as_ref().and_then(|result| result.as_ref().err()),
            "fd_error": fds.as_ref().and_then(|result| result.as_ref().err()),
            "memory": memory.and_then(Result::ok),
            "fd_summary": fds.and_then(Result::ok),
        }))
    }

    fn resources(
        &self,
        status: &str,
        usage: Usage,
        io: IoCounts,
        elapsed: Option<f64>,
    ) -> Resources {
        let previous = self.previous.as_ref().filter(|_| elapsed.is_some());
        let elapsed = elapsed.unwrap_or(1.0);
        let ratio = |new: f64, old: f64| (new >= old).then_some((new - old) * 100.0 / elapsed);
        let user_pct = previous.and_then(|p| ratio(usage.user_seconds, p.usage.user_seconds));
        let system_pct = previous.and_then(|p| ratio(usage.system_seconds, p.usage.system_seconds));
        let counter = |new: u64, old: u64| new.checked_sub(old).map(|n| n as f64 / elapsed);
        Resources {
            cpu_pct: user_pct.zip(system_pct).map(|(user, sys)| user + sys),
            user_pct,
            system_pct,
            cpu_seconds: usage.user_seconds + usage.system_seconds,
            rss_bytes: status_bytes(status, "VmRSS"),
            peak_rss_bytes: status_bytes(status, "VmHWM"),
            anon_bytes: status_bytes(status, "RssAnon"),
            file_bytes: status_bytes(status, "RssFile"),
            shmem_bytes: status_bytes(status, "RssShmem"),
            swap_bytes: status_bytes(status, "VmSwap"),
            virt_bytes: status_bytes(status, "VmSize"),
            threads: value(status, "Threads"),
            minor_faults: usage.minor_faults,
            major_faults: usage.major_faults,
            voluntary_switches: usage.voluntary_switches,
            involuntary_switches: usage.involuntary_switches,
            minor_faults_per_sec: previous
                .and_then(|p| counter(usage.minor_faults, p.usage.minor_faults)),
            major_faults_per_sec: previous
                .and_then(|p| counter(usage.major_faults, p.usage.major_faults)),
            voluntary_switches_per_sec: previous
                .and_then(|p| counter(usage.voluntary_switches, p.usage.voluntary_switches)),
            involuntary_switches_per_sec: previous
                .and_then(|p| counter(usage.involuntary_switches, p.usage.involuntary_switches)),
            io_totals: io,
            read_bps: previous.and_then(|p| counter(io.read_bytes?, p.io.read_bytes?)),
            write_bps: previous.and_then(|p| counter(io.write_bytes?, p.io.write_bytes?)),
        }
    }

    fn threads(&mut self, proc: &Path, at: Instant, hz: f64) -> io::Result<ThreadList> {
        let mut rows = Vec::new();
        let mut partial = false;
        let mut next = HashMap::new();
        for (index, entry) in fs::read_dir(proc.join("task"))?.enumerate() {
            if index >= THREAD_CAP {
                partial = true;
                break;
            }
            let row = entry.ok().and_then(|entry| {
                let tid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                let text = read_bytes(&entry.path().join("stat"), 4096).ok()?;
                let stat = parse_stat(&text)?;
                if stat.pid != tid {
                    return None;
                }
                let ticks = stat.user_ticks.checked_add(stat.system_ticks)?;
                let cpu_pct = self.previous_threads.as_ref().and_then(|previous| {
                    let seconds = at.saturating_duration_since(previous.at).as_secs_f64();
                    let (start, previous_ticks) = previous.counters.get(&tid)?;
                    if *start != stat.start_ticks || seconds == 0.0 {
                        return None;
                    }
                    ticks
                        .checked_sub(*previous_ticks)
                        .map(|delta| delta as f64 / hz * 100.0 / seconds)
                });
                next.insert(tid, (stat.start_ticks, ticks));
                Some(ThreadSample {
                    tid,
                    name: stat.name,
                    state: stat.state,
                    cpu_pct,
                    cpu_seconds: ticks as f64 / hz,
                })
            });
            if let Some(row) = row {
                rows.push(row);
            } else {
                partial = true;
            }
        }
        rows.sort_by(|left, right| {
            right
                .cpu_pct
                .partial_cmp(&left.cpu_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.tid.cmp(&right.tid))
        });
        self.previous_threads = Some(ThreadBaseline { at, counters: next });
        Ok(ThreadList { rows, partial })
    }

    fn transport(
        &mut self,
        cfg: &AgentConfig,
        status: &TransportStatus,
        at: Instant,
        elapsed: Option<f64>,
    ) -> Value {
        let previous = self.previous_traffic.take();
        let traffic = status.traffic.started.map(|window| TrafficBaseline {
            window,
            sampled: at,
            bytes: status.traffic.bytes,
            backfill_bytes: status.traffic.backfill_bytes,
        });
        let rates = traffic.zip(previous).and_then(|(new, prev)| {
            if new.window != prev.window || elapsed.is_none() || new.sampled <= prev.sampled {
                return None;
            }
            let dt = new.sampled.duration_since(prev.sampled).as_secs_f64();
            Some((
                new.bytes.checked_sub(prev.bytes)? as f64 / dt,
                new.backfill_bytes.checked_sub(prev.backfill_bytes)? as f64 / dt,
            ))
        });
        self.previous_traffic = traffic;
        let age = |since: Option<Instant>| {
            since.map(|t| at.saturating_duration_since(t).as_millis() as u64)
        };
        let millis = |value: Option<Duration>| value.map(|d| d.as_secs_f64() * 1000.0);
        serde_json::json!({
            "connected": status.connected,
            "connected_age_ms": age(status.connected_since),
            "reconnects": status.reconnects,
            "acked_seq": status.acked_seq.to_string(),
            "ack_age_ms": age(status.last_ack_at),
            "ack_latency_ms": millis(status.traffic.ack_delay),
            "backfill_ack_latency_ms": millis(status.traffic.backfill_ack_delay),
            "cap_batches": cfg.transport.max_buffered_batches,
            "cap_bytes": cfg.transport.ring_buffer_bytes,
            "buffered_batches": status.buffered_batches,
            "buffered_bytes": status.buffered_bytes,
            "in_flight_batches": status.in_flight_batches,
            "queued_batches": status.buffered_batches.saturating_sub(status.in_flight_batches as usize),
            "oldest_batch_age_ms": (status.buffered_batches != 0).then_some(status.oldest_batch_age_ms),
            "evicted_batches": status.evicted_batches,
            "dropped_oversize_samples": status.dropped_oversize_samples,
            "hub_regression_events": status.hub_regression_events,
            "sent_bps": rates.map(|(bytes, _)| bytes),
            "backfill_bps": rates.map(|(_, backfill_bytes)| backfill_bytes),
        })
    }
}

fn source_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "failed",
    }
}

fn read_bytes(path: &Path, cap: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "proc field exceeds limit",
        ));
    }
    Ok(bytes)
}

fn read_text(path: &Path, cap: usize) -> io::Result<String> {
    String::from_utf8(read_bytes(path, cap)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name == key).then(|| value.trim())
    })
}

fn value(text: &str, key: &str) -> Option<u64> {
    field(text, key)?.parse().ok()
}

fn status_bytes(text: &str, key: &str) -> Option<u64> {
    let mut values = field(text, key)?.split_whitespace();
    let kib: u64 = values.next()?.parse().ok()?;
    (values.next()? == "kB").then(|| kib.saturating_mul(1024))
}

fn parse_io(text: &str) -> IoCounts {
    IoCounts {
        read_bytes: value(text, "read_bytes"),
        write_bytes: value(text, "write_bytes"),
        rchar: value(text, "rchar"),
        wchar: value(text, "wchar"),
    }
}

fn clock_ticks() -> Option<f64> {
    // sysconf has no pointer arguments and returns -1 on failure.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (hz > 0).then_some(hz as f64)
}

fn self_usage() -> io::Result<Usage> {
    let mut storage = MaybeUninit::<libc::rusage>::uninit();
    // getrusage initializes the output on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, storage.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let data = unsafe { storage.assume_init() };
    let seconds = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1_000_000.0;
    Ok(Usage {
        user_seconds: seconds(data.ru_utime),
        system_seconds: seconds(data.ru_stime),
        minor_faults: data.ru_minflt.max(0) as u64,
        major_faults: data.ru_majflt.max(0) as u64,
        voluntary_switches: data.ru_nvcsw.max(0) as u64,
        involuntary_switches: data.ru_nivcsw.max(0) as u64,
    })
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn process_uptime_ms(start_ticks: u64, ticks_per_second: f64) -> Option<u64> {
    let mut storage = MaybeUninit::<libc::timespec>::uninit();
    // Linux records stat starttime in ticks since boot, including suspend time.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, storage.as_mut_ptr()) } != 0 {
        return None;
    }
    let now = unsafe { storage.assume_init() };
    let seconds = now.tv_sec as f64 + now.tv_nsec as f64 / 1_000_000_000.0;
    let elapsed = seconds - start_ticks as f64 / ticks_per_second;
    (elapsed >= 0.0).then_some((elapsed * 1000.0) as u64)
}

fn fd_limit() -> Option<u64> {
    let mut storage = MaybeUninit::<libc::rlimit>::uninit();
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, storage.as_mut_ptr()) } != 0 {
        return None;
    }
    let limit = unsafe { storage.assume_init() };
    (limit.rlim_cur != libc::RLIM_INFINITY).then_some(limit.rlim_cur)
}

fn fd_count(fd_dir: &Path) -> io::Result<(usize, bool)> {
    let mut count = 0_usize;
    let mut partial = false;
    for (n, entry) in fs::read_dir(fd_dir)?.enumerate() {
        if n >= FD_CAP {
            partial = true;
            break;
        }
        count += usize::from(entry.is_ok());
        partial |= entry.is_err();
    }
    // read_dir itself has one open FD for /proc/self/fd.
    Ok((count.saturating_sub(1), partial))
}

fn fd_summary(fd_dir: &Path) -> io::Result<FdSummary> {
    let mut summary = FdSummary::default();
    for (n, entry) in fs::read_dir(fd_dir)?.enumerate() {
        if n >= FD_SUMMARY_CAP {
            summary.partial = true;
            break;
        }
        let link = entry.and_then(|value| fs::read_link(value.path()));
        match link {
            Ok(path) => {
                let name = path.as_os_str().as_encoded_bytes();
                if name.starts_with(b"socket:") {
                    summary.sockets += 1;
                } else if name.starts_with(b"pipe:") {
                    summary.pipes += 1;
                } else if name.starts_with(b"anon_inode:") {
                    summary.anon_inodes += 1;
                } else if path.is_absolute() {
                    summary.files += 1;
                } else {
                    summary.other += 1;
                }
            }
            Err(_) => {
                summary.unavailable += 1;
                summary.partial = true;
            }
        }
    }
    summary.files = summary.files.saturating_sub(1);
    Ok(summary)
}

fn cgroup_dir(text: &str, root: &Path) -> Option<PathBuf> {
    let relative = Path::new(text.lines().find_map(|line| line.strip_prefix("0::"))?)
        .strip_prefix("/")
        .ok()?;
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(relative))
}

fn numeric_file(path: &Path) -> Option<u64> {
    read_text(path, 64).ok()?.trim().parse().ok()
}

fn cgroup_usage(process: &Path) -> Option<CgroupUsage> {
    let location = read_text(&process.join("cgroup"), 16_384).ok()?;
    let group = cgroup_dir(&location, Path::new("/sys/fs/cgroup"))?;
    let members = read_text(&group.join("cgroup.procs"), 65_536).ok()?;
    let identity = std::process::id().to_string();
    if !members.lines().any(|member| member == identity) {
        return None;
    }

    let mem_limit = read_text(&group.join("memory.max"), 64).ok();
    let event_text = read_text(&group.join("memory.events"), 4096).unwrap_or_default();
    let cpu_text = read_text(&group.join("cpu.stat"), 4096).unwrap_or_default();
    let cpu_max = read_text(&group.join("cpu.max"), 64).unwrap_or_default();
    let mut cpu_period = cpu_max.split_whitespace();
    let quota = cpu_period.next();
    let period = cpu_period
        .next()
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|v| *v > 0);
    let limit = quota.and_then(|text| text.parse::<u64>().ok());
    Some(CgroupUsage {
        memory_bytes: numeric_file(&group.join("memory.current")),
        memory_max_bytes: mem_limit.as_ref().and_then(|text| text.trim().parse().ok()),
        memory_unlimited: mem_limit.is_some_and(|text| text.trim() == "max"),
        memory_high_events: cgroup_value(&event_text, "high"),
        memory_oom_events: cgroup_value(&event_text, "oom"),
        memory_oom_kills: cgroup_value(&event_text, "oom_kill"),
        cpu_quota_cores: limit
            .zip(period)
            .map(|(quota, period)| quota as f64 / period as f64),
        cpu_unlimited: quota == Some("max"),
        cpu_throttled_count: cgroup_value(&cpu_text, "nr_throttled"),
        cpu_throttled_us: cgroup_value(&cpu_text, "throttled_usec"),
    })
}

fn cgroup_value(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == key).then(|| value.trim().parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_location_is_absolute_and_unified() {
        let root = Path::new("/cg");
        assert_eq!(
            cgroup_dir("0::/system.slice/pilotd-agent.service\n", root),
            Some(root.join("system.slice/pilotd-agent.service"))
        );
        assert_eq!(cgroup_dir("0::/../../other\n", root), None);
        assert_eq!(cgroup_dir("3:cpu:/somewhere\n", root), None);
    }

    #[tokio::test]
    async fn reads_real_resources_and_preserves_thread_rates_only_while_fresh() {
        let status = TransportStatus::default();
        let mut cfg: AgentConfig = toml::from_str(
            "[node]\nnode_id = 'diagnostics-test'\n[hub]\ntransport = 'tls'\nurl = 'https://localhost:8443'",
        ).expect("test config");
        let mut sampler = Diagnostics::default();
        let first = sampler
            .sample(&cfg, &status, None, true)
            .expect("own process readable");
        assert_eq!(first["pid"], std::process::id());
        assert!(first["resource"]["rss_bytes"].as_u64().unwrap() > 0);
        assert!(first["resource"]["cpu_pct"].is_null());
        assert!(first["threads"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["tid"] == std::process::id()));
        let next = sampler.sample(&cfg, &status, None, false).unwrap();
        assert!(next["resource"]["cpu_pct"].is_number());
        assert!(next["threads"].is_null());
        assert!(sampler.previous_threads.is_some());
        let follow = sampler.sample(&cfg, &status, None, true).unwrap();
        assert!(follow["threads"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["tid"] == std::process::id() && row["cpu_pct"].is_number() }));
        sampler.previous_threads.as_mut().unwrap().at -= Duration::from_secs(20);
        sampler.sample(&cfg, &status, None, false).unwrap();
        assert!(sampler.previous_threads.is_none());
        let limits = Default::default();
        cfg.process.allow_memory_inspect = false;
        cfg.process.allow_fd_summary = false;
        assert_eq!(Diagnostics::inspect(&cfg, &limits), Err("denied"));
        cfg.process.allow_fd_summary = true;
        let summary = Diagnostics::inspect(&cfg, &limits).unwrap();
        assert!(summary["memory"].is_null());
        assert!(summary["fd_summary"].is_object());
        assert_eq!(Diagnostics::inspect(&cfg, &limits), Err("busy"));
    }
}
