//! Linux inet_diag UAPI. Read-only dumps, one fresh socket per family/protocol.
//! Keep the wire layout explicit: aligned native-endian headers, network-order IP and port.
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Instant;

use super::{Endpoint, Inventory};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const TCP_LISTEN: u8 = 10;
const UDP_UNCONNECTED: u8 = 7; // TCP_CLOSE in the shared kernel state table
const NL_HEADER: usize = 16;
const DIAG_REQUEST: usize = 56;
const DIAG_MESSAGE: usize = 72;

#[derive(Clone, Copy)]
pub(super) struct Query {
    pub family: u8,
    pub protocol: u8,
}

impl Query {
    fn state(self) -> u8 {
        if self.protocol == libc::IPPROTO_TCP as u8 {
            TCP_LISTEN
        } else {
            UDP_UNCONNECTED
        }
    }

    fn request(self) -> [u8; NL_HEADER + DIAG_REQUEST] {
        let mut bytes = [0; NL_HEADER + DIAG_REQUEST];
        let len = bytes.len() as u32;
        bytes[0..4].copy_from_slice(&len.to_ne_bytes());
        bytes[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
        let flags = (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16;
        bytes[6..8].copy_from_slice(&flags.to_ne_bytes());
        bytes[8..12].copy_from_slice(&1_u32.to_ne_bytes());
        let req = &mut bytes[NL_HEADER..];
        req[0] = self.family;
        req[1] = self.protocol;
        req[4..8].copy_from_slice(&(1_u32 << self.state()).to_ne_bytes());
        bytes
    }

    pub fn dump(self, inventory: &mut Inventory, deadline: Instant) -> io::Result<()> {
        // SAFETY: on success socket returns a new descriptor owned only by this call.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                libc::NETLINK_SOCK_DIAG,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        let fd = socket.as_raw_fd();
        let request = self.request();
        // SAFETY: all-zero sockaddr_nl padding, pid and groups address the kernel.
        let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        kernel.nl_family = libc::AF_NETLINK as _;
        let addr_len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        let sent = unsafe {
            libc::sendto(
                fd,
                request.as_ptr().cast(),
                request.len(),
                0,
                (&raw const kernel).cast(),
                addr_len,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll has one live descriptor, buffers below are valid for their given lengths.
            let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32) };
            if ready < 0 {
                return Err(io::Error::last_os_error());
            }
            if left.is_zero() || ready == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut from = kernel;
            let mut len = addr_len;
            let n = unsafe {
                libc::recvfrom(
                    fd,
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    libc::MSG_TRUNC,
                    (&raw mut from).cast(),
                    &mut len,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if len != addr_len || from.nl_pid != 0 || n == 0 || n as usize > buffer.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if self.parse(&buffer[..n as usize], inventory)? {
                return Ok(());
            }
        }
    }

    fn parse(self, mut bytes: &[u8], inventory: &mut Inventory) -> io::Result<bool> {
        let invalid = io::ErrorKind::InvalidData;
        while !bytes.is_empty() {
            let header = bytes.get(..NL_HEADER).ok_or(invalid)?;
            let len = native_u32(header, 0) as usize;
            let kind = u16::from_ne_bytes([header[4], header[5]]);
            let flags = u16::from_ne_bytes([header[6], header[7]]);
            let msg = bytes.get(NL_HEADER..len).ok_or(invalid)?;
            if native_u32(header, 8) != 1 || flags & libc::NLM_F_DUMP_INTR as u16 != 0 {
                return Err(invalid.into());
            }
            if kind == libc::NLMSG_DONE as u16 || kind == libc::NLMSG_ERROR as u16 {
                if msg.len() >= 4 {
                    let status = native_u32(msg, 0) as i32;
                    if status < 0 {
                        return Err(io::Error::from_raw_os_error(status.saturating_neg()));
                    }
                    if status != 0 {
                        return Err(invalid.into());
                    }
                } else if !msg.is_empty() {
                    return Err(invalid.into());
                }
                return if kind == libc::NLMSG_DONE as u16 {
                    Ok(true)
                } else {
                    Err(invalid.into())
                };
            }
            if kind != SOCK_DIAG_BY_FAMILY || msg.len() < DIAG_MESSAGE || msg[0] != self.family {
                return Err(invalid.into());
            }
            let port = u16::from_be_bytes([msg[4], msg[5]]);
            if msg[1] == self.state() && port != 0 && msg[6..8] == [0, 0] {
                let addr_len = if self.family == libc::AF_INET as u8 {
                    4
                } else {
                    16
                };
                let endpoint = Endpoint {
                    protocol: self.protocol,
                    port,
                    address: msg[8..8 + addr_len].to_vec(),
                    ifindex: native_u32(msg, 40),
                };
                inventory.add(endpoint, native_u32(msg, 68));
                if inventory.truncated {
                    return Ok(true);
                }
            }
            bytes = bytes.get(len.next_multiple_of(4)..).ok_or(invalid)?;
        }
        Ok(false)
    }
}

// All callers check the enclosing UAPI structure length first.
fn native_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_incomplete_dumps_and_other_states() {
        let q = Query {
            family: libc::AF_INET6 as u8,
            protocol: libc::IPPROTO_TCP as u8,
        };
        let mut data = [0; NL_HEADER + DIAG_MESSAGE];
        data[..NL_HEADER].copy_from_slice(&q.request()[..NL_HEADER]);
        data[..4].copy_from_slice(&88u32.to_ne_bytes());
        data[NL_HEADER] = q.family;
        data[NL_HEADER + 1] = 1;
        data[NL_HEADER + 4..NL_HEADER + 6].copy_from_slice(&443u16.to_be_bytes());
        let mut inventory = Inventory::default();
        assert!(!q.parse(&data, &mut inventory).unwrap());
        assert!(inventory.endpoints.is_empty());
        data[NL_HEADER + 1] = TCP_LISTEN;
        assert!(q.parse(&data[..87], &mut inventory).is_err());
        data[6] = libc::NLM_F_DUMP_INTR as u8;
        assert!(q.parse(&data, &mut inventory).is_err());
        data[6] = 0;
        data[NL_HEADER + 40..NL_HEADER + 44].copy_from_slice(&19u32.to_ne_bytes());
        assert!(!q.parse(&data, &mut inventory).unwrap());
        assert_eq!(inventory.endpoints[0].ifindex, 19);
        assert_eq!(inventory.endpoints[0].port, 443);
        assert_eq!(inventory.endpoints[0].address.len(), 16);
    }
}
