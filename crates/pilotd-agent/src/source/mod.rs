pub mod dbus;
pub mod hwmon;
pub mod netlink;
pub mod procfs;

use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;

pub use dbus::{DbusSystemdSource, SystemdUnitSnapshot};
pub use hwmon::{FsHwmonSource, HwmonReading};
pub use netlink::{NetIfCounterReading, NetlinkNetSource, SysfsNetSource};
pub use procfs::{CpuTimes, FsProcSource, LoadAvg, MemInfo, ProcStatSnapshot, SoftirqCounts};

#[derive(Debug, Error)]
pub enum SourceError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
}

pub trait ProcSource: Send + Sync {
    fn probe(&self) -> Result<(), SourceError>;
    fn read_stat(&self) -> Result<ProcStatSnapshot, SourceError>;
    fn read_softirqs(&self) -> Result<SoftirqCounts, SourceError>;
    fn read_meminfo(&self) -> Result<MemInfo, SourceError>;
    fn read_loadavg(&self) -> Result<LoadAvg, SourceError>;
    fn read_cap_eff_mask(&self) -> Result<u64, SourceError>;
}

pub trait HwmonSource: Send + Sync {
    fn probe(&self) -> Result<usize, SourceError>;
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError>;
}

pub trait SystemdSource: Send + Sync {
    fn probe(&self) -> Result<(), SourceError>;
    fn read_unit(&self, unit: &str) -> Result<SystemdUnitSnapshot, SourceError>;
}

pub trait NetIfSource: Send + Sync {
    fn source_name(&self) -> &'static str;
    fn probe(&self) -> Result<(), SourceError>;
    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError>;
}

#[derive(Clone)]
pub struct SystemSources {
    pub proc_fs: Arc<dyn ProcSource>,
    pub hwmon: Arc<dyn HwmonSource>,
    pub systemd: Arc<dyn SystemdSource>,
    pub net_if: Arc<dyn NetIfSource>,
}

impl SystemSources {
    pub fn from_paths(
        proc_root: PathBuf,
        sys_root: PathBuf,
        dbus_socket: PathBuf,
        use_netlink: bool,
    ) -> Self {
        let hwmon_root = sys_root.join("class/hwmon");
        let sys_net_root = sys_root.join("class/net");
        let net_if: Arc<dyn NetIfSource> = if use_netlink {
            Arc::new(NetlinkNetSource::with_sysfs_fallback(sys_net_root))
        } else {
            Arc::new(SysfsNetSource::new(sys_net_root))
        };
        Self {
            proc_fs: Arc::new(FsProcSource::new(proc_root)),
            hwmon: Arc::new(FsHwmonSource::new(hwmon_root)),
            systemd: Arc::new(DbusSystemdSource::new(dbus_socket)),
            net_if,
        }
    }
}

pub fn parse_cap_eff_hex(hex: &str) -> Option<u64> {
    let trimmed = hex.trim();
    if trimmed.is_empty() {
        return None;
    }
    u64::from_str_radix(trimmed, 16).ok()
}
