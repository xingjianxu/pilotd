use super::{fs, io, read, text, Instant, Path, Scan};
use pilotd_proto::hardware_limits::{MAX_NICS, MAX_PCI, MAX_USB};
use pilotd_proto::v1::{HardwareNic, HardwarePci, HardwareUsb};
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

fn link_name(path: &Path) -> String {
    fs::read_link(path)
        .ok()
        .and_then(|p| p.file_name()?.to_str().map(text))
        .unwrap_or_default()
}

fn hex(value: &str, size: usize) -> String {
    let raw = value.strip_prefix("0x").unwrap_or(value);
    if raw.len() == size && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        raw.to_ascii_lowercase()
    } else {
        String::new()
    }
}

fn property(data: &str, key: &str) -> String {
    data.lines()
        .find_map(|line| {
            line.strip_prefix("E:")?
                .strip_prefix(key)?
                .strip_prefix('=')
                .map(text)
        })
        .unwrap_or_default()
}

impl Scan<'_> {
    fn entries(&mut self, source: &str, path: &Path, max: usize) -> Vec<String> {
        let mut names = Vec::new();
        let dir = match fs::read_dir(path) {
            Ok(dir) => dir,
            Err(e) => {
                self.error(source, e);
                return names;
            }
        };
        for entry in dir.take(max + 1) {
            let Some(name) = entry.ok().and_then(|e| e.file_name().into_string().ok()) else {
                self.warn(source, "partial");
                continue;
            };
            if text(&name) != name {
                self.warn(source, "partial");
                continue;
            }
            names.push(name);
        }
        names.sort();
        if names.len() > max {
            self.warn(source, "truncated");
            names.truncate(max);
        }
        names
    }

    fn properties(&self, id: &str) -> String {
        self.udev
            .and_then(|dir| read(&dir.join(id), 64 * 1024).ok())
            .and_then(|data| String::from_utf8(data).ok())
            .unwrap_or_default()
    }

    fn stop(&mut self, source: &str, len: usize, max: usize) -> bool {
        if len >= max || Instant::now() >= self.deadline {
            self.warn(source, "truncated");
            return true;
        }
        false
    }

    pub(super) fn pci(&mut self) -> Vec<HardwarePci> {
        let root = self.sys.join("bus/pci/devices");
        let mut rows = Vec::new();
        for address in self.entries("pci", &root, MAX_PCI) {
            if self.stop("pci", rows.len(), MAX_PCI) {
                break;
            }
            let path = root.join(&address);
            let vendor_id = hex(&self.attr("pci", &path, "vendor"), 4);
            let device_id = hex(&self.attr("pci", &path, "device"), 4);
            if vendor_id.is_empty() || device_id.is_empty() {
                self.warn("pci", "partial");
                continue;
            }
            let props = self.properties(&format!("+pci:{address}"));
            let mut class_name = property(&props, "ID_PCI_SUBCLASS_FROM_DATABASE");
            if class_name.is_empty() {
                class_name = property(&props, "ID_PCI_CLASS_FROM_DATABASE");
            }
            rows.push(HardwarePci {
                address,
                vendor_id,
                device_id,
                class_name,
                class_code: hex(&self.attr("pci", &path, "class"), 6),
                vendor: property(&props, "ID_VENDOR_FROM_DATABASE"),
                model: property(&props, "ID_MODEL_FROM_DATABASE"),
                driver: link_name(&path.join("driver")),
                serial: self.serial("pci", &path, "serial_number"),
            });
        }
        rows
    }

    pub(super) fn usb(&mut self) -> Vec<HardwareUsb> {
        let root = self.sys.join("bus/usb/devices");
        let names = self.entries("usb", &root, MAX_USB * 8);
        let mut interfaces = BTreeMap::<&str, BTreeSet<String>>::new();
        for name in &names {
            if let Some((parent, _)) = name.split_once(':') {
                let driver = link_name(&root.join(name).join("driver"));
                if !driver.is_empty() {
                    interfaces.entry(parent).or_default().insert(driver);
                }
            }
        }
        let mut rows = Vec::new();
        for name in names.iter().filter(|n| !n.contains(':')) {
            if self.stop("usb", rows.len(), MAX_USB) {
                break;
            }
            let path = root.join(name);
            let vendor_id = hex(&self.attr("usb", &path, "idVendor"), 4);
            let product_id = hex(&self.attr("usb", &path, "idProduct"), 4);
            if vendor_id.is_empty() || product_id.is_empty() {
                self.warn("usb", "partial");
                continue;
            }
            let mut manufacturer = self.attr("usb", &path, "manufacturer");
            let mut product = self.attr("usb", &path, "product");
            if manufacturer.is_empty() || product.is_empty() {
                let dev = self.attr("usb", &path, "dev");
                if dev
                    .split_once(':')
                    .is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())
                {
                    let props = self.properties(&format!("c{dev}"));
                    if manufacturer.is_empty() {
                        manufacturer = property(&props, "ID_VENDOR_FROM_DATABASE");
                    }
                    if product.is_empty() {
                        product = property(&props, "ID_MODEL_FROM_DATABASE");
                    }
                }
            }
            let parent = name.strip_prefix("usb").map(|bus| format!("{bus}-0"));
            let drivers = interfaces
                .remove(parent.as_deref().unwrap_or(name))
                .map(|set| text(&set.into_iter().collect::<Vec<_>>().join(", ")))
                .unwrap_or_default();
            rows.push(HardwareUsb {
                port: name.clone(),
                vendor_id,
                product_id,
                manufacturer,
                product,
                drivers,
                speed_mbps: self.attr("usb", &path, "speed"),
                serial: self.serial("usb", &path, "serial"),
            });
        }
        rows
    }

    pub(super) fn nics(&mut self, pci: &[HardwarePci], usb: &[HardwareUsb]) -> Vec<HardwareNic> {
        let root = self.sys.join("class/net");
        let mut rows = Vec::new();
        let socket = self.udev.and_then(|_| {
            // SAFETY: a fresh unbound datagram socket for local ioctls only.
            let fd =
                unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
            if fd < 0 {
                self.error("nics", io::Error::last_os_error());
                return None;
            }
            // SAFETY: we own this newly created nonnegative descriptor.
            Some(unsafe { OwnedFd::from_raw_fd(fd) })
        });
        for name in self.entries("nics", &root, 4096) {
            if self.stop("nics", rows.len(), MAX_NICS) {
                break;
            }
            let path = root.join(&name);
            let device = path.join("device");
            let target = match fs::canonicalize(&device) {
                Ok(target) => target,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    self.error("nics", e);
                    continue;
                }
            };
            // Resolve the nearest bus device, including nested virtio and USB interfaces.
            let mut bus = link_name(&device);
            let mut model = String::new();
            for part in target.iter().rev().filter_map(|c| c.to_str()) {
                if let Some(row) = pci.iter().find(|p| p.address == part) {
                    bus = row.address.clone();
                    model = if row.model.is_empty() {
                        format!("{}:{}", row.vendor_id, row.device_id)
                    } else {
                        row.model.clone()
                    };
                    break;
                }
                let port = part.split_once(':').map_or(part, |(s, _)| s);
                if let Some(row) = usb.iter().find(|u| u.port == port) {
                    bus = row.port.clone();
                    model = if row.product.is_empty() {
                        format!("{}:{}", row.vendor_id, row.product_id)
                    } else {
                        row.product.clone()
                    };
                    break;
                }
            }
            let mut row = HardwareNic {
                driver: link_name(&device.join("driver")),
                name,
                bus,
                model,
                ..Default::default()
            };
            if self.identifiers {
                row.mac =
                    super::super::netlink::parse_mac_str(&self.attr("nics", &path, "address"));
            }
            if let Some(socket) = &socket {
                if let Err(e) = driver_info(socket, &mut row) {
                    if e.raw_os_error() != Some(libc::EOPNOTSUPP) {
                        self.error("nics", e);
                    }
                }
            }
            // systemd net_id can put a permanent MAC directly into the
            // interface name (e.g. enx001122334455), even after an address change.
            if !self.identifiers && mac_named_interface(&row.name) {
                row.name = self
                    .attr("nics", &path, "ifindex")
                    .parse::<u32>()
                    .map(|index| format!("ifindex {index}"))
                    .unwrap_or_else(|_| format!("NIC {}", rows.len() + 1));
            }
            if row.driver.is_empty() {
                self.warn("nics", "partial");
            }
            rows.push(row);
        }
        rows
    }
}

