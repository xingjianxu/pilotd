pub const PROTOCOL_VERSION: u32 = 1;
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 1;
pub const MAX_SUPPORTED_PROTOCOL_VERSION: u32 = 1;

pub mod dae;

pub mod hardware_limits {
    pub const MAX_RESPONSE_BYTES: usize = 512 * 1024;
    pub const MAX_TEXT: usize = 256;
    pub const MAX_SLOTS: usize = 256;
    pub const MAX_PCI: usize = 1024;
    pub const MAX_USB: usize = 512;
    pub const MAX_NICS: usize = 256;
}

pub mod firewall_limits {
    pub const MAX_REQUEST_BYTES: usize = 32 * 1024;
    pub const MAX_RESPONSE_BYTES: usize = 768 * 1024;
    pub const MAX_REQUEST_FRAME: usize = MAX_REQUEST_BYTES + 128;
    pub const MAX_RESPONSE_FRAME: usize = MAX_RESPONSE_BYTES + 128;
}

pub mod ports_limits {
    pub const MAX_ENDPOINTS: usize = 2000;
    pub const MAX_OWNERS: usize = 4096;
    pub const MAX_RESPONSE_BYTES: usize = 512 * 1024;
}

pub const MAX_USERS_BYTES: usize = 512 * 1024;
pub const MAX_USERS_ROWS: usize = 1024;

pub const MAX_SSH_CHUNK: usize = 16 * 1024;
pub const SESSION_ID_LEN: usize = 16;
pub const MAX_LOSS_PPM: u32 = 1_000_000;
pub const MAX_CPU_DETAIL_CORES: usize = 4096;

pub fn is_cpu_detail_metric(metric_id: &str) -> bool {
    matches!(
        metric_id,
        "sys.cpu.utilization"
            | "sys.cpu.softirq_pct"
            | "sys.cpu.iowait_pct"
            | "sys.softirq.net_rx_rate"
            | "sys.softirq.net_tx_rate"
    )
}

pub fn is_per_core_cpu_metric(metric_id: &str, cpu: &str) -> bool {
    is_cpu_detail_metric(metric_id)
        && cpu
            .strip_prefix("cpu")
            .is_some_and(|index| index.parse::<u32>().is_ok())
}

/// Fixed-label, byte-valued gauges, in physical stack order.
pub mod memory {
    pub const BREAKDOWN: &str = "sys.mem.breakdown_bytes";
    pub const LAYERS: [&str; 9] = [
        "apps",
        "page_tables",
        "per_cpu",
        "swap_cache",
        "slab",
        "shmem",
        "cached",
        "buffers",
        "free",
    ];
    pub const COMMITTED: &str = "sys.mem.committed_bytes";
    pub const MAPPED: &str = "sys.mem.mapped_bytes";
    pub const ACTIVE: &str = "sys.mem.active_bytes";
    pub const INACTIVE: &str = "sys.mem.inactive_bytes";
}

pub const META_NODE_ID: &str = "x-node-id";
pub const META_CONN_ID: &str = "x-conn-id";
pub const META_AUTHORIZATION: &str = "authorization";

pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pilotd_descriptor.bin"));

#[allow(clippy::result_large_err)]
pub mod v1 {
    tonic::include_proto!("pilotd.v1");
}

