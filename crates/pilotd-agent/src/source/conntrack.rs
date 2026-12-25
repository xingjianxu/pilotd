use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{ClientActiveFlows, CoverageState, FlowEntry, FlowSnapshot, TcpStateCount};
use prost::Message;

use crate::source::SourceError;

const NETLINK_NETFILTER: libc::c_int = 12;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_DUMP: u16 = 0x0300;
const NLA_TYPE_MASK: u16 = 0x3fff;

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_NEW: u16 = 0;
const IPCTNL_MSG_CT_GET: u16 = 1;
const IPCTNL_MSG_CT_GET_STATS_CPU: u16 = 4;
const NFNETLINK_V0: u8 = 0;

// Linux ctattr_type enum (include/uapi/linux/netfilter/nfnetlink_conntrack.h).
const CTA_TUPLE_ORIG: u16 = 1;
const CTA_TUPLE_REPLY: u16 = 2;
const CTA_PROTOINFO: u16 = 4;
const CTA_MARK: u16 = 9;
const CTA_COUNTERS_ORIG: u16 = 10;
const CTA_COUNTERS_REPLY: u16 = 11;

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

const CTA_COUNTERS_PACKETS: u16 = 1;
const CTA_COUNTERS_BYTES: u16 = 2;

pub const DEFAULT_MAX_FLOW_DISPLAY_ENTRIES: usize = 2_000;
pub const DEFAULT_MAX_FLOW_ENCODED_BYTES: usize = 512 * 1024;
pub const DEFAULT_MAX_FLOW_SCAN_ENTRIES: usize = 20_000;
pub const DEFAULT_FLOW_SCAN_TIMEOUT: Duration = Duration::from_millis(1_500);

static FLOW_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CtTuple {
    pub src_ip: Vec<u8>,
    pub dst_ip: Vec<u8>,
    pub src_port: u16,
    pub dst_port: u16,
    pub proto: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedConntrackFlow {
    pub orig: CtTuple,
    pub reply: CtTuple,
    pub tcp_state: String,
    pub ctmark: Option<u32>,
    pub packets_orig: u64,
    pub packets_reply: u64,
    pub bytes_orig: u64,
    pub bytes_reply: u64,
    pub acct_available: bool,
}

#[derive(Debug, Clone)]
pub struct FlowScanBudget {
    pub max_display_entries: usize,
    pub max_encoded_bytes: usize,
    pub max_scan_entries: usize,
    pub timeout: Duration,
}

impl Default for FlowScanBudget {
    fn default() -> Self {
        Self {
            max_display_entries: DEFAULT_MAX_FLOW_DISPLAY_ENTRIES,
            max_encoded_bytes: DEFAULT_MAX_FLOW_ENCODED_BYTES,
            max_scan_entries: DEFAULT_MAX_FLOW_SCAN_ENTRIES,
            timeout: DEFAULT_FLOW_SCAN_TIMEOUT,
        }
    }
}

fn tcp_state_name(state: u8) -> &'static str {
    match state {
        1 => "SYN_SENT",
        2 => "SYN_RECV",
        3 => "ESTABLISHED",
        4 => "FIN_WAIT",
        5 => "CLOSE_WAIT",
        6 => "LAST_ACK",
        7 => "TIME_WAIT",
        8 => "CLOSE",
        9 => "SYN_SENT2",
        _ => "",
    }
}

fn iter_attrs(buf: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut offset = 0usize;
    std::iter::from_fn(move || {
        if offset + size_of::<NlAttr>() > buf.len() {
            return None;
        }
        let attr: NlAttr =
            unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast::<NlAttr>()) };
        let attr_len = attr.nla_len as usize;
        if attr_len < size_of::<NlAttr>() || offset + attr_len > buf.len() {
            return None;
        }
        let val = &buf[offset + size_of::<NlAttr>()..offset + attr_len];
        offset += nl_align(attr_len);
        Some((attr.nla_type & NLA_TYPE_MASK, val))
    })
}

