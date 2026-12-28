use super::*;
use serde_json::Value;
use std::path::PathBuf;

fn stat_line(pid: u32, name: &str, start: u64) -> String {
    let tail = [
        "D", "1", "8", "8", "0", "-1", "2097152", "21", "0", "39", "0", "300", "50", "0", "0",
        "20", "0", "3", "0",
    ];
    format!(
        "{pid} ({name}) {} {start} 4096 3 0 0 0 0 0 0 0 0 0 0 0 0 0 0 9\n",
        tail.join(" ")
    )
}

#[test]
fn parses_stat_with_parentheses_whitespace_and_invalid_utf8() {
    let mut bytes = stat_line(14, "a (b)\n名字", 888).into_bytes();
    bytes[4] = 0xff;
    let stat = parse_stat(&bytes).unwrap();
    assert!(stat.name.starts_with("� (b)�"));
    assert_eq!(stat.pid, 14);
    assert_eq!(stat.ppid, 1);
    assert_eq!(stat.state, "D");
    assert!(stat.kernel_thread);
    assert_eq!(stat.minflt, 21);
    assert_eq!(stat.majflt, 39);
    assert_eq!(stat.user_ticks, 300);
    assert_eq!(stat.system_ticks, 50);
    assert_eq!(stat.start_ticks, 888);
    assert_eq!(stat.threads, 3);
    assert_eq!(stat.last_cpu, Some(9));
    assert_eq!(stat.rss_pages, Some(3));
    assert_eq!(stat.virt_bytes, 4096);
    assert!(parse_stat(b"no stat").is_none());
}

#[test]
fn reads_identity_from_status_and_rejects_duplicates() {
    let raw = b"Name:\tuid-beacon\nTgid:\t71\nUid:\t1000 1001 1002 1003\nGid:\t20 21 22 23\n";
    let ids = parse_ids(raw).unwrap();
    assert_eq!(
        [ids.uid, ids.euid, ids.suid, ids.fsuid],
        [1000, 1001, 1002, 1003]
    );
    assert_eq!([ids.gid, ids.egid, ids.sgid, ids.fsgid], [20, 21, 22, 23]);
    assert_eq!(ids.tgid, 71);
    let mut duplicate = raw.to_vec();
    duplicate.extend_from_slice(b"Uid:\t1 1 1 1\n");
    assert!(parse_ids(&duplicate).is_none());
}

#[test]
fn applies_exclusions_to_managed_ancestors_without_exposing_uncertain_units() {
    let cfg = SystemdConfig {
        exclude: vec!["hidden@*.service".into()],
        ..Default::default()
    };
    let excluded =
        parse_placement(b"0::/system.slice/hidden@one.service/delegated\n", &cfg).unwrap();
    assert!(excluded.excluded);
    assert_eq!(excluded.unit.as_deref(), Some("hidden@one.service"));
    assert!(excluded.managed);
    let delegated = parse_placement(
        b"0::/user.slice/user-1000.slice/session-4.scope/pretend.service\n",
        &cfg,
    )
    .unwrap();
    assert!(delegated.unit.is_none());
    assert!(delegated.managed);
    assert!(!delegated.excluded);
    let legacy = parse_placement(
        b"0::/system.slice/other.service\n1:name=systemd:/system.slice/hidden@two.service\n",
        &cfg,
    )
    .unwrap();
    assert!(legacy.excluded);
    assert!(
        parse_placement(
            b"0::/system.slice/hidden@two.service\n1:name=systemd:/system.slice/other.service\n",
            &cfg,
        )
        .unwrap()
        .excluded
    );
    assert!(parse_placement(b"0::/\n", &cfg).is_none());
    assert!(parse_placement(b"0::/../system.slice/hidden@one.service\n", &cfg).is_none());
}

