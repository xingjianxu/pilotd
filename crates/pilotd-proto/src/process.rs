//! Wire schema for transient JSON process snapshots.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub user: String,
    pub uid: Option<u32>,
    pub state: String,
    pub start_ticks: String,
    pub cpu_pct: Option<f64>,
    pub rss_bytes: Option<u64>,
    pub virt_bytes: u64,
    pub threads: u32,
    pub nice: i64,
    pub priority: i64,
    pub last_cpu: Option<u32>,
    pub cpu_ms: u64,
    pub elapsed_ms: Option<u64>,
    pub unit: Option<String>,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    pub kernel_thread: bool,
    pub is_agent: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<ProcessRow>,
    pub sampled_at_ms: u64,
    pub scan_ms: u64,
    pub scan_cpu_ms: Option<f64>,
    pub scanned: usize,
    pub truncated: bool,
    pub incomplete: bool,
    pub mem_total_bytes: Option<u64>,
    pub cpu_count: Option<u32>,
    pub min_interval_ms: u64,
    pub io_available: bool,
}
