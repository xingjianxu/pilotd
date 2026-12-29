use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{stream, StreamExt};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::net::{TcpStream, UdpSocket};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Semaphore;

static NEXT_ICMP_SEQ: AtomicU16 = AtomicU16::new(1);
static NEXT_DNS_TXID: AtomicU16 = AtomicU16::new(0x1000);

const MAX_TARGET_LEN: usize = 256;
const MAX_DOMAIN_LEN: usize = 253;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeProtocol {
    Icmp,
    Tcp,
    Dns,
}

impl ProbeProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProbeProtocol::Icmp => "icmp",
            ProbeProtocol::Tcp => "tcp",
            ProbeProtocol::Dns => "dns",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTarget {
    pub raw: String,
    pub protocol: ProbeProtocol,
    pub host: String,
    pub port: Option<u16>,
    pub domain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    ExactIp(IpAddr),
    Cidr { addr: IpAddr, prefix: u8 },
    Hostname(String),
}

impl HostPattern {
    fn matches_ip(&self, ip: IpAddr) -> bool {
        match self {
            HostPattern::ExactIp(allowed) => *allowed == ip,
            HostPattern::Cidr { addr, prefix } => ip_in_cidr(ip, *addr, *prefix),
            HostPattern::Hostname(_) => false,
        }
    }

    fn is_ip_rule(&self) -> bool {
        matches!(self, HostPattern::ExactIp(_) | HostPattern::Cidr { .. })
    }

