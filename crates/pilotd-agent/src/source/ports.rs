//! Pull-only local port inventory. No socket or process details survive a request.
mod diag;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pilotd_proto::ports_limits::{MAX_ENDPOINTS, MAX_OWNERS, MAX_RESPONSE_BYTES};
use pilotd_proto::v1::{PortEndpoint, PortOwner, PortsResponse};
use prost::Message;

use super::process::{load_user_names, proc_visibility_complete, ProcessDir};
use crate::config::{PolicyConfig, ProcessConfig, SystemdConfig};

const MAX_SOCKETS: usize = 8192;
const MAX_PIDS: usize = 8192;
const MAX_FDS: usize = 32768;
const DUMP_TIME: Duration = Duration::from_millis(200);
const OWNER_TIME: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct Scanner {
    last: Mutex<Option<Instant>>,
}

impl Scanner {
    pub(crate) fn read(
        &self,
        policy: &PolicyConfig,
        process: &ProcessConfig,
        systemd: &SystemdConfig,
        request_id: u64,
        now: i64,
    ) -> PortsResponse {
        let failure = |code: &str| PortsResponse {
            request_id,
            error: code.to_owned(),
            ..Default::default()
        };
        if !policy.allow_ports_query {
            return failure("denied");
        }
        let Ok(mut last) = self.last.lock() else {
            return failure("failed");
        };
        if last.is_some_and(|ts| ts.elapsed() < Duration::from_secs(1)) {
            return failure("busy");
        }
        *last = Some(Instant::now());
        drop(last);

        let mut inventory = Inventory::default();
        let mut response = PortsResponse {
            request_id,
            collected_at_secs: now,
            owners_restricted: !process.allow_list || !process.allow_fd_summary,
            ..Default::default()
        };
        let deadline = Instant::now() + DUMP_TIME;
        let mut complete = 0;
        let mut error = "unsupported";
        for family in [libc::AF_INET, libc::AF_INET6] {
            for protocol in [libc::IPPROTO_TCP, libc::IPPROTO_UDP] {
                let query = diag::Query {
                    family: family as u8,
                    protocol: protocol as u8,
                };
                if inventory.truncated {
                    break;
                }
                match query.dump(&mut inventory, deadline) {
                    Ok(()) => complete += 1,
                    Err(e) => {
                        response.partial = true;
                        match e.raw_os_error() {
                            Some(
                                libc::EAFNOSUPPORT
                                | libc::EPROTONOSUPPORT
                                | libc::ENOENT
                                | libc::EOPNOTSUPP,
                            ) => (),
                            _ if e.kind() == io::ErrorKind::PermissionDenied => {
                                error = "permission_denied"
                            }
                            _ if e.kind() == io::ErrorKind::TimedOut => error = "timeout",
                            _ => error = "failed",
                        }
                    }
                }
            }
        }
        if complete == 0 && inventory.endpoints.is_empty() {
            return failure(error);
        }
        response.truncated = inventory.truncated;
        response.endpoints = inventory.endpoints;
        if !response.owners_restricted && !inventory.inodes.is_empty() {
            response.owners_partial =
                !attribute(&mut response.endpoints, &inventory.inodes, systemd);
        }
        response.endpoints.sort_unstable_by(|a, b| {
            (a.port, &a.protocol, &a.address, a.ifindex).cmp(&(
                b.port,
                &b.protocol,
                &b.address,
                b.ifindex,
            ))
        });
        bound_owners(&mut response);
        response
    }
}

// Reserve room for every endpoint first. Each nested message needs one tag
// and at most five bytes for its length. Only owner coverage may be reduced.
fn bound_owners(response: &mut PortsResponse) {
    // An endpoint without owners uses at most 48 bytes including its envelope
    // (protocol, 16 address bytes, port and interface index).
    let mut room = MAX_RESPONSE_BYTES - 128 - 48 * response.endpoints.len();
    for row in &mut response.endpoints {
        row.owners.sort_unstable_by_key(|owner| owner.pid);
        row.owners.retain(|owner| {
            if let Some(left) = room.checked_sub(owner.encoded_len() + 6) {
                room = left;
                true
            } else {
                response.owners_partial = true;
                false
            }
        });
    }
}

