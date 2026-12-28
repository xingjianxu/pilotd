use super::*;
use pilotd_proto::v1::HardwarePci;
use std::os::unix::fs::symlink;

pub(super) fn scan() -> Scan<'static> {
    Scan {
        sys: Path::new(""),
        udev: None,
        identifiers: false,
        warnings: BTreeSet::new(),
        deadline: Instant::now() + Duration::from_secs(1),
    }
}

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn local_policy_topology_identifiers_and_hotplug() {
    let root = Fixture(std::env::temp_dir().join(format!("hardware-{}", rand::random::<u64>())));
    let base = &root.0;
    let file = |path: &str, content: &str| {
        let target = base.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, content).unwrap();
    };
    file("cpuinfo","processor : 0\nmodel name : Test\nphysical id : 0\ncore id : 0\n\nprocessor : 1\nmodel name : Test\nphysical id : 1\ncore id : 0\n");
    file("class/dmi/id/board_name", "Board");
    file("class/dmi/id/product_uuid", "private-uuid");
    file("class/dmi/id/board_serial", "private-board");
    file("bus/usb/devices/1-2/product", "Composite");
    file("bus/usb/devices/1-2/idVendor", "1234");
    file("bus/usb/devices/1-2/idProduct", "abcd");
    file("bus/usb/devices/1-2/serial", "private-usb");
    for (i, driver) in ["kbd", "audio", "audio"].iter().enumerate() {
        let path = base.join(format!("bus/usb/devices/1-2:1.{i}"));
        fs::create_dir_all(&path).unwrap();
        symlink(driver, path.join("driver")).unwrap();
    }
    for i in 0..2 {
        file(&format!("bus/pci/devices/0000:01:00.{i}/vendor"), "0x1d0f");
        file(&format!("bus/pci/devices/0000:01:00.{i}/device"), "0x0001");
        file(
            &format!("bus/pci/devices/0000:01:00.{i}/serial_number"),
            "private-pci",
        );
    }
    file("class/net/enx020102030405/address", "02:01:02:03:04:05");
    file("class/net/enx020102030405/ifindex", "17");
    file("class/net/lo/address", "00:00:00:00:00:00");
    symlink(
        base.join("bus/pci/devices/0000:01:00.0"),
        base.join("class/net/enx020102030405/device"),
    )
    .unwrap();
    symlink("igb", base.join("bus/pci/devices/0000:01:00.0/driver")).unwrap();
    let scanner = || Scanner::new(base.clone(), base.clone());
    let mut policy = PolicyConfig::default();
    let reader = scanner();
    let data = reader.read(&policy, 1, 1);
    assert_eq!(reader.read(&policy, 2, 2).error, "busy");
    assert_eq!(data.system.as_ref().unwrap().cores, Some(2));
    assert_eq!(data.pci.len(), 2);
    assert_eq!(data.usb.len(), 1);
    assert_eq!(data.usb[0].drivers, "audio, kbd");
    assert_eq!(data.nics.len(), 1);
    assert_eq!(data.nics[0].driver, "igb");
    assert_eq!(data.nics[0].model, "1d0f:0001");
    assert!(data.nics[0].mac.is_empty());
    assert_eq!(data.nics[0].name, "ifindex 17");
    assert!(!data.encode_to_vec().windows(7).any(|w| w == b"private"));
    policy.allow_hardware_identifiers = true;
    let full = scanner().read(&policy, 3, 3);
    assert_eq!(full.system.unwrap().uuid, "private-uuid");
    assert_eq!(full.usb[0].serial, "private-usb");
    assert_eq!(full.pci[0].serial, "private-pci");
    assert_eq!(full.nics[0].name, "enx020102030405");
    assert_eq!(full.nics[0].mac, [2, 1, 2, 3, 4, 5]);
    fs::remove_dir_all(base.join("bus/usb/devices/1-2")).unwrap();
    assert!(scanner().read(&policy, 4, 4).usb.is_empty());
    file(
        "cpuinfo",
        "processor: 0\nCPU implementer: 0x41\nCPU part: 0xd03\n",
    );
    let arm = scanner().read(&policy, 5, 5).system.unwrap();
    assert_eq!(arm.cpu_model, "CPU part 0xd03");
    assert_eq!(arm.sockets, None);
    policy.allow_hardware_query = false;
    let denied = reader.read(&policy, 6, 6);
    assert_eq!(denied.error, "denied");
    assert!(denied.system.is_none());
}

#[test]
fn short_udev_table_preserves_known_rows_and_reports_incomplete() {
    let temp = Fixture(std::env::temp_dir().join(format!("hardware-{}", rand::random::<u64>())));
    let root = &temp.0;
    for n in 0..2 {
        fs::create_dir_all(root.join(format!("firmware/dmi/entries/17-{n}"))).unwrap();
    }
    fs::write(root.join("+dmi:id"), "E:MEMORY_DEVICE_0_SIZE=8589934592\n").unwrap();
    let mut reader = Scan {
        sys: root,
        udev: Some(root),
        ..scan()
    };
    assert_eq!(memory::read(&mut reader).len(), 1);
    assert!(reader.warnings.contains("memory:partial"));
    let mut record = [0; 23];
    record[0] = 17;
    record[1] = 21;
    record[13] = 32;
    fs::create_dir_all(root.join("firmware/dmi/tables")).unwrap();
    fs::write(root.join("firmware/dmi/tables/DMI"), record.repeat(2)).unwrap();
    reader.warnings.clear();
    let rows = memory::read(&mut reader);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].size_bytes, Some(8 << 30));
    assert!(reader.warnings.is_empty());
}

#[test]
fn large_inventory_is_bounded_and_not_silently_complete() {
    let label = "a".repeat(MAX_TEXT);
    let mut reply = Assets {
        pci: vec![
            HardwarePci {
                model: label.clone(),
                vendor: label.clone(),
                serial: label,
                ..Default::default()
            };
            1024
        ],
        ..Default::default()
    };
    bound(&mut reply);
    assert!(reply.truncated);
    assert!(reply.encoded_len() <= MAX_RESPONSE_BYTES);
    assert!(reply.warnings.contains(&"pci:truncated".into()));
}

#[test]
fn real_linux_inventory_has_no_default_identifiers() {
    let reply = Scanner::new("/proc".into(), "/sys".into()).read(&PolicyConfig::default(), 1, 1);
    assert!(!reply.identifiers_allowed);
    assert!(reply.nics.iter().all(|n| n.mac.is_empty()));
    assert!(reply.memory.iter().all(|m| m.serial.is_empty()));
    assert!(reply.encoded_len() <= MAX_RESPONSE_BYTES);
    let system = reply.system.unwrap();
    assert!(system.uuid.is_empty() && system.serial.is_empty() && system.board_serial.is_empty());
    println!("{} CPU threads, {} slots, {} PCI, {} USB, {} NICs, {} drivers and {} NIC firmware versions",
        system.threads.unwrap_or_default(),reply.memory.len(),reply.pci.len(),reply.usb.len(),reply.nics.len(),
        reply.nics.iter().filter(|n|!n.driver.is_empty()).count(),reply.nics.iter().filter(|n|!n.firmware.is_empty()).count());
}