fn parse_ct_tuple(buf: &[u8]) -> Option<CtTuple> {
    let mut src_ip = Vec::new();
    let mut dst_ip = Vec::new();
    let mut src_port = 0u16;
    let mut dst_port = 0u16;
    let mut proto = 0u8;

    for (ty, val) in iter_attrs(buf) {
        match ty {
            CTA_TUPLE_IP => {
                for (ity, ival) in iter_attrs(val) {
                    match ity {
                        CTA_IP_V4_SRC if ival.len() == 4 => src_ip = ival.to_vec(),
                        CTA_IP_V4_DST if ival.len() == 4 => dst_ip = ival.to_vec(),
                        CTA_IP_V6_SRC if ival.len() == 16 => src_ip = ival.to_vec(),
                        CTA_IP_V6_DST if ival.len() == 16 => dst_ip = ival.to_vec(),
                        _ => {}
                    }
                }
            }
            CTA_TUPLE_PROTO => {
                for (pty, pval) in iter_attrs(val) {
                    match pty {
                        CTA_PROTO_NUM if !pval.is_empty() => proto = pval[0],
                        CTA_PROTO_SRC_PORT if pval.len() >= 2 => {
                            src_port = u16::from_be_bytes([pval[0], pval[1]]);
                        }
                        CTA_PROTO_DST_PORT if pval.len() >= 2 => {
                            dst_port = u16::from_be_bytes([pval[0], pval[1]]);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if (src_ip.len() != 4 && src_ip.len() != 16) || (dst_ip.len() != 4 && dst_ip.len() != 16) {
        return None;
    }
    Some(CtTuple {
        src_ip,
        dst_ip,
        src_port,
        dst_port,
        proto,
    })
}

fn parse_ct_counters(buf: &[u8]) -> (u64, u64) {
    let mut packets = 0u64;
    let mut bytes = 0u64;
    for (ty, val) in iter_attrs(buf) {
        match ty {
            CTA_COUNTERS_PACKETS if val.len() >= 8 => {
                packets = u64::from_be_bytes([
                    val[0], val[1], val[2], val[3], val[4], val[5], val[6], val[7],
                ]);
            }
            CTA_COUNTERS_BYTES if val.len() >= 8 => {
                bytes = u64::from_be_bytes([
                    val[0], val[1], val[2], val[3], val[4], val[5], val[6], val[7],
                ]);
            }
            _ => {}
        }
    }
    (packets, bytes)
}

pub fn parse_ctnetlink_flow_message(payload: &[u8]) -> Option<ParsedConntrackFlow> {
    if payload.len() < size_of::<NfGenMsg>() {
        return None;
    }
    let attrs_buf = &payload[nl_align(size_of::<NfGenMsg>())..];
    let mut orig: Option<CtTuple> = None;
    let mut reply: Option<CtTuple> = None;
    let mut tcp_state = String::new();
    let mut ctmark: Option<u32> = None;
    let mut orig_counters: Option<(u64, u64)> = None;
    let mut reply_counters: Option<(u64, u64)> = None;

    for (ty, val) in iter_attrs(attrs_buf) {
        match ty {
            CTA_TUPLE_ORIG => orig = parse_ct_tuple(val),
            CTA_TUPLE_REPLY => reply = parse_ct_tuple(val),
            CTA_PROTOINFO => {
                for (pty, pval) in iter_attrs(val) {
                    if pty == CTA_PROTOINFO_TCP {
                        for (tty, tval) in iter_attrs(pval) {
                            if tty == CTA_PROTOINFO_TCP_STATE && !tval.is_empty() {
                                tcp_state = tcp_state_name(tval[0]).to_string();
                            }
                        }
                    }
                }
            }
            CTA_MARK if val.len() >= 4 => {
                ctmark = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
            }
            CTA_COUNTERS_ORIG => orig_counters = Some(parse_ct_counters(val)),
            CTA_COUNTERS_REPLY => reply_counters = Some(parse_ct_counters(val)),
            _ => {}
        }
    }

    let orig = orig?;
    let reply = reply?;
    let acct_available = orig_counters.is_some() || reply_counters.is_some();
    let (packets_orig, bytes_orig) = orig_counters.unwrap_or((0, 0));
    let (packets_reply, bytes_reply) = reply_counters.unwrap_or((0, 0));

    Some(ParsedConntrackFlow {
        orig,
        reply,
        tcp_state,
        ctmark,
        packets_orig,
        packets_reply,
        bytes_orig,
        bytes_reply,
        acct_available,
    })
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn build_flow_snapshot_from_parsed(
    session_id: &[u8],
    snapshot_id: u64,
    flows: Vec<ParsedConntrackFlow>,
    budget: &FlowScanBudget,
    scan_incomplete: bool,
    filter_scope: &str,
) -> FlowSnapshot {
    let mut seen: HashSet<(CtTuple, CtTuple)> = HashSet::with_capacity(flows.len());
    let mut tcp_counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut client_counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    let mut unique_entries: Vec<FlowEntry> = Vec::with_capacity(flows.len());

    for f in flows {
        let key = (f.orig.clone(), f.reply.clone());
        if !seen.insert(key) {
            continue;
        }
        if f.orig.proto == 6 && !f.tcp_state.is_empty() {
            *tcp_counts.entry(f.tcp_state.clone()).or_insert(0) += 1;
        }
        *client_counts.entry(f.orig.src_ip.clone()).or_insert(0) += 1;

        let snat = f.orig.src_ip != f.reply.dst_ip || f.orig.src_port != f.reply.dst_port;
        let dnat = f.orig.dst_ip != f.reply.src_ip || f.orig.dst_port != f.reply.src_port;

        unique_entries.push(FlowEntry {
            src_ip: f.orig.src_ip,
            dst_ip: f.orig.dst_ip,
            src_port: f.orig.src_port as u32,
            dst_port: f.orig.dst_port as u32,
            proto: f.orig.proto as u32,
            nat_src_ip: if snat { f.reply.dst_ip } else { Vec::new() },
            nat_dst_ip: if dnat { f.reply.src_ip } else { Vec::new() },
            nat_src_port: if snat { f.reply.dst_port as u32 } else { 0 },
            nat_dst_port: if dnat { f.reply.src_port as u32 } else { 0 },
            tcp_state: f.tcp_state,
            fwmark: None,
            ctmark: f.ctmark,
            packets_orig: f.packets_orig,
            packets_reply: f.packets_reply,
            acct_available: f.acct_available,
            bytes_orig: f.bytes_orig,
            bytes_reply: f.bytes_reply,
        });
    }

    let total_scanned = unique_entries.len() as u32;
    let display_cap = budget.max_display_entries.max(1);
    let max_bytes = budget.max_encoded_bytes.max(1024);

    let mut snap = FlowSnapshot {
        session_id: session_id.to_vec(),
        snapshot_id,
        collected_at_ms: now_epoch_ms(),
        aggregation_coverage: if scan_incomplete {
            CoverageState::Partial as i32
        } else {
            CoverageState::Full as i32
        },
        display_truncated: false,
        scan_incomplete,
        filter_scope: filter_scope.to_string(),
        total_scanned,
        entries: Vec::new(),
        tcp_state_counts: tcp_counts
            .into_iter()
            .map(|(state, count)| TcpStateCount { state, count })
            .collect(),
        client_active_flows: client_counts
            .into_iter()
            .map(|(client_ip, active_flows)| ClientActiveFlows {
                client_ip,
                active_flows,
                truncated: scan_incomplete,
            })
            .collect(),
    };

    for entry in unique_entries.into_iter().take(display_cap) {
        snap.entries.push(entry);
        if snap.encoded_len() > max_bytes {
            snap.entries.pop();
            snap.display_truncated = true;
            break;
        }
    }
    if snap.entries.len() < total_scanned as usize {
        snap.display_truncated = true;
    }
    snap
}

pub fn dump_conntrack_flows<F>(
    session_id: &[u8],
    snapshot_id: u64,
    budget: &FlowScanBudget,
    is_cancelled: F,
) -> Result<FlowSnapshot, SourceError>
where
    F: Fn() -> bool,
{
    if FLOW_SCAN_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(SourceError::Unavailable(
            "conntrack flow scan already in flight".into(),
        ));
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FLOW_SCAN_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }
    let _guard = Guard;

    if is_cancelled() {
        return Err(SourceError::Unavailable("conntrack scan cancelled".into()));
    }

    let fd = open_nfnetlink_socket()?;
    let tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 250_000,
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

    let msg_type = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_GET;
    let reply_msg_type = (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_NEW;
    let total_len = size_of::<NlMsgHdr>() + size_of::<NfGenMsg>();
    let mut req = Vec::with_capacity(total_len);
    let hdr = NlMsgHdr {
        nlmsg_len: total_len as u32,
        nlmsg_type: msg_type,
        nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
        nlmsg_seq: 1,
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
                SourceError::PermissionDenied(format!("ctnetlink dump send denied: {err}"))
            }
            Some(libc::ENOENT) | Some(libc::EPROTONOSUPPORT) => {
                SourceError::Unavailable(format!("ctnetlink dump unavailable: {err}"))
            }
            _ => SourceError::Io(err),
        });
    }

    let deadline = Instant::now() + budget.timeout.max(Duration::from_millis(100));
    let mut parsed = Vec::new();
    let mut scan_incomplete = false;
    let mut buf = vec![0u8; 64 * 1024];

    'recv_loop: loop {
        if is_cancelled() {
            return Err(SourceError::Unavailable("conntrack scan cancelled".into()));
        }
        if Instant::now() >= deadline {
            scan_incomplete = true;
            break;
        }
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EAGAIN) => continue,
                Some(libc::EINTR) => {
                    scan_incomplete = true;
                    break;
                }
                Some(libc::ENOBUFS) => {
                    scan_incomplete = true;
                    break;
                }
                Some(libc::EPERM) | Some(libc::EACCES) => {
                    return Err(SourceError::PermissionDenied(format!(
                        "ctnetlink dump recv denied: {err}"
                    )));
                }
                _ => {
                    if parsed.is_empty() {
                        return Err(SourceError::Io(err));
                    }
                    scan_incomplete = true;
                    break;
                }
            }
        }
        let n = n as usize;
        let mut offset = 0usize;
        while offset + size_of::<NlMsgHdr>() <= n {
            if is_cancelled() {
                return Err(SourceError::Unavailable("conntrack scan cancelled".into()));
            }
            let msg_hdr: NlMsgHdr =
                unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr().cast::<NlMsgHdr>()) };
            let msg_len = msg_hdr.nlmsg_len as usize;
            if msg_len < size_of::<NlMsgHdr>() || offset + msg_len > n {
                scan_incomplete = true;
                break 'recv_loop;
            }
            let payload = &buf[offset + size_of::<NlMsgHdr>()..offset + msg_len];
            match msg_hdr.nlmsg_type {
                NLMSG_DONE => break 'recv_loop,
                NLMSG_ERROR => {
                    if payload.len() >= 4 {
                        let errno =
                            i32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
                        if errno == 0 {
                            break 'recv_loop;
                        }
                        let code = -errno;
                        return Err(match code {
                            libc::EPERM | libc::EACCES => SourceError::PermissionDenied(format!(
                                "ctnetlink dump denied (errno={code})"
                            )),
                            libc::ENOENT | libc::EPROTONOSUPPORT | libc::EOPNOTSUPP => {
                                SourceError::Unavailable(format!(
                                    "ctnetlink dump unavailable (errno={code})"
                                ))
                            }
                            _ => SourceError::Io(std::io::Error::from_raw_os_error(code)),
                        });
                    }
                    scan_incomplete = true;
                    break 'recv_loop;
                }
                t if t == reply_msg_type || t == msg_type => {
                    if parsed.len() >= budget.max_scan_entries.max(1) {
                        scan_incomplete = true;
                        break 'recv_loop;
                    }
                    if let Some(flow) = parse_ctnetlink_flow_message(payload) {
                        parsed.push(flow);
                    }
                }
                _ => {}
            }
            offset += nl_align(msg_len);
        }
    }

    if is_cancelled() {
        return Err(SourceError::Unavailable("conntrack scan cancelled".into()));
    }

    Ok(build_flow_snapshot_from_parsed(
        session_id,
        snapshot_id,
        parsed,
        budget,
        scan_incomplete,
        "ctnetlink:all",
    ))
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

    fn build_nested_attr(attr_type: u16, children: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(size_of::<NlAttr>() + nl_align(children.len()));
        let len = (size_of::<NlAttr>() + children.len()) as u16;
        let ty = attr_type | 0x8000; // NLA_F_NESTED
        buf.extend_from_slice(&len.to_ne_bytes());
        buf.extend_from_slice(&ty.to_ne_bytes());
        buf.extend_from_slice(children);
        buf.resize(nl_align(buf.len()), 0);
        buf
    }

    fn build_raw_attr(attr_type: u16, payload: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(size_of::<NlAttr>() + nl_align(payload.len()));
        let len = (size_of::<NlAttr>() + payload.len()) as u16;
        buf.extend_from_slice(&len.to_ne_bytes());
        buf.extend_from_slice(&attr_type.to_ne_bytes());
        buf.extend_from_slice(payload);
        buf.resize(nl_align(buf.len()), 0);
        buf
    }

    fn build_v4_tuple(src: [u8; 4], dst: [u8; 4], proto: u8, sport: u16, dport: u16) -> Vec<u8> {
        let mut ip_children = Vec::new();
        ip_children.extend(build_raw_attr(CTA_IP_V4_SRC, &src));
        ip_children.extend(build_raw_attr(CTA_IP_V4_DST, &dst));
        let mut l4_children = Vec::new();
        l4_children.extend(build_raw_attr(CTA_PROTO_NUM, &[proto]));
        l4_children.extend(build_raw_attr(CTA_PROTO_SRC_PORT, &sport.to_be_bytes()));
        l4_children.extend(build_raw_attr(CTA_PROTO_DST_PORT, &dport.to_be_bytes()));
        let mut tuple_children = Vec::new();
        tuple_children.extend(build_nested_attr(CTA_TUPLE_IP, &ip_children));
        tuple_children.extend(build_nested_attr(CTA_TUPLE_PROTO, &l4_children));
        tuple_children
    }

    #[test]
    fn parses_nat_flow_deduplicates_and_enforces_budget_and_no_acct() {
        // SNAT + DNAT flow with TCP ESTABLISHED and NO counters (nf_conntrack_acct=0).
        let orig = build_v4_tuple([10, 0, 0, 2], [198, 51, 100, 10], 6, 40000, 443);
        let reply = build_v4_tuple([198, 51, 100, 20], [203, 0, 113, 1], 6, 8443, 50000);
        let tcp_state = build_raw_attr(CTA_PROTOINFO_TCP_STATE, &[3]); // ESTABLISHED
        let protoinfo_tcp = build_nested_attr(CTA_PROTOINFO_TCP, &tcp_state);

        let mut payload = vec![libc::AF_INET as u8, NFNETLINK_V0, 0, 0];
        payload.extend(build_nested_attr(CTA_TUPLE_ORIG, &orig));
        payload.extend(build_nested_attr(CTA_TUPLE_REPLY, &reply));
        payload.extend(build_nested_attr(CTA_PROTOINFO, &protoinfo_tcp));
        payload.extend(build_raw_attr(CTA_MARK, &42u32.to_be_bytes()));

        let flow = parse_ctnetlink_flow_message(&payload).unwrap();
        assert_eq!(flow.tcp_state, "ESTABLISHED");
        assert_eq!(flow.ctmark, Some(42));
        assert!(!flow.acct_available);

        // Pass the same flow twice to verify dedup by (orig, reply) tuple.
        let snap = build_flow_snapshot_from_parsed(
            &[9u8; 16],
            1,
            vec![flow.clone(), flow],
            &FlowScanBudget {
                max_display_entries: 1,
                max_encoded_bytes: DEFAULT_MAX_FLOW_ENCODED_BYTES,
                max_scan_entries: 100,
                timeout: DEFAULT_FLOW_SCAN_TIMEOUT,
            },
            true,
            "ctnetlink:all",
        );
        assert_eq!(snap.total_scanned, 1);
        assert_eq!(snap.entries.len(), 1);
        assert!(snap.scan_incomplete);
        assert_eq!(snap.aggregation_coverage, CoverageState::Partial as i32);
        assert_eq!(snap.entries[0].nat_src_ip, vec![203, 0, 113, 1]);
        assert_eq!(snap.entries[0].nat_src_port, 50000);
        assert_eq!(snap.entries[0].nat_dst_ip, vec![198, 51, 100, 20]);
        assert_eq!(snap.entries[0].nat_dst_port, 8443);
        assert!(!snap.entries[0].acct_available);
        assert_eq!(snap.tcp_state_counts.len(), 1);
        assert_eq!(snap.tcp_state_counts[0].count, 1);
        assert_eq!(snap.client_active_flows[0].active_flows, 1);
        assert!(snap.client_active_flows[0].truncated);

        // Verify 512 KiB encoded byte cap truncation on large tables.
        let many: Vec<ParsedConntrackFlow> = (0u16..3000)
            .map(|i| ParsedConntrackFlow {
                orig: CtTuple {
                    src_ip: vec![192, 168, (i / 250) as u8, (i % 250) as u8],
                    dst_ip: vec![198, 51, 100, 1],
                    src_port: 10_000 + i,
                    dst_port: 443,
                    proto: 6,
                },
                reply: CtTuple {
                    src_ip: vec![198, 51, 100, 1],
                    dst_ip: vec![203, 0, 113, 1],
                    src_port: 443,
                    dst_port: 20_000 + i,
                    proto: 6,
                },
                tcp_state: "ESTABLISHED".into(),
                ctmark: Some(1),
                packets_orig: 10,
                packets_reply: 10,
                bytes_orig: 1000,
                bytes_reply: 2000,
                acct_available: true,
            })
            .collect();
        let big = build_flow_snapshot_from_parsed(
            &[1u8; 16],
            2,
            many,
            &FlowScanBudget::default(),
            false,
            "ctnetlink:all",
        );
        assert_eq!(big.total_scanned, 3000);
        assert!(big.display_truncated);
        assert!(big.entries.len() <= DEFAULT_MAX_FLOW_DISPLAY_ENTRIES);
        assert!(big.encoded_len() <= DEFAULT_MAX_FLOW_ENCODED_BYTES);
    }
}
