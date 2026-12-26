//! Validate the complete browser-facing shape and drop unknown fields from agent frames.
use super::json_error;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct ResponseFrame<T> {
    session: String,
    #[serde(flatten)]
    body: T,
}

#[derive(Deserialize, Serialize)]
struct Agent {
    sampled_at_ms: u64,
    sampling_ms: f64,
    interval_ms: Option<u64>,
    min_interval_ms: u64,
    pid: u32,
    start_ticks: String,
    started_at_ms: Option<u64>,
    uptime_ms: Option<u64>,
    version: String,
    git_sha: String,
    config_version: Option<u64>,
    resource: Resources,
    slow: Option<SlowFields>,
    threads: Option<ThreadList>,
    transport: Transport,
    modules: Vec<Module>,
    list_scan: Option<Scan>,
    can_inspect_memory: bool,
    can_inspect_fds: bool,
}
#[derive(Deserialize, Serialize)]
struct Scan {
    sampled_at_ms: u64,
    scan_ms: f64,
    scanned: usize,
    incomplete: bool,
    truncated: bool,
}
#[derive(Deserialize, Serialize)]
struct Module {
    module_id: String,
    state: i32,
    interval_ms: u32,
    base_interval_ms: Option<u32>,
    active_leases: u64,
    samples_emitted: u64,
    errors: u64,
    dropped_samples: u64,
    kernel_ring_drops: u64,
    timing: Option<Timing>,
}
#[derive(Deserialize, Serialize)]
struct Timing {
    latest_ms: Option<f64>,
    p95_ms: Option<f64>,
    maximum_ms: Option<f64>,
    timing_count: u64,
    last_success_age_ms: Option<u64>,
    timeouts: u64,
    missed_periods: u64,
    latest_output: Option<Output>,
}
#[derive(Deserialize, Serialize)]
struct Output {
    samples: u64,
    encoded_bytes: u64,
}
#[derive(Deserialize, Serialize)]
struct Transport {
    connected: bool,
    connected_age_ms: Option<u64>,
    reconnects: u64,
    acked_seq: String,
    ack_age_ms: Option<u64>,
    ack_latency_ms: Option<f64>,
    backfill_ack_latency_ms: Option<f64>,
    cap_batches: u64,
    cap_bytes: u64,
    buffered_batches: u64,
    buffered_bytes: u64,
    in_flight_batches: u64,
    queued_batches: u64,
    oldest_batch_age_ms: Option<u64>,
    evicted_batches: u64,
    dropped_oversize_samples: u64,
    hub_regression_events: u64,
    sent_bps: Option<f64>,
    backfill_bps: Option<f64>,
    active_leases: Option<u64>,
}
#[derive(Deserialize, Serialize)]
struct Inspection {
    sampled_at_ms: u64,
    sampling_ms: f64,
    memory_error: Option<String>,
    fd_error: Option<String>,
    memory: Option<Memory>,
    fd_summary: Option<FdSummary>,
}
#[derive(Deserialize, Serialize)]
struct Memory {
    pss_bytes: Option<u64>,
    private_clean_bytes: Option<u64>,
    private_dirty_bytes: Option<u64>,
    shared_clean_bytes: Option<u64>,
    shared_dirty_bytes: Option<u64>,
    swap_pss_bytes: Option<u64>,
}

pub(super) fn agent_response(
    session: String,
    threads: bool,
    inspect: bool,
    bytes: &[u8],
) -> Response {
    let invalid = || json_error(StatusCode::BAD_GATEWAY, "failed");
    if inspect {
        let Ok(body) = serde_json::from_slice::<Inspection>(bytes) else {
            return invalid();
        };
        if body.memory.is_none()
            && body.fd_summary.is_none()
            && body.memory_error.is_none()
            && body.fd_error.is_none()
        {
            return invalid();
        }
        return Json(ResponseFrame { session, body }).into_response();
    }
    let Ok(mut body) = serde_json::from_slice::<Agent>(bytes) else {
        return invalid();
    };
    if body.pid == 0
        || body.start_ticks.parse::<u64>().is_err()
        || body.transport.acked_seq.parse::<u64>().is_err()
        || !(1000..=10000).contains(&body.min_interval_ms)
        || body.modules.len() > 256
        || body.threads.as_ref().is_some_and(|t| t.rows.len() > 128)
    {
        return invalid();
    }
    if !threads {
        body.threads = None
    }
    Json(ResponseFrame { session, body }).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_incomplete_diagnostics_and_malformed_rows() {
        let bytes=br#"{"sampled_at_ms":1,"sampling_ms":1,"pid":2,"start_ticks":"1","min_interval_ms":1000,"resource":{},"transport":{},"modules":[]}"#;
        for inspect in [true, false] {
            assert_eq!(
                agent_response(String::new(), false, inspect, bytes).status(),
                StatusCode::BAD_GATEWAY
            );
        }
        assert!(serde_json::from_str::<ThreadList>(r#"{"rows":[null],"partial":false}"#).is_err());
        assert!(serde_json::from_str::<Vec<Module>>("[null]").is_err());
    }
}

#[derive(Deserialize, Serialize)]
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

#[derive(Deserialize, Serialize)]
struct IoCounts {
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
    rchar: Option<u64>,
    wchar: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct SlowFields {
    fd_count: Option<usize>,
    fd_count_partial: bool,
    fd_soft_limit: Option<u64>,
    cgroup: Option<CgroupUsage>,
}

#[derive(Deserialize, Serialize)]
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

#[derive(Deserialize, Serialize)]
struct ThreadSample {
    tid: u32,
    name: String,
    state: String,
    cpu_pct: Option<f64>,
    cpu_seconds: f64,
}

#[derive(Deserialize, Serialize)]
struct ThreadList {
    rows: Vec<ThreadSample>,
    partial: bool,
}

#[derive(Deserialize, Serialize)]
struct FdSummary {
    files: usize,
    sockets: usize,
    pipes: usize,
    anon_inodes: usize,
    other: usize,
    unavailable: usize,
    partial: bool,
}
