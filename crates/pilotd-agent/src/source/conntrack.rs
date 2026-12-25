use std::fs;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;

use crate::source::SourceError;

const NETLINK_NETFILTER: libc::c_int = 12;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_DUMP: u16 = 0x0300;
const NLA_TYPE_MASK: u16 = 0x3fff;

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_GET_STATS_CPU: u16 = 4;
const NFNETLINK_V0: u8 = 0;

// Linux ctattr_stats_cpu enum values (include/uapi/linux/netfilter/nfnetlink_conntrack.h).
pub const CTA_STATS_INSERT_FAILED: u16 = 9;
pub const CTA_STATS_DROP: u16 = 10;
pub const CTA_STATS_EARLY_DROP: u16 = 11;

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
struct NfGenMsg {
    nfgen_family: u8,
    version: u8,
    res_id: u16, // big-endian CPU id in stats replies
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NlAttr {
    nla_len: u16,
    nla_type: u16,
}

fn nl_align(len: usize) -> usize {
    (len + 3) & !3
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConntrackCapacity {
    pub count: u64,
    pub max: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConntrackCpuStats {
    pub cpu_id: u16,
    pub insert_failed: Option<u32>,
    pub drop: Option<u32>,
    pub early_drop: Option<u32>,
}

pub trait ConntrackStatsSource: Send + Sync {
    fn read_capacity(&self) -> Result<ConntrackCapacity, SourceError>;
    fn read_cpu_stats(&self) -> Result<Vec<ConntrackCpuStats>, SourceError>;
}

pub struct SysfsCtnetlinkStatsSource {
    netfilter_dir: PathBuf,
}

impl SysfsCtnetlinkStatsSource {
    pub fn new(netfilter_dir: PathBuf) -> Self {
        Self { netfilter_dir }
    }

    pub fn from_proc_root(proc_root: &std::path::Path) -> Self {
        Self {
            netfilter_dir: proc_root.join("sys/net/netfilter"),
        }
    }
}

fn read_sysctl_u64(path: &std::path::Path) -> Result<u64, SourceError> {
    let raw = fs::read_to_string(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            SourceError::Unavailable(format!("sysctl missing: {}", path.display()))
        }
        std::io::ErrorKind::PermissionDenied => {
            SourceError::PermissionDenied(format!("sysctl denied: {}", path.display()))
        }
        _ => SourceError::Io(e),
    })?;
    raw.trim()
        .parse::<u64>()
        .map_err(|e| SourceError::Parse(format!("invalid integer in {}: {e}", path.display())))
}

impl ConntrackStatsSource for SysfsCtnetlinkStatsSource {
    fn read_capacity(&self) -> Result<ConntrackCapacity, SourceError> {
        let count = read_sysctl_u64(&self.netfilter_dir.join("nf_conntrack_count"))?;
        let max = read_sysctl_u64(&self.netfilter_dir.join("nf_conntrack_max"))?;
        Ok(ConntrackCapacity { count, max })
    }

