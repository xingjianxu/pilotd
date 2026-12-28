use std::collections::HashMap;
use std::fs;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use crate::source::{NetIfSource, SourceError};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetIfCounterReading {
    pub ifindex: u32,
    pub hardware_type: u16,
    pub master_ifindex: u32,
    pub name: String,
    pub operstate: String,
    pub mac: Vec<u8>,
    pub mtu: u32,
    pub kind: String,
    pub parent_ifindex: u32,
    pub vlan_id: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RouteReading {
    pub dst_ip: Vec<u8>,
    pub prefix_len: u32,
    pub gateway_ip: Vec<u8>,
    pub out_iface: String,
    pub metric: u32,
    pub table_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NeighborReading {
    pub ip: Vec<u8>,
    pub mac: Vec<u8>,
    pub iface: String,
    pub state: u32,
}

#[derive(Debug, Clone)]
pub struct SysfsNetSource {
    root: PathBuf,
}

impl SysfsNetSource {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

fn read_u64_file(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

pub(super) fn parse_mac_str(raw: &str) -> Vec<u8> {
    let bytes: Option<Vec<u8>> = raw
        .trim()
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).ok())
        .collect();
    match bytes {
        Some(v) if v.len() == 6 => v,
        _ => Vec::new(),
    }
}

impl NetIfSource for SysfsNetSource {
    fn source_name(&self) -> &'static str {
        "sysfs"
    }

    fn probe(&self) -> Result<(), SourceError> {
        let _ = self.read_interfaces()?;
        Ok(())
    }

    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError> {
        let entries = fs::read_dir(&self.root).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                SourceError::Unavailable(format!("sysfs net root missing: {}", self.root.display()))
            }
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(format!(
                "sysfs net root denied: {}",
                self.root.display()
            )),
            _ => SourceError::Io(e),
        })?;

        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        let mut out = Vec::new();
        for dir in dirs {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()).map(str::to_string) else {
                continue;
            };
            let stats = dir.join("statistics");
            if !stats.is_dir() {
                continue;
            }
            let ifindex = read_u64_file(&dir.join("ifindex")).unwrap_or(0) as u32;
            let operstate = fs::read_to_string(dir.join("operstate"))
                .ok()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let mac = fs::read_to_string(dir.join("address"))
                .ok()
                .map(|s| parse_mac_str(&s))
                .unwrap_or_default();

            out.push(NetIfCounterReading {
                ifindex,
                hardware_type: read_u64_file(&dir.join("type")).unwrap_or(0) as u16,
                master_ifindex: read_u64_file(&dir.join("master/ifindex")).unwrap_or(0) as u32,
                name,
                operstate,
                mac,
                mtu: read_u64_file(&dir.join("mtu")).unwrap_or(0) as u32,
                kind: String::new(),
                parent_ifindex: read_u64_file(&dir.join("iflink")).unwrap_or(0) as u32,
                vlan_id: 0,
                rx_bytes: read_u64_file(&stats.join("rx_bytes")).unwrap_or(0),
                tx_bytes: read_u64_file(&stats.join("tx_bytes")).unwrap_or(0),
                rx_packets: read_u64_file(&stats.join("rx_packets")).unwrap_or(0),
                tx_packets: read_u64_file(&stats.join("tx_packets")).unwrap_or(0),
                rx_dropped: read_u64_file(&stats.join("rx_dropped")).unwrap_or(0),
                tx_dropped: read_u64_file(&stats.join("tx_dropped")).unwrap_or(0),
                rx_errors: read_u64_file(&stats.join("rx_errors")).unwrap_or(0),
                tx_errors: read_u64_file(&stats.join("tx_errors")).unwrap_or(0),
            });
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct NetlinkNetSource {
    sysfs_fallback: Option<SysfsNetSource>,
}

impl NetlinkNetSource {
    pub fn new() -> Self {
        Self {
            sysfs_fallback: None,
        }
    }

    pub fn with_sysfs_fallback(sys_net_root: PathBuf) -> Self {
        Self {
            sysfs_fallback: Some(SysfsNetSource::new(sys_net_root)),
        }
    }

