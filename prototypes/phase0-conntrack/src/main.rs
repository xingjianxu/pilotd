use std::collections::HashMap;
use std::fs;
use std::io;
use std::mem;
use std::os::raw::c_int;
use std::time::{Duration, Instant};

const NETLINK_NETFILTER: c_int = 12;
const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_GET: u16 = 1;
const IPCTNL_MSG_CT_GET_STATS_CPU: u16 = 4;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLA_TYPE_MASK: u16 = 0x3fff;

const CTA_TUPLE_ORIG: u16 = 1;
const CTA_PROTOINFO: u16 = 4;
const CTA_TUPLE_IP: u16 = 1;
const CTA_TUPLE_PROTO: u16 = 2;
const CTA_IP_V4_SRC: u16 = 1;
const CTA_IP_V4_DST: u16 = 2;
const CTA_IP_V6_SRC: u16 = 3;
const CTA_IP_V6_DST: u16 = 4;
const CTA_PROTO_NUM: u16 = 1;
const CTA_PROTO_SRC_PORT: u16 = 2;
const CTA_PROTO_DST_PORT: u16 = 3;
const CTA_PROTOINFO_TCP: u16 = 1;
const CTA_PROTOINFO_TCP_STATE: u16 = 1;

const CTA_STATS_INSERT_FAILED: u16 = 9;
const CTA_STATS_DROP: u16 = 10;
const CTA_STATS_EARLY_DROP: u16 = 11;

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
    res_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NlAttr {
    nla_len: u16,
    nla_type: u16,
}

struct NlSocket(c_int);

