use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::SourceError;

const MAX_BLOCK_ENTRIES: usize = 512;
const MAX_DISKS: usize = 16;

/// An inventory of readable whole block devices with a nonzero capacity.
#[derive(Debug, Default)]
pub struct DiskIoSnapshot {
    pub(crate) disks: Vec<DiskIoReading>,
    pub(crate) incomplete: bool,
    pub(crate) truncated: bool,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DiskKey {
    pub name: String,
    pub major: u32,
    pub minor: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DiskIdentity {
    sysfs_dev: u64,
    sysfs_inode: u64,
    diskseq: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct DiskIoReading {
    pub key: DiskKey,
    pub identity: DiskIdentity,
    pub counters: DiskIoCounters,
}

#[derive(Debug)]
pub(crate) struct DiskIoCounters {
    pub reads: u64,
    pub read_sectors: u64,
    pub read_ms: u64,
    pub writes: u64,
    pub write_sectors: u64,
    pub write_ms: u64,
    pub in_flight: u64,
    pub busy_ms: u64,
    pub weighted_ms: u64,
}

pub(super) fn read_snapshot(block: &Path) -> Result<DiskIoSnapshot, SourceError> {
    // /sys/block lists whole devices. Its partition directories are nested under
    // individual devices and therefore never enter this inventory.
    let entries = match fs::read_dir(block) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SourceError::Unavailable(format!(
                "{}: {err}",
                block.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return Err(SourceError::PermissionDenied(format!(
                "{}: {err}",
                block.display()
            )));
        }
        Err(err) => return Err(err.into()),
    };

    let mut snapshot = DiskIoSnapshot::default();
    let mut paths = Vec::new();
    for (index, entry) in entries.take(MAX_BLOCK_ENTRIES + 1).enumerate() {
        if index == MAX_BLOCK_ENTRIES {
            snapshot.truncated = true;
            break;
        }
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(_) => snapshot.incomplete = true,
        }
    }

    paths.sort_unstable_by(|a, b| low_priority(a).cmp(&low_priority(b)).then_with(|| a.cmp(b)));
    for path in paths {
        match read_disk(&path) {
            Ok(Some(reading)) if snapshot.disks.len() < MAX_DISKS => snapshot.disks.push(reading),
            Ok(Some(_)) => {
                snapshot.truncated = true;
                break;
            }
            Ok(None) => {}
            Err(_) => snapshot.incomplete = true,
        }
    }
    Ok(snapshot)
}

fn low_priority(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            ["loop", "ram", "zram"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
}

fn read_disk(path: &Path) -> io::Result<Option<DiskIoReading>> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(io::Error::other("invalid block device name"));
    };
    // Ignore unconfigured loop/NBD devices and drives with no medium.
    if number::<u64>(&fs::read_to_string(path.join("size"))?)? == 0 {
        return Ok(None);
    }

    let identity = read_identity(path)?;
    let dev = fs::read_to_string(path.join("dev"))?;
    let (major, minor) = dev
        .trim()
        .split_once(':')
        .ok_or_else(|| io::Error::other("invalid block device number"))?;
    let stat = fs::read_to_string(path.join("stat"))?;
    let counters = parse_stat(&stat)?;
    if read_identity(path)? != identity {
        return Err(io::Error::other("block device changed during sampling"));
    }
    Ok(Some(DiskIoReading {
        key: DiskKey {
            name: name.into(),
            major: number(major)?,
            minor: number(minor)?,
        },
        identity,
        counters,
    }))
}

fn read_identity(path: &Path) -> io::Result<DiskIdentity> {
    let metadata = fs::metadata(path)?;
    let diskseq = match fs::read_to_string(path.join("diskseq")) {
        Ok(value) => Some(number(&value)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    Ok(DiskIdentity {
        sysfs_dev: metadata.dev(),
        sysfs_inode: metadata.ino(),
        diskseq,
    })
}

fn parse_stat(stat: &str) -> io::Result<DiskIoCounters> {
    // Linux exposes 11 base fields, followed by optional discard/flush counters.
    let mut fields = [0; 11];
    let mut raw = stat.split_ascii_whitespace();
    for field in &mut fields {
        *field = number(
            raw.next()
                .ok_or_else(|| io::Error::other("incomplete block stat"))?,
        )?;
    }
    let [reads, _, read_sectors, read_ms, writes, _, write_sectors, write_ms, in_flight, busy_ms, weighted_ms] =
        fields;
    Ok(DiskIoCounters {
        reads,
        read_sectors,
        read_ms,
        writes,
        write_sectors,
        write_ms,
        in_flight,
        busy_ms,
        weighted_ms,
    })
}

fn number<T: std::str::FromStr>(raw: &str) -> io::Result<T> {
    raw.trim()
        .parse()
        .map_err(|_| io::Error::other("invalid number in block statistics"))
}
