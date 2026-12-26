//! Bounded, read-only Linux storage snapshots.
mod block;
mod btrfs;
mod mounts;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use pilotd_proto::disk_limits::{MAX_PATH_BYTES, MAX_RESPONSE_BYTES};
use pilotd_proto::v1::{DiskFilesystem, DiskResponse, DiskSubvolume};
use prost::Message;

use self::block::BlockDevices;
use self::mounts::{display_path, read_mounts, read_usage, Mount, VisibleMounts};

type DeviceNumber = (u32, u32);
const MAX_ATTRIBUTE_BYTES: usize = 4096;

pub fn read_snapshot(request_id: u64, now_secs: i64) -> DiskResponse {
    read_snapshot_at(Path::new("/proc"), Path::new("/sys"), request_id, now_secs)
}

fn read_snapshot_at(
    proc_root: &Path,
    sys_root: &Path,
    request_id: u64,
    now_secs: i64,
) -> DiskResponse {
    let mut response = DiskResponse {
        request_id,
        collected_at_secs: now_secs,
        ..Default::default()
    };

    let devices = BlockDevices::read(&sys_root.join("class/block"), &mut response);
    let host = read_mounts(&proc_root.join("1/mountinfo"), &mut response);
    let own = read_mounts(&proc_root.join("self/mountinfo"), &mut response);
    if let (Err(device_error), Err(host_error), Err(own_error)) = (&devices, &host, &own) {
        response.error = if [device_error, host_error, own_error]
            .iter()
            .any(|error| error.kind() == io::ErrorKind::PermissionDenied)
        {
            "permission_denied"
        } else {
            "failed"
        }
        .into();
        return response;
    }
    response.partial |= devices.is_err() || host.is_err() || own.is_err();
    let use_own = host.is_err();
    let devices = devices.unwrap_or_default();
    let own = own.unwrap_or_default();
    let visible = VisibleMounts::new(&own);
    let btrfs_root = sys_root.join("fs/btrfs");
    let btrfs = btrfs::Index::read(&btrfs_root, &mut response);
    let mut filesystems = BTreeMap::<String, Filesystem>::new();

    for mount in host.as_deref().unwrap_or(&own) {
        // With only the Agent's namespace available, omit directory and file bind mounts.
        if use_own
            && mount.root.as_slice()
                != mount
                    .subvolume
                    .as_ref()
                    .map_or(b"/".as_slice(), |subvolume| &subvolume.path)
        {
            continue;
        }
        let point = display_path(&mount.point);
        if point.len() > MAX_PATH_BYTES {
            response.truncated = true;
            continue;
        }
        let mut opened = None;
        let Some(identity) = identify(
            mount,
            &devices,
            &btrfs,
            &visible,
            &mut opened,
            &mut response,
        ) else {
            continue;
        };
        let filesystem = filesystems
            .entry(identity.id.clone())
            .or_insert_with(|| Filesystem::new(identity, &mount.fs_type));
        filesystem.mount_points.insert(point.clone());
        if filesystem.data.total_bytes.is_none() {
            if let Some(usage) = opened
                .or_else(|| visible.open(mount).ok())
                .and_then(|file| read_usage(&file).ok())
            {
                filesystem.data.total_bytes = Some(usage.total);
                filesystem.data.used_bytes = Some(usage.used);
                filesystem.data.available_bytes = Some(usage.available);
            }
        }
        if let Some(subvolume) = &mount.subvolume {
            let path = display_path(&subvolume.path);
            if path.len() > MAX_PATH_BYTES {
                response.truncated = true;
                continue;
            }
            let (subvolume, points) =
                filesystem
                    .subvolumes
                    .entry(subvolume.id)
                    .or_insert_with(|| {
                        let quota = filesystem
                            .uuid
                            .as_deref()
                            .map_or(btrfs::Quota::Unavailable, |uuid| {
                                btrfs::read_quota(&btrfs_root.join(uuid), subvolume.id)
                            });
                        let (status, referenced_bytes, exclusive_bytes) = quota.fields();
                        (
                            DiskSubvolume {
                                filesystem_id: filesystem.data.id.clone(),
                                subvol_id: subvolume.id,
                                path,
                                quota_status: status.into(),
                                referenced_bytes,
                                exclusive_bytes,
                                ..Default::default()
                            },
                            BTreeSet::new(),
                        )
                    });
            points.insert(point);
            if subvolume.quota_status == "permission_denied" {
                response.partial = true;
            }
        } else if mount.fs_type == "btrfs" {
            response.partial = true;
        }
    }

    // Preserve referential integrity from subvolumes to returned filesystems when truncating.
    // Truncation and missing usage can still set both boolean fields below.
    let mut remaining = MAX_RESPONSE_BYTES - response.encoded_len() - 4;
    for device in devices.into_devices() {
        if !charge(&mut remaining, &device, &mut response.truncated) {
            break;
        }
        response.devices.push(device);
    }
    let mut subvolumes = Vec::new();
    for mut filesystem in filesystems.into_values() {
        response.partial |= filesystem.data.total_bytes.is_none();
        filesystem.data.mount_points = filesystem.mount_points.into_iter().collect();
        if !charge(&mut remaining, &filesystem.data, &mut response.truncated) {
            break;
        }
        response.filesystems.push(filesystem.data);
        subvolumes.extend(filesystem.subvolumes.into_values());
    }
    for (mut subvolume, points) in subvolumes {
        subvolume.mount_points = points.into_iter().collect();
        if !charge(&mut remaining, &subvolume, &mut response.truncated) {
            break;
        }
        response.subvolumes.push(subvolume);
    }
    response
}