    fn is_concrete(&self) -> bool {
        !matches!(self, HostPattern::Cidr { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PortPattern {
    Exact(u16),
    Any,
}

impl PortPattern {
    fn matches(&self, port: Option<u16>) -> bool {
        match (self, port) {
            (PortPattern::Any, Some(_)) => true,
            (PortPattern::Exact(p), Some(target_p)) => *p == target_p,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DomainPattern {
    Exact(String),
    Suffix(String),
    Any,
}

impl DomainPattern {
    fn matches(&self, domain: &str) -> bool {
        let d = domain.trim_end_matches('.').to_ascii_lowercase();
        match self {
            DomainPattern::Any => !d.is_empty(),
            DomainPattern::Exact(exact) => d == *exact,
            DomainPattern::Suffix(suffix) => d == *suffix || d.ends_with(&format!(".{suffix}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeAllowRule {
    pub raw: String,
    pub protocol: ProbeProtocol,
    host: HostPattern,
    port: Option<PortPattern>,
    domain: Option<DomainPattern>,
}

impl ProbeAllowRule {
    pub fn as_concrete_target(&self) -> Option<ProbeTarget> {
        if !self.host.is_concrete() {
            return None;
        }
        let host = match &self.host {
            HostPattern::ExactIp(ip) => ip.to_string(),
            HostPattern::Hostname(name) => name.clone(),
            HostPattern::Cidr { .. } => return None,
        };
        let port = match &self.port {
            Some(PortPattern::Exact(p)) => Some(*p),
            Some(PortPattern::Any) => return None,
            None => None,
        };
        let domain = match &self.domain {
            Some(DomainPattern::Exact(d)) => Some(d.clone()),
            Some(DomainPattern::Suffix(_)) | Some(DomainPattern::Any) => return None,
            None => None,
        };
        Some(ProbeTarget {
            raw: self.raw.clone(),
            protocol: self.protocol,
            host,
            port,
            domain,
        })
    }

    pub fn allows_target(&self, target: &ProbeTarget) -> bool {
        if self.protocol != target.protocol {
            return false;
        }
        let host_ok = match (&self.host, target.host.parse::<IpAddr>()) {
            (pat, Ok(ip)) => pat.matches_ip(ip),
            (HostPattern::Hostname(rule_host), Err(_)) => {
                rule_host.eq_ignore_ascii_case(&target.host)
            }
            (HostPattern::ExactIp(_) | HostPattern::Cidr { .. }, Err(_)) => true,
        };
        if !host_ok {
            return false;
        }
        let port_ok = match self.protocol {
            ProbeProtocol::Icmp => target.port.is_none(),
            ProbeProtocol::Tcp | ProbeProtocol::Dns => self
                .port
                .as_ref()
                .map(|p| p.matches(target.port))
                .unwrap_or(false),
        };
        if !port_ok {
            return false;
        }
        match self.protocol {
            ProbeProtocol::Dns => {
                let Some(ref d) = target.domain else {
                    return false;
                };
                self.domain
                    .as_ref()
                    .map(|pat| pat.matches(d))
                    .unwrap_or(false)
            }
            _ => target.domain.is_none(),
        }
    }

    pub fn allows_resolved_ip(&self, target: &ProbeTarget, ip: IpAddr) -> bool {
        if self.protocol != target.protocol {
            return false;
        }
        let port_ok = match self.protocol {
            ProbeProtocol::Icmp => target.port.is_none(),
            ProbeProtocol::Tcp | ProbeProtocol::Dns => self
                .port
                .as_ref()
                .map(|p| p.matches(target.port))
                .unwrap_or(false),
        };
        if !port_ok {
            return false;
        }
        if self.protocol == ProbeProtocol::Dns {
            let Some(ref d) = target.domain else {
                return false;
            };
            if !self
                .domain
                .as_ref()
                .map(|pat| pat.matches(d))
                .unwrap_or(false)
            {
                return false;
            }
        }
        match &self.host {
            HostPattern::ExactIp(_) | HostPattern::Cidr { .. } => self.host.matches_ip(ip),
            HostPattern::Hostname(rule_host) => rule_host.eq_ignore_ascii_case(&target.host),
        }
    }
}

fn ip_in_cidr(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(ip4), IpAddr::V4(net4)) => {
            if prefix > 32 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = (!0u32) << (32 - prefix);
            (u32::from(ip4) & mask) == (u32::from(net4) & mask)
        }
        (IpAddr::V6(ip6), IpAddr::V6(net6)) => {
            if prefix > 128 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = (!0u128) << (128 - prefix);
            (u128::from(ip6) & mask) == (u128::from(net6) & mask)
        }
        _ => false,
    }
}

fn parse_cidr_or_host(s: &str, allow_cidr: bool) -> Result<HostPattern, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("host is empty".into());
    }
    if allow_cidr {
        if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
            let addr: IpAddr = ip_part
                .parse()
                .map_err(|_| format!("invalid CIDR IP '{ip_part}'"))?;
            let prefix: u8 = prefix_part
                .parse()
                .map_err(|_| format!("invalid CIDR prefix '{prefix_part}'"))?;
            let max = match addr {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            if prefix > max {
                return Err(format!("CIDR prefix {prefix} exceeds {max}"));
            }
            return Ok(HostPattern::Cidr { addr, prefix });
        }
    } else if trimmed.contains('/') {
        return Err("CIDR is not allowed in concrete probe target".into());
    }

    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(HostPattern::ExactIp(ip));
    }

    if trimmed.len() > MAX_DOMAIN_LEN
        || trimmed.contains('*')
        || trimmed.chars().any(|c| c.is_whitespace())
    {
        return Err(format!("invalid hostname '{trimmed}'"));
    }
    Ok(HostPattern::Hostname(trimmed.to_ascii_lowercase()))
}

fn split_authority_and_path(rest: &str) -> (&str, Option<&str>) {
    // Wait: CIDR contains `/prefix`, so only treat `/` as path separator for DNS
    // when it is not followed purely by digits (or parse scheme-specific below).
    match rest.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (rest, None),
    }
}

fn split_host_and_port(authority: &str) -> Result<(&str, Option<&str>), String> {
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_bracket.split_once(']') else {
            return Err("unclosed IPv6 bracket".into());
        };
        if tail.is_empty() {
            Ok((host, None))
        } else if let Some(port_s) = tail.strip_prefix(':') {
            if port_s.is_empty() {
                Err("empty port".into())
            } else {
                Ok((host, Some(port_s)))
            }
        } else {
            Err(format!("invalid authority suffix '{tail}'"))
        }
    } else if let Some((host, port_s)) = authority.rsplit_once(':') {
        // Distinguish bare IPv6 (multiple colons) from host:port.
        if host.contains(':') {
            Ok((authority, None))
        } else if port_s.is_empty() {
            Err("empty port".into())
        } else {
            Ok((host, Some(port_s)))
        }
    } else {
        Ok((authority, None))
    }
}

fn parse_port_pattern(port_s: &str, allow_wildcard: bool) -> Result<PortPattern, String> {
    if port_s == "*" {
        if allow_wildcard {
            return Ok(PortPattern::Any);
        }
        return Err("wildcard port is not allowed in concrete target".into());
    }
    let port: u16 = port_s
        .parse()
        .map_err(|_| format!("invalid port '{port_s}'"))?;
    if port == 0 {
        return Err("port must be 1..=65535".into());
    }
    Ok(PortPattern::Exact(port))
}

fn validate_dns_domain(domain: &str) -> Result<String, String> {
    let d = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if d.is_empty() || d.len() > MAX_DOMAIN_LEN {
        return Err(format!("invalid DNS domain '{domain}'"));
    }
    for label in d.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("invalid DNS label in '{domain}'"));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!("invalid character in DNS domain '{domain}'"));
        }
    }
    Ok(d)
}