    pub fn read_via_netlink(&self) -> Result<Vec<NetIfCounterReading>, SourceError> {
        query_rtnetlink_links()
    }
}

impl Default for NetlinkNetSource {
    fn default() -> Self {
        Self::new()
    }
}

impl NetIfSource for NetlinkNetSource {
    fn source_name(&self) -> &'static str {
        "netlink"
    }

    fn probe(&self) -> Result<(), SourceError> {
        match self.read_via_netlink() {
            Ok(_) => Ok(()),
            Err(e) => {
                if let Some(fb) = &self.sysfs_fallback {
                    fb.probe()
                } else {
                    Err(e)
                }
            }
        }
    }

    fn read_interfaces(&self) -> Result<Vec<NetIfCounterReading>, SourceError> {
        match self.read_via_netlink() {
            Ok(items) => Ok(items),
            Err(e) => {
                if let Some(fb) = &self.sysfs_fallback {
                    fb.read_interfaces()
                } else {
                    Err(e)
                }
            }
        }
    }
}

// Linux rtnetlink ABI constants & structs
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const RTM_NEWNEIGH: u16 = 28;
const RTM_GETNEIGH: u16 = 30;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_DUMP: u16 = 0x0300;

const IFLA_ADDRESS: u16 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_MTU: u16 = 4;
const IFLA_LINK: u16 = 5;
const IFLA_STATS: u16 = 7;
const IFLA_MASTER: u16 = 10;
const IFLA_OPERSTATE: u16 = 16;
const IFLA_LINKINFO: u16 = 18;
const IFLA_STATS64: u16 = 23;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_VLAN_ID: u16 = 1;

const RTA_DST: u16 = 1;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTA_PRIORITY: u16 = 6;
const RTA_TABLE: u16 = 15;

