//! Local-only hardware inventory. No persistent state or periodic scans.
mod devices;
mod memory;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pilotd_proto::hardware_limits::{MAX_RESPONSE_BYTES, MAX_TEXT};
use pilotd_proto::v1::{HardwareAssetsResponse as Assets, HardwareSystem};
use prost::Message;

use crate::config::PolicyConfig;

pub(crate) struct Scanner {
    proc_root: PathBuf,
    sys: PathBuf,
    last: Mutex<Option<Instant>>,
}

impl Scanner {
    pub(crate) fn new(proc_root: PathBuf, sys: PathBuf) -> Self {
        Self {
            proc_root,
            sys,
            last: Mutex::default(),
        }
    }

    pub(crate) fn read(&self, policy: &PolicyConfig, request_id: u64, now: i64) -> Assets {
        let fail = |code: &str| Assets {
            request_id,
            error: code.into(),
            ..Default::default()
        };
        if !policy.allow_hardware_query {
            return fail("denied");
        }
        let Ok(mut last) = self.last.lock() else {
            return fail("failed");
        };
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return fail("busy");
        }
        *last = Some(Instant::now());
        drop(last);
        // A fixture or alternate sysfs must not be enriched with host data.
        let host = self.sys == Path::new("/sys");
        let mut scan = Scan {
            sys: &self.sys,
            udev: host.then_some(Path::new("/run/udev/data")),
            identifiers: policy.allow_hardware_identifiers,
            warnings: BTreeSet::new(),
            deadline: Instant::now() + Duration::from_secs(6),
        };
        let mut system = HardwareSystem {
            arch: std::env::consts::ARCH.into(),
            ..Default::default()
        };
        scan.cpu(&self.proc_root, &mut system);
        scan.board(&mut system);
        let mut result = Assets {
            request_id,
            collected_at_secs: now,
            identifiers_allowed: scan.identifiers,
            system: Some(system),
            memory: memory::read(&mut scan),
            pci: scan.pci(),
            usb: scan.usb(),
            ..Default::default()
        };
        result.nics = scan.nics(&result.pci, &result.usb);
        result.warnings = scan.warnings.into_iter().collect();
        bound(&mut result);
        result
    }
}

fn bound(result: &mut Assets) {
    result.truncated = result.warnings.iter().any(|s| s.ends_with(":truncated"));
    if result.encoded_len() <= MAX_RESPONSE_BYTES {
        return;
    }
    // Leave room for the summary, all warning codes and the envelope. Preserve
    // smaller classes before a large PCI inventory can consume the entire frame.
    let mut left = MAX_RESPONSE_BYTES - 8192;
    fn fit<T: Message>(rows: &mut Vec<T>, left: &mut usize) -> bool {
        let len = rows.len();
        for (i, item) in rows.iter().enumerate() {
            let n = item.encoded_len() + 6;
            if n > *left {
                rows.truncate(i);
                break;
            }
            *left -= n;
        }
        rows.len() != len
    }
    for (source, cut) in [
        ("memory", fit(&mut result.memory, &mut left)),
        ("nics", fit(&mut result.nics, &mut left)),
        ("usb", fit(&mut result.usb, &mut left)),
        ("pci", fit(&mut result.pci, &mut left)),
    ] {
        let warning = format!("{source}:truncated");
        if cut && !result.warnings.contains(&warning) {
            result.warnings.push(warning);
        }
    }
    result.truncated = true;
}

struct Scan<'a> {
    sys: &'a Path,
    udev: Option<&'a Path>,
    identifiers: bool,
    warnings: BTreeSet<String>,
    deadline: Instant,
}

fn read(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(data)
}

fn text(raw: &str) -> String {
    let s = raw.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if s.len() > MAX_TEXT
        || s.chars().any(char::is_control)
        || matches!(
            s.to_ascii_lowercase().as_str(),
            "unknown"
                | "none"
                | "not specified"
                | "to be filled by o.e.m."
                | "default string"
                | "system serial number"
                | "not applicable"
        )
    {
        return String::new();
    }
    s.into()
}