fn split_dns_rule(rest: &str) -> Result<(&str, &str), String> {
    // Support `127.0.0.0/24:5353/example.com` and `127.0.0.1:5353/example.com`.
    let Some(last_slash) = rest.rfind('/') else {
        return Err("dns target requires '/<domain>'".into());
    };
    let authority = &rest[..last_slash];
    let domain = &rest[last_slash + 1..];
    if authority.is_empty() || domain.is_empty() {
        return Err("dns target requires server and domain".into());
    }
    Ok((authority, domain))
}

fn split_host_cidr_and_port(authority: &str) -> Result<(&str, Option<&str>), String> {
    // Handles `[::1]/128:8080`, `127.0.0.0/24:8080`, `127.0.0.0/24:*`, `example.com:443`.
    if let Some((before_slash, after_slash)) = authority.split_once('/') {
        if after_slash.contains(':') {
            let (prefix, port) = after_slash.rsplit_once(':').unwrap();
            let host_end = before_slash.len() + 1 + prefix.len();
            return Ok((&authority[..host_end], Some(port)));
        }
        return Ok((authority, None));
    }
    split_host_and_port(authority)
}

pub fn parse_allow_rule(raw: &str) -> Result<ProbeAllowRule, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TARGET_LEN {
        return Err(format!("invalid probe rule '{raw}'"));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("probe rule missing scheme:// in '{raw}'"));
    };
    let protocol = match scheme.to_ascii_lowercase().as_str() {
        "icmp" => ProbeProtocol::Icmp,
        "tcp" => ProbeProtocol::Tcp,
        "dns" => ProbeProtocol::Dns,
        other => return Err(format!("unsupported probe protocol '{other}'")),
    };

    match protocol {
        ProbeProtocol::Icmp => {
            let (host_s, port_opt) = split_host_cidr_and_port(rest)?;
            if port_opt.is_some() {
                return Err("icmp target must not specify a port".into());
            }
            let host = parse_cidr_or_host(host_s, true)?;
            Ok(ProbeAllowRule {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: None,
                domain: None,
            })
        }
        ProbeProtocol::Tcp => {
            let (authority, path) = split_authority_and_path(rest);
            // If `path` exists, check whether it is actually a CIDR suffix like `127.0.0.0/24:8080`.
            let full_auth = match path {
                Some(p) if !p.is_empty() && rest.matches('/').count() == 1 => {
                    if p.split(':')
                        .next()
                        .map(|x| x.chars().all(|c| c.is_ascii_digit()))
                        .unwrap_or(false)
                    {
                        rest
                    } else {
                        return Err("tcp target must not contain path".into());
                    }
                }
                Some(_) => return Err("tcp target must not contain path".into()),
                None => authority,
            };
            let (host_s, port_opt) = split_host_cidr_and_port(full_auth)?;
            let port_s = port_opt.ok_or_else(|| "tcp target requires explicit port".to_string())?;
            let host = parse_cidr_or_host(host_s, true)?;
            let port = parse_port_pattern(port_s, true)?;
            Ok(ProbeAllowRule {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: Some(port),
                domain: None,
            })
        }
        ProbeProtocol::Dns => {
            let (authority, domain_s) = split_dns_rule(rest)?;
            let (host_s, port_opt) = split_host_cidr_and_port(authority)?;
            let host = parse_cidr_or_host(host_s, true)?;
            let port = match port_opt {
                Some(ps) => parse_port_pattern(ps, true)?,
                None => PortPattern::Exact(53),
            };
            let domain = if domain_s == "*" {
                DomainPattern::Any
            } else if let Some(suffix) = domain_s.strip_prefix("*.") {
                DomainPattern::Suffix(validate_dns_domain(suffix)?)
            } else {
                DomainPattern::Exact(validate_dns_domain(domain_s)?)
            };
            Ok(ProbeAllowRule {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: Some(port),
                domain: Some(domain),
            })
        }
    }
}

