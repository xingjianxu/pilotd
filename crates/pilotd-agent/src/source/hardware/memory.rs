//! systemd dmi_memory_id properties, with a bounded SMBIOS Type 17 fallback.
use super::{read as read_file, text, Scan};
use pilotd_proto::hardware_limits::MAX_SLOTS;
use pilotd_proto::v1::HardwareMemory as Slot;
use std::collections::BTreeMap;

pub(super) fn read(scan: &mut Scan<'_>) -> Vec<Slot> {
    let cached = scan
        .udev
        .and_then(|dir| read_file(&dir.join("+dmi:id"), 512 * 1024).ok())
        .map(|data| properties(scan, &String::from_utf8_lossy(&data)))
        .unwrap_or_default();
    // udev may have stopped saving properties partway through the last slot.
    let count = std::fs::read_dir(scan.sys.join("firmware/dmi/entries"))
        .ok()
        .map(|entries| {
            entries
                .take(4096)
                .flatten()
                .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"17-"))
                .count()
        })
        .unwrap_or_default();
    if !cached.is_empty() && cached.len() >= count {
        return cached;
    }
    let path = scan.sys.join("firmware/dmi/tables/DMI");
    let rows = match read_file(&path, 1024 * 1024) {
        Ok(data) => table(scan, &data),
        Err(e) => {
            if cached.is_empty() || e.kind() != std::io::ErrorKind::NotFound {
                scan.error("memory", e);
            }
            Vec::new()
        }
    };
    let best = if rows.len() >= cached.len() {
        rows
    } else {
        cached
    };
    if best.len() < count {
        scan.warn("memory", "partial");
    }
    if best.is_empty() && !scan.warnings.contains("memory:permission") {
        scan.warn("memory", "unavailable");
    }
    best
}

fn properties(scan: &mut Scan<'_>, raw: &str) -> Vec<Slot> {
    let mut rows = BTreeMap::new();
    for line in raw.lines() {
        let Some((key, value)) = line
            .strip_prefix("E:MEMORY_DEVICE_")
            .and_then(|s| s.split_once('='))
        else {
            continue;
        };
        let Some((index, key)) = key.split_once('_') else {
            continue;
        };
        let Ok(slot) = index.parse::<u32>() else {
            continue;
        };
        if slot >= MAX_SLOTS as u32 {
            scan.warn("memory", "truncated");
            continue;
        }
        let row = rows.entry(slot).or_insert_with(|| Slot {
            slot,
            ..Default::default()
        });
        match key {
            "PRESENT" => {
                row.present = match value {
                    "0" => Some(false),
                    "1" => Some(true),
                    _ => None,
                }
            }
            "SIZE" => row.size_bytes = value.parse().ok().filter(|v| (1..(1u64 << 53)).contains(v)),
            "LOCATOR" => row.locator = text(value),
            "BANK_LOCATOR" => row.bank = text(value),
            "TYPE" => row.kind = text(value),
            "FORM_FACTOR" => row.form_factor = text(value),
            "SPEED_MTS" => row.speed_mts = value.parse().ok().filter(|v| *v > 0),
            "CONFIGURED_SPEED_MTS" => row.configured_mts = value.parse().ok().filter(|v| *v > 0),
            "MANUFACTURER" => row.manufacturer = text(value),
            "PART_NUMBER" => row.part_number = text(value),
            "SERIAL_NUMBER" if scan.identifiers => row.serial = text(value),
            _ => (),
        }
    }
    rows.into_values()
        .map(|mut row| {
            if row.size_bytes.is_some() {
                row.present = Some(true);
            }
            if row.present.is_none() {
                scan.warn("memory", "partial");
            }
            row
        })
        .collect()
}

fn table(scan: &mut Scan<'_>, mut data: &[u8]) -> Vec<Slot> {
    let mut rows = Vec::new();
    while !data.is_empty() && data[0] != 127 {
        let len = data.get(1).copied().unwrap_or(0) as usize;
        if len < 4 || len > data.len() {
            scan.warn("memory", "partial");
            break;
        }
        let Some(end) = data[len..].windows(2).position(|s| s == [0, 0]) else {
            scan.warn("memory", "partial");
            break;
        };
        if data[0] == 17 {
            if rows.len() >= MAX_SLOTS {
                scan.warn("memory", "truncated");
                break;
            }
            if len < 0x15 {
                scan.warn("memory", "partial");
            } else {
                let slot = device(
                    &data[..len],
                    &data[len..len + end],
                    rows.len() as u32,
                    scan.identifiers,
                );
                if slot.present != Some(false) && slot.size_bytes.is_none() {
                    scan.warn("memory", "partial");
                }
                rows.push(slot);
            }
        }
        data = &data[len + end + 2..];
    }
    rows
}

