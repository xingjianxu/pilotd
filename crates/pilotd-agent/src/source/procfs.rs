use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::source::{
    disk_io, parse_cap_eff_hex, psi, DiskIoSnapshot, ProcSource, PsiReading, PsiResource,
    SourceError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuTimes {
    pub fn total(&self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.system)
            .saturating_add(self.idle)
            .saturating_add(self.iowait)
            .saturating_add(self.irq)
            .saturating_add(self.softirq)
            .saturating_add(self.steal)
    }

    pub fn idle_all(&self) -> u64 {
        self.idle.saturating_add(self.iowait)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStatSnapshot {
    pub total: CpuTimes,
    pub per_cpu: Vec<(String, CpuTimes)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftirqCounts {
    pub cpu_names: Vec<String>,
    pub net_rx: Vec<u64>,
    pub net_tx: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftirqTotals {
    pub layout: u64,
    pub net_rx: u64,
    pub net_tx: u64,
}

impl SoftirqCounts {
    pub fn totals(&self) -> SoftirqTotals {
        SoftirqTotals {
            layout: softirq_layout(self.cpu_names.iter().map(String::as_str)),
            net_rx: self.net_rx.iter().copied().fold(0, u64::saturating_add),
            net_tx: self.net_tx.iter().copied().fold(0, u64::saturating_add),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub free_bytes: Option<u64>,
    pub buffers: Option<u64>,
    pub cached: Option<u64>,
    pub shmem: Option<u64>,
    pub page_tables: Option<u64>,
    pub per_cpu: Option<u64>,
    pub swap_cache: Option<u64>,
    pub slab: Option<u64>,
    pub committed: Option<u64>,
    pub mapped: Option<u64>,
    pub active: Option<u64>,
    pub inactive: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub swap_free_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadAvg {
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
}

#[derive(Debug, Clone)]
pub struct FsProcSource {
    root: PathBuf,
    block_root: Option<PathBuf>,
}

impl FsProcSource {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            block_root: None,
        }
    }

    pub(crate) fn with_block_root(mut self, root: PathBuf) -> Self {
        self.block_root = Some(root);
        self
    }

    fn read_file(&self, rel: &str) -> Result<String, SourceError> {
        let p = self.root.join(rel);
        fs::read_to_string(&p).map_err(|e| map_io_err(&p, e))
    }
}

pub(super) fn map_io_err(path: &Path, err: std::io::Error) -> SourceError {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => {
            SourceError::PermissionDenied(format!("{}: {err}", path.display()))
        }
        std::io::ErrorKind::NotFound => {
            SourceError::Unavailable(format!("{}: {err}", path.display()))
        }
        _ => SourceError::Io(err),
    }
}

impl ProcSource for FsProcSource {
    fn probe(&self) -> Result<(), SourceError> {
        let _ = self.read_total_cpu()?;
        let _ = self.read_meminfo()?;
        let _ = self.read_loadavg()?;
        Ok(())
    }

    fn read_stat(&self) -> Result<ProcStatSnapshot, SourceError> {
        let raw = self.read_file("stat")?;
        parse_proc_stat(&raw)
    }

    fn read_softirqs(&self) -> Result<SoftirqCounts, SourceError> {
        let raw = self.read_file("softirqs")?;
        parse_proc_softirqs(&raw)
    }

    fn read_total_cpu(&self) -> Result<CpuTimes, SourceError> {
        let path = self.root.join("stat");
        let file = fs::File::open(&path).map_err(|err| map_io_err(&path, err))?;
        let mut line = String::new();
        BufReader::new(file).read_line(&mut line)?;
        let mut fields = line.split_whitespace();
        if fields.next() != Some("cpu") {
            return Err(SourceError::Parse("missing aggregate 'cpu' line".into()));
        }
        parse_cpu_fields(&fields.collect::<Vec<_>>())
    }

    fn read_softirq_totals(&self) -> Result<SoftirqTotals, SourceError> {
        parse_softirq_totals(&self.read_file("softirqs")?)
    }

    fn read_meminfo(&self) -> Result<MemInfo, SourceError> {
        let raw = self.read_file("meminfo")?;
        parse_proc_meminfo(&raw)
    }

    fn read_loadavg(&self) -> Result<LoadAvg, SourceError> {
        let raw = self.read_file("loadavg")?;
        parse_proc_loadavg(&raw)
    }

    fn read_disk_io(&self) -> Result<Option<DiskIoSnapshot>, SourceError> {
        match &self.block_root {
            Some(root) => disk_io::read_snapshot(root).map(Some),
            None => Ok(None),
        }
    }

    fn read_psi(&self, resource: PsiResource) -> Result<PsiReading, SourceError> {
        psi::read_pressure(&self.root, resource)
    }

    fn read_cap_eff_mask(&self) -> Result<u64, SourceError> {
        let raw = self.read_file("self/status")?;
        for line in raw.lines() {
            if let Some(hex) = line.strip_prefix("CapEff:") {
                if let Some(mask) = parse_cap_eff_hex(hex) {
                    return Ok(mask);
                }
            }
        }
        Err(SourceError::Parse(
            "CapEff not found in /proc/self/status".into(),
        ))
    }
}

fn parse_cpu_fields(cols: &[&str]) -> Result<CpuTimes, SourceError> {
    if cols.len() < 4 {
        return Err(SourceError::Parse(
            "incomplete cpu line in /proc/stat".into(),
        ));
    }
    let get = |idx: usize| -> Result<u64, SourceError> {
        match cols.get(idx) {
            Some(s) => s
                .parse::<u64>()
                .map_err(|_| SourceError::Parse(format!("invalid cpu tick '{s}'"))),
            None => Ok(0),
        }
    };
    Ok(CpuTimes {
        user: get(0)?,
        nice: get(1)?,
        system: get(2)?,
        idle: get(3)?,
        iowait: get(4)?,
        irq: get(5)?,
        softirq: get(6)?,
        steal: get(7)?,
    })
}

pub fn parse_proc_stat(raw: &str) -> Result<ProcStatSnapshot, SourceError> {
    let mut total: Option<CpuTimes> = None;
    let mut per_cpu = Vec::new();

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else {
            continue;
        };
        if tag == "cpu" {
            let cols: Vec<&str> = parts.collect();
            total = Some(parse_cpu_fields(&cols)?);
        } else if let Some(rest) = tag.strip_prefix("cpu") {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                let cols: Vec<&str> = parts.collect();
                per_cpu.push((tag.to_string(), parse_cpu_fields(&cols)?));
            }
        }
    }

    let total = total.ok_or_else(|| SourceError::Parse("missing aggregate 'cpu' line".into()))?;
    Ok(ProcStatSnapshot { total, per_cpu })
}

pub fn parse_proc_softirqs(raw: &str) -> Result<SoftirqCounts, SourceError> {
    let mut lines = raw.lines();
    let header = lines
        .next()
        .ok_or_else(|| SourceError::Parse("empty /proc/softirqs".into()))?;
    let cpu_names: Vec<String> = header
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if cpu_names.is_empty() {
        return Err(SourceError::Parse(
            "missing CPU columns in /proc/softirqs".into(),
        ));
    }

    let mut net_rx: Option<Vec<u64>> = None;
    let mut net_tx: Option<Vec<u64>> = None;

    for line in lines {
        let mut parts = line.split_whitespace();
        let Some(label) = parts.next() else {
            continue;
        };
        if label == "NET_RX:" {
            let vals = parse_u64_row(parts, cpu_names.len(), "NET_RX")?;
            net_rx = Some(vals);
        } else if label == "NET_TX:" {
            let vals = parse_u64_row(parts, cpu_names.len(), "NET_TX")?;
            net_tx = Some(vals);
        }
    }

    Ok(SoftirqCounts {
        cpu_names,
        net_rx: net_rx.ok_or_else(|| SourceError::Parse("missing NET_RX row".into()))?,
        net_tx: net_tx.ok_or_else(|| SourceError::Parse("missing NET_TX row".into()))?,
    })
}

fn softirq_layout<'a>(columns: impl Iterator<Item = &'a str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    for column in columns {
        column
            .strip_prefix("CPU")
            .or_else(|| column.strip_prefix("cpu"))
            .unwrap_or(column)
            .hash(&mut hasher);
    }
    hasher.finish()
}

fn parse_softirq_totals(raw: &str) -> Result<SoftirqTotals, SourceError> {
    let mut lines = raw.lines();
    let header = lines
        .next()
        .ok_or_else(|| SourceError::Parse("empty /proc/softirqs".into()))?;
    let expected = header.split_whitespace().count();
    let mut net_rx = None;
    let mut net_tx = None;
    for line in lines {
        let mut fields = line.split_whitespace();
        let slot = match fields.next() {
            Some("NET_RX:") => &mut net_rx,
            Some("NET_TX:") => &mut net_tx,
            _ => continue,
        };
        let mut count = 0;
        let mut total = 0u64;
        for field in fields {
            let value = field
                .parse::<u64>()
                .map_err(|_| SourceError::Parse(format!("invalid softirq counter '{field}'")))?;
            total = total.saturating_add(value);
            count += 1;
        }
        if count == 0 || count != expected {
            return Err(SourceError::Parse(
                "mismatched /proc/softirqs CPU columns".into(),
            ));
        }
        *slot = Some(total);
    }
    Ok(SoftirqTotals {
        layout: softirq_layout(header.split_whitespace()),
        net_rx: net_rx.ok_or_else(|| SourceError::Parse("missing NET_RX row".into()))?,
        net_tx: net_tx.ok_or_else(|| SourceError::Parse("missing NET_TX row".into()))?,
    })
}

fn parse_u64_row<'a>(
    parts: impl Iterator<Item = &'a str>,
    expected: usize,
    name: &str,
) -> Result<Vec<u64>, SourceError> {
    let mut vals = Vec::with_capacity(expected);
    for tok in parts {
        vals.push(
            tok.parse::<u64>()
                .map_err(|_| SourceError::Parse(format!("invalid {name} counter '{tok}'")))?,
        );
    }
    if vals.len() != expected {
        return Err(SourceError::Parse(format!(
            "{name} column count {} != CPU count {expected}",
            vals.len()
        )));
    }
    Ok(vals)
}