const NDA_DST: u16 = 1;
const NDA_LLADDR: u16 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct RtMsg {
    rtm_family: u8,
    rtm_dst_len: u8,
    rtm_src_len: u8,
    rtm_tos: u8,
    rtm_table: u8,
    rtm_protocol: u8,
    rtm_scope: u8,
    rtm_type: u8,
    rtm_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NdMsg {
    ndm_family: u8,
    ndm_pad1: u8,
    ndm_pad2: u16,
    ndm_ifindex: i32,
    ndm_state: u16,
    ndm_flags: u8,
    ndm_type: u8,
}

#[repr(C)]
struct GetRouteReq {
    hdr: NlMsgHdr,
    rtm: RtMsg,
}

#[repr(C)]
struct GetNeighReq {
    hdr: NlMsgHdr,
    ndm: NdMsg,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NlMsgHdr {
    nlmsg_len: u32,
    nlmsg_type: u16,
    nlmsg_flags: u16,
    nlmsg_seq: u32,
    nlmsg_pid: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IfInfoMsg {
    ifi_family: u8,
    _pad: u8,
    ifi_type: u16,
    ifi_index: i32,
    ifi_flags: u32,
    ifi_change: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RtAttr {
    rta_len: u16,
    rta_type: u16,
}

#[repr(C)]
struct GetLinkReq {
    hdr: NlMsgHdr,
    ifi: IfInfoMsg,
}

fn nlmsg_align(len: usize) -> usize {
    (len + 3) & !3
}

fn operstate_name(code: u8) -> &'static str {
    match code {
        0 => "unknown",
        1 => "notpresent",
        2 => "down",
        3 => "lowerlayerdown",
        4 => "testing",
        5 => "dormant",
        6 => "up",
        _ => "unknown",
    }
}

fn query_rtnetlink_links() -> Result<Vec<NetIfCounterReading>, SourceError> {
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.kind() {
            std::io::ErrorKind::PermissionDenied => {
                SourceError::PermissionDenied(format!("netlink socket denied: {err}"))
            }
            _ => SourceError::Unavailable(format!("netlink socket failed: {err}")),
        });
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let tv = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        );
    }

    let mut local: libc::sockaddr_nl = unsafe { zeroed() };
    local.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    if unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&local as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(SourceError::Io(std::io::Error::last_os_error()));
    }

    let req = GetLinkReq {
        hdr: NlMsgHdr {
            nlmsg_len: size_of::<GetLinkReq>() as u32,
            nlmsg_type: RTM_GETLINK,
            nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
            nlmsg_seq: 1,
            nlmsg_pid: 0,
        },
        ifi: IfInfoMsg {
            ifi_family: libc::AF_UNSPEC as u8,
            _pad: 0,
            ifi_type: 0,
            ifi_index: 0,
            ifi_flags: 0,
            ifi_change: 0,
        },
    };

    let mut kernel: libc::sockaddr_nl = unsafe { zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let sent = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            (&req as *const GetLinkReq).cast(),
            size_of::<GetLinkReq>(),
            0,
            (&kernel as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return Err(SourceError::Io(std::io::Error::last_os_error()));
    }

    let mut buf = vec![0u8; 64 * 1024];
    let mut results = Vec::new();
    loop {
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(SourceError::Io(std::io::Error::last_os_error()));
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        let mut offset = 0usize;
        let mut done = false;
        while offset + size_of::<NlMsgHdr>() <= n {
            let hdr: NlMsgHdr = unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast()) };
            let msg_len = hdr.nlmsg_len as usize;
            if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
                break;
            }
            if hdr.nlmsg_type == NLMSG_DONE {
                done = true;
                break;
            }
            if hdr.nlmsg_type == NLMSG_ERROR {
                if msg_len >= size_of::<NlMsgHdr>() + 4 {
                    let err_code = i32::from_ne_bytes([
                        buf[offset + 16],
                        buf[offset + 17],
                        buf[offset + 18],
                        buf[offset + 19],
                    ]);
                    if err_code != 0 {
                        return Err(SourceError::Io(std::io::Error::from_raw_os_error(
                            -err_code,
                        )));
                    }
                }
                done = true;
                break;
            }
            if hdr.nlmsg_type == RTM_NEWLINK
                && msg_len >= size_of::<NlMsgHdr>() + size_of::<IfInfoMsg>()
            {
                let payload = &buf[offset + size_of::<NlMsgHdr>()..offset + msg_len];
                if let Some(item) = parse_rtm_newlink(payload) {
                    results.push(item);
                }
            }
            offset += nlmsg_align(msg_len);
        }
        if done {
            break;
        }
    }

    results.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(results)
}

