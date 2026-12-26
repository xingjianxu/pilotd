use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use pilotd_proto::disk_limits::MAX_ITEMS;
use pilotd_proto::v1::DiskResponse;

use super::block::{read_slaves, BlockDevices};
use super::{read_attribute, read_number};

pub(super) struct Filesystem {
    pub uuid: String,
    pub devices: Vec<String>,
}

#[derive(Default)]
pub(super) struct Index {
    by_uuid: BTreeMap<String, Filesystem>,
    by_device: HashMap<String, String>,
}

impl Index {
    pub fn read(root: &Path, response: &mut DiskResponse) -> Self {
        let mut index = Self::default();
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return index,
            Err(_) => {
                response.partial = true;
                return index;
            }
        };
        for (offset, entry) in entries.enumerate() {
            if offset == MAX_ITEMS {
                response.truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                response.partial = true;
                continue;
            };
            let Ok(uuid) = entry.file_name().into_string() else {
                continue;
            };
            if !is_uuid(&uuid) {
                continue;
            }
            let mut devices = read_slaves(&entry.path().join("devices"), response);
            devices.sort_unstable();
            devices.dedup();
            for device in &devices {
                index.by_device.insert(device.clone(), uuid.clone());
            }
            index
                .by_uuid
                .insert(uuid.clone(), Filesystem { uuid, devices });
        }
        index
    }

    pub fn lookup_source(&self, block: &BlockDevices, source: &[u8]) -> Option<&Filesystem> {
        let name = block.lookup_source(source)?;
        self.by_device
            .get(name)
            .and_then(|uuid| self.lookup_uuid(uuid))
    }

    pub fn lookup_uuid(&self, uuid: &str) -> Option<&Filesystem> {
        self.by_uuid.get(uuid)
    }
}

fn is_uuid(name: &str) -> bool {
    name.len() == 36
        && name.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

pub(super) fn read_uuid(mount: &File) -> io::Result<String> {
    // Before reopening this verified O_PATH descriptor, check that it refers to a directory.
    let mount = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", mount.as_raw_fd()))?;
    // The kernel UAPI's btrfs_ioctl_fs_info_args is 1 KiB and starts with two u64s and the FSID.
    const FS_INFO: libc::Ioctl = libc::_IOR::<[u64; 128]>(0x94, 31);
    let mut info = [0u64; 128];
    // The input flags are zero and the ioctl can write the entire buffer.
    if unsafe { libc::ioctl(mount.as_raw_fd(), FS_INFO, info.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut uuid = String::with_capacity(36);
    for (index, byte) in info[2..4]
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .enumerate()
    {
        if matches!(index, 4 | 6 | 8 | 10) {
            uuid.push('-');
        }
        let _ = write!(&mut uuid, "{byte:02x}");
    }
    Ok(uuid)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Quota {
    Available { referenced: u64, exclusive: u64 },
    Disabled,
    Simple,
    Inconsistent,
    Unavailable,
    PermissionDenied,
}

impl Quota {
    pub fn fields(self) -> (&'static str, Option<u64>, Option<u64>) {
        match self {
            Self::Available {
                referenced,
                exclusive,
            } => ("ok", Some(referenced), Some(exclusive)),
            Self::Disabled => ("disabled", None, None),
            Self::Simple => ("simple", None, None),
            Self::Inconsistent => ("inconsistent", None, None),
            Self::Unavailable => ("unavailable", None, None),
            Self::PermissionDenied => ("permission_denied", None, None),
        }
    }
}

pub(super) fn read_quota(filesystem: &Path, subvolume_id: u64) -> Quota {
    match read_quota_inner(filesystem, subvolume_id) {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Quota::PermissionDenied,
        Err(_) => Quota::Unavailable,
    }
}

fn read_quota_inner(filesystem: &Path, subvolume_id: u64) -> io::Result<Quota> {
    let qgroups = filesystem.join("qgroups");
    match read_attribute(&qgroups.join("enabled")) {
        Ok(enabled) if enabled.trim() == "1" => {}
        Ok(enabled) if enabled.trim() == "0" => return Ok(Quota::Disabled),
        Err(error) if error.kind() == io::ErrorKind::NotFound && filesystem.is_dir() => {
            return Ok(Quota::Disabled);
        }
        Err(error) => return Err(error),
        _ => return Ok(Quota::Unavailable),
    }
    match read_attribute(&qgroups.join("mode")) {
        Ok(mode) if mode.trim() == "squota" => return Ok(Quota::Simple),
        Ok(mode) if mode.trim() == "qgroup" => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Older kernels lack the mode attribute. The per-filesystem feature reports squota.
            if filesystem.join("features/simple_quota").try_exists()? {
                return Ok(Quota::Simple);
            }
        }
        Err(error) => return Err(error),
        _ => return Ok(Quota::Unavailable),
    }
    let inconsistent = qgroups.join("inconsistent");
    if read_number(&inconsistent)? != 0 {
        return Ok(Quota::Inconsistent);
    }
    let subvolume = qgroups.join(format!("0_{subvolume_id}"));
    let referenced = read_number(&subvolume.join("referenced"))?;
    let exclusive = read_number(&subvolume.join("exclusive"))?;
    // Each sysfs read is independent. Avoid returning impossible pairs or a rescan's counts.
    if exclusive > referenced || read_number(&inconsistent)? != 0 {
        return Ok(Quota::Inconsistent);
    }
    Ok(Quota::Available {
        referenced,
        exclusive,
    })
}