pub fn parse_probe_target(raw: &str) -> Result<ProbeTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TARGET_LEN {
        return Err(format!("invalid probe target '{raw}'"));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("probe target missing scheme:// in '{raw}'"));
    };
    let protocol = match scheme.to_ascii_lowercase().as_str() {
        "icmp" => ProbeProtocol::Icmp,
        "tcp" => ProbeProtocol::Tcp,
        "dns" => ProbeProtocol::Dns,
        other => return Err(format!("unsupported probe protocol '{other}'")),
    };

    match protocol {
        ProbeProtocol::Icmp => {
            if rest.contains('/') {
                return Err("icmp target must not contain path or CIDR".into());
            }
            let (host_s, port_opt) = split_host_and_port(rest)?;
            if port_opt.is_some() {
                return Err("icmp target must not specify a port".into());
            }
            let host = match parse_cidr_or_host(host_s, false)? {
                HostPattern::ExactIp(ip) => ip.to_string(),
                HostPattern::Hostname(h) => h,
                HostPattern::Cidr { .. } => unreachable!(),
            };
            Ok(ProbeTarget {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: None,
                domain: None,
            })
        }
        ProbeProtocol::Tcp => {
            if rest.contains('/') {
                return Err("tcp target must not contain path or CIDR".into());
            }
            let (host_s, port_opt) = split_host_and_port(rest)?;
            let port_s = port_opt.ok_or_else(|| "tcp target requires explicit port".to_string())?;
            let host = match parse_cidr_or_host(host_s, false)? {
                HostPattern::ExactIp(ip) => ip.to_string(),
                HostPattern::Hostname(h) => h,
                HostPattern::Cidr { .. } => unreachable!(),
            };
            let PortPattern::Exact(port) = parse_port_pattern(port_s, false)? else {
                unreachable!()
            };
            Ok(ProbeTarget {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: Some(port),
                domain: None,
            })
        }
        ProbeProtocol::Dns => {
            let (authority, domain_s) = split_dns_rule(rest)?;
            if authority.contains('/') {
                return Err("dns target server must not contain CIDR".into());
            }
            let (host_s, port_opt) = split_host_and_port(authority)?;
            let host = match parse_cidr_or_host(host_s, false)? {
                HostPattern::ExactIp(ip) => ip.to_string(),
                HostPattern::Hostname(h) => h,
                HostPattern::Cidr { .. } => unreachable!(),
            };
            let port = match port_opt {
                Some(ps) => match parse_port_pattern(ps, false)? {
                    PortPattern::Exact(p) => p,
                    PortPattern::Any => unreachable!(),
                },
                None => 53,
            };
            if domain_s.contains('*') {
                return Err("wildcard domain is not allowed in concrete DNS target".into());
            }
            let domain = validate_dns_domain(domain_s)?;
            Ok(ProbeTarget {
                raw: trimmed.to_string(),
                protocol,
                host,
                port: Some(port),
                domain: Some(domain),
            })
        }
    }
}

pub fn parse_allowlist(entries: &[String]) -> Vec<ProbeAllowRule> {
    entries
        .iter()
        .filter_map(|e| parse_allow_rule(e).ok())
        .collect()
}

pub fn validate_target_against_policy(
    raw_target: &str,
    policy_entries: &[String],
) -> Result<ProbeTarget, String> {
    let target = parse_probe_target(raw_target)?;
    let rules = parse_allowlist(policy_entries);
    if rules.is_empty() {
        return Err("probe denied by local policy (probe_targets is empty)".into());
    }
    if rules.iter().any(|r| r.allows_target(&target)) {
        Ok(target)
    } else {
        Err(format!(
            "probe target '{raw_target}' denied by local policy allowlist"
        ))
    }
}

