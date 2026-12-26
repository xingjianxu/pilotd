use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::source::{HwmonSource, SourceError};

const MAX_CHIPS: usize = 32;
const MAX_CHIP_ENTRIES: usize = 4096;
const MAX_CHANNELS: usize = 96;
const MAX_SERIES: usize = 160;
const MAX_LABEL_BYTES: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwmonReading {
    pub chip: String,
    pub sensor: String,
    pub temp_millicelsius: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HwmonKind {
    Fan,
    Temperature,
}

impl HwmonKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fan => "fan",
            Self::Temperature => "temp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HwmonAttribute {
    Fault,
    Alarm(&'static str),
    Limit(&'static str),
}

impl HwmonAttribute {
    fn parse(kind: HwmonKind, suffix: &str) -> Option<Self> {
        if suffix == "fault" {
            return Some(Self::Fault);
        }
        if suffix == "alarm" {
            return Some(Self::Alarm("input"));
        }
        let alarm = suffix.strip_suffix("_alarm");
        let limit = match alarm.unwrap_or(suffix) {
            "min" => "min",
            "max" => "max",
            "crit" if kind == HwmonKind::Temperature => "crit",
            "lcrit" if kind == HwmonKind::Temperature => "lcrit",
            "emergency" if kind == HwmonKind::Temperature => "emergency",
            _ => return None,
        };
        if alarm.is_some() {
            Some(Self::Alarm(limit))
        } else {
            Some(Self::Limit(limit))
        }
    }

    fn valid(self, kind: HwmonKind, value: i64) -> bool {
        match self {
            Self::Fault | Self::Alarm(_) => matches!(value, 0 | 1),
            Self::Limit(_) => kind == HwmonKind::Temperature || value >= 0,
        }
    }
}

#[derive(Debug)]
pub struct HwmonChannel {
    pub chip: String,
    pub sensor: String,
    pub device: Option<String>,
    pub channel: Option<String>,
    pub kind: HwmonKind,
    pub value: Option<i64>,
    pub attributes: Vec<(HwmonAttribute, Option<i64>)>,
}

#[derive(Debug, Default)]
pub struct HwmonSnapshot {
    pub channels: Vec<HwmonChannel>,
    pub incomplete: bool,
    pub truncated: bool,
}

impl HwmonSnapshot {
    pub fn from_temperatures(readings: Vec<HwmonReading>) -> Self {
        let truncated = readings.len() > MAX_CHANNELS;
        Self {
            channels: readings
                .into_iter()
                .take(MAX_CHANNELS)
                .map(|reading| HwmonChannel {
                    chip: reading.chip,
                    sensor: reading.sensor,
                    device: None,
                    channel: None,
                    kind: HwmonKind::Temperature,
                    value: Some(reading.temp_millicelsius),
                    attributes: Vec::new(),
                })
                .collect(),
            incomplete: false,
            truncated,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FsHwmonSource {
    root: PathBuf,
}

enum AttributeSource {
    Sampled(Option<i64>),
    File(PathBuf),
}

#[derive(Default)]
struct ChannelFiles {
    input: bool,
    label: bool,
    attributes: BTreeMap<HwmonAttribute, String>,
}

impl FsHwmonSource {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn device_id(&self, dir: &Path, fallback: &str) -> String {
        let Some(sys_root) = self.root.parent().and_then(Path::parent) else {
            return fallback.to_owned();
        };
        let Ok(dir) = dir.canonicalize() else {
            return fallback.to_owned();
        };
        let devices = sys_root.join("devices");
        let Ok(relative) = dir.strip_prefix(devices) else {
            return fallback.to_owned();
        };
        let relative = relative
            .parent()
            .filter(|parent| parent.ends_with("hwmon"))
            .and_then(Path::parent)
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(relative);
        fit_label(&relative.to_string_lossy())
    }
}

impl HwmonSource for FsHwmonSource {
    fn probe(&self) -> Result<usize, SourceError> {
        let snapshot = self.read_health()?;
        let count = snapshot
            .channels
            .iter()
            .filter(|channel| channel.value.is_some())
            .count();
        if count == 0 {
            return Err(SourceError::Unavailable(
                "no readable hwmon temperature or fan sensors".into(),
            ));
        }
        Ok(count)
    }

    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        Ok(self
            .read_health()?
            .channels
            .into_iter()
            .filter(|channel| channel.kind == HwmonKind::Temperature)
            .filter_map(|channel| {
                Some(HwmonReading {
                    chip: channel.chip,
                    sensor: channel.sensor,
                    temp_millicelsius: channel.value?,
                })
            })
            .collect())
    }

    fn read_health(&self) -> Result<HwmonSnapshot, SourceError> {
        let entries = fs::read_dir(&self.root).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => SourceError::Unavailable("hwmon class missing".into()),
            io::ErrorKind::PermissionDenied => {
                SourceError::PermissionDenied("hwmon class unreadable".into())
            }
            _ => SourceError::Io(err),
        })?;
        let mut snapshot = HwmonSnapshot::default();
        let mut candidates = Vec::new();
        for (index, entry) in entries.enumerate() {
            if index == MAX_CHIP_ENTRIES {
                snapshot.truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                snapshot.incomplete = true;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name
                .strip_prefix("hwmon")
                .is_some_and(|id| id.parse::<u32>().is_ok())
            {
                let dir = entry.path();
                candidates.push((self.device_id(&dir, &name), name, dir));
            }
        }
        candidates.sort_unstable();
        snapshot.truncated |= candidates.len() > MAX_CHIPS;
        let mut sources = Vec::new();
        for (device, name, dir) in candidates.into_iter().take(MAX_CHIPS) {
            let Some(files) = scan_channels(&dir, &mut snapshot) else {
                continue;
            };
            let chip = read_text(&dir.join("name")).unwrap_or(name);
            for ((index, kind, prefix), files) in files {
                if files.input {
                    sources.push((
                        index,
                        kind,
                        device.clone(),
                        chip.clone(),
                        dir.clone(),
                        prefix,
                        files,
                    ));
                }
            }
        }
        // Sample the first few channels across all chips before later channels.
        sources.sort_unstable_by(|a, b| (a.0, a.1, &a.2, &a.5).cmp(&(b.0, b.1, &b.2, &b.5)));
        snapshot.truncated |= sources.len() > MAX_CHANNELS;
        let mut optional = Vec::new();
        for (_, kind, device, chip, dir, prefix, mut files) in
            sources.into_iter().take(MAX_CHANNELS)
        {
            let sensor = files
                .label
                .then(|| read_text(&dir.join(format!("{prefix}_label"))))
                .flatten()
                .unwrap_or_else(|| prefix.clone());
            let fault = files
                .attributes
                .remove(&HwmonAttribute::Fault)
                .map(|name| read_number(&dir.join(name)).filter(|&value| matches!(value, 0 | 1)));
            let value = if fault.is_none() || fault == Some(Some(0)) {
                read_number(&dir.join(format!("{prefix}_input")))
                    .filter(|&value| kind == HwmonKind::Temperature || value >= 0)
            } else {
                None
            };
            snapshot.incomplete |= value.is_none();
            let channel_index = snapshot.channels.len();
            // Give fault flags priority over thresholds and other alarm flags.
            optional.extend(fault.map(|value| {
                (
                    HwmonAttribute::Fault,
                    channel_index,
                    AttributeSource::Sampled(value),
                )
            }));
            optional.extend(files.attributes.into_iter().map(|(attribute, file)| {
                (
                    attribute,
                    channel_index,
                    AttributeSource::File(dir.join(file)),
                )
            }));
            snapshot.channels.push(HwmonChannel {
                chip,
                sensor,
                device: Some(device),
                channel: Some(prefix),
                kind,
                value,
                attributes: Vec::new(),
            });
        }
        optional.sort_unstable_by_key(|item| (item.0, item.1));
        let budget = MAX_SERIES - snapshot.channels.len();
        snapshot.truncated |= optional.len() > budget;
        for (attribute, index, source) in optional.into_iter().take(budget) {
            let channel = &mut snapshot.channels[index];
            let value = match source {
                AttributeSource::Sampled(value) => value,
                AttributeSource::File(path) => {
                    read_number(&path).filter(|&value| attribute.valid(channel.kind, value))
                }
            };
            snapshot.incomplete |= value.is_none();
            channel.attributes.push((attribute, value));
        }
        Ok(snapshot)
    }
}

type ChipFiles = BTreeMap<(u16, HwmonKind, String), ChannelFiles>;

fn scan_channels(dir: &Path, snapshot: &mut HwmonSnapshot) -> Option<ChipFiles> {
    let Ok(entries) = fs::read_dir(dir) else {
        snapshot.incomplete = true;
        return None;
    };
    let mut out = ChipFiles::new();
    for (index, entry) in entries.enumerate() {
        if index == MAX_CHIP_ENTRIES {
            snapshot.truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            snapshot.incomplete = true;
            continue;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((prefix, suffix)) = name.split_once('_') else {
            continue;
        };
        let Some((kind, number)) = prefix
            .strip_prefix("temp")
            .map(|number| (HwmonKind::Temperature, number))
            .or_else(|| {
                prefix
                    .strip_prefix("fan")
                    .map(|number| (HwmonKind::Fan, number))
            })
        else {
            continue;
        };
        let Ok(number) = number.parse::<u16>() else {
            continue;
        };
        let attribute = HwmonAttribute::parse(kind, suffix);
        if number == 0 || (!matches!(suffix, "input" | "label") && attribute.is_none()) {
            continue;
        }
        let files = out.entry((number, kind, prefix.to_owned())).or_default();
        match suffix {
            "input" => files.input = true,
            "label" => files.label = true,
            _ => {
                if let Some(attribute) = attribute {
                    files.attributes.insert(attribute, name);
                }
            }
        }
    }
    Some(out)
}

fn read_text(path: &Path) -> Option<String> {
    let mut text = String::new();
    let limit = 256;
    File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_string(&mut text)
        .ok()?;
    let value = text.trim();
    (!value.is_empty() && text.len() <= limit as usize).then(|| fit_label(value))
}

fn read_number(path: &Path) -> Option<i64> {
    read_text(path)?.parse().ok()
}

fn fit_label(label: &str) -> String {
    if label.len() <= MAX_LABEL_BYTES {
        return label.to_owned();
    }
    // Keep the sysfs device name and distinguish paths with matching suffixes.
    let hash = label.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    let start = label.ceil_char_boundary(label.len() - (MAX_LABEL_BYTES - 17));
    format!("{hash:016x}/{}", &label[start..])
}
