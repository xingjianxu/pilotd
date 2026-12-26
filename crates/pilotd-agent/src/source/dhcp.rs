use std::fs::OpenOptions;
use std::io::{self, Read};
use std::net::IpAddr;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::thread;
use std::time::Duration;

use pilotd_proto::dhcp_limits::{
    MAX_CLIENT_ID_BYTES, MAX_DATE_SECS, MAX_HOSTNAME_BYTES, MAX_LEASES, MAX_RESPONSE_BYTES,
};
use pilotd_proto::v1::{DhcpLease, DhcpResponse};
use prost::Message;

use crate::config::PolicyConfig;

pub(super) const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

// Only probe well-known system paths. Never scan directories or accept paths from the Hub.
const LEASE_FILES: &[&str] = &[
    "/var/lib/misc/dnsmasq.leases",
    "/var/lib/dnsmasq/dnsmasq.leases",
    "/var/lib/dnsmasq.leases",
    "/var/lib/dnsmasq/leases",
    "/var/db/dnsmasq.leases",
    "/run/dnsmasq/dnsmasq.leases",
    "/run/dnsmasq.leases",
];

pub(super) struct LeaseFields<'a> {
    pub expires_at_secs: i64,
    pub hardware_address: &'a str,
    pub address: IpAddr,
    pub hostname: &'a str,
    pub client_id: Option<&'a str>,
    has_extra_fields: bool,
}

/// Splits dnsmasq lease records for both LAN identity and the on-demand DHCP query.
pub(super) fn lease_fields(line: &str) -> Result<Option<LeaseFields<'_>>, ()> {
    let mut columns = line.split_whitespace();
    let Some(expiry) = columns.next() else {
        return Ok(None);
    };
    if expiry.starts_with('#') || matches!(expiry, "duid" | "agent-info" | "vendorclass") {
        return Ok(None);
    }
    let optional_value = |value| if value == "*" { "" } else { value };
    Ok(Some(LeaseFields {
        expires_at_secs: expiry.parse().map_err(|_| ())?,
        hardware_address: columns.next().ok_or(())?,
        address: columns.next().ok_or(())?.parse().map_err(|_| ())?,
        hostname: optional_value(columns.next().ok_or(())?),
        client_id: columns.next().map(optional_value),
        has_extra_fields: columns.next().is_some(),
    }))
}

fn ethernet_mac(raw: &str) -> Result<Option<[u8; 6]>, ()> {
    let address = match raw.split_once('-') {
        Some((kind, address)) if kind.len() == 2 && kind.bytes().all(|b| b.is_ascii_hexdigit()) => {
            // dnsmasq prefixes non-Ethernet or missing hardware addresses with the hardware type.
            if kind != "01" || address.is_empty() {
                return Ok(None);
            }
            address
        }
        _ => raw,
    };
    let mut mac = [0; 6];
    let mut octets = address.split(':');
    for byte in &mut mac {
        let octet = octets
            .next()
            .filter(|octet| octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(())?;
        *byte = u8::from_str_radix(octet, 16).map_err(|_| ())?;
    }
    if octets.next().is_some() {
        return Err(());
    }
    Ok(Some(mac))
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let limit = (MAX_FILE_BYTES + 1) as u64;
    let mut content = Vec::with_capacity(before.len().min(limit) as usize);
    // Borrowed reads and metadata checks refer to the same file descriptor.
    (&file).take(limit).read_to_end(&mut content)?;
    let after = file.metadata()?;
    // dnsmasq updates its lease database in place. Retry if the write overlaps our read.
    let before_version = (before.len(), before.mtime(), before.mtime_nsec());
    let after_version = (after.len(), after.mtime(), after.mtime_nsec());
    if before_version != after_version {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok(content)
}

fn read_stable_file(path: &Path) -> Result<Vec<u8>, &'static str> {
    let mut result = read_file(path);
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
    {
        thread::sleep(Duration::from_millis(5));
        result = read_file(path);
    }
    result.map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::WouldBlock => "busy",
        _ => "failed",
    })
}