pub fn validate_resolved_ip_against_rules(
    target: &ProbeTarget,
    ip: IpAddr,
    rules: &[ProbeAllowRule],
) -> Result<(), String> {
    if rules.is_empty() {
        return Err("probe denied by local policy (no allowlist rules)".into());
    }
    let has_ip_rule_for_proto = rules
        .iter()
        .any(|r| r.protocol == target.protocol && r.host.is_ip_rule());
    let allowed = rules.iter().any(|r| {
        if has_ip_rule_for_proto {
            r.host.is_ip_rule() && r.allows_resolved_ip(target, ip)
        } else {
            r.allows_resolved_ip(target, ip)
        }
    });
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "resolved IP {ip} for probe target '{}' is outside local policy allowlist",
            target.raw
        ))
    }
}

#[derive(Debug, Clone)]
pub struct ProbeBudget {
    pub max_concurrency: usize,
    pub timeout_ms: u64,
    pub count_per_cycle: u32,
    pub max_targets: usize,
}

impl Default for ProbeBudget {
    fn default() -> Self {
        Self {
            max_concurrency: 4,
            timeout_ms: 1_000,
            count_per_cycle: 3,
            max_targets: 16,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProbeSampleResult {
    pub target: String,
    pub protocol: ProbeProtocol,
    pub sent: u64,
    pub lost: u64,
    pub rtt_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub dns_duration_ms: Option<f64>,
    pub collected_at_ms: i64,
    pub permission_denied: bool,
    pub policy_rejected_reason: Option<String>,
    pub error: Option<String>,
}

pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>>;

pub trait DnsResolver: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a>;
}

pub struct TokioDnsResolver {
    slots: Arc<Semaphore>,
    runtime: Mutex<Option<Runtime>>,
}

impl TokioDnsResolver {
    pub fn new(concurrency: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(concurrency.max(1))),
            runtime: Mutex::new(None),
        }
    }
}

impl DnsResolver for TokioDnsResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move {
            let permit = self
                .slots
                .clone()
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            let host = host.to_owned();
            let task = {
                let mut runtime = self
                    .runtime
                    .lock()
                    .map_err(|_| io::Error::other("probe DNS runtime lock poisoned"))?;
                if runtime.is_none() {
                    *runtime = Some(Builder::new_current_thread().build()?);
                }
                runtime.as_ref().unwrap().spawn_blocking(move || {
                    // A running system resolver cannot be interrupted. Keep
                    // its slot until it returns, even if the tick is cancelled.
                    let _permit = permit;
                    Ok((host.as_str(), port)
                        .to_socket_addrs()?
                        .map(|addr| addr.ip())
                        .collect())
                })
            };
            task.await.map_err(io::Error::other)?
        })
    }
}

