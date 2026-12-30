pub mod conntrack;
pub(crate) mod dae;
pub mod dbus;
pub mod dhcp;
pub(crate) mod diagnostics;
pub mod disk;
pub(crate) mod disk_io;
pub mod domain_attr;
pub(crate) mod domain_live;
pub mod ebpf;
pub mod ebpf_cgroup;
pub(crate) mod hardware;
pub mod hwmon;
pub mod lan_clients;
pub mod netlink;
pub(crate) mod ports;
pub mod probe;
pub(crate) mod process;
pub(crate) mod process_actions;
pub(crate) mod process_detail;
pub mod procfs;
pub mod psi;
pub(crate) mod tc_discovery;
pub(crate) mod users;
pub mod wireguard;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;

pub use dbus::{DbusSystemdSource, SystemdUnitSnapshot};
pub use disk_io::DiskIoSnapshot;
pub use hwmon::{FsHwmonSource, HwmonAttribute, HwmonKind, HwmonReading, HwmonSnapshot};
pub use netlink::{
    query_rtnetlink_neighbors, query_rtnetlink_routes, NeighborReading, NetIfCounterReading,
    NetlinkNetSource, RouteReading, SysfsNetSource,
};
pub use procfs::{
    CpuTimes, FsProcSource, LoadAvg, MemInfo, ProcStatSnapshot, SoftirqCounts, SoftirqTotals,
};
pub use psi::{PsiReading, PsiResource};
pub use wireguard::{query_wireguard_peers, WireGuardPeerReading};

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
    fn read_total_cpu(&self) -> Result<CpuTimes, SourceError> {
        Ok(self.read_stat()?.total)
    }
    fn read_softirqs(&self) -> Result<SoftirqCounts, SourceError>;
    fn read_softirq_totals(&self) -> Result<SoftirqTotals, SourceError> {
        Ok(self.read_softirqs()?.totals())
    }
    fn read_meminfo(&self) -> Result<MemInfo, SourceError>;
    fn read_loadavg(&self) -> Result<LoadAvg, SourceError>;
    fn read_psi(&self, _resource: PsiResource) -> Result<PsiReading, SourceError> {
        Err(SourceError::Unavailable("PSI source unavailable".into()))
    }
    fn read_cap_eff_mask(&self) -> Result<u64, SourceError>;
    fn read_disk_io(&self) -> Result<Option<DiskIoSnapshot>, SourceError> {
        Ok(None)
    }
}

pub trait HwmonSource: Send + Sync {
    fn probe(&self) -> Result<usize, SourceError>;
    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError>;
    fn read_health(&self) -> Result<HwmonSnapshot, SourceError> {
        self.read_temps().map(HwmonSnapshot::from_temperatures)
    }
}

pub trait SystemdSource: Send + Sync {
    fn probe(&self) -> Result<(), SourceError>;
    fn read_unit(&self, unit: &str) -> Result<SystemdUnitSnapshot, SourceError>;
    fn read_matching(
        &self,
        _include: &[String],
        _exclude: &[String],
    ) -> Result<Vec<SystemdUnitSnapshot>, SourceError> {
        Err(SourceError::Unavailable(
            "systemd enumeration unavailable".into(),
        ))
    }
}

pub trait NetIfSource: Send + Sync {
    fn source_name(&self) -> &'static str;
    fn probe(&self) -> Result<(), SourceError>;
    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError>;
}

pub trait NetTopologySource: Send + Sync {
    fn read_routes(&self, ifnames: &HashMap<u32, String>)
        -> Result<Vec<RouteReading>, SourceError>;
    fn read_neighbors(
        &self,
        ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<NeighborReading>, SourceError>;
    fn read_wg_peers(&self, wg_ifaces: &[String])
        -> Result<Vec<WireGuardPeerReading>, SourceError>;
}

pub struct NetlinkTopologySource;

impl NetTopologySource for NetlinkTopologySource {
    fn read_routes(
        &self,
        ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<RouteReading>, SourceError> {
        query_rtnetlink_routes(ifnames)
    }

    fn read_neighbors(
        &self,
        ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<NeighborReading>, SourceError> {
        query_rtnetlink_neighbors(ifnames)
    }

    fn read_wg_peers(
        &self,
        wg_ifaces: &[String],
    ) -> Result<Vec<WireGuardPeerReading>, SourceError> {
        query_wireguard_peers(wg_ifaces)
    }
}

pub struct NoopTopologySource;

impl NetTopologySource for NoopTopologySource {
    fn read_routes(
        &self,
        _ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<RouteReading>, SourceError> {
        Ok(Vec::new())
    }

    fn read_neighbors(
        &self,
        _ifnames: &HashMap<u32, String>,
    ) -> Result<Vec<NeighborReading>, SourceError> {
        Ok(Vec::new())
    }

    fn read_wg_peers(
        &self,
        _wg_ifaces: &[String],
    ) -> Result<Vec<WireGuardPeerReading>, SourceError> {
        Ok(Vec::new())
    }
}

#[derive(Clone)]
pub struct SystemSources {
    pub proc_fs: Arc<dyn ProcSource>,
    pub hwmon: Arc<dyn HwmonSource>,
    pub systemd: Arc<dyn SystemdSource>,
    pub net_if: Arc<dyn NetIfSource>,
    pub topology: Arc<dyn NetTopologySource>,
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
        let (net_if, topology): (Arc<dyn NetIfSource>, Arc<dyn NetTopologySource>) = if use_netlink
        {
            (
                Arc::new(NetlinkNetSource::with_sysfs_fallback(sys_net_root)),
                Arc::new(NetlinkTopologySource),
            )
        } else {
            (
                Arc::new(SysfsNetSource::new(sys_net_root)),
                Arc::new(NoopTopologySource),
            )
        };
        Self {
            proc_fs: Arc::new(FsProcSource::new(proc_root).with_block_root(sys_root.join("block"))),
            hwmon: Arc::new(FsHwmonSource::new(hwmon_root)),
            systemd: Arc::new(DbusSystemdSource::new(dbus_socket)),
            net_if,
            topology,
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