fn mac_named_interface(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 15 && bytes[2] == b'x' && bytes[3..].iter().all(u8::is_ascii_hexdigit)
}

// Linux UAPI <linux/ethtool.h> struct ethtool_drvinfo. Keep all reserved
// fields zeroed, including the trailing five u32 statistics lengths.
#[repr(C)]
#[derive(Default)]
struct DriverInfo {
    cmd: u32,
    driver: [u8; 32],
    version: [u8; 32],
    firmware: [u8; 32],
    bus: [u8; 32],
    rom: [u8; 32],
    reserved: [u8; 12],
    lengths: [u32; 5],
}

fn driver_info(socket: &OwnedFd, row: &mut HardwareNic) -> io::Result<()> {
    if row.name.len() >= libc::IFNAMSIZ {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    const ETHTOOL_GDRVINFO: u32 = 3;
    let mut info = DriverInfo {
        cmd: ETHTOOL_GDRVINFO,
        ..Default::default()
    };
    // SAFETY: an all-zero ifreq has an empty interface name and null data pointer.
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    for (dst, byte) in req.ifr_name.iter_mut().zip(row.name.bytes()) {
        *dst = byte as libc::c_char;
    }
    req.ifr_ifru.ifru_data = std::ptr::from_mut(&mut info).cast();
    // SAFETY: the name is NUL-terminated and both request and writable result
    // are live for the synchronous read-only ioctl.
    if unsafe { libc::ioctl(socket.as_raw_fd(), libc::SIOCETHTOOL, &mut req) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let field = |bytes: &[u8]| {
        text(&String::from_utf8_lossy(
            bytes.split(|b| *b == 0).next().unwrap_or_default(),
        ))
    };
    let driver = field(&info.driver);
    if !driver.is_empty() {
        row.driver = driver;
    }
    row.driver_version = field(&info.version);
    row.firmware = field(&info.firmware);
    if row.bus.is_empty() {
        row.bus = field(&info.bus);
    }
    Ok(())
}