impl Drop for TokioDnsResolver {
    fn drop(&mut self) {
        let runtime = self.runtime.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(runtime) = runtime.take() {
            // Resolve through NSS without holding up Agent shutdown.
            runtime.shutdown_background();
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn icmp_raw_socket_available() -> bool {
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::IPPROTO_ICMP,
        )
    };
    if fd >= 0 {
        unsafe { libc::close(fd) };
        true
    } else {
        false
    }
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (chunks, remainder) = data.as_chunks::<2>();
    for chunk in chunks {
        sum += u16::from_be_bytes(*chunk) as u32;
    }
    if let Some(&rem) = remainder.first() {
        sum += (rem as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn build_icmp_echo_request(icmp_v6: bool, id: u16, seq: u16) -> [u8; 16] {
    let mut pkt = [0u8; 16];
    pkt[0] = if icmp_v6 { 128 } else { 8 };
    pkt[1] = 0;
    pkt[4..6].copy_from_slice(&id.to_be_bytes());
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    pkt[8..16].copy_from_slice(&[b'p', b'i', b'l', b'o', b't', b'd', 0, 1]);
    if !icmp_v6 {
        let csum = internet_checksum(&pkt);
        pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    }
    pkt
}

fn is_matching_icmp_echo_reply(buf: &[u8], icmp_v6: bool, id: u16, seq: u16) -> bool {
    let icmp_slice = if icmp_v6 {
        buf
    } else {
        if buf.len() < 20 {
            return false;
        }
        let ihl = ((buf[0] & 0x0f) as usize) * 4;
        if ihl < 20 || buf.len() < ihl + 8 {
            return false;
        }
        &buf[ihl..]
    };
    if icmp_slice.len() < 8 {
        return false;
    }
    let expected_type = if icmp_v6 { 129 } else { 0 };
    if icmp_slice[0] != expected_type || icmp_slice[1] != 0 {
        return false;
    }
    let got_id = u16::from_be_bytes([icmp_slice[4], icmp_slice[5]]);
    let got_seq = u16::from_be_bytes([icmp_slice[6], icmp_slice[7]]);
    got_id == id && got_seq == seq
}

async fn probe_icmp_once(ip: IpAddr, timeout: Duration) -> Result<f64, (bool, String)> {
    let (domain, proto, icmp_v6) = match ip {
        IpAddr::V4(_) => (libc::AF_INET, libc::IPPROTO_ICMP, false),
        IpAddr::V6(_) => (libc::AF_INET6, libc::IPPROTO_ICMPV6, true),
    };
    let raw_fd = unsafe {
        libc::socket(
            domain,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            proto,
        )
    };
    if raw_fd < 0 {
        let err = io::Error::last_os_error();
        let perm = matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES));
        return Err((perm, format!("raw ICMP socket failed: {err}")));
    }
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    // SAFETY: `owned` is exclusively owned by this `AsyncFd` and stays valid until `AsyncFd` drops.
    let async_fd =
        unsafe { AsyncFd::register_with_interest(owned, Interest::READABLE | Interest::WRITABLE) }
            .map_err(|e| (false, format!("AsyncFd error: {e}")))?;

    let id = (std::process::id() as u16) ^ 0x5044;
    let seq = NEXT_ICMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pkt = build_icmp_echo_request(icmp_v6, id, seq);

    let start = Instant::now();
    let deadline = start + timeout;

    let send_res = match ip {
        IpAddr::V4(v4) => {
            let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            addr.sin_family = libc::AF_INET as libc::sa_family_t;
            addr.sin_addr = libc::in_addr {
                s_addr: u32::from_ne_bytes(v4.octets()),
            };
            unsafe {
                libc::sendto(
                    async_fd.as_raw_fd(),
                    pkt.as_ptr().cast(),
                    pkt.len(),
                    0,
                    (&addr as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        IpAddr::V6(v6) => {
            let mut addr: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            addr.sin6_addr = libc::in6_addr {
                s6_addr: v6.octets(),
            };
            unsafe {
                libc::sendto(
                    async_fd.as_raw_fd(),
                    pkt.as_ptr().cast(),
                    pkt.len(),
                    0,
                    (&addr as *const libc::sockaddr_in6).cast(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if send_res < 0 {
        let err = io::Error::last_os_error();
        let perm = matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES));
        return Err((perm, format!("ICMP sendto failed: {err}")));
    }

    let mut recv_buf = [0u8; 512];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err((false, "icmp echo timeout".into()));
        }
        let guard_res = tokio::time::timeout(remaining, async_fd.readable()).await;
        let mut guard = match guard_res {
            Ok(Ok(g)) => g,
            Ok(Err(e)) => return Err((false, format!("ICMP readable error: {e}"))),
            Err(_) => return Err((false, "icmp echo timeout".into())),
        };
        let try_res = guard.try_io(|inner| {
            let n = unsafe {
                libc::recvfrom(
                    inner.get_ref().as_raw_fd(),
                    recv_buf.as_mut_ptr().cast(),
                    recv_buf.len(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });
        match try_res {
            Ok(Ok(n)) => {
                if is_matching_icmp_echo_reply(&recv_buf[..n], icmp_v6, id, seq) {
                    return Ok(start.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Ok(Err(e)) => {
                if e.kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                return Err((false, format!("ICMP recvfrom failed: {e}")));
            }
            Err(_) => continue,
        }
    }
}

async fn probe_tcp_once(ip: IpAddr, port: u16, timeout: Duration) -> Result<f64, String> {
    let addr = SocketAddr::new(ip, port);
    let start = Instant::now();
    match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => {
            let rtt_ms = start.elapsed().as_secs_f64() * 1000.0;
            drop(stream);
            Ok(rtt_ms)
        }
        Ok(Err(e)) => Err(format!("tcp connect failed: {e}")),
        Err(_) => Err("tcp connect timeout".into()),
    }
}

pub fn build_dns_a_query(txid: u16, domain: &str) -> Result<Vec<u8>, String> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&txid.to_be_bytes());
    pkt.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
    for label in domain.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("invalid DNS label in '{domain}'"));
        }
        pkt.push(label.len() as u8);
        pkt.extend_from_slice(label.as_bytes());
    }
    pkt.push(0);
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QTYPE=A
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS=IN
    Ok(pkt)
}

async fn probe_dns_once(
    server_ip: IpAddr,
    port: u16,
    domain: &str,
    timeout: Duration,
) -> Result<f64, String> {
    let bind_addr: SocketAddr = match server_ip {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let sock = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("dns udp bind failed: {e}"))?;
    let txid = NEXT_DNS_TXID.fetch_add(1, Ordering::Relaxed);
    let query = build_dns_a_query(txid, domain)?;
    let server = SocketAddr::new(server_ip, port);

    let start = Instant::now();
    let deadline = start + timeout;
    tokio::time::timeout_at(deadline.into(), sock.send_to(&query, server))
        .await
        .map_err(|_| "dns query timeout".to_owned())?
        .map_err(|e| format!("dns send failed: {e}"))?;

    let mut buf = [0u8; 1500];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("dns query timeout".into());
        }
        match tokio::time::timeout(remaining, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _from))) if n >= 12 => {
                let got_txid = u16::from_be_bytes([buf[0], buf[1]]);
                let flags = u16::from_be_bytes([buf[2], buf[3]]);
                let is_response = (flags & 0x8000) != 0;
                if got_txid == txid && is_response {
                    return Ok(start.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => return Err(format!("dns recv failed: {e}")),
            Err(_) => return Err("dns query timeout".into()),
        }
    }
}

fn summarize_rtts(rtts: &[f64]) -> (Option<f64>, Option<f64>) {
    if rtts.is_empty() {
        return (None, None);
    }
    let mean = rtts.iter().sum::<f64>() / (rtts.len() as f64);
    let jitter = if rtts.len() == 1 {
        0.0
    } else {
        let diff_sum: f64 = rtts.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
        diff_sum / ((rtts.len() - 1) as f64)
    };
    (Some(mean), Some(jitter))
}

async fn resolve_and_validate(
    target: &ProbeTarget,
    rules: &[ProbeAllowRule],
    resolver: &dyn DnsResolver,
    timeout: Duration,
) -> Result<IpAddr, String> {
    if let Ok(ip) = target.host.parse::<IpAddr>() {
        validate_resolved_ip_against_rules(target, ip, rules)?;
        return Ok(ip);
    }
    let port = target.port.unwrap_or(0);
    let resolved = tokio::time::timeout(timeout, resolver.resolve(&target.host, port))
        .await
        .map_err(|_| format!("DNS resolve timeout for '{}'", target.host))?
        .map_err(|e| format!("DNS resolve failed for '{}': {e}", target.host))?;
    if resolved.is_empty() {
        return Err(format!(
            "DNS resolve returned no addresses for '{}'",
            target.host
        ));
    }
    for &ip in &resolved {
        validate_resolved_ip_against_rules(target, ip, rules)?;
    }
    Ok(resolved[0])
}

async fn probe_target_once_cycle(
    target: ProbeTarget,
    rules: Arc<Vec<ProbeAllowRule>>,
    resolver: Arc<dyn DnsResolver>,
    timeout: Duration,
    count: u32,
) -> ProbeSampleResult {
    let ip = match resolve_and_validate(&target, &rules, resolver.as_ref(), timeout).await {
        Ok(ip) => ip,
        Err(reason) => {
            let is_policy = reason.contains("local policy");
            return ProbeSampleResult {
                target: target.raw,
                protocol: target.protocol,
                sent: 0,
                lost: 0,
                rtt_ms: None,
                jitter_ms: None,
                dns_duration_ms: None,
                collected_at_ms: now_ms(),
                permission_denied: false,
                policy_rejected_reason: if is_policy {
                    Some(reason.clone())
                } else {
                    None
                },
                error: Some(reason),
            };
        }
    };

    let mut sent = 0u64;
    let mut lost = 0u64;
    let mut rtts = Vec::with_capacity(count as usize);
    let mut perm_denied = false;
    let mut last_err = None;

    for _ in 0..count.max(1) {
        sent += 1;
        let res = match target.protocol {
            ProbeProtocol::Icmp => probe_icmp_once(ip, timeout).await.map_err(|(p, e)| {
                if p {
                    perm_denied = true;
                }
                e
            }),
            ProbeProtocol::Tcp => probe_tcp_once(ip, target.port.unwrap_or(80), timeout).await,
            ProbeProtocol::Dns => {
                probe_dns_once(
                    ip,
                    target.port.unwrap_or(53),
                    target.domain.as_deref().unwrap_or("localhost"),
                    timeout,
                )
                .await
            }
        };
        match res {
            Ok(rtt) => rtts.push(rtt),
            Err(err) => {
                lost += 1;
                last_err = Some(err);
                if perm_denied {
                    break;
                }
            }
        }
    }

    let (rtt_ms, jitter_ms) = summarize_rtts(&rtts);
    let dns_duration_ms = if target.protocol == ProbeProtocol::Dns {
        rtt_ms
    } else {
        None
    };

    ProbeSampleResult {
        target: target.raw,
        protocol: target.protocol,
        sent,
        lost,
        rtt_ms,
        jitter_ms,
        dns_duration_ms,
        collected_at_ms: now_ms(),
        permission_denied: perm_denied,
        policy_rejected_reason: None,
        error: last_err,
    }
}

pub async fn run_probe_cycle(
    targets: &[ProbeTarget],
    rules: Arc<Vec<ProbeAllowRule>>,
    resolver: Arc<dyn DnsResolver>,
    budget: &ProbeBudget,
) -> Vec<ProbeSampleResult> {
    let timeout = Duration::from_millis(budget.timeout_ms.max(50));
    let count = budget.count_per_cycle.max(1);
    let targets = targets.iter().take(budget.max_targets.max(1)).cloned();
    // Keep all network futures owned by this tick so dropping it cancels
    // pending and in-flight targets.
    let mut results: Vec<_> = stream::iter(targets.enumerate())
        .map(|(index, target)| {
            let rules = rules.clone();
            let resolver = resolver.clone();
            async move {
                let result = probe_target_once_cycle(target, rules, resolver, timeout, count).await;
                (index, result)
            }
        })
        .buffer_unordered(budget.max_concurrency.max(1))
        .collect()
        .await;
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_matches_allow_rules() {
        let rules = parse_allowlist(&[
            "icmp://127.0.0.1".into(),
            "icmp://192.0.2.0/24".into(),
            "tcp://127.0.0.0/24:8080".into(),
            "dns://127.0.0.1:5353/*.example.test".into(),
        ]);
        assert!(
            validate_target_against_policy("icmp://127.0.0.1", &["icmp://127.0.0.1".into()])
                .is_ok()
        );
        assert!(validate_target_against_policy(
            "icmp://192.0.2.55",
            &["icmp://192.0.2.0/24".into()]
        )
        .is_ok());
        assert!(validate_target_against_policy(
            "icmp://198.51.100.1",
            &["icmp://192.0.2.0/24".into()]
        )
        .is_err());
        assert!(validate_target_against_policy(
            "tcp://127.0.0.10:8080",
            &["tcp://127.0.0.0/24:8080".into()]
        )
        .is_ok());
        assert!(validate_target_against_policy(
            "tcp://127.0.0.10:9090",
            &["tcp://127.0.0.0/24:8080".into()]
        )
        .is_err());
        assert!(validate_target_against_policy(
            "dns://127.0.0.1:5353/api.example.test",
            &["dns://127.0.0.1:5353/*.example.test".into()]
        )
        .is_ok());
        assert!(validate_target_against_policy(
            "dns://127.0.0.1:5353/evil.org",
            &["dns://127.0.0.1:5353/*.example.test".into()]
        )
        .is_err());
        assert_eq!(rules.len(), 4);
    }

    #[test]
    fn resolved_ip_revalidation_blocks_rebinding() {
        let rules = parse_allowlist(&["tcp://127.0.0.0/24:8080".into()]);
        let target = parse_probe_target("tcp://svc.local:8080").unwrap();
        assert!(
            validate_resolved_ip_against_rules(&target, "127.0.0.5".parse().unwrap(), &rules)
                .is_ok()
        );
        assert!(
            validate_resolved_ip_against_rules(&target, "10.0.0.1".parse().unwrap(), &rules)
                .is_err()
        );
    }
}