fn parse_rtm_newlink(payload: &[u8]) -> Option<NetIfCounterReading> {
    if payload.len() < size_of::<IfInfoMsg>() {
        return None;
    }
    let ifi: IfInfoMsg = unsafe { std::ptr::read_unaligned(payload.as_ptr().cast()) };
    let mut pos = nlmsg_align(size_of::<IfInfoMsg>());

    let mut name: Option<String> = None;
    let mut operstate = "unknown".to_string();
    let mut mac = Vec::new();
    let mut mtu = 0u32;
    let mut kind = String::new();
    let mut parent_ifindex = 0u32;
    let mut master_ifindex = 0u32;
    let mut vlan_id = 0u32;
    let mut stats64: Option<[u64; 8]> = None;
    let mut stats32: Option<[u64; 8]> = None;

    while pos + size_of::<RtAttr>() <= payload.len() {
        let rta: RtAttr = unsafe { std::ptr::read_unaligned(payload[pos..].as_ptr().cast()) };
        let rta_len = rta.rta_len as usize;
        if rta_len < size_of::<RtAttr>() || pos + rta_len > payload.len() {
            break;
        }
        let val = &payload[pos + size_of::<RtAttr>()..pos + rta_len];
        let rta_type = rta.rta_type & 0x3fff; // strip NLA_F_NESTED / NLA_F_NET_BYTEORDER
        match rta_type {
            IFLA_IFNAME => {
                let nul_end = val.iter().position(|&b| b == 0).unwrap_or(val.len());
                if let Ok(s) = std::str::from_utf8(&val[..nul_end]) {
                    if !s.is_empty() {
                        name = Some(s.to_string());
                    }
                }
            }
            IFLA_OPERSTATE if !val.is_empty() => {
                operstate = operstate_name(val[0]).to_string();
            }
            IFLA_ADDRESS if val.len() == 6 => {
                mac = val.to_vec();
            }
            IFLA_MTU if val.len() >= 4 => {
                mtu = u32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
            }
            IFLA_LINK if val.len() >= 4 => {
                parent_ifindex = u32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
            }
            IFLA_MASTER if val.len() >= 4 => {
                master_ifindex = u32::from_ne_bytes(val[..4].try_into().unwrap());
            }
            IFLA_LINKINFO => {
                let (k, vid) = parse_linkinfo(val);
                if !k.is_empty() {
                    kind = k;
                }
                if vid > 0 {
                    vlan_id = vid;
                }
            }
            IFLA_STATS64 if val.len() >= 64 => {
                let mut arr = [0u64; 8];
                for (i, slot) in arr.iter_mut().enumerate() {
                    let b = &val[i * 8..i * 8 + 8];
                    *slot = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                }
                stats64 = Some(arr);
            }
            IFLA_STATS if val.len() >= 32 => {
                let mut arr = [0u64; 8];
                for (i, slot) in arr.iter_mut().enumerate() {
                    let b = &val[i * 4..i * 4 + 4];
                    *slot = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as u64;
                }
                stats32 = Some(arr);
            }
            _ => {}
        }
        pos += nlmsg_align(rta_len);
    }

    let name = name?;
    let s = stats64.or(stats32).unwrap_or([0; 8]);
    // rtnl_link_stats64 order:
    // [0] rx_packets, [1] tx_packets, [2] rx_bytes, [3] tx_bytes,
    // [4] rx_errors, [5] tx_errors, [6] rx_dropped, [7] tx_dropped
    Some(NetIfCounterReading {
        ifindex: ifi.ifi_index.max(0) as u32,
        hardware_type: ifi.ifi_type,
        master_ifindex,
        name,
        operstate,
        mac,
        mtu,
        kind,
        parent_ifindex,
        vlan_id,
        rx_packets: s[0],
        tx_packets: s[1],
        rx_bytes: s[2],
        tx_bytes: s[3],
        rx_errors: s[4],
        tx_errors: s[5],
        rx_dropped: s[6],
        tx_dropped: s[7],
    })
}

fn parse_linkinfo(buf: &[u8]) -> (String, u32) {
    let mut kind = String::new();
    let mut vlan_id = 0u32;
    let mut pos = 0usize;
    while pos + size_of::<RtAttr>() <= buf.len() {
        let rta: RtAttr = unsafe { std::ptr::read_unaligned(buf[pos..].as_ptr().cast()) };
        let rta_len = rta.rta_len as usize;
        if rta_len < size_of::<RtAttr>() || pos + rta_len > buf.len() {
            break;
        }
        let val = &buf[pos + size_of::<RtAttr>()..pos + rta_len];
        match rta.rta_type & 0x3fff {
            IFLA_INFO_KIND => {
                let nul_end = val.iter().position(|&b| b == 0).unwrap_or(val.len());
                if let Ok(s) = std::str::from_utf8(&val[..nul_end]) {
                    kind = s.to_string();
                }
            }
            IFLA_INFO_DATA => {
                let mut dpos = 0usize;
                while dpos + size_of::<RtAttr>() <= val.len() {
                    let drta: RtAttr =
                        unsafe { std::ptr::read_unaligned(val[dpos..].as_ptr().cast()) };
                    let dlen = drta.rta_len as usize;
                    if dlen < size_of::<RtAttr>() || dpos + dlen > val.len() {
                        break;
                    }
                    let dval = &val[dpos + size_of::<RtAttr>()..dpos + dlen];
                    if (drta.rta_type & 0x3fff) == IFLA_VLAN_ID && dval.len() >= 2 {
                        vlan_id = u16::from_ne_bytes([dval[0], dval[1]]) as u32;
                    }
                    dpos += nlmsg_align(dlen);
                }
            }
            _ => {}
        }
        pos += nlmsg_align(rta_len);
    }
    if kind != "vlan" {
        vlan_id = 0;
    }
    (kind, vlan_id)
}

