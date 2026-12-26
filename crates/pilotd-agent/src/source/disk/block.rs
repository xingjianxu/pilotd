use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::Path;

use pilotd_proto::disk_limits::{MAX_ITEMS, MAX_NAME_BYTES};
use pilotd_proto::v1::{DiskDevice, DiskResponse};

use super::mounts::display_path;
use super::{parse_device_number, read_attribute, read_number, DeviceNumber};

#[derive(Default)]
pub(super) struct BlockDevices {
    devices: BTreeMap<String, DiskDevice>,
    numbers: HashMap<DeviceNumber, String>,
    aliases: HashMap<Vec<u8>, String>,
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.chars().any(char::is_control)
}

fn excluded_device(name: &str) -> bool {
    ["loop", "zram", "ram", "nbd", "rbd"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|suffix| suffix.as_bytes().first())
            .is_some_and(u8::is_ascii_digit)
    })
}

pub(super) fn is_excluded_source(source: &[u8]) -> bool {
    source
        .strip_prefix(b"/dev/")
        .and_then(|name| std::str::from_utf8(name).ok())
        .is_some_and(excluded_device)
}

impl BlockDevices {
    pub fn contains(&self, name: &str) -> bool {
        self.devices.contains_key(name)
    }

    pub fn read(path: &Path, response: &mut DiskResponse) -> io::Result<Self> {
        let mut inventory = Self::default();
        for (index, entry) in fs::read_dir(path)?.enumerate() {
            if index == MAX_ITEMS {
                response.truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                response.partial = true;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                response.partial = true;
                continue;
            };
            if !valid_name(&name) {
                response.partial = true;
                continue;
            }
            if excluded_device(&name) {
                continue;
            }
            let path = entry.path();
            match read_device(&name, &path, response) {
                Ok(Some((number, device))) => {
                    inventory.numbers.insert(number, name.clone());
                    if let Ok(alias) = read_attribute(&path.join("dm/name")) {
                        let alias = alias.trim();
                        if valid_name(alias) {
                            inventory
                                .aliases
                                .insert(format!("/dev/mapper/{alias}").into_bytes(), name.clone());
                        }
                    }
                    inventory.devices.insert(name, device);
                }
                Ok(None) => {}
                Err(_) => response.partial = true,
            }
        }
        Ok(inventory)
    }

    pub fn lookup_number(&self, number: DeviceNumber) -> Option<&str> {
        self.numbers.get(&number).map(String::as_str)
    }

    pub fn lookup_source(&self, source: &[u8]) -> Option<&str> {
        if let Some(name) = self.aliases.get(source) {
            return Some(name);
        }
        let name = source
            .strip_prefix(b"/dev/")
            .and_then(|source| std::str::from_utf8(source).ok())?;
        if let Some((name, _)) = self.devices.get_key_value(name) {
            return Some(name);
        }
        // Sysfs escapes slashes in kernel names, such as cciss/c0d0.
        let escaped = name.replace('/', "!");
        self.devices
            .get_key_value(&escaped)
            .map(|(name, _)| name.as_str())
    }

    pub fn into_devices(self) -> impl Iterator<Item = DiskDevice> {
        self.devices.into_values()
    }
}

fn read_device(
    name: &str,
    path: &Path,
    response: &mut DiskResponse,
) -> io::Result<Option<(DeviceNumber, DiskDevice)>> {
    // SCSI peripheral type 5 includes virtual cloud-init CD-ROMs.
    if read_number(&path.join("device/type")).ok() == Some(5) {
        return Ok(None);
    }
    // Linux reports block device sizes in 512-byte units, independent of logical sector size.
    let size_bytes = read_number(&path.join("size"))?
        .checked_mul(512)
        .ok_or(io::ErrorKind::InvalidData)?;
    if size_bytes == 0 {
        return Ok(None);
    }
    let device_number = parse_device_number(read_attribute(&path.join("dev"))?.trim().as_bytes())
        .ok_or(io::ErrorKind::InvalidData)?;
    let partition = path.join("partition").try_exists()?;
    let mut parents = if partition {
        let target = fs::read_link(path)?;
        let parent = target
            .parent()
            .and_then(Path::file_name)
            .and_then(|value| value.to_str())
            .filter(|parent| valid_name(parent))
            .ok_or(io::ErrorKind::InvalidData)?;
        vec![parent.to_string()]
    } else {
        read_slaves(&path.join("slaves"), response)
    };
    parents.sort_unstable();
    parents.dedup();

    let kind = if partition {
        "part"
    } else if path.join("dm").try_exists()? {
        let uuid = read_attribute(&path.join("dm/uuid")).unwrap_or_default();
        if uuid.starts_with("LVM-") {
            "lvm"
        } else if uuid.starts_with("CRYPT-") {
            "crypt"
        } else {
            "dm"
        }
    } else if path.join("md").try_exists()? {
        "raid"
    } else {
        "disk"
    };
    let model = ["device/model", "device/name", "dm/name"]
        .iter()
        .find_map(|attribute| read_attribute(&path.join(attribute)).ok())
        .map(|model| display_path(model.trim().as_bytes()))
        .filter(|model| model.len() <= MAX_NAME_BYTES)
        .unwrap_or_default();
    Ok(Some((
        device_number,
        DiskDevice {
            name: name.to_string(),
            kind: kind.to_string(),
            model,
            parents,
            size_bytes,
        },
    )))
}

pub(super) fn read_slaves(path: &Path, response: &mut DiskResponse) -> Vec<String> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            response.partial = true;
            return Vec::new();
        }
    };
    let mut names = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index == MAX_ITEMS {
            response.truncated = true;
            break;
        }
        match entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
        {
            Some(name) if valid_name(&name) => names.push(name),
            _ => response.partial = true,
        }
    }
    names
}