pub mod process {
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
        pub swap_used_bytes: Option<u64>,
        pub cpu_count: Option<u32>,
        pub min_interval_ms: u64,
        pub io_available: bool,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Inspection<T> {
        pub pid: u32,
        pub start_ticks: String,
        pub sampled_at_ms: u64,
        pub min_interval_ms: u64,
        pub unit: Option<String>,
        pub can_view_logs: bool,
        pub data: T,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Resources {
        pub cpu_user_pct: Option<f64>,
        pub cpu_system_pct: Option<f64>,
        pub cpu_pct: Option<f64>,
        pub cpu_user_ms: Option<f64>,
        pub cpu_system_ms: Option<f64>,
        pub rss_bytes: Option<u64>,
        pub peak_rss_bytes: Option<u64>,
        pub anonymous_bytes: Option<u64>,
        pub file_bytes: Option<u64>,
        pub shared_memory_bytes: Option<u64>,
        pub swap_bytes: Option<u64>,
        pub minor_faults: String,
        pub major_faults: String,
        pub voluntary_context_switches: Option<String>,
        pub involuntary_context_switches: Option<String>,
        pub read_bytes: Option<String>,
        pub write_bytes: Option<String>,
        pub logical_read_bytes: Option<String>,
        pub logical_write_bytes: Option<String>,
        pub read_bps: Option<f64>,
        pub write_bps: Option<f64>,
        pub io_error: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Threads {
        pub threads: Vec<Thread>,
        pub truncated: bool,
        pub unavailable: u32,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Thread {
        pub tid: u32,
        pub start_ticks: String,
        pub name: String,
        pub state: String,
        pub cpu_pct: Option<f64>,
        pub cpu_ms: Option<f64>,
        pub last_cpu: Option<u32>,
        pub nice: i64,
        pub priority: i64,
        pub allowed_cpus: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Memory {
        pub rss_bytes: Option<u64>,
        pub pss_bytes: Option<u64>,
        pub private_clean_bytes: Option<u64>,
        pub private_dirty_bytes: Option<u64>,
        pub shared_clean_bytes: Option<u64>,
        pub shared_dirty_bytes: Option<u64>,
        pub swap_bytes: Option<u64>,
        pub swap_pss_bytes: Option<u64>,
    }

    #[derive(Serialize, Deserialize)]
    pub struct FdSummary {
        pub count: u32,
        pub sockets: u32,
        pub pipes: u32,
        pub anonymous: u32,
        pub files_or_devices: u32,
        pub unknown: u32,
        pub soft_limit: Option<String>,
        pub truncated: bool,
    }
}
pub mod validate;

/// Shared bounds for the read-only IPv4 lease snapshot.
pub mod dhcp_limits {
    pub const MAX_RESPONSE_BYTES: usize = 3 * 1024 * 1024;
    pub const MAX_LEASES: usize = 4096;
    pub const MAX_HOSTNAME_BYTES: usize = 255;
    pub const MAX_CLIENT_ID_BYTES: usize = 512;
    /// Largest timestamp representable by a JavaScript Date, in seconds.
    pub const MAX_DATE_SECS: i64 = 8_640_000_000_000;
}

pub mod disk_limits {
    pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
    pub const MAX_ITEMS: usize = 2048;
    pub const MAX_PATH_BYTES: usize = 4096;
    pub const MAX_NAME_BYTES: usize = 255;
}

/// Upper bound for one process snapshot including the RPC envelope.
pub const MAX_PROCESS_FRAME: usize = 512 * 1024;

/// Both RPCs carry bounded byte fragments, but cannot be interchanged on the wire.
macro_rules! byte_frame {
    ($ty:ident) => {
        impl From<Vec<u8>> for v1::$ty {
            fn from(data: Vec<u8>) -> Self {
                Self { data }
            }
        }
        impl From<v1::$ty> for Vec<u8> {
            fn from(frame: v1::$ty) -> Self {
                frame.data
            }
        }
    };
}
byte_frame!(SshFrame);
byte_frame!(ShellFrame);

/// Local PTY protocol. A length-delimited message contains a tag followed
/// by zero or more bytes. Dimensions are two big-endian u16s.
pub mod shell {
    pub const OPEN: u8 = 1;
    pub const INPUT: u8 = 2;
    pub const RESIZE: u8 = 3;
    pub const END: u8 = 4;
    pub const READY: u8 = 5;
    pub const OUTPUT: u8 = 6;
    pub const STATUS: u8 = 7;
    pub const MAX_DATA: usize = 16 * 1024;
    pub fn codec() -> tokio_util::codec::LengthDelimitedCodec {
        tokio_util::codec::LengthDelimitedCodec::builder()
            .max_frame_length(MAX_DATA + 1)
            .new_codec()
    }
    pub fn packet(tag: u8, data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(data.len() + 1);
        buf.push(tag);
        buf.extend_from_slice(data);
        buf
    }
    pub fn valid_size(cols: u32, rows: u32) -> bool {
        (2..=1000).contains(&cols) && (1..=500).contains(&rows)
    }
}

pub mod dae_history;