fn charge(remaining: &mut usize, item: &impl Message, truncated: &mut bool) -> bool {
    // Response repeated fields have single-byte tags followed by a length-delimited message.
    let payload_len = item.encoded_len();
    let needed = 1 + prost::length_delimiter_len(payload_len) + payload_len;
    if let Some(after) = remaining.checked_sub(needed) {
        *remaining = after;
        true
    } else {
        *truncated = true;
        false
    }
}

struct Identity {
    id: String,
    devices: Vec<String>,
    uuid: Option<String>,
}

struct Filesystem {
    data: DiskFilesystem,
    uuid: Option<String>,
    mount_points: BTreeSet<String>,
    subvolumes: BTreeMap<u64, (DiskSubvolume, BTreeSet<String>)>,
}

impl Filesystem {
    fn new(identity: Identity, fs_type: &str) -> Self {
        Self {
            data: DiskFilesystem {
                id: identity.id,
                fs_type: fs_type.into(),
                devices: identity.devices,
                ..Default::default()
            },
            uuid: identity.uuid,
            mount_points: BTreeSet::new(),
            subvolumes: BTreeMap::new(),
        }
    }
}

fn identify(
    mount: &Mount,
    block: &BlockDevices,
    btrfs: &btrfs::Index,
    visible: &VisibleMounts<'_>,
    opened: &mut Option<File>,
    response: &mut DiskResponse,
) -> Option<Identity> {
    if mount.fs_type != "btrfs" {
        let mut name = block.lookup_number(mount.device);
        if name.is_none() && mount.fs_type == "fuseblk" {
            name = block.lookup_source(&mount.source);
        }
        let name = name?;
        return Some(Identity {
            id: format!("{}:{}:{}", mount.device.0, mount.device.1, mount.fs_type),
            devices: vec![name.into()],
            uuid: None,
        });
    }
    let source_device = block.lookup_source(&mount.source);
    let filesystem = btrfs.lookup_source(block, &mount.source);
    let uuid = if let Some(filesystem) = filesystem {
        Some(filesystem.uuid.clone())
    } else {
        // Sandboxed Agents may not see /dev aliases. FS_INFO reads the ID from the mounted FS.
        *opened = visible.open(mount).ok();
        opened.as_ref().and_then(|file| btrfs::read_uuid(file).ok())
    };
    let filesystem =
        filesystem.or_else(|| uuid.as_deref().and_then(|uuid| btrfs.lookup_uuid(uuid)));
    let devices = match filesystem {
        Some(filesystem) => filesystem
            .devices
            .iter()
            .filter(|name| block.contains(name))
            .cloned()
            .collect::<Vec<_>>(),
        None => source_device.into_iter().map(ToOwned::to_owned).collect(),
    };
    if devices.is_empty() {
        // A loop-backed Btrfs image is outside the local disk inventory.
        if !block::is_excluded_source(&mount.source) {
            response.partial = true;
        }
        return None;
    }
    if uuid.is_none() {
        response.partial = true;
    }
    let id = format!("btrfs:{}", uuid.as_ref().unwrap_or(&devices[0]));
    Some(Identity { id, devices, uuid })
}

fn read_attribute(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    File::open(path)?
        .take(MAX_ATTRIBUTE_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_ATTRIBUTE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

fn read_number(path: &Path) -> io::Result<u64> {
    parse_number(read_attribute(path)?.trim().as_bytes())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn parse_number(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn parse_device_number(bytes: &[u8]) -> Option<DeviceNumber> {
    let device = std::str::from_utf8(bytes).ok()?;
    let (major, minor) = device.split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

#[cfg(test)]
mod tests;