#[derive(Eq, Hash, PartialEq)]
struct Endpoint {
    protocol: u8,
    port: u16,
    address: Vec<u8>,
    ifindex: u32,
}

#[derive(Default)]
struct Inventory {
    indexes: HashMap<Endpoint, usize>,
    inodes: HashMap<u32, usize>,
    endpoints: Vec<PortEndpoint>,
    sockets: usize,
    truncated: bool,
}

impl Inventory {
    fn add(&mut self, endpoint: Endpoint, inode: u32) {
        self.sockets += 1;
        if self.sockets > MAX_SOCKETS {
            self.truncated = true;
            return;
        }
        let index = match self.indexes.get(&endpoint) {
            Some(&index) => index,
            None if self.endpoints.len() == MAX_ENDPOINTS => {
                self.truncated = true;
                return;
            }
            None => {
                let index = self.endpoints.len();
                self.endpoints.push(PortEndpoint {
                    protocol: if endpoint.protocol == libc::IPPROTO_TCP as u8 {
                        "tcp"
                    } else {
                        "udp"
                    }
                    .into(),
                    port: endpoint.port.into(),
                    address: endpoint.address.clone(),
                    ifindex: endpoint.ifindex,
                    owners: Vec::new(),
                });
                self.indexes.insert(endpoint, index);
                index
            }
        };
        if inode != 0 {
            self.inodes.insert(inode, index);
        }
    }
}

fn attribute(
    endpoints: &mut [PortEndpoint],
    inodes: &HashMap<u32, usize>,
    systemd: &SystemdConfig,
) -> bool {
    let deadline = Instant::now() + OWNER_TIME;
    let root = Path::new("/proc");
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    let mut complete = proc_visibility_complete(root);
    let users = load_user_names();
    let mut fds = 0;
    let mut owners = 0;
    for (i, entry) in entries.enumerate() {
        if i >= MAX_PIDS || Instant::now() >= deadline || fds >= MAX_FDS {
            return false;
        }
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let result = ProcessDir::open(pid).and_then(|dir| {
            let matches = matching_endpoints(&dir, inodes, &mut fds, deadline)?;
            if matches.is_empty() {
                return Ok(None);
            }
            Ok(dir
                .port_owner(systemd, &users)?
                .map(|owner| (owner, matches)))
        });
        match result {
            Ok(Some((owner, matches))) => {
                for index in matches {
                    if owners == MAX_OWNERS {
                        return false;
                    }
                    endpoints[index].owners.push(owner.clone());
                    owners += 1;
                }
            }
            Ok(None) => (),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return false,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(_) => complete = false,
        }
    }
    complete
}