#[test]
fn rates_use_elapsed_time_and_preserve_unavailable_values() {
    let origin = Instant::now();
    let baseline = Baseline {
        interval_origin: origin,
        start_ticks: 30,
        user_ticks: 200,
        system_ticks: 60,
        io: Some(IoCounters {
            read: 50,
            write: 150,
        }),
    };
    let mut observed = Baseline {
        interval_origin: origin + Duration::from_secs(2),
        start_ticks: 30,
        user_ticks: 450,
        system_ticks: 110,
        io: Some(IoCounters {
            read: 2050,
            write: 140,
        }),
    };
    assert_eq!(
        rates(&baseline, &observed, 100),
        (Some(150.0), Some(1000.0), None)
    );
    observed.io = None;
    assert_eq!(rates(&baseline, &observed, 100), (Some(150.0), None, None));
    observed.user_ticks = 10;
    assert_eq!(rates(&baseline, &observed, 100), (None, None, None));
    observed.user_ticks = 450;
    observed.start_ticks = 301;
    assert_eq!(rates(&baseline, &observed, 100), (None, None, None));
    observed.start_ticks = 30;
    observed.interval_origin += MAX_BASELINE_AGE;
    assert_eq!(rates(&baseline, &observed, 100), (None, None, None));
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "pilotd-process-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn add(&self, pid: u32, cgroup: &str) {
        let dir = self.0.join(pid.to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("stat"), stat_line(pid, "test-worker", 100)).unwrap();
        fs::write(
            dir.join("status"),
            format!("Tgid:\t{pid}\nUid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\n"),
        )
        .unwrap();
        fs::write(dir.join("cgroup"), cgroup).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn opened_pid_directory_never_reads_the_replacement() {
    let fixture = Fixture::new();
    fixture.add(333, "0::/system.slice/old.service\n");
    let old = ProcessDir::open_under(&fixture.0, 333).unwrap();
    fs::rename(fixture.0.join("333"), fixture.0.join("expired")).unwrap();
    fixture.add(333, "0::/system.slice/new.service\n");
    let new = ProcessDir::open_under(&fixture.0, 333).unwrap();
    let rules = SystemdConfig::default();
    assert_eq!(
        old.placement(&rules).unwrap().unit.as_deref(),
        Some("old.service")
    );
    assert_eq!(
        new.placement(&rules).unwrap().unit.as_deref(),
        Some("new.service")
    );
    assert_eq!(
        old.read(c"../333/cgroup", MAX_CGROUP_BYTES)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        old.read(c"stat", 1).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn snapshot_respects_visibility_budgets_and_does_not_count_excluded_rows() {
    let fixture = Fixture::new();
    for (pid, cgroup) in [
        (10, "0::/system.slice/hidden.service\n"),
        (20, "0::/system.slice/http.service\n"),
        (30, "0::/user.slice/session-1.scope\n"),
        (40, "0::/../unknown\n"),
    ] {
        fixture.add(pid, cgroup);
    }
    fs::write(
        fixture.0.join("meminfo"),
        "MemTotal: 1024 kB\nSwapTotal: 256 kB\nSwapFree: 128 kB\n",
    )
    .unwrap();
    let mut cfg = ProcessConfig {
        max_rows: 1,
        ..Default::default()
    };
    let rules = SystemdConfig {
        exclude: vec!["hidden.service".into()],
        ..Default::default()
    };
    let mut scanner = Scanner::default();
    assert_eq!(scanner.interval_ms(), 0);
    let bytes = scanner.scan_under(&fixture.0, &cfg, &rules, false).unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["rows"][0]["pid"], 20);
    assert_eq!(snapshot["rows"][0]["ppid"], 0);
    assert_eq!(snapshot["rows"][0]["start_ticks"], "100");
    assert_eq!(snapshot["rows"][0]["cpu_pct"], Value::Null);
    assert_eq!(snapshot["scanned"], 2);
    assert_eq!(snapshot["truncated"], true);
    assert_eq!(snapshot["incomplete"], true);
    assert_eq!(snapshot["mem_total_bytes"], 1_048_576);
    assert_eq!(snapshot["swap_used_bytes"], 131_072);
    assert_eq!(snapshot["io_available"], true);
    assert!(scanner.interval_ms() >= cfg.min_interval_ms);
    assert!(!scanner.previous.contains_key(&10) && !scanner.previous.contains_key(&40));
    assert!(bytes.len() <= MAX_SNAPSHOT_BYTES);
    cfg.allow_list = false;
    assert_eq!(scanner.scan(&cfg, &rules, false).unwrap_err(), "denied");
    assert!(scanner.previous.is_empty());
}

#[test]
fn recognizes_the_running_agent_process_on_live_procfs() {
    let pid: u32 = fs::read_link("/proc/self")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let dir = ProcessDir::open(pid).unwrap();
    let stat = dir.stat().unwrap();
    assert_eq!(stat.pid, pid);
    assert_eq!(stat.pid, dir.ids().unwrap().tgid);
    assert!(stat.threads > 0 && stat.rss_pages.unwrap_or_default() > 0);
    assert!(!stat.kernel_thread);
    assert_eq!(dir.open_thread(pid).unwrap().stat().unwrap().pid, pid);
    let cfg = ProcessConfig {
        allow_io_table: false,
        ..Default::default()
    };
    let snapshot = Scanner::default()
        .scan(&cfg, &SystemdConfig::default(), true)
        .unwrap();
    let snapshot: Value = serde_json::from_slice(&snapshot).unwrap();
    assert_eq!(snapshot["io_available"], false);
    assert!(snapshot["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| { row["read_bps"].is_null() && row["write_bps"].is_null() }));
}

#[test]
fn namespace_root_disallows_direct_signals() {
    let cfg = SystemdConfig::default();
    assert!(parse_placement(b"0::/\n", &cfg).unwrap().managed);
    assert!(
        !parse_placement(b"0::/user.slice/session-2.scope\n", &cfg)
            .unwrap()
            .managed
    );
}

#[test]
fn port_owner_omits_excluded_and_uncertain_services() {
    let fixture = Fixture::new();
    fixture.add(555, "0::/system.slice/worker@a.service\n");
    let dir = ProcessDir::open_under(&fixture.0, 555).unwrap();
    let users = HashMap::from([(1000, "worker".to_string())]);
    let owner = dir
        .port_owner(&SystemdConfig::default(), &users)
        .unwrap()
        .unwrap();
    assert_eq!(owner.unit.as_deref(), Some("worker@a.service"));
    assert_eq!(owner.user, "worker");
    let cfg = SystemdConfig {
        exclude: vec!["worker@*.service".into()],
        ..Default::default()
    };
    assert!(dir.port_owner(&cfg, &users).unwrap().is_none());
    fs::write(fixture.0.join("555/cgroup"), "0::/\n").unwrap();
    assert!(dir.port_owner(&cfg, &users).is_err());
}