impl Scan<'_> {
    fn warn(&mut self, source: &str, reason: &str) {
        self.warnings.insert(format!("{source}:{reason}"));
    }

    fn error(&mut self, source: &str, e: io::Error) {
        self.warn(
            source,
            match e.kind() {
                io::ErrorKind::PermissionDenied => "permission",
                io::ErrorKind::NotFound => "unavailable",
                _ => "partial",
            },
        );
    }

    fn attr(&mut self, source: &str, base: &Path, key: &str) -> String {
        match read(&base.join(key), 4096) {
            Ok(bytes) => text(&String::from_utf8_lossy(&bytes)),
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    self.error(source, e);
                }
                String::new()
            }
        }
    }

    fn serial(&mut self, source: &str, base: &Path, key: &str) -> String {
        if self.identifiers {
            self.attr(source, base, key)
        } else {
            String::new()
        }
    }

    fn cpu(&mut self, root: &Path, info: &mut HardwareSystem) {
        let data = match read(&root.join("cpuinfo"), 8 * 1024 * 1024) {
            Ok(data) => data,
            Err(e) => {
                self.error("cpu", e);
                return;
            }
        };
        let raw = String::from_utf8_lossy(&data);
        let mut models = BTreeSet::new();
        let mut vendors = BTreeSet::new();
        let mut codes = BTreeSet::new();
        let mut sockets = BTreeSet::new();
        let mut cores = BTreeSet::new();
        let mut threads = 0;
        let mut complete = true;
        for record in raw.split("\n\n") {
            let mut cpu = None;
            let mut socket = None;
            let mut core = None;
            let mut part = "";
            let mut model = "";
            for (key, value) in record.lines().filter_map(|l| l.split_once(':')) {
                let v = value.trim();
                match key.trim() {
                    "processor" => cpu = v.parse::<u32>().ok(),
                    "model name" | "Processor" => model = v,
                    "CPU part" => part = v,
                    "vendor_id" | "CPU implementer" => {
                        vendors.insert(text(v));
                    }
                    "microcode" => {
                        codes.insert(text(v));
                    }
                    "physical id" => socket = v.parse::<u32>().ok(),
                    "core id" => core = v.parse::<u32>().ok(),
                    _ => (),
                }
            }
            if !model.is_empty() {
                models.insert(text(model));
            } else if !part.is_empty() {
                models.insert(text(&format!("CPU part {part}")));
            }
            let Some(index) = cpu else { continue };
            if threads >= 4096 || Instant::now() >= self.deadline {
                self.warn("cpu", "truncated");
                complete = false;
                break;
            }
            threads += 1;
            if socket.is_none() || core.is_none() {
                let dir = self
                    .sys
                    .join(format!("devices/system/cpu/cpu{index}/topology"));
                socket = self.attr("cpu", &dir, "physical_package_id").parse().ok();
                core = self.attr("cpu", &dir, "core_id").parse().ok();
            }
            if let (Some(s), Some(c)) = (socket, core) {
                sockets.insert(s);
                cores.insert((s, c));
            } else {
                complete = false;
            }
        }
        let joined = |set: BTreeSet<String>| text(&set.into_iter().collect::<Vec<_>>().join(" / "));
        info.cpu_model = joined(models);
        info.cpu_vendor = joined(vendors);
        info.microcode = joined(codes);
        info.threads = (threads > 0).then_some(threads);
        if complete && threads > 0 {
            info.cores = Some(cores.len() as u32);
            info.sockets = Some(sockets.len() as u32);
        }
        if info.cpu_model.is_empty() || info.cores.is_none() {
            self.warn("cpu", "partial");
        }
    }

    fn board(&mut self, info: &mut HardwareSystem) {
        let dmi = self.sys.join("class/dmi/id");
        info.vendor = self.attr("board", &dmi, "sys_vendor");
        info.product = self.attr("board", &dmi, "product_name");
        info.serial = self.serial("board", &dmi, "product_serial");
        info.uuid = self.serial("board", &dmi, "product_uuid");
        if matches!(
            info.uuid.to_ascii_lowercase().as_str(),
            "00000000-0000-0000-0000-000000000000" | "ffffffff-ffff-ffff-ffff-ffffffffffff"
        ) {
            info.uuid.clear();
        }
        info.board_vendor = self.attr("board", &dmi, "board_vendor");
        info.board_model = self.attr("board", &dmi, "board_name");
        info.board_version = self.attr("board", &dmi, "board_version");
        info.board_serial = self.serial("board", &dmi, "board_serial");
        if info.board_model.is_empty() {
            info.board_model =
                self.attr("board", &self.sys.join("firmware/devicetree/base"), "model");
            if info.board_model.is_empty() {
                self.warn("board", "unavailable");
            }
        }
        info.bios_vendor = self.attr("bios", &dmi, "bios_vendor");
        info.bios_version = self.attr("bios", &dmi, "bios_version");
        info.bios_date = self.attr("bios", &dmi, "bios_date");
        if info.bios_version.is_empty() {
            self.warn("bios", "unavailable");
        }
        if self.sys.join("firmware/efi").is_dir() {
            info.boot_mode = "UEFI".into();
        } else if dmi.is_dir() && self.sys.join("firmware").is_dir() && cfg!(target_arch = "x86_64")
        {
            info.boot_mode = "BIOS".into();
        }
    }
}