fn matching_endpoints(
    dir: &ProcessDir,
    inodes: &HashMap<u32, usize>,
    fds: &mut usize,
    deadline: Instant,
) -> io::Result<HashSet<usize>> {
    let fd = dir.open_child_dir(c"fd")?;
    // Keep the process and fd directory pinned while reading symlinks. Never open a target.
    let files = fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    let mut matches = HashSet::new();
    for item in files {
        *fds += 1;
        if *fds > MAX_FDS || Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let link = match fs::read_link(item?.path()) {
            Ok(link) => link,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let Some(inode) = link
            .to_str()
            .and_then(|link| link.strip_prefix("socket:["))
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some(&index) = inodes.get(&inode) {
            matches.insert(index);
        }
    }

    Ok(matches)
}

impl ProcessDir {
    pub(super) fn port_owner(
        &self,
        systemd: &SystemdConfig,
        users: &HashMap<u32, String>,
    ) -> io::Result<Option<PortOwner>> {
        let stat = self.stat()?;
        let unit = match self.placement(systemd) {
            Ok(p) if p.excluded => return Ok(None),
            Ok(p) => p.unit,
            Err(_) if systemd.exclude.is_empty() => None,
            Err(e) => return Err(e),
        };
        let user = self
            .ids()
            .ok()
            .filter(|ids| ids.tgid == stat.pid)
            .map(|ids| {
                users
                    .get(&ids.uid)
                    .cloned()
                    .unwrap_or_else(|| ids.uid.to_string())
            })
            .unwrap_or_else(|| "—".into());
        if !systemd.exclude.is_empty() {
            let confirmed = self.placement(systemd)?;
            if confirmed.excluded || confirmed.unit != unit {
                return Ok(None);
            }
        }
        Ok(Some(PortOwner {
            pid: stat.pid,
            start_ticks: stat.start_ticks,
            name: stat.name,
            user,
            unit,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, UdpSocket};

    #[test]
    fn local_ports_distinguish_listeners_and_unconnected_udp() {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let _duplicate = tcp.try_clone().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.connect(udp.local_addr().unwrap()).unwrap();
        let query = |scanner: &Scanner, process: ProcessConfig| {
            scanner.read(
                &PolicyConfig::default(),
                &process,
                &SystemdConfig::default(),
                5,
                1,
            )
        };
        let scanner = Scanner::default();
        let snapshot = query(&scanner, ProcessConfig::default());
        assert!(snapshot.error.is_empty(), "{}", snapshot.error);
        let lookup = |proto, port: u16| {
            snapshot.endpoints.iter().find(|row| {
                row.protocol == proto
                    && row.port == u32::from(port)
                    && row.address == [127, 0, 0, 1]
            })
        };
        let row = lookup("tcp", tcp.local_addr().unwrap().port()).unwrap();
        assert!(lookup("udp", udp.local_addr().unwrap().port()).is_some());
        assert!(lookup("udp", client.local_addr().unwrap().port()).is_none());
        if !snapshot.owners_partial {
            assert_eq!(
                row.owners
                    .iter()
                    .filter(|o| o.pid == std::process::id())
                    .count(),
                1
            );
        }
        assert_eq!(query(&scanner, ProcessConfig::default()).error, "busy");
        let restricted = query(
            &Scanner::default(),
            ProcessConfig {
                allow_list: false,
                ..Default::default()
            },
        );
        assert!(
            restricted.owners_restricted
                && restricted.endpoints.iter().all(|r| r.owners.is_empty())
        );
        assert_eq!(
            scanner
                .read(
                    &PolicyConfig {
                        allow_ports_query: false,
                        ..Default::default()
                    },
                    &ProcessConfig::default(),
                    &SystemdConfig::default(),
                    6,
                    1
                )
                .error,
            "denied"
        );
    }

    #[test]
    fn reuse_and_payload_limits_preserve_endpoint_coverage() {
        let mut inventory = Inventory::default();
        for n in 1..=(MAX_ENDPOINTS + 1) {
            for offset in [0, 3000] {
                inventory.add(
                    Endpoint {
                        protocol: 6,
                        port: n as u16,
                        address: vec![0; 16],
                        ifindex: 2,
                    },
                    (n + offset) as u32,
                );
            }
        }
        assert_eq!(inventory.inodes[&1], inventory.inodes[&3001]);
        assert!(inventory.truncated);
        let mut snapshot = PortsResponse {
            endpoints: inventory.endpoints,
            ..Default::default()
        };
        for row in &mut snapshot.endpoints {
            row.owners = vec![
                PortOwner {
                    name: "a".repeat(64),
                    user: "b".repeat(64),
                    unit: Some("c".repeat(255)),
                    ..Default::default()
                };
                2
            ];
        }
        bound_owners(&mut snapshot);
        assert!(snapshot.owners_partial);
        assert_eq!(snapshot.endpoints.len(), MAX_ENDPOINTS);
        assert!(snapshot.encoded_len() <= MAX_RESPONSE_BYTES);
    }
}
