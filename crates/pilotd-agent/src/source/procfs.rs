use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::source::{parse_cap_eff_hex, ProcSource, SourceError};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub free_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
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
}

impl FsProcSource {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn read_file(&self, rel: &str) -> Result<String, SourceError> {
        let p = self.root.join(rel);
        fs::read_to_string(&p).map_err(|e| map_io_err(&p, e))
    }
}

fn map_io_err(path: &Path, err: std::io::Error) -> SourceError {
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

pub fn parse_proc_meminfo(raw: &str) -> Result<MemInfo, SourceError> {
    let mut total_kib: Option<u64> = None;
    let mut free_kib: Option<u64> = None;
    let mut avail_kib: Option<u64> = None;
    let mut buffers_kib: u64 = 0;
    let mut cached_kib: u64 = 0;
    let mut swap_total_kib: u64 = 0;
    let mut swap_free_kib: u64 = 0;

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => total_kib = Some(val),
            "MemFree:" => free_kib = Some(val),
            "MemAvailable:" => avail_kib = Some(val),
            "Buffers:" => buffers_kib = val,
            "Cached:" => cached_kib = val,
            "SwapTotal:" => swap_total_kib = val,
            "SwapFree:" => swap_free_kib = val,
            _ => {}
        }
    }

    let total = total_kib.ok_or_else(|| SourceError::Parse("missing MemTotal".into()))?;
    let free = free_kib.unwrap_or(0);
    let avail = avail_kib
        .unwrap_or_else(|| free.saturating_add(buffers_kib).saturating_add(cached_kib))
        .min(total);

    Ok(MemInfo {
        total_bytes: total.saturating_mul(1024),
        available_bytes: avail.saturating_mul(1024),
        free_bytes: free.saturating_mul(1024),
        swap_total_bytes: swap_total_kib.saturating_mul(1024),
        swap_free_bytes: swap_free_kib.saturating_mul(1024),
    })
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