/// Explicit paths are authoritative. Recheck defaults on each read so late starts
/// and file removal need no Agent restart. An empty file is a valid snapshot.
pub(super) fn read_leases(configured: Option<&Path>) -> Result<Vec<u8>, &'static str> {
    if let Some(path) = configured {
        return read_stable_file(path);
    }
    let mut permission_denied = false;
    for name in LEASE_FILES {
        match read_stable_file(Path::new(name)) {
            Err("not_found") => continue,
            Err("permission_denied") => permission_denied = true,
            result => return result,
        }
    }
    if permission_denied {
        Err("permission_denied")
    } else {
        Ok(Vec::new())
    }
}

fn limit_text(value: &str, max_bytes: usize, truncated: &mut bool) -> String {
    *truncated |= value.len() > max_bytes;
    value[..value.floor_char_boundary(value.len().min(max_bytes))].to_owned()
}

fn ipv4_lease(
    raw_line: &[u8],
    now_secs: i64,
    truncated: &mut bool,
) -> Result<Option<DhcpLease>, ()> {
    let line = std::str::from_utf8(raw_line).map_err(|_| ())?;
    let Some(fields) = lease_fields(line)? else {
        return Ok(None);
    };
    let IpAddr::V4(ip) = fields.address else {
        return Ok(None);
    };
    let client_id = fields.client_id.ok_or(())?;
    if !(0..=MAX_DATE_SECS).contains(&fields.expires_at_secs)
        || fields.has_extra_fields
        || fields.hostname.chars().any(char::is_control)
        || client_id.chars().any(char::is_control)
    {
        return Err(());
    }
    if fields.expires_at_secs != 0 && fields.expires_at_secs <= now_secs {
        return Ok(None);
    }
    let Some(mac) = ethernet_mac(fields.hardware_address)? else {
        *truncated = true;
        return Ok(None);
    };
    Ok(Some(DhcpLease {
        ip: ip.octets().to_vec(),
        mac: mac.to_vec(),
        hostname: limit_text(fields.hostname, MAX_HOSTNAME_BYTES, truncated),
        client_id: limit_text(client_id, MAX_CLIENT_ID_BYTES, truncated),
        expires_at_secs: fields.expires_at_secs,
    }))
}

fn snapshot(policy: &PolicyConfig, now_secs: i64) -> Result<DhcpResponse, &'static str> {
    if !policy.allow_dhcp_query {
        return Err("denied");
    }
    if !(1..=MAX_DATE_SECS).contains(&now_secs) {
        return Err("failed");
    }
    let content = read_leases(policy.dhcp_lease_file.as_deref())?;
    let mut response = DhcpResponse {
        collected_at_secs: now_secs,
        truncated: content.len() > MAX_FILE_BYTES,
        ..Default::default()
    };
    let bytes = if response.truncated {
        // Include only complete records at the byte limit.
        let prefix = &content[..MAX_FILE_BYTES];
        let end = prefix
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        &prefix[..end]
    } else {
        &content[..]
    };
    // Reserve space for request ID, timestamp, truncation flag and malformed line count.
    let mut encoded_bytes = 64;
    for line in bytes.split(|byte| *byte == b'\n') {
        match ipv4_lease(line, now_secs, &mut response.truncated) {
            Ok(Some(lease)) => {
                let size = lease.encoded_len();
                encoded_bytes += 1 + prost::length_delimiter_len(size) + size;
                if response.leases.len() == MAX_LEASES || encoded_bytes > MAX_RESPONSE_BYTES {
                    response.truncated = true;
                    break;
                }
                response.leases.push(lease);
            }
            Ok(None) => {}
            Err(()) => response.malformed_lines += 1,
        }
    }
    Ok(response)
}

/// Reads a bounded IPv4 lease snapshot using the independently authorized local lease path.
pub fn read_snapshot(policy: &PolicyConfig, request_id: u64, now_secs: i64) -> DhcpResponse {
    let mut response = snapshot(policy, now_secs).unwrap_or_else(|code| DhcpResponse {
        error: code.into(),
        ..Default::default()
    });
    response.request_id = request_id;
    response
}
