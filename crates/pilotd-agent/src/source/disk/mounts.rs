use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use pilotd_proto::disk_limits::{MAX_ITEMS, MAX_PATH_BYTES};
use pilotd_proto::v1::DiskResponse;

use super::{parse_device_number, parse_number, DeviceNumber};

const MAX_MOUNTINFO_BYTES: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Subvolume {
    pub id: u64,
    pub path: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct Mount {
    id: u64,
    parent: u64,
    pub device: DeviceNumber,
    pub root: Vec<u8>,
    pub point: Vec<u8>,
    pub fs_type: String,
    pub source: Vec<u8>,
    pub subvolume: Option<Subvolume>,
}

fn unescape(mut field: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(field.len().min(MAX_PATH_BYTES));
    while let Some((&byte, rest)) = field.split_first() {
        field = rest;
        if byte == b'\\' {
            let [a, b, c, remainder @ ..] = field else {
                return None;
            };
            let [a, b, c] = [*a, *b, *c].map(|digit| digit.wrapping_sub(b'0'));
            if a > 3 || b > 7 || c > 7 {
                return None;
            }
            output.push(a * 64 + b * 8 + c);
            field = remainder;
        } else {
            output.push(byte);
        }
        if output.len() > MAX_PATH_BYTES {
            return None;
        }
    }
    (!output.contains(&0)).then_some(output)
}

pub(super) fn display_path(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => text.push_str("\\\\"),
                c if c.is_control() => text.extend(c.escape_default()),
                c => text.push(c),
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(text, "\\x{byte:02x}");
        }
    }
    text
}

fn absolute_path(field: &[u8]) -> Option<Vec<u8>> {
    let path = unescape(field)?;
    (path.starts_with(b"/")
        && !path
            .split(|b| *b == b'/')
            .any(|part| part == b"." || part == b".."))
    .then_some(path)
}

fn subvolume(options: &[u8]) -> Option<Subvolume> {
    // The kernel emits subvol last. Older kernels leave its commas unescaped.
    let (metadata, path) = options
        .windows(b",subvol=".len())
        .position(|field| field == b",subvol=")
        .map(|index| (&options[..index], &options[index + b",subvol=".len()..]))?;
    let id = metadata
        .split(|byte| *byte == b',')
        .next_back()?
        .strip_prefix(b"subvolid=")
        .and_then(parse_number)?;
    (id != 0).then_some(Subvolume {
        id,
        path: absolute_path(path)?,
    })
}

pub(super) fn parse_mount(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|byte| *byte == b' ');
    let id = parse_number(fields.next()?)?;
    let parent = parse_number(fields.next()?)?;
    let device = parse_device_number(fields.next()?)?;
    // Pseudo filesystems such as nsfs can have a root of the form net:[inode].
    let root = unescape(fields.next()?)?;
    let point = absolute_path(fields.next()?)?;
    fields.next()?; // mount flags
    fields.find(|field| *field == b"-")?;
    let fs_type = std::str::from_utf8(fields.next()?).ok()?;
    if fs_type.is_empty() || fs_type.len() > 255 || !fs_type.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let source = unescape(fields.next()?)?;
    let options = fields.next()?;
    let subvolume = (fs_type == "btrfs").then(|| subvolume(options)).flatten();
    Some(Mount {
        id,
        parent,
        device,
        root,
        point,
        fs_type: fs_type.to_string(),
        source,
        subvolume,
    })
}

pub(super) fn read_mounts(path: &Path, response: &mut DiskResponse) -> io::Result<Vec<Mount>> {
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX_MOUNTINFO_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX_MOUNTINFO_BYTES {
        response.truncated = true;
        data.truncate(MAX_MOUNTINFO_BYTES);
        data.truncate(data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
    }
    let mut mounts = Vec::new();
    for line in data
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if mounts.len() == MAX_ITEMS {
            response.truncated = true;
            break;
        }
        if let Some(mount) = parse_mount(line) {
            mounts.push(mount);
        } else {
            response.partial = true;
        }
    }
    hide_covered_mounts(&mut mounts);
    Ok(mounts)
}

fn hide_covered_mounts(mounts: &mut Vec<Mount>) {
    let index: HashMap<_, _> = mounts.iter().map(|mount| (mount.id, mount)).collect();
    let covered: HashSet<_> = mounts
        .iter()
        .filter_map(|mount| {
            let parent = index.get(&mount.parent)?;
            (parent.id != mount.id && parent.point == mount.point).then_some(parent.id)
        })
        .collect();
    if covered.is_empty() {
        return;
    }
    let mut hidden = covered.clone();
    for mount in mounts.iter().filter(|mount| !covered.contains(&mount.id)) {
        let mut child = mount;
        for _ in 0..mounts.len() {
            let Some(parent) = index.get(&child.parent) else {
                break;
            };
            if parent.id == child.id {
                break;
            }
            // A replacement at the same path can sit directly on the covered mount.
            if child.point != parent.point && covered.contains(&parent.id) {
                hidden.insert(mount.id);
                break;
            }
            child = parent;
        }
    }
    mounts.retain(|mount| !hidden.contains(&mount.id));
}

pub(super) struct VisibleMounts<'a>(HashMap<&'a [u8], &'a Mount>);

impl<'a> VisibleMounts<'a> {
    pub fn new(mounts: &'a [Mount]) -> Self {
        Self(
            mounts
                .iter()
                .map(|mount| (mount.point.as_slice(), mount))
                .collect(),
        )
    }

    pub fn open(&self, mount: &Mount) -> io::Result<File> {
        let visible = self
            .0
            .get(mount.point.as_slice())
            .filter(|other| {
                other.device == mount.device
                    && other.root == mount.root
                    && other.fs_type == mount.fs_type
                    && other.subvolume.as_ref().map(|sub| sub.id)
                        == mount.subvolume.as_ref().map(|sub| sub.id)
            })
            .ok_or(io::ErrorKind::NotFound)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(Path::new(std::ffi::OsStr::from_bytes(&mount.point)))?;
        // Use the opened file's mount ID to catch overmounts and mount table races.
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        let mount_id = info
            .lines()
            .find_map(|line| line.strip_prefix("mnt_id:"))
            .and_then(|id| id.trim().parse::<u64>().ok());
        if mount_id != Some(visible.id) {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(file)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Usage {
    pub total: u64,
    pub used: u64,
    pub available: u64,
}

impl Usage {
    pub fn from_blocks(block_size: u64, blocks: u64, free: u64, available: u64) -> Option<Self> {
        if block_size == 0 || available > free {
            return None;
        }
        Some(Self {
            total: blocks.checked_mul(block_size)?,
            used: blocks.checked_sub(free)?.checked_mul(block_size)?,
            available: available.checked_mul(block_size)?,
        })
    }
}

#[allow(clippy::unnecessary_cast)]
pub(super) fn read_usage(file: &File) -> io::Result<Usage> {
    let mut buf = MaybeUninit::<libc::statvfs>::uninit();
    // fstatvfs initializes the output on success and accepts Linux O_PATH descriptors.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), buf.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let buf = unsafe { buf.assume_init() };
    let block_size = if buf.f_frsize == 0 {
        buf.f_bsize
    } else {
        buf.f_frsize
    };
    Usage::from_blocks(
        block_size as u64,
        buf.f_blocks as u64,
        buf.f_bfree as u64,
        buf.f_bavail as u64,
    )
    .ok_or_else(|| io::ErrorKind::InvalidData.into())
}