fn open_rtnetlink_socket() -> Result<OwnedFd, SourceError> {
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.kind() {
            std::io::ErrorKind::PermissionDenied => {
                SourceError::PermissionDenied(format!("netlink socket denied: {err}"))
            }
            _ => SourceError::Unavailable(format!("netlink socket failed: {err}")),
        });
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let tv = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    let mut local: libc::sockaddr_nl = unsafe { zeroed() };
    local.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    if unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&local as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(SourceError::Io(std::io::Error::last_os_error()));
    }
    Ok(fd)
}

fn dump_rtnetlink<T>(
    req: &T,
    expected_type: u16,
    mut on_msg: impl FnMut(&[u8]),
) -> Result<(), SourceError> {
    let fd = open_rtnetlink_socket()?;
    let mut kernel: libc::sockaddr_nl = unsafe { zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let sent = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            (req as *const T).cast(),
            size_of::<T>(),
            0,
            (&kernel as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return Err(SourceError::Io(std::io::Error::last_os_error()));
    }
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(SourceError::Io(std::io::Error::last_os_error()));
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        let mut offset = 0usize;
        let mut done = false;
        while offset + size_of::<NlMsgHdr>() <= n {
            let hdr: NlMsgHdr = unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast()) };
            let msg_len = hdr.nlmsg_len as usize;
            if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
                break;
            }
            if hdr.nlmsg_type == NLMSG_DONE {
                done = true;
                break;
            }
            if hdr.nlmsg_type == NLMSG_ERROR {
                if msg_len >= size_of::<NlMsgHdr>() + 4 {
                    let err_code =
                        i32::from_ne_bytes(buf[offset + 16..offset + 20].try_into().unwrap());
                    if err_code != 0 {
                        return Err(SourceError::Io(std::io::Error::from_raw_os_error(
                            -err_code,
                        )));
                    }
                }
                done = true;
                break;
            }
            if hdr.nlmsg_type == expected_type {
                on_msg(&buf[offset + size_of::<NlMsgHdr>()..offset + msg_len]);
            }
            offset += nlmsg_align(msg_len);
        }
        if done {
            break;
        }
    }
    Ok(())
}

pub fn query_rtnetlink_routes(
    ifnames: &HashMap<u32, String>,
) -> Result<Vec<RouteReading>, SourceError> {
    let mut out = Vec::new();
    for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
        let req = GetRouteReq {
            hdr: NlMsgHdr {
                nlmsg_len: size_of::<GetRouteReq>() as u32,
                nlmsg_type: RTM_GETROUTE,
                nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
                nlmsg_seq: 1,
                nlmsg_pid: 0,
            },
            rtm: RtMsg {
                rtm_family: family,
                rtm_dst_len: 0,
                rtm_src_len: 0,
                rtm_tos: 0,
                rtm_table: 0,
                rtm_protocol: 0,
                rtm_scope: 0,
                rtm_type: 0,
                rtm_flags: 0,
            },
        };
        dump_rtnetlink(&req, RTM_NEWROUTE, |payload| {
            if payload.len() < size_of::<RtMsg>() {
                return;
            }
            let rtm: RtMsg = unsafe { std::ptr::read_unaligned(payload.as_ptr().cast()) };
            let ip_len = if rtm.rtm_family == libc::AF_INET as u8 {
                4
            } else if rtm.rtm_family == libc::AF_INET6 as u8 {
                16
            } else {
                return;
            };
            let mut dst_ip = vec![0u8; ip_len];
            let mut gateway_ip = Vec::new();
            let mut out_iface = String::new();
            let mut metric = 0u32;
            let mut table_id = rtm.rtm_table as u32;
            let mut pos = nlmsg_align(size_of::<RtMsg>());
            while pos + size_of::<RtAttr>() <= payload.len() {
                let rta: RtAttr =
                    unsafe { std::ptr::read_unaligned(payload[pos..].as_ptr().cast()) };
                let rta_len = rta.rta_len as usize;
                if rta_len < size_of::<RtAttr>() || pos + rta_len > payload.len() {
                    break;
                }
                let val = &payload[pos + size_of::<RtAttr>()..pos + rta_len];
                match rta.rta_type & 0x3fff {
                    RTA_DST if val.len() == 4 || val.len() == 16 => dst_ip = val.to_vec(),
                    RTA_GATEWAY if val.len() == 4 || val.len() == 16 => gateway_ip = val.to_vec(),
                    RTA_OIF if val.len() >= 4 => {
                        let idx = u32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
                        if let Some(n) = ifnames.get(&idx) {
                            out_iface = n.clone();
                        }
                    }
                    RTA_PRIORITY if val.len() >= 4 => {
                        metric = u32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
                    }
                    RTA_TABLE if val.len() >= 4 => {
                        table_id = u32::from_ne_bytes([val[0], val[1], val[2], val[3]]);
                    }
                    _ => {}
                }
                pos += nlmsg_align(rta_len);
            }
            out.push(RouteReading {
                dst_ip,
                prefix_len: rtm.rtm_dst_len as u32,
                gateway_ip,
                out_iface,
                metric,
                table_id,
            });
        })?;
    }
    Ok(out)
}

