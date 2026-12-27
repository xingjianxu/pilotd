use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use pilotd_proto::v1::TrafficDirection;

use crate::source::NeighborReading;

use super::dhcp::{lease_fields, read_leases, MAX_FILE_BYTES};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpLeaseRecord {
    pub expires_at_secs: i64,
    pub mac: String,
    pub ip: String,
    pub hostname: String,
    pub client_id: String,
    pub scope: String,
}

#[derive(Debug, Clone)]
pub enum LeaseReadResult {
    Authorized(Vec<DhcpLeaseRecord>),
    Unauthorized,
    Failed(String),
}

/// Parses dnsmasq-compatible lease lines: `<expiry> <mac> <ip> <hostname> <client_id>`.
/// Filters out expired leases (except expiry=0 which denotes infinite lease).
pub fn parse_dnsmasq_leases(content: &str, scope: &str, now_secs: i64) -> Vec<DhcpLeaseRecord> {
    let mut out = Vec::new();
    for line in content.lines() {
        let Ok(Some(fields)) = lease_fields(line) else {
            continue;
        };
        let expires_at_secs = fields.expires_at_secs;
        if expires_at_secs != 0 && expires_at_secs <= now_secs {
            continue;
        }
        out.push(DhcpLeaseRecord {
            expires_at_secs,
            mac: fields.hardware_address.to_ascii_lowercase(),
            ip: fields.address.to_string(),
            hostname: fields.hostname.to_owned(),
            client_id: fields.client_id.unwrap_or("").to_owned(),
            scope: scope.to_string(),
        });
    }
    out
}

/// Reads DHCP leases strictly only when authorized by local policy.
pub fn read_dhcp_leases_if_authorized(
    allow_dhcp_leases: bool,
    lease_file: Option<&Path>,
    scope: &str,
    now_secs: i64,
) -> LeaseReadResult {
    if !allow_dhcp_leases {
        return LeaseReadResult::Unauthorized;
    }
    match read_leases(lease_file) {
        Ok(bytes) if bytes.len() > MAX_FILE_BYTES => {
            LeaseReadResult::Failed("DHCP lease file too large".into())
        }
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Ok(content) => {
                LeaseReadResult::Authorized(parse_dnsmasq_leases(content, scope, now_secs))
            }
            Err(_) => LeaseReadResult::Failed("invalid DHCP lease file encoding".into()),
        },
        Err(e) => LeaseReadResult::Failed(format!("failed to read DHCP lease file: {e}")),
    }
}

#[derive(Debug, Clone)]
pub struct LanClientObservation {
    pub collected_at_ms: i64,
    pub scope: String,
    pub ip: String,
    pub ip_version: u8,
    pub peer: String,
    pub paths: Vec<pilotd_proto::v1::LanPathDelta>,
    pub direction: TrafficDirection,
    pub bytes_delta: u64,
    pub packets_delta: u64,
    pub fwmark: Option<u32>,
}

#[derive(Default)]
pub struct LanQueue {
    pub disabled: bool,
    pub observations: Vec<LanClientObservation>,
    pub windows: Vec<pilotd_proto::v1::LanPeerWindow>,
    pub dropped: bool,
}

pub(crate) fn merge_paths(
    row: &mut pilotd_proto::v1::LanPeerDelta,
    paths: Vec<pilotd_proto::v1::LanPathDelta>,
) {
    for path in paths {
        if let Some(total) = row.paths.iter_mut().find(|p| p.iface == path.iface) {
            total.upload = total.upload.saturating_add(path.upload);
            total.download = total.download.saturating_add(path.download);
        } else if row.paths.len() < 32 {
            row.paths.push(path);
        }
    }
}

pub type SharedLanObsQueue = Arc<Mutex<LanQueue>>;