    fn read_cpu_stats(&self) -> Result<Vec<ConntrackCpuStats>, SourceError> {
        query_ctnetlink_stats_cpu()
    }
}

pub fn parse_ctnetlink_stats_message(payload: &[u8]) -> Option<ConntrackCpuStats> {
    if payload.len() < size_of::<NfGenMsg>() {
        return None;
    }
    let nfgen: NfGenMsg = unsafe { std::ptr::read_unaligned(payload.as_ptr().cast()) };
    let cpu_id = u16::from_be(nfgen.res_id);
    let mut stats = ConntrackCpuStats {
        cpu_id,
        ..Default::default()
    };

    let mut offset = nl_align(size_of::<NfGenMsg>());
    while offset + size_of::<NlAttr>() <= payload.len() {
        let attr: NlAttr =
            unsafe { std::ptr::read_unaligned(payload[offset..].as_ptr().cast::<NlAttr>()) };
        let attr_len = attr.nla_len as usize;
        if attr_len < size_of::<NlAttr>() || offset + attr_len > payload.len() {
            break;
        }
        let val = &payload[offset + size_of::<NlAttr>()..offset + attr_len];
        let attr_type = attr.nla_type & NLA_TYPE_MASK;
        if val.len() >= 4 {
            let num = u32::from_be_bytes([val[0], val[1], val[2], val[3]]);
            match attr_type {
                CTA_STATS_INSERT_FAILED => stats.insert_failed = Some(num),
                CTA_STATS_DROP => stats.drop = Some(num),
                CTA_STATS_EARLY_DROP => stats.early_drop = Some(num),
                _ => {}
            }
        }
        offset += nl_align(attr_len);
    }
    Some(stats)
}

fn open_nfnetlink_socket() -> Result<OwnedFd, SourceError> {
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            NETLINK_NETFILTER,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(libc::EPERM) | Some(libc::EACCES) => {
                SourceError::PermissionDenied(format!("ctnetlink socket denied: {err}"))
            }
            Some(libc::EPROTONOSUPPORT) | Some(libc::EAFNOSUPPORT) => {
                SourceError::Unavailable(format!("ctnetlink unsupported: {err}"))
            }
            _ => SourceError::Io(err),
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

pub fn query_ctnetlink_stats_cpu() -> Result<Vec<ConntrackCpuStats>, SourceError> {
    let fd = open_nfnetlink_socket()?;
    let msg_type = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_GET_STATS_CPU;
    let total_len = size_of::<NlMsgHdr>() + size_of::<NfGenMsg>();
    let seq = 1u32;

    let mut req = Vec::with_capacity(total_len);
    let hdr = NlMsgHdr {
        nlmsg_len: total_len as u32,
        nlmsg_type: msg_type,
        nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
        nlmsg_seq: seq,
        nlmsg_pid: 0,
    };
    let nfgen = NfGenMsg {
        nfgen_family: libc::AF_UNSPEC as u8,
        version: NFNETLINK_V0,
        res_id: 0,
    };
    let hdr_bytes: [u8; size_of::<NlMsgHdr>()] = unsafe { std::mem::transmute(hdr) };
    let gen_bytes: [u8; size_of::<NfGenMsg>()] = unsafe { std::mem::transmute(nfgen) };
    req.extend_from_slice(&hdr_bytes);
    req.extend_from_slice(&gen_bytes);

    let mut kernel: libc::sockaddr_nl = unsafe { zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let sent = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            req.as_ptr().cast(),
            req.len(),
            0,
            (&kernel as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(libc::EPERM) | Some(libc::EACCES) => {
                SourceError::PermissionDenied(format!("ctnetlink stats send denied: {err}"))
            }
            Some(libc::ENOENT) | Some(libc::EPROTONOSUPPORT) => {
                SourceError::Unavailable(format!("ctnetlink stats unavailable: {err}"))
            }
            _ => SourceError::Io(err),
        });
    }

    let mut out = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            return Err(match err.raw_os_error() {
                Some(libc::EPERM) | Some(libc::EACCES) => {
                    SourceError::PermissionDenied(format!("ctnetlink stats recv denied: {err}"))
                }
                _ => SourceError::Io(err),
            });
        }
        let n = n as usize;
        let mut offset = 0usize;
        while offset + size_of::<NlMsgHdr>() <= n {
            let msg_hdr: NlMsgHdr =
                unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast::<NlMsgHdr>()) };
            let msg_len = msg_hdr.nlmsg_len as usize;
            if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
                break;
            }
            let payload = &buf[offset + size_of::<NlMsgHdr>()..offset + msg_len];
            match msg_hdr.nlmsg_type {
                NLMSG_DONE => return Ok(out),
                NLMSG_ERROR => {
                    if payload.len() >= 4 {
                        let errno =
                            i32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
                        if errno == 0 {
                            return Ok(out);
                        }
                        let code = -errno;
                        return Err(match code {
                            libc::EPERM | libc::EACCES => SourceError::PermissionDenied(format!(
                                "ctnetlink stats denied (errno={code})"
                            )),
                            libc::ENOENT | libc::EPROTONOSUPPORT | libc::EOPNOTSUPP => {
                                SourceError::Unavailable(format!(
                                    "ctnetlink stats unavailable (errno={code})"
                                ))
                            }
                            _ => SourceError::Io(std::io::Error::from_raw_os_error(code)),
                        });
                    }
                    return Err(SourceError::Parse("truncated NLMSG_ERROR".into()));
                }
                t if t == msg_type => {
                    if let Some(stats) = parse_ctnetlink_stats_message(payload) {
                        out.push(stats);
                    }
                }
                _ => {}
            }
            offset += nl_align(msg_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_be32_attr(buf: &mut Vec<u8>, attr_type: u16, val: u32) {
        let len = (size_of::<NlAttr>() + 4) as u16;
        buf.extend_from_slice(&len.to_ne_bytes());
        buf.extend_from_slice(&attr_type.to_ne_bytes());
        buf.extend_from_slice(&val.to_be_bytes());
    }

    #[test]
    fn parses_ctnetlink_stats_cpu_payload_and_missing_fields() {
        let mut payload = vec![libc::AF_UNSPEC as u8, NFNETLINK_V0];
        payload.extend_from_slice(&3u16.to_be_bytes()); // CPU 3
        push_be32_attr(&mut payload, CTA_STATS_INSERT_FAILED, 7);
        push_be32_attr(&mut payload, CTA_STATS_DROP, 11);
        // deliberately omit CTA_STATS_EARLY_DROP
        let parsed = parse_ctnetlink_stats_message(&payload).unwrap();
        assert_eq!(parsed.cpu_id, 3);
        assert_eq!(parsed.insert_failed, Some(7));
        assert_eq!(parsed.drop, Some(11));
        assert_eq!(parsed.early_drop, None);
    }
}
