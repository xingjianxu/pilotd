use super::{btrfs, mounts, read_snapshot_at};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "disk-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn mountinfo_handles_bind_roots_and_escaped_paths() {
    let line = br"41 1 0:35 /@a\040b,c/store /nix\040store ro shared:6 - btrfs /dev/sda2 rw,ssd,subvolid=259,subvol=/@a\040b,c";
    let mount = mounts::parse_mount(line).unwrap();
    assert_eq!(mount.point, b"/nix store");
    assert!(
        mounts::parse_mount(b"88 1 0:4 net:[42] /run/netns/router rw - nsfs nsfs rw").is_some()
    );
    let sub = mount.subvolume.unwrap();
    assert_eq!(sub.id, 259);
    assert_eq!(sub.path, b"/@a b,c");
    assert!(mounts::parse_mount(br"1 2 3:4 / /bad\000 rw - ext4 /dev/sda rw").is_none());
    assert!(mounts::parse_mount(b"1 2 3:4 / /../bad rw - ext4 /dev/sda rw").is_none());
}

#[test]
fn reserved_blocks_are_neither_used_nor_user_available() {
    let usage = mounts::Usage::from_blocks(4096, 100, 20, 15).unwrap();
    assert_eq!(usage.total, 409600);
    assert_eq!(usage.used, 327680);
    assert_eq!(usage.available, 61440);
    assert!(mounts::Usage::from_blocks(4096, u64::MAX, 1, 0).is_none());
    assert!(mounts::Usage::from_blocks(4096, 10, 11, 0).is_none());
}

#[test]
fn quota_mode_and_consistency_gate_both_counters() {
    let root = Fixture::new();
    let dir = root.0.join("qgroups");
    let read = || btrfs::read_quota(&root.0, 256).fields();
    assert_eq!(read(), ("disabled", None, None));
    fs::create_dir_all(dir.join("0_256")).unwrap();
    for (name, value) in [
        ("enabled", "1"),
        ("mode", "qgroup"),
        ("inconsistent", "0"),
        ("0_256/referenced", "1234"),
        ("0_256/exclusive", "0"),
    ] {
        fs::write(dir.join(name), value).unwrap();
    }
    assert_eq!(read(), ("ok", Some(1234), Some(0)));
    assert_eq!(
        btrfs::read_quota(&root.0, 257).fields(),
        ("unavailable", None, None)
    );
    fs::write(dir.join("inconsistent"), "1").unwrap();
    assert_eq!(read(), ("inconsistent", None, None));
    fs::write(dir.join("mode"), "squota").unwrap();
    assert_eq!(read(), ("simple", None, None));
}

#[test]
fn inventory_keeps_unmounted_partitions_and_deduplicates_btrfs() {
    let root = Fixture::new();
    let sys = root.0.join("sys");
    let proc = root.0.join("proc");
    let block = sys.join("class/block");
    fs::create_dir_all(&block).unwrap();
    for (index, name) in ["vda", "vda1", "vda2", "loop0", "zram0"].iter().enumerate() {
        let path = sys.join("devices/vda").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("dev"), format!("8:{index}")).unwrap();
        fs::write(path.join("size"), "2048").unwrap();
        if index == 1 || index == 2 {
            fs::write(path.join("partition"), index.to_string()).unwrap();
        }
        symlink(path, block.join(name)).unwrap();
    }
    let fsid = "12345678-1234-1234-1234-123456789abc";
    fs::create_dir_all(sys.join(format!("fs/btrfs/{fsid}/devices/vda2"))).unwrap();
    let info = "999941 1 0:35 /@ /fixture-root rw - btrfs /dev/vda2 rw,subvolid=256,subvol=/@
999942 999941 0:35 /@home /fixture-home rw - btrfs /dev/vda2 rw,subvolid=257,subvol=/@home
999943 999941 0:35 /@home/a /fixture-mnt rw - btrfs /dev/vda2 rw,subvolid=257,subvol=/@home
999944 999941 0:43 / /proc rw - proc proc rw
999945 999941 0:44 / /remote rw - nfs example:/srv rw
";
    for pid in ["1", "self"] {
        fs::create_dir_all(proc.join(pid)).unwrap();
        fs::write(proc.join(pid).join("mountinfo"), info).unwrap();
    }
    let result = read_snapshot_at(&proc, &sys, 3, 999);
    assert_eq!(result.request_id, 3);
    assert_eq!(result.collected_at_secs, 999);
    assert_eq!(result.devices.len(), 3);
    assert_eq!(result.devices[1].parents, ["vda"]);
    assert_eq!(result.devices[1].size_bytes, 1048576);
    assert_eq!(result.filesystems.len(), 1);
    assert_eq!(result.filesystems[0].devices, ["vda2"]);
    assert_eq!(result.subvolumes.len(), 2);
    assert!(result
        .subvolumes
        .iter()
        .any(|v| v.subvol_id == 257 && v.path == "/@home"));
    assert!(result.partial);
    assert!(result.filesystems[0].total_bytes.is_none());
    assert_eq!(result.filesystems[0].mount_points.len(), 3);

    // In the fallback namespace the Agent's private bind mounts stay hidden.
    fs::remove_file(proc.join("1/mountinfo")).unwrap();
    let own = read_snapshot_at(&proc, &sys, 4, 1000);
    assert!(own.partial);
    assert_eq!(own.filesystems[0].mount_points.len(), 2);
    assert_eq!(own.subvolumes.len(), 2);

    use pilotd_proto::disk_limits::{MAX_ITEMS, MAX_RESPONSE_BYTES};
    let many = (0..=MAX_ITEMS)
        .map(|i| {
            format!(
                "{} 1 0:35 /@ /test-{i} rw - btrfs /dev/vda2 rw,subvolid=256,subvol=/@\n",
                i + 2
            )
        })
        .collect::<String>();
    fs::write(proc.join("self/mountinfo"), many).unwrap();
    let limited = read_snapshot_at(&proc, &sys, 5, 1001);
    assert!(limited.truncated);
    assert_eq!(limited.subvolumes[0].mount_points.len(), MAX_ITEMS);
    assert!(prost::Message::encoded_len(&limited) <= MAX_RESPONSE_BYTES);
}
