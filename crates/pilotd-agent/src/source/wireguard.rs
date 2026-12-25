use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::source::SourceError;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WireGuardPeerReading {
    pub iface: String,
    pub public_key: Vec<u8>,
    pub endpoint_ip: Vec<u8>,
    pub endpoint_port: u32,
    pub latest_handshake_sec: i64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_DUMP: u16 = 0x0300;
const NLA_TYPE_MASK: u16 = 0x3fff;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const WG_CMD_GET_DEVICE: u8 = 0;
const WGDEVICE_A_IFNAME: u16 = 2;
const WGDEVICE_A_PEERS: u16 = 8;
// Strictly never decode or retain WGDEVICE_A_PRIVATE_KEY (3) or WGPEER_A_PRESHARED_KEY (2).
const WGPEER_A_PUBLIC_KEY: u16 = 1;
const WGPEER_A_ENDPOINT: u16 = 4;
const WGPEER_A_LAST_HANDSHAKE_TIME: u16 = 6;
const WGPEER_A_RX_BYTES: u16 = 7;
const WGPEER_A_TX_BYTES: u16 = 8;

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
struct GenlMsgHdr {
    cmd: u8,
    version: u8,
    reserved: u16,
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

fn push_attr(buf: &mut Vec<u8>, attr_type: u16, payload: &[u8]) {
    let total = size_of::<NlAttr>() + payload.len();
    let aligned = nl_align(total);
    buf.extend_from_slice(&(total as u16).to_ne_bytes());
    buf.extend_from_slice(&attr_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    buf.resize(buf.len() + (aligned - total), 0);
}

fn open_genl_socket() -> Result<OwnedFd, SourceError> {
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_GENERIC,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(libc::EPERM) | Some(libc::EACCES) => {
                SourceError::PermissionDenied(format!("genetlink socket denied: {err}"))
            }
            _ => SourceError::Unavailable(format!("genetlink socket failed: {err}")),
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

fn map_nl_errno(errno: i32, ctx: &str) -> SourceError {
    match errno {
        libc::EPERM | libc::EACCES => {
            SourceError::PermissionDenied(format!("{ctx}: permission denied (errno={errno})"))
        }
        libc::ENOENT | libc::ENODEV | libc::EPROTONOSUPPORT => {
            SourceError::Unavailable(format!("{ctx}: unavailable (errno={errno})"))
        }
        _ => SourceError::Io(std::io::Error::from_raw_os_error(errno)),
    }
}

fn send_genl_msg(fd: &OwnedFd, msg: &[u8]) -> Result<(), SourceError> {
    let mut kernel: libc::sockaddr_nl = unsafe { zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let sent = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            msg.as_ptr().cast(),
            msg.len(),
            0,
            (&kernel as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(e) => map_nl_errno(e, "genetlink send"),
            None => SourceError::Io(err),
        });
    }
    Ok(())
}

fn resolve_wireguard_family(fd: &OwnedFd) -> Result<Option<u16>, SourceError> {
    let mut msg = Vec::with_capacity(64);
    msg.resize(size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>(), 0);
    push_attr(&mut msg, CTRL_ATTR_FAMILY_NAME, b"wireguard\0");
    let hdr = NlMsgHdr {
        nlmsg_len: msg.len() as u32,
        nlmsg_type: GENL_ID_CTRL,
        nlmsg_flags: NLM_F_REQUEST,
        nlmsg_seq: 1,
        nlmsg_pid: 0,
    };
    let ghdr = GenlMsgHdr {
        cmd: CTRL_CMD_GETFAMILY,
        version: 1,
        reserved: 0,
    };
    unsafe {
        std::ptr::write_unaligned(msg.as_mut_ptr().cast(), hdr);
        std::ptr::write_unaligned(msg.as_mut_ptr().add(size_of::<NlMsgHdr>()).cast(), ghdr);
    }
    send_genl_msg(fd, &msg)?;

    let mut buf = vec![0u8; 16 * 1024];
    let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
    if n < 0 {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(e) => map_nl_errno(e, "resolve wireguard family"),
            None => SourceError::Io(err),
        });
    }
    let n = n as usize;
    let mut offset = 0usize;
    while offset + size_of::<NlMsgHdr>() <= n {
        let h: NlMsgHdr = unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast()) };
        let msg_len = h.nlmsg_len as usize;
        if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
            break;
        }
        if h.nlmsg_type == NLMSG_ERROR && msg_len >= size_of::<NlMsgHdr>() + 4 {
            let err_code = i32::from_ne_bytes(
                buf[offset + size_of::<NlMsgHdr>()..offset + size_of::<NlMsgHdr>() + 4]
                    .try_into()
                    .unwrap(),
            );
            if err_code == -libc::ENOENT {
                return Ok(None);
            }
            if err_code != 0 {
                return Err(map_nl_errno(-err_code, "resolve wireguard family"));
            }
        }
        if h.nlmsg_type == GENL_ID_CTRL
            && msg_len >= size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>()
        {
            let mut pos = offset + size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>();
            let end = offset + msg_len;
            while pos + size_of::<NlAttr>() <= end {
                let a: NlAttr = unsafe { std::ptr::read_unaligned(buf[pos..].as_ptr().cast()) };
                let a_len = a.nla_len as usize;
                if a_len < size_of::<NlAttr>() || pos + a_len > end {
                    break;
                }
                if (a.nla_type & NLA_TYPE_MASK) == CTRL_ATTR_FAMILY_ID && a_len >= 6 {
                    let val = &buf[pos + size_of::<NlAttr>()..pos + size_of::<NlAttr>() + 2];
                    return Ok(Some(u16::from_ne_bytes([val[0], val[1]])));
                }
                pos += nl_align(a_len);
            }
        }
        offset += nl_align(msg_len);
    }
    Ok(None)
}