pub fn new_shared_lan_obs_queue() -> SharedLanObsQueue {
    Arc::new(Mutex::new(LanQueue::default()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoundClientRecord {
    pub collected_at_ms: i64,
    pub scope: String,
    pub ip: String,
    pub ip_version: u8,
    pub peer: String,
    pub paths: Vec<pilotd_proto::v1::LanPathDelta>,
    pub mac: String,
    pub hostname: String,
    pub identity_evidence: &'static str,
    pub policy: String,
    pub direction: &'static str,
    pub bytes_delta: u64,
    pub packets_delta: u64,
}

fn fmt_mac_bytes(mac: &[u8]) -> Option<String> {
    if mac.len() == 6 && mac.iter().any(|&b| b != 0) {
        Some(format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        ))
    } else {
        None
    }
}

fn fmt_ip_bytes(ip: &[u8]) -> Option<String> {
    match ip.len() {
        4 => Some(std::net::Ipv4Addr::from(<[u8; 4]>::try_from(ip).ok()?).to_string()),
        16 => Some(std::net::Ipv6Addr::from(<[u8; 16]>::try_from(ip).ok()?).to_string()),
        _ => None,
    }
}

/// Temporally binds LAN TC observations to the neighbor and authorized DHCP evidence
/// present at the moment of collection. Past records are immutable across reassignments.
pub fn bind_observations(
    observations: &[LanClientObservation],
    neighbors: &[NeighborReading],
    leases: &[DhcpLeaseRecord],
) -> Vec<BoundClientRecord> {
    // Scope-isolated lookups: (scope, ip) -> mac / (mac, hostname)
    let mut neigh_by_scope_ip: HashMap<(String, String), String> = HashMap::new();
    for n in neighbors {
        if let (Some(ip), Some(mac)) = (fmt_ip_bytes(&n.ip), fmt_mac_bytes(&n.mac)) {
            neigh_by_scope_ip.insert((n.iface.clone(), ip), mac);
        }
    }

    let mut lease_by_scope_ip: HashMap<(String, String), &DhcpLeaseRecord> = HashMap::new();
    let mut lease_by_scope_mac: HashMap<(String, String), &DhcpLeaseRecord> = HashMap::new();
    for l in leases {
        lease_by_scope_ip.insert((l.scope.clone(), l.ip.clone()), l);
        if !l.mac.is_empty() {
            lease_by_scope_mac.insert((l.scope.clone(), l.mac.clone()), l);
        }
    }

    let mut out = Vec::with_capacity(observations.len());
    for obs in observations {
        // Only LAN Upload/Download observations belong to lan_clients; never double-count WAN/cgroup.
        let dir_str = match obs.direction {
            TrafficDirection::Upload => "upload",
            TrafficDirection::Download => "download",
            _ => continue,
        };

        let key = (obs.scope.clone(), obs.ip.clone());
        let neigh_mac = neigh_by_scope_ip.get(&key).cloned();
        let ip_lease = lease_by_scope_ip.get(&key).copied();
        let mac_lease = neigh_mac.as_ref().and_then(|m| {
            lease_by_scope_mac
                .get(&(obs.scope.clone(), m.clone()))
                .copied()
        });

        // Prefer matching neighbor+lease on the same scope; avoid cross-MAC stale IP lease mismatch.
        let (mac, hostname, identity_evidence) = match (neigh_mac, ip_lease, mac_lease) {
            (Some(n_mac), Some(il), _) if il.mac == n_mac => (
                n_mac,
                if il.hostname.is_empty() {
                    "unknown".to_string()
                } else {
                    il.hostname.clone()
                },
                "neighbor+dhcp",
            ),
            (Some(n_mac), _, Some(ml)) => (
                n_mac,
                if ml.hostname.is_empty() {
                    "unknown".to_string()
                } else {
                    ml.hostname.clone()
                },
                "neighbor+dhcp_mac",
            ),
            (Some(n_mac), _, None) => (n_mac, "unknown".to_string(), "neighbor"),
            (None, Some(il), _) => (
                if il.mac.is_empty() {
                    "unknown".to_string()
                } else {
                    il.mac.clone()
                },
                if il.hostname.is_empty() {
                    "unknown".to_string()
                } else {
                    il.hostname.clone()
                },
                "dhcp",
            ),
            (None, None, _) => ("unknown".to_string(), "unknown".to_string(), "unknown"),
        };

        let policy = match obs.fwmark {
            Some(m) if m != 0 => format!("0x{m:x}"),
            _ => "unknown".to_string(),
        };

        out.push(BoundClientRecord {
            collected_at_ms: obs.collected_at_ms,
            scope: obs.scope.clone(),
            ip: obs.ip.clone(),
            ip_version: obs.ip_version,
            peer: obs.peer.clone(),
            paths: obs.paths.clone(),
            mac,
            hostname,
            identity_evidence,
            policy,
            direction: dir_str,
            bytes_delta: obs.bytes_delta,
            packets_delta: obs.packets_delta,
        });
    }
    out
}

/// Addresses assigned in this network namespace at observation time.
pub(crate) fn local_addresses() -> std::collections::HashSet<String> {
    let mut addresses = std::collections::HashSet::new();
    let mut first = std::ptr::null_mut();
    // SAFETY: getifaddrs owns the linked list until freeifaddrs. Linux
    // supplies sockaddr_in or sockaddr_in6 according to sa_family.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return addresses;
        }
        let mut next = first;
        while let Some(item) = next.as_ref() {
            next = item.ifa_next;
            let Some(addr) = item.ifa_addr.as_ref() else {
                continue;
            };
            match addr.sa_family as i32 {
                libc::AF_INET => {
                    let raw = (*item.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr;
                    addresses
                        .insert(std::net::Ipv4Addr::from(raw.s_addr.to_ne_bytes()).to_string());
                }
                libc::AF_INET6 => {
                    let raw = (*item.ifa_addr.cast::<libc::sockaddr_in6>()).sin6_addr;
                    addresses.insert(std::net::Ipv6Addr::from(raw.s6_addr).to_string());
                }
                _ => {}
            }
        }
        libc::freeifaddrs(first);
    }
    addresses
}