impl MemInfo {
    pub fn swap_used_bytes(&self) -> Option<u64> {
        self.swap_total_bytes?.checked_sub(self.swap_free_bytes?)
    }

    /// Cached includes tmpfs/shmem. Unreported optional categories remain in
    /// the residual, never manufacture zeroes or a negative stack.
    pub fn layers(&self) -> Option<[Option<u64>; 9]> {
        let file_cache = match (self.cached, self.shmem) {
            (Some(cache), Some(shared)) => Some(cache.checked_sub(shared)?),
            _ => None,
        };
        let mut layers = [
            None,
            self.page_tables,
            self.per_cpu,
            self.swap_cache,
            self.slab,
            self.shmem,
            file_cache,
            self.buffers,
            Some(self.free_bytes?),
        ];
        let residual = layers
            .iter()
            .flatten()
            .try_fold(self.total_bytes, |remaining, value| {
                remaining.checked_sub(*value)
            })?;
        layers[0] = Some(residual);
        Some(layers)
    }
}

pub fn parse_proc_meminfo(raw: &str) -> Result<MemInfo, SourceError> {
    let mut mem = MemInfo::default();
    let mut total = None;
    let mut available = None;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(value), Some("kB")) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Some(bytes) = value.parse::<u64>().ok().and_then(|v| v.checked_mul(1024)) else {
            continue;
        };
        match key {
            "MemTotal:" => total = Some(bytes),
            "MemFree:" => mem.free_bytes = Some(bytes),
            "MemAvailable:" => available = Some(bytes),
            "Buffers:" => mem.buffers = Some(bytes),
            "Cached:" => mem.cached = Some(bytes),
            "Shmem:" => mem.shmem = Some(bytes),
            "PageTables:" => mem.page_tables = Some(bytes),
            "Percpu:" => mem.per_cpu = Some(bytes),
            "SwapCached:" => mem.swap_cache = Some(bytes),
            "Slab:" => mem.slab = Some(bytes),
            "Committed_AS:" => mem.committed = Some(bytes),
            "Mapped:" => mem.mapped = Some(bytes),
            "Active:" => mem.active = Some(bytes),
            "Inactive:" => mem.inactive = Some(bytes),
            "SwapTotal:" => mem.swap_total_bytes = Some(bytes),
            "SwapFree:" => mem.swap_free_bytes = Some(bytes),
            _ => {}
        }
    }
    mem.total_bytes = total.ok_or_else(|| SourceError::Parse("missing MemTotal".into()))?;
    mem.available_bytes = available
        .unwrap_or_else(|| {
            mem.free_bytes
                .unwrap_or(0)
                .saturating_add(mem.buffers.unwrap_or(0))
                .saturating_add(mem.cached.unwrap_or(0))
        })
        .min(mem.total_bytes);
    Ok(mem)
}