fn parse_endpoint(val: &[u8]) -> (Vec<u8>, u32) {
    if val.len() < 2 {
        return (Vec::new(), 0);
    }
    let family = u16::from_ne_bytes([val[0], val[1]]) as i32;
    if family == libc::AF_INET && val.len() >= 8 {
        let port = u16::from_be_bytes([val[2], val[3]]) as u32;
        (val[4..8].to_vec(), port)
    } else if family == libc::AF_INET6 && val.len() >= 24 {
        let port = u16::from_be_bytes([val[2], val[3]]) as u32;
        (val[8..24].to_vec(), port)
    } else {
        (Vec::new(), 0)
    }
}

fn parse_peer(iface: &str, attrs: &[u8]) -> Option<WireGuardPeerReading> {
    let mut peer = WireGuardPeerReading {
        iface: iface.to_string(),
        ..Default::default()
    };
    let mut pos = 0usize;
    while pos + size_of::<NlAttr>() <= attrs.len() {
        let a: NlAttr = unsafe { std::ptr::read_unaligned(attrs[pos..].as_ptr().cast()) };
        let a_len = a.nla_len as usize;
        if a_len < size_of::<NlAttr>() || pos + a_len > attrs.len() {
            break;
        }
        let val = &attrs[pos + size_of::<NlAttr>()..pos + a_len];
        match a.nla_type & NLA_TYPE_MASK {
            WGPEER_A_PUBLIC_KEY if val.len() == 32 => {
                peer.public_key = val.to_vec();
            }
            WGPEER_A_ENDPOINT => {
                let (ip, port) = parse_endpoint(val);
                peer.endpoint_ip = ip;
                peer.endpoint_port = port;
            }
            WGPEER_A_LAST_HANDSHAKE_TIME if val.len() >= 8 => {
                peer.latest_handshake_sec = i64::from_ne_bytes(val[0..8].try_into().unwrap());
            }
            WGPEER_A_RX_BYTES if val.len() >= 8 => {
                peer.rx_bytes = u64::from_ne_bytes(val[0..8].try_into().unwrap());
            }
            WGPEER_A_TX_BYTES if val.len() >= 8 => {
                peer.tx_bytes = u64::from_ne_bytes(val[0..8].try_into().unwrap());
            }
            _ => {
                // Explicitly ignore preshared key and unused attributes.
            }
        }
        pos += nl_align(a_len);
    }
    if peer.public_key.len() == 32 {
        Some(peer)
    } else {
        None
    }
}