impl NlSocket {
    fn open(timeout_ms: u64) -> io::Result<Self> {
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                NETLINK_NETFILTER,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut rcvbuf: c_int = 4 * 1024 * 1024;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &mut rcvbuf as *mut c_int as *const libc::c_void,
                mem::size_of::<c_int>() as libc::socklen_t,
            );
            let tv = libc::timeval {
                tv_sec: (timeout_ms / 1000) as libc::time_t,
                tv_usec: ((timeout_ms % 1000) * 1000) as libc::suseconds_t,
            };
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const libc::timeval as *const libc::c_void,
                mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
        let mut addr: libc::sockaddr_nl = unsafe { mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
                mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(err);
        }
        Ok(Self(fd))
    }

    fn send_dump(&self, msg_type: u16, family: u8, seq: u32) -> io::Result<()> {
        let mut buf = [0u8; 20];
        let hdr = NlMsgHdr {
            nlmsg_len: 20,
            nlmsg_type: (NFNL_SUBSYS_CTNETLINK << 8) | msg_type,
            nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
            nlmsg_seq: seq,
            nlmsg_pid: 0,
        };
        let gen = NfGenMsg {
            nfgen_family: family,
            version: 0,
            res_id: 0,
        };
        unsafe {
            std::ptr::copy_nonoverlapping(&hdr as *const _ as *const u8, buf.as_mut_ptr(), 16);
            std::ptr::copy_nonoverlapping(&gen as *const _ as *const u8, buf.as_mut_ptr().add(16), 4);
        }
        let mut dest: libc::sockaddr_nl = unsafe { mem::zeroed() };
        dest.nl_family = libc::AF_NETLINK as u16;
        let sent = unsafe {
            libc::sendto(
                self.0,
                buf.as_ptr() as *const libc::c_void,
                buf.len(),
                0,
                &dest as *const libc::sockaddr_nl as *const libc::sockaddr,
                mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn recv_into(&self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { libc::recv(self.0, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

impl Drop for NlSocket {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn iter_attrs(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + 4 > data.len() {
            return None;
        }
        let attr: NlAttr = unsafe { std::ptr::read_unaligned(data.as_ptr().add(off) as *const NlAttr) };
        let len = attr.nla_len as usize;
        if len < 4 || off + len > data.len() {
            return None;
        }
        let ty = attr.nla_type & NLA_TYPE_MASK;
        let payload = &data[off + 4..off + len];
        off += align4(len);
        Some((ty, payload))
    })
}

fn read_u64_sysctl(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_rss_kb() -> (u64, u64) {
    let (mut rss, mut hwm) = (0u64, 0u64);
    if let Ok(s) = fs::read_to_string("/proc/self/status") {
        for line in s.lines() {
            if let Some(v) = line.strip_prefix("VmRSS:") {
                rss = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("VmHWM:") {
                hwm = v.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            }
        }
    }
    (rss, hwm)
}

fn read_cpu_ticks() -> u64 {
    if let Ok(stat) = fs::read_to_string("/proc/self/stat") {
        if let Some(end) = stat.rfind(')') {
            let fields: Vec<&str> = stat[end + 2..].split_whitespace().collect();
            if fields.len() > 12 {
                let u: u64 = fields[11].parse().unwrap_or(0);
                let s: u64 = fields[12].parse().unwrap_or(0);
                return u + s;
            }
        }
    }
    0
}

fn fetch_stats_cpu(timeout_ms: u64) -> serde_json::Value {
    let t0 = Instant::now();
    let sock = match NlSocket::open(timeout_ms) {
        Ok(s) => s,
        Err(e) => {
            return serde_json::json!({
                "status": if e.raw_os_error() == Some(libc::EPERM) { "permission_denied" } else { "error" },
                "error": e.to_string(),
            });
        }
    };
    if let Err(e) = sock.send_dump(IPCTNL_MSG_CT_GET_STATS_CPU, 0, 1) {
        return serde_json::json!({
            "status": if e.raw_os_error() == Some(libc::EPERM) { "permission_denied" } else { "error" },
            "error": e.to_string(),
        });
    }

    let mut buf = vec![0u8; 65536];
    let mut cpus = 0u64;
    let mut insert_failed = 0u64;
    let mut drop_cnt = 0u64;
    let mut early_drop = 0u64;
    let mut bytes_recv = 0usize;

    loop {
        let n = match sock.recv_into(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                let status = if e.raw_os_error() == Some(libc::EPERM) {
                    "permission_denied"
                } else {
                    "error"
                };
                return serde_json::json!({ "status": status, "error": e.to_string() });
            }
        };
        bytes_recv += n;
        let mut off = 0usize;
        let mut done = false;
        while off + 16 <= n {
            let hdr: NlMsgHdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const NlMsgHdr) };
            let mlen = hdr.nlmsg_len as usize;
            if mlen < 16 || off + mlen > n {
                break;
            }
            if hdr.nlmsg_type == NLMSG_DONE {
                done = true;
                break;
            }
            if hdr.nlmsg_type == NLMSG_ERROR {
                if mlen >= 20 {
                    let code: i32 = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off + 16) as *const i32) };
                    if code != 0 {
                        let status = if -code == libc::EPERM { "permission_denied" } else { "error" };
                        return serde_json::json!({ "status": status, "errno": -code });
                    }
                }
                done = true;
                break;
            }
            if mlen > 20 {
                cpus += 1;
                for (ty, val) in iter_attrs(&buf[off + 20..off + mlen]) {
                    if val.len() == 4 {
                        let v = u32::from_be_bytes([val[0], val[1], val[2], val[3]]) as u64;
                        match ty {
                            CTA_STATS_INSERT_FAILED => insert_failed += v,
                            CTA_STATS_DROP => drop_cnt += v,
                            CTA_STATS_EARLY_DROP => early_drop += v,
                            _ => {}
                        }
                    }
                }
            }
            off += align4(mlen);
        }
        if done {
            break;
        }
    }

    serde_json::json!({
        "status": "ok",
        "elapsed_us": t0.elapsed().as_micros() as u64,
        "cpus_reported": cpus,
        "bytes_recv": bytes_recv,
        "insert_failed": insert_failed,
        "drop": drop_cnt,
        "early_drop": early_drop,
    })
}

fn scan_entries(
    max_entries: usize,
    max_bytes: usize,
    max_scan_entries: usize,
    timeout_ms: u64,
) -> serde_json::Value {
    let t0 = Instant::now();
    let deadline = Duration::from_millis(timeout_ms);
    let sock = match NlSocket::open(timeout_ms.max(10)) {
        Ok(s) => s,
        Err(e) => {
            return serde_json::json!({
                "status": if e.raw_os_error() == Some(libc::EPERM) { "permission_denied" } else { "error" },
                "error": e.to_string(),
            });
        }
    };
    if let Err(e) = sock.send_dump(IPCTNL_MSG_CT_GET, libc::AF_INET as u8, 2) {
        return serde_json::json!({
            "status": if e.raw_os_error() == Some(libc::EPERM) { "permission_denied" } else { "error" },
            "error": e.to_string(),
        });
    }

    let mut buf = vec![0u8; 65536];
    let mut total_scanned = 0usize;
    let mut display_kept = 0usize;
    let mut encoded_bytes = 0usize;
    let mut display_truncated = false;
    let mut scan_incomplete = false;
    let mut incomplete_reason = "";
    let mut raw_bytes_recv = 0usize;
    let mut tcp_states: HashMap<u8, u64> = HashMap::new();
    let mut snapshot_buf: Vec<u8> = Vec::with_capacity(max_bytes.min(512 * 1024));

    loop {
        if t0.elapsed() >= deadline {
            scan_incomplete = true;
            incomplete_reason = "deadline_exceeded";
            break;
        }
        let n = match sock.recv_into(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                if e.raw_os_error() == Some(libc::EPERM) {
                    return serde_json::json!({ "status": "permission_denied", "error": e.to_string() });
                }
                scan_incomplete = true;
                incomplete_reason = if e.raw_os_error() == Some(libc::EAGAIN)
                    || e.raw_os_error() == Some(libc::EWOULDBLOCK)
                {
                    "recv_timeout"
                } else if e.raw_os_error() == Some(libc::ENOBUFS) {
                    "enobufs_interrupted"
                } else {
                    "recv_error"
                };
                break;
            }
        };
        raw_bytes_recv += n;
        let mut off = 0usize;
        let mut done = false;
        while off + 16 <= n {
            let hdr: NlMsgHdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const NlMsgHdr) };
            let mlen = hdr.nlmsg_len as usize;
            if mlen < 16 || off + mlen > n {
                break;
            }
            if hdr.nlmsg_type == NLMSG_DONE {
                done = true;
                break;
            }
            if hdr.nlmsg_type == NLMSG_ERROR {
                if mlen >= 20 {
                    let code: i32 = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off + 16) as *const i32) };
                    if code != 0 {
                        if -code == libc::EPERM {
                            return serde_json::json!({ "status": "permission_denied", "errno": -code });
                        }
                        scan_incomplete = true;
                        incomplete_reason = "netlink_error";
                    }
                }
                done = true;
                break;
            }

            if mlen > 20 {
                if max_scan_entries > 0 && total_scanned >= max_scan_entries {
                    scan_incomplete = true;
                    incomplete_reason = "scan_limit_reached";
                    done = true;
                    break;
                }
                total_scanned += 1;

                let mut proto = 0u8;
                let mut src_port = 0u16;
                let mut dst_port = 0u16;
                let mut addr_len = 0usize;
                let mut tcp_state: Option<u8> = None;

                for (ty, val) in iter_attrs(&buf[off + 20..off + mlen]) {
                    match ty {
                        CTA_TUPLE_ORIG => {
                            for (st, sval) in iter_attrs(val) {
                                if st == CTA_TUPLE_IP {
                                    for (it, ival) in iter_attrs(sval) {
                                        if it == CTA_IP_V4_SRC || it == CTA_IP_V4_DST {
                                            addr_len = 4;
                                            let _ = ival;
                                        } else if it == CTA_IP_V6_SRC || it == CTA_IP_V6_DST {
                                            addr_len = 16;
                                            let _ = ival;
                                        }
                                    }
                                } else if st == CTA_TUPLE_PROTO {
                                    for (pt, pval) in iter_attrs(sval) {
                                        if pt == CTA_PROTO_NUM && !pval.is_empty() {
                                            proto = pval[0];
                                        } else if pt == CTA_PROTO_SRC_PORT && pval.len() == 2 {
                                            src_port = u16::from_be_bytes([pval[0], pval[1]]);
                                        } else if pt == CTA_PROTO_DST_PORT && pval.len() == 2 {
                                            dst_port = u16::from_be_bytes([pval[0], pval[1]]);
                                        }
                                    }
                                }
                            }
                        }
                        CTA_PROTOINFO => {
                            for (pt, pval) in iter_attrs(val) {
                                if pt == CTA_PROTOINFO_TCP {
                                    for (tt, tval) in iter_attrs(pval) {
                                        if tt == CTA_PROTOINFO_TCP_STATE && !tval.is_empty() {
                                            tcp_state = Some(tval[0]);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(st) = tcp_state {
                    *tcp_states.entry(st).or_insert(0) += 1;
                }

                // Compact binary record estimate matching architecture §4.1 (IP bytes + ports + proto + state + NAT/meta)
                let compact_len = (if addr_len == 16 { 64 } else { 32 }) + 16;
                if display_kept < max_entries && encoded_bytes + compact_len <= max_bytes {
                    display_kept += 1;
                    encoded_bytes += compact_len;
                    snapshot_buf.extend_from_slice(&[proto, tcp_state.unwrap_or(0)]);
                    snapshot_buf.extend_from_slice(&src_port.to_be_bytes());
                    snapshot_buf.extend_from_slice(&dst_port.to_be_bytes());
                    snapshot_buf.resize(snapshot_buf.len() + compact_len - 6, 0);
                } else {
                    display_truncated = true;
                }
            }
            off += align4(mlen);
        }
        if done {
            break;
        }
    }

    let elapsed_us = t0.elapsed().as_micros() as u64;
    // Simulate releasing snapshot buffer on unsubscribe/drop
    let retained_before_drop = snapshot_buf.len();
    drop(snapshot_buf);

    let (rss_kb, vm_hwm_kb) = read_rss_kb();
    serde_json::json!({
        "status": if scan_incomplete { "incomplete" } else { "ok" },
        "incomplete_reason": incomplete_reason,
        "elapsed_us": elapsed_us,
        "raw_bytes_recv": raw_bytes_recv,
        "total_scanned": total_scanned,
        "display_kept": display_kept,
        "encoded_bytes": encoded_bytes,
        "display_truncated": display_truncated,
        "scan_incomplete": scan_incomplete,
        "tcp_state_counts": tcp_states,
        "retained_before_drop_bytes": retained_before_drop,
        "rss_kb": rss_kb,
        "vm_hwm_kb": vm_hwm_kb,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("idle");

    let count = read_u64_sysctl("/proc/sys/net/netfilter/nf_conntrack_count");
    let max = read_u64_sysctl("/proc/sys/net/netfilter/nf_conntrack_max");
    let acct = read_u64_sysctl("/proc/sys/net/netfilter/nf_conntrack_acct");

    match mode {
        "idle" => {
            let iters: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            let cpu0 = read_cpu_ticks();
            let t0 = Instant::now();
            let mut last = serde_json::Value::Null;
            for _ in 0..iters {
                last = fetch_stats_cpu(2000);
            }
            let (rss_kb, vm_hwm_kb) = read_rss_kb();
            println!(
                "{}",
                serde_json::json!({
                    "mode": "idle",
                    "iterations": iters,
                    "full_table_scans": 0,
                    "nf_conntrack_count": count,
                    "nf_conntrack_max": max,
                    "nf_conntrack_acct": acct,
                    "stats_cpu": last,
                    "total_elapsed_us": t0.elapsed().as_micros() as u64,
                    "cpu_ticks_delta": read_cpu_ticks().saturating_sub(cpu0),
                    "rss_kb": rss_kb,
                    "vm_hwm_kb": vm_hwm_kb,
                })
            );
        }
        "scan" => {
            let max_entries: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(2000);
            let max_bytes: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(512 * 1024);
            let max_scan: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(50_000);
            let timeout_ms: u64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(2000);
            let res = scan_entries(max_entries, max_bytes, max_scan, timeout_ms);
            println!(
                "{}",
                serde_json::json!({
                    "mode": "scan",
                    "nf_conntrack_count": count,
                    "nf_conntrack_max": max,
                    "nf_conntrack_acct": acct,
                    "limits": {
                        "max_entries": max_entries,
                        "max_bytes": max_bytes,
                        "max_scan_entries": max_scan,
                        "timeout_ms": timeout_ms,
                    },
                    "scan": res,
                })
            );
        }
        other => {
            eprintln!("unknown mode: {other}");
            std::process::exit(2);
        }
    }
}
