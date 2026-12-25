use std::env;
use std::mem::{size_of, zeroed};
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLA_F_NESTED: u16 = 0x8000;
const NLA_TYPE_MASK: u16 = 0x3fff;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const WG_CMD_SET_DEVICE: u8 = 1;
const WGDEVICE_A_IFNAME: u16 = 2;
const WGDEVICE_A_PRIVATE_KEY: u16 = 3;
const WGDEVICE_A_FLAGS: u16 = 5;
const WGDEVICE_A_PEERS: u16 = 8;
const WGDEVICE_F_REPLACE_PEERS: u32 = 1 << 0;

const WGPEER_A_PUBLIC_KEY: u16 = 1;
const WGPEER_A_FLAGS: u16 = 3;
const WGPEER_A_ENDPOINT: u16 = 4;
const WGPEER_A_ALLOWEDIPS: u16 = 9;
const WGPEER_F_REPLACE_ALLOWEDIPS: u32 = 1 << 1;

const WGALLOWEDIP_A_FAMILY: u16 = 1;
const WGALLOWEDIP_A_IPADDR: u16 = 2;
const WGALLOWEDIP_A_CIDR_MASK: u16 = 3;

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

fn nl_align(n: usize) -> usize {
    (n + 3) & !3
}

fn push_attr(buf: &mut Vec<u8>, attr_type: u16, payload: &[u8]) {
    let total = size_of::<NlAttr>() + payload.len();
    let aligned = nl_align(total);
    buf.extend_from_slice(&(total as u16).to_ne_bytes());
    buf.extend_from_slice(&attr_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    buf.resize(buf.len() + (aligned - total), 0);
}

fn push_nested<F: FnOnce(&mut Vec<u8>)>(buf: &mut Vec<u8>, attr_type: u16, f: F) {
    let start = buf.len();
    buf.resize(start + size_of::<NlAttr>(), 0);
    f(buf);
    let len = buf.len() - start;
    buf[start..start + 2].copy_from_slice(&(len as u16).to_ne_bytes());
    buf[start + 2..start + 4].copy_from_slice(&(attr_type | NLA_F_NESTED).to_ne_bytes());
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if i + 1 < input.len() {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if i + 2 < input.len() {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}

fn open_genl() -> OwnedFd {
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_GENERIC,
        )
    };
    assert!(fd >= 0, "socket NETLINK_GENERIC failed");
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut local: libc::sockaddr_nl = unsafe { zeroed() };
    local.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&local as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    assert!(rc >= 0, "bind failed");
    owned
}

fn send_and_recv(fd: &OwnedFd, msg: &[u8]) -> Vec<u8> {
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
    assert!(sent >= 0, "sendto failed");
    let mut buf = vec![0u8; 16 * 1024];
    let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
    assert!(n >= 0, "recv failed");
    buf.truncate(n as usize);
    buf
}

fn resolve_wg_family(fd: &OwnedFd) -> u16 {
    let mut msg = vec![0u8; size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>()];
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
    let buf = send_and_recv(fd, &msg);
    let mut pos = size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>();
    while pos + size_of::<NlAttr>() <= buf.len() {
        let a: NlAttr = unsafe { std::ptr::read_unaligned(buf[pos..].as_ptr().cast()) };
        let alen = a.nla_len as usize;
        if alen < size_of::<NlAttr>() || pos + alen > buf.len() {
            break;
        }
        if (a.nla_type & NLA_TYPE_MASK) == CTRL_ATTR_FAMILY_ID && alen >= 6 {
            return u16::from_ne_bytes([buf[pos + 4], buf[pos + 5]]);
        }
        pos += nl_align(alen);
    }
    panic!("wireguard genetlink family not found");
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: setup_wg_test <ifname> <ipv4:port>");
        std::process::exit(2);
    }
    let ifname = &args[1];
    let (ip_str, port_str) = args[2].split_once(':').expect("endpoint must be ipv4:port");
    let ip: Ipv4Addr = ip_str.parse().expect("valid ipv4");
    let port: u16 = port_str.parse().expect("valid port");

    // Throwaway test-only keys inside isolated netns; private key is never printed.
    let mut priv_key = [0x42u8; 32];
    priv_key[0] &= 248;
    priv_key[31] &= 127;
    priv_key[31] |= 64;
    let peer_pub: [u8; 32] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xf0,
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10, 0x12,
    ];

    let mut endpoint = [0u8; 16];
    endpoint[0..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
    endpoint[2..4].copy_from_slice(&port.to_be_bytes());
    endpoint[4..8].copy_from_slice(&ip.octets());

    let fd = open_genl();
    let family = resolve_wg_family(&fd);

    let mut msg = vec![0u8; size_of::<NlMsgHdr>() + size_of::<GenlMsgHdr>()];
    let mut ifbytes = ifname.as_bytes().to_vec();
    ifbytes.push(0);
    push_attr(&mut msg, WGDEVICE_A_IFNAME, &ifbytes);
    push_attr(&mut msg, WGDEVICE_A_PRIVATE_KEY, &priv_key);
    push_attr(
        &mut msg,
        WGDEVICE_A_FLAGS,
        &WGDEVICE_F_REPLACE_PEERS.to_ne_bytes(),
    );
    push_nested(&mut msg, WGDEVICE_A_PEERS, |peers| {
        push_nested(peers, 0, |peer| {
            push_attr(peer, WGPEER_A_PUBLIC_KEY, &peer_pub);
            push_attr(
                peer,
                WGPEER_A_FLAGS,
                &WGPEER_F_REPLACE_ALLOWEDIPS.to_ne_bytes(),
            );
            push_attr(peer, WGPEER_A_ENDPOINT, &endpoint);
            push_nested(peer, WGPEER_A_ALLOWEDIPS, |ips| {
                push_nested(ips, 0, |ip_attr| {
                    push_attr(
                        ip_attr,
                        WGALLOWEDIP_A_FAMILY,
                        &(libc::AF_INET as u16).to_ne_bytes(),
                    );
                    push_attr(
                        ip_attr,
                        WGALLOWEDIP_A_IPADDR,
                        &Ipv4Addr::new(10, 99, 0, 2).octets(),
                    );
                    push_attr(ip_attr, WGALLOWEDIP_A_CIDR_MASK, &[32u8]);
                });
            });
        });
    });

    let hdr = NlMsgHdr {
        nlmsg_len: msg.len() as u32,
        nlmsg_type: family,
        nlmsg_flags: NLM_F_REQUEST | NLM_F_ACK,
        nlmsg_seq: 2,
        nlmsg_pid: 0,
    };
    let ghdr = GenlMsgHdr {
        cmd: WG_CMD_SET_DEVICE,
        version: 1,
        reserved: 0,
    };
    unsafe {
        std::ptr::write_unaligned(msg.as_mut_ptr().cast(), hdr);
        std::ptr::write_unaligned(msg.as_mut_ptr().add(size_of::<NlMsgHdr>()).cast(), ghdr);
    }

    let resp = send_and_recv(&fd, &msg);
    let h: NlMsgHdr = unsafe { std::ptr::read_unaligned(resp.as_ptr().cast()) };
    assert_eq!(h.nlmsg_type, NLMSG_ERROR, "expected NLMSG_ERROR ack");
    let err = i32::from_ne_bytes(
        resp[size_of::<NlMsgHdr>()..size_of::<NlMsgHdr>() + 4]
            .try_into()
            .unwrap(),
    );
    assert_eq!(err, 0, "WG_CMD_SET_DEVICE failed with errno={}", -err);
    println!("{}", b64_encode(&peer_pub));
}