pub fn query_rtnetlink_neighbors(
    ifnames: &HashMap<u32, String>,
) -> Result<Vec<NeighborReading>, SourceError> {
    let mut out = Vec::new();
    for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
        let req = GetNeighReq {
            hdr: NlMsgHdr {
                nlmsg_len: size_of::<GetNeighReq>() as u32,
                nlmsg_type: RTM_GETNEIGH,
                nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
                nlmsg_seq: 1,
                nlmsg_pid: 0,
            },
            ndm: NdMsg {
                ndm_family: family,
                ndm_pad1: 0,
                ndm_pad2: 0,
                ndm_ifindex: 0,
                ndm_state: 0,
                ndm_flags: 0,
                ndm_type: 0,
            },
        };
        dump_rtnetlink(&req, RTM_NEWNEIGH, |payload| {
            if payload.len() < size_of::<NdMsg>() {
                return;
            }
            let ndm: NdMsg = unsafe { std::ptr::read_unaligned(payload.as_ptr().cast()) };
            let iface = ifnames
                .get(&(ndm.ndm_ifindex.max(0) as u32))
                .cloned()
                .or_else(|| super::ebpf::interface_name(ndm.ndm_ifindex.max(0) as u32))
                .unwrap_or_default();
            let mut ip = Vec::new();
            let mut mac = Vec::new();
            let mut pos = nlmsg_align(size_of::<NdMsg>());
            while pos + size_of::<RtAttr>() <= payload.len() {
                let rta: RtAttr =
                    unsafe { std::ptr::read_unaligned(payload[pos..].as_ptr().cast()) };
                let rta_len = rta.rta_len as usize;
                if rta_len < size_of::<RtAttr>() || pos + rta_len > payload.len() {
                    break;
                }
                let val = &payload[pos + size_of::<RtAttr>()..pos + rta_len];
                match rta.rta_type & 0x3fff {
                    NDA_DST if val.len() == 4 || val.len() == 16 => ip = val.to_vec(),
                    NDA_LLADDR if val.len() == 6 => mac = val.to_vec(),
                    _ => {}
                }
                pos += nlmsg_align(rta_len);
            }
            if !ip.is_empty() {
                out.push(NeighborReading {
                    ip,
                    mac,
                    iface,
                    state: ndm.ndm_state as u32,
                });
            }
        })?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netlink_reads_loopback_interface_without_privileges() {
        let src = NetlinkNetSource::new();
        let ifaces = src.read_via_netlink().unwrap();
        let lo = ifaces.iter().find(|i| i.name == "lo").expect("lo present");
        assert!(lo.ifindex > 0);
    }
}