pub fn query_wireguard_peers(
    wg_ifaces: &[String],
) -> Result<Vec<WireGuardPeerReading>, SourceError> {
    if wg_ifaces.is_empty() {
        return Ok(Vec::new());
    }
    let fd = open_genl_socket()?;
    let Some(family_id) = resolve_wireguard_family(&fd)? else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut seq = 2u32;
    let mut buf = vec![0u8; 64 * 1024];

    for iface in wg_ifaces {
        let mut msg = Vec::with_capacity(64);
        msg.resize(size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>(), 0);
        let mut name_bytes = iface.as_bytes().to_vec();
        name_bytes.push(0);
        push_attr(&mut msg, WGDEVICE_A_IFNAME, &name_bytes);
        let hdr = NlMsgHdr {
            nlmsg_len: msg.len() as u32,
            nlmsg_type: family_id,
            nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
            nlmsg_seq: seq,
            nlmsg_pid: 0,
        };
        seq = seq.wrapping_add(1);
        let ghdr = GenlMsgHdr {
            cmd: WG_CMD_GET_DEVICE,
            version: 1,
            reserved: 0,
        };
        unsafe {
            std::ptr::write_unaligned(msg.as_mut_ptr().cast(), hdr);
            std::ptr::write_unaligned(msg.as_mut_ptr().add(size_of::<NlMsgHdr>()).cast(), ghdr);
        }
        send_genl_msg(&fd, &msg)?;

        loop {
            let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                return Err(match err.raw_os_error() {
                    Some(e) => map_nl_errno(e, "wg get device"),
                    None => SourceError::Io(err),
                });
            }
            if n == 0 {
                break;
            }
            let n = n as usize;
            let mut offset = 0usize;
            let mut done = false;
            while offset + size_of::<NlMsgHdr>() <= n {
                let h: NlMsgHdr =
                    unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast()) };
                let msg_len = h.nlmsg_len as usize;
                if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
                    break;
                }
                if h.nlmsg_type == NLMSG_DONE {
                    done = true;
                    break;
                }
                if h.nlmsg_type == NLMSG_ERROR {
                    if msg_len >= size_of::<NlMsgHdr>() + 4 {
                        let err_code = i32::from_ne_bytes(
                            buf[offset + size_of::<NlMsgHdr>()..offset + size_of::<NlMsgHdr>() + 4]
                                .try_into()
                                .unwrap(),
                        );
                        if err_code != 0 {
                            return Err(map_nl_errno(-err_code, "wg get device"));
                        }
                    }
                    done = true;
                    break;
                }
                if h.nlmsg_type == family_id
                    && msg_len >= size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>()
                {
                    let mut pos = offset + size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>();
                    let end = offset + msg_len;
                    while pos + size_of::<NlAttr>() <= end {
                        let a: NlAttr =
                            unsafe { std::ptr::read_unaligned(buf[pos..].as_ptr().cast()) };
                        let a_len = a.nla_len as usize;
                        if a_len < size_of::<NlAttr>() || pos + a_len > end {
                            break;
                        }
                        if (a.nla_type & NLA_TYPE_MASK) == WGDEVICE_A_PEERS {
                            let peers_buf = &buf[pos + size_of::<NlAttr>()..pos + a_len];
                            let mut ppos = 0usize;
                            while ppos + size_of::<NlAttr>() <= peers_buf.len() {
                                let pa: NlAttr = unsafe {
                                    std::ptr::read_unaligned(peers_buf[ppos..].as_ptr().cast())
                                };
                                let pa_len = pa.nla_len as usize;
                                if pa_len < size_of::<NlAttr>() || ppos + pa_len > peers_buf.len() {
                                    break;
                                }
                                let pval = &peers_buf[ppos + size_of::<NlAttr>()..ppos + pa_len];
                                if let Some(peer) = parse_peer(iface, pval) {
                                    out.push(peer);
                                }
                                ppos += nl_align(pa_len);
                            }
                        }
                        pos += nl_align(a_len);
                    }
                }
                offset += nl_align(msg_len);
            }
            if done {
                break;
            }
        }
    }
    Ok(out)
}