pub fn parse_proc_loadavg(raw: &str) -> Result<LoadAvg, SourceError> {
    let cols: Vec<&str> = raw.split_whitespace().collect();
    if cols.len() < 3 {
        return Err(SourceError::Parse("incomplete /proc/loadavg".into()));
    }
    let parse_f = |s: &str| -> Result<f64, SourceError> {
        let v = s
            .parse::<f64>()
            .map_err(|_| SourceError::Parse(format!("invalid loadavg '{s}'")))?;
        if !v.is_finite() || v < 0.0 {
            return Err(SourceError::Parse(format!(
                "non-finite/negative loadavg '{s}'"
            )));
        }
        Ok(v)
    };
    Ok(LoadAvg {
        load1: parse_f(cols[0])?,
        load5: parse_f(cols[1])?,
        load15: parse_f(cols[2])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_no_swap_from_unavailable_and_invalid_readings() {
        let missing = parse_proc_meminfo("MemTotal: 1024 kB\n").unwrap();
        assert_eq!(missing.swap_used_bytes(), None);
        assert!(missing.layers().is_none());
        let mut mem =
            parse_proc_meminfo("MemTotal: 1024 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n").unwrap();
        assert_eq!(mem.swap_used_bytes(), Some(0));
        mem.swap_free_bytes = Some(100);
        assert_eq!(mem.swap_used_bytes(), None);
    }

    #[test]
    fn physical_stack_excludes_swap_and_overlapping_counters() {
        let mut mem = parse_proc_meminfo("MemTotal: 1000 kB\nMemFree: 200 kB\nBuffers: 10 kB\nCached: 250 kB\nShmem: 50 kB\nPageTables: 5 kB\nPercpu: 3 kB\nSwapCached: 2 kB\nSlab: 30 kB\nSReclaimable: 20 kB\nSwapTotal: 400 kB\nSwapFree: 30 kB\nCommitted_AS: 1500 kB\nActive: 600 kB\nInactive: 100 kB\nMapped: 5 kB").unwrap();
        assert_eq!(
            mem.layers().unwrap(),
            [500, 5, 3, 2, 30, 50, 200, 10, 200].map(|v| Some(v * 1024))
        );
        assert_eq!(mem.available_bytes, 460 * 1024);
        assert_eq!(mem.swap_used_bytes(), Some(370 * 1024));
        assert_eq!(
            [mem.committed, mem.active, mem.inactive, mem.mapped],
            [1500, 600, 100, 5].map(|v| Some(v * 1024))
        );
        mem.per_cpu = None;
        let layers = mem.layers().unwrap();
        assert_eq!(layers[2], None);
        assert_eq!(layers[0], Some(503 * 1024));
        mem.cached = Some(0);
        assert!(mem.layers().is_none());
        mem.cached = Some(u64::MAX);
        assert!(mem.layers().is_none());
    }

    #[test]
    fn parses_proc_files_accurately() {
        let stat = parse_proc_stat(
            "cpu  100 10 50 800 20 5 15 0\ncpu0 60 5 30 400 10 2 10 0\ncpu1 40 5 20 400 10 3 5 0\nintr 123\n",
        )
        .unwrap();
        assert_eq!(stat.total.total(), 1000);
        assert_eq!(stat.total.softirq, 15);
        assert_eq!(stat.per_cpu.len(), 2);
        assert_eq!(stat.per_cpu[0].0, "cpu0");

        let soft = parse_proc_softirqs(
            "                    CPU0       CPU1\n      NET_TX:         10         20\n      NET_RX:        100        250\n",
        )
        .unwrap();
        assert_eq!(soft.cpu_names, vec!["cpu0", "cpu1"]);
        assert_eq!(soft.net_rx, vec![100, 250]);
        assert_eq!(soft.net_tx, vec![10, 20]);

        let mem = parse_proc_meminfo(
            "MemTotal:       1048576 kB\nMemFree:         262144 kB\nMemAvailable:    524288 kB\nSwapTotal:        65536 kB\nSwapFree:         32768 kB\n",
        )
        .unwrap();
        assert_eq!(mem.total_bytes, 1024 * 1024 * 1024);
        assert_eq!(mem.available_bytes, 512 * 1024 * 1024);

        let load = parse_proc_loadavg("0.42 0.85 1.10 2/300 12345\n").unwrap();
        assert!((load.load1 - 0.42).abs() < 1e-9);
        assert!((load.load5 - 0.85).abs() < 1e-9);
        assert!((load.load15 - 1.10).abs() < 1e-9);
    }
}