fn device(d: &[u8], strings: &[u8], slot: u32, identifiers: bool) -> Slot {
    let string = |at: usize| {
        d.get(at)
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| strings.split(|b| *b == 0).nth(n as usize))
            .map(|s| text(&String::from_utf8_lossy(s)))
            .unwrap_or_default()
    };
    let word = |at: usize| Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?));
    let speed = |at, ext| match word(at)? {
        0 => None,
        0xffff => long(ext).filter(|v| (1..=0x7fff_ffff).contains(v)),
        n => Some(n.into()),
    };
    let size = word(0x0c);
    let size_bytes = match size {
        None | Some(0 | 0xffff) => None,
        Some(0x7fff) => long(0x1c).map(|v| u64::from(v & 0x7fff_ffff) << 20),
        Some(v) if v & 0x8000 != 0 => Some(u64::from(v & 0x7fff) << 10),
        Some(v) => Some(u64::from(v) << 20),
    }
    .filter(|v| *v > 0);
    Slot {
        slot,
        locator: string(0x10),
        bank: string(0x11),
        present: match size {
            Some(0) => Some(false),
            Some(0xffff) | None => None,
            _ => Some(true),
        },
        size_bytes,
        manufacturer: string(0x17),
        part_number: string(0x1a),
        serial: if identifiers {
            string(0x18)
        } else {
            String::new()
        },
        kind: match d[0x12] {
            0x03 => "DRAM",
            0x0f => "SDRAM",
            0x12 => "DDR",
            0x13 => "DDR2",
            0x18 => "DDR3",
            0x1a => "DDR4",
            0x1b => "LPDDR",
            0x1c => "LPDDR2",
            0x1d => "LPDDR3",
            0x1e => "LPDDR4",
            0x20 => "HBM",
            0x21 => "HBM2",
            0x22 => "DDR5",
            0x23 => "LPDDR5",
            0x24 => "HBM3",
            _ => "",
        }
        .into(),
        form_factor: match d[0xe] {
            5 => "Chip",
            9 => "DIMM",
            0x0d => "SODIMM",
            0x0f => "FB-DIMM",
            0x10 => "Die",
            _ => "",
        }
        .into(),
        speed_mts: speed(0x15, 0x54),
        configured_mts: speed(0x20, 0x58),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn properties_keep_empty_distinct_from_unknown() {
        let mut scan = super::super::tests::scan();
        let data="E:MEMORY_DEVICE_0_SIZE=4294967296\nE:MEMORY_DEVICE_0_SERIAL_NUMBER=private\nE:MEMORY_DEVICE_1_PRESENT=0\nE:MEMORY_DEVICE_2_LOCATOR=A2";
        let rows = properties(&mut scan, data);
        assert_eq!(
            rows.iter().map(|r| r.present).collect::<Vec<_>>(),
            [Some(true), Some(false), None]
        );
        assert!(rows[0].serial.is_empty());
        scan.identifiers = true;
        assert_eq!(properties(&mut scan, data)[0].serial, "private");
    }

    #[test]
    fn extended_size_speed_and_invalid_tables() {
        let mut scan = super::super::tests::scan();
        let mut raw = vec![0; 0x5c];
        raw[0] = 17;
        raw[1] = 0x5c;
        raw[12..14].copy_from_slice(&0x7fffu16.to_le_bytes());
        raw[28..32].copy_from_slice(&65536u32.to_le_bytes());
        raw[21..23].copy_from_slice(&0xffffu16.to_le_bytes());
        raw[84..88].copy_from_slice(&72000u32.to_le_bytes());
        raw[16] = 1;
        raw[24] = 2;
        raw.extend(b"A1\0private\0\0");
        let rows = table(&mut scan, &raw);
        assert_eq!(rows[0].size_bytes, Some(64 << 30));
        assert_eq!(rows[0].speed_mts, Some(72000));
        assert_eq!(rows[0].locator, "A1");
        assert!(rows[0].serial.is_empty());
        for end in 0..raw.len() {
            assert!(table(&mut scan, &raw[..end]).is_empty());
        }
        assert!(scan.warnings.contains("memory:partial"));
    }
}
