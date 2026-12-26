use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::source::{SourceError, SystemdSource};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdUnitSnapshot {
    pub unit: String,
    pub active_state: String,
    pub restart_count: u64,
    pub state_since_ms: i64,
}

#[derive(Debug, Clone)]
pub struct DbusSystemdSource {
    socket_path: PathBuf,
    timeout: Duration,
}

impl DbusSystemdSource {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: Duration::from_secs(2),
        }
    }

    pub fn with_timeout(socket_path: PathBuf, timeout: Duration) -> Self {
        Self {
            socket_path,
            timeout,
        }
    }
}

impl SystemdSource for DbusSystemdSource {
    fn probe(&self) -> Result<(), SourceError> {
        let mut conn = DbusClient::connect(&self.socket_path, self.timeout)?;
        conn.hello()?;
        Ok(())
    }

    fn read_matching(
        &self,
        include: &[String],
        exclude: &[String],
    ) -> Result<Vec<SystemdUnitSnapshot>, SourceError> {
        crate::systemd::snapshots(&self.socket_path, self.timeout, include, exclude)
            .map_err(|code| SourceError::Unavailable(code.into()))
    }

    fn read_unit(&self, unit: &str) -> Result<SystemdUnitSnapshot, SourceError> {
        let mut conn = DbusClient::connect(&self.socket_path, self.timeout)?;
        conn.hello()?;
        let unit_path = conn.get_unit_path(unit)?;
        let active_state = conn
            .get_string_property(&unit_path, "org.freedesktop.systemd1.Unit", "ActiveState")
            .unwrap_or_else(|_| "unknown".to_string());
        let state_since_us = conn
            .get_u64_property(
                &unit_path,
                "org.freedesktop.systemd1.Unit",
                "StateChangeTimestamp",
            )
            .unwrap_or(0);
        let restart_count = if unit.ends_with(".service") {
            conn.get_u32_property(&unit_path, "org.freedesktop.systemd1.Service", "NRestarts")
                .map(u64::from)
                .unwrap_or(0)
        } else {
            0
        };
        Ok(SystemdUnitSnapshot {
            unit: unit.to_string(),
            active_state,
            restart_count,
            state_since_ms: (state_since_us / 1000) as i64,
        })
    }
}

struct DbusClient {
    stream: UnixStream,
    next_serial: u32,
}

#[derive(Debug)]
struct DbusReply {
    msg_type: u8,
    reply_serial: Option<u32>,
    body: Vec<u8>,
}

const MSG_METHOD_CALL: u8 = 1;
const MSG_METHOD_RETURN: u8 = 2;
const MSG_ERROR: u8 = 3;

const HDR_PATH: u8 = 1;
const HDR_INTERFACE: u8 = 2;
const HDR_MEMBER: u8 = 3;
const HDR_REPLY_SERIAL: u8 = 5;
const HDR_DESTINATION: u8 = 6;
const HDR_SIGNATURE: u8 = 8;

impl DbusClient {
    fn connect(path: &Path, timeout: Duration) -> Result<Self, SourceError> {
        let stream = UnixStream::connect(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                SourceError::Unavailable(format!(
                    "D-Bus socket unavailable {}: {e}",
                    path.display()
                ))
            }
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(format!(
                "D-Bus socket denied {}: {e}",
                path.display()
            )),
            _ => SourceError::Io(e),
        })?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        let mut client = Self {
            stream,
            next_serial: 1,
        };
        client.authenticate_external()?;
        Ok(client)
    }

    fn authenticate_external(&mut self) -> Result<(), SourceError> {
        let uid = unsafe { libc::geteuid() };
        let uid_hex = hex_encode(uid.to_string().as_bytes());
        let auth_cmd = format!("\0AUTH EXTERNAL {uid_hex}\r\n");
        self.stream.write_all(auth_cmd.as_bytes())?;
        self.stream.flush()?;

        let mut line = String::new();
        let mut reader = BufReader::new(&self.stream);
        reader.read_line(&mut line)?;
        if !line.starts_with("OK ") {
            return Err(SourceError::PermissionDenied(format!(
                "D-Bus EXTERNAL auth rejected: {}",
                line.trim()
            )));
        }
        drop(reader);

        self.stream.write_all(b"BEGIN\r\n")?;
        self.stream.flush()?;
        Ok(())
    }

    fn alloc_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.saturating_add(1).max(1);
        s
    }

    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, SourceError> {
        let serial = self.alloc_serial();
        let msg = encode_method_call(serial, dest, path, iface, member, sig, body);
        self.stream.write_all(&msg)?;
        self.stream.flush()?;

        // Read until we receive the reply matching `serial`.
        for _ in 0..64 {
            let reply = read_dbus_message(&mut self.stream)?;
            if reply.reply_serial == Some(serial) {
                if reply.msg_type == MSG_METHOD_RETURN {
                    return Ok(reply.body);
                }
                if reply.msg_type == MSG_ERROR {
                    let mut pos = 0;
                    let detail = decode_dbus_string(&reply.body, &mut pos)
                        .unwrap_or_else(|_| "D-Bus error reply".into());
                    return Err(SourceError::Unavailable(format!(
                        "D-Bus error on {iface}.{member}: {detail}"
                    )));
                }
            }
        }
        Err(SourceError::Unavailable(
            "D-Bus reply not received within message limit".into(),
        ))
    }

    fn hello(&mut self) -> Result<String, SourceError> {
        let body = self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        let mut pos = 0;
        decode_dbus_string(&body, &mut pos)
    }

    fn get_unit_path(&mut self, unit: &str) -> Result<String, SourceError> {
        let mut body = Vec::new();
        encode_dbus_string(&mut body, unit);
        let reply = self.call(
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
            "s",
            &body,
        )?;
        let mut pos = 0;
        decode_dbus_string(&reply, &mut pos)
    }

    fn get_property_variant(
        &mut self,
        path: &str,
        iface: &str,
        prop: &str,
    ) -> Result<(String, Vec<u8>, usize), SourceError> {
        let mut body = Vec::new();
        encode_dbus_string(&mut body, iface);
        encode_dbus_string(&mut body, prop);
        let reply = self.call(
            "org.freedesktop.systemd1",
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &body,
        )?;
        let mut pos = 0;
        let sig = decode_dbus_signature(&reply, &mut pos)?;
        Ok((sig, reply, pos))
    }

    fn get_string_property(
        &mut self,
        path: &str,
        iface: &str,
        prop: &str,
    ) -> Result<String, SourceError> {
        let (sig, reply, mut pos) = self.get_property_variant(path, iface, prop)?;
        if sig != "s" {
            return Err(SourceError::Parse(format!(
                "expected string variant for {prop}, got '{sig}'"
            )));
        }
        decode_dbus_string(&reply, &mut pos)
    }

    fn get_u32_property(
        &mut self,
        path: &str,
        iface: &str,
        prop: &str,
    ) -> Result<u32, SourceError> {
        let (sig, reply, mut pos) = self.get_property_variant(path, iface, prop)?;
        if sig != "u" {
            return Err(SourceError::Parse(format!(
                "expected u32 variant for {prop}, got '{sig}'"
            )));
        }
        decode_u32(&reply, &mut pos)
    }

    fn get_u64_property(
        &mut self,
        path: &str,
        iface: &str,
        prop: &str,
    ) -> Result<u64, SourceError> {
        let (sig, reply, mut pos) = self.get_property_variant(path, iface, prop)?;
        if sig != "t" {
            return Err(SourceError::Parse(format!(
                "expected u64 variant for {prop}, got '{sig}'"
            )));
        }
        decode_u64(&reply, &mut pos)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn align_pos(pos: &mut usize, align: usize) {
    let rem = *pos % align;
    if rem != 0 {
        *pos += align - rem;
    }
}

fn encode_dbus_string(buf: &mut Vec<u8>, s: &str) {
    pad_to(buf, 4);
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn encode_dbus_sig(buf: &mut Vec<u8>, sig: &str) {
    buf.push(sig.len() as u8);
    buf.extend_from_slice(sig.as_bytes());
    buf.push(0);
}

fn encode_header_field_str(fields: &mut Vec<u8>, code: u8, sig: &str, val: &str) {
    pad_to(fields, 8);
    fields.push(code);
    encode_dbus_sig(fields, sig);
    if sig == "g" {
        encode_dbus_sig(fields, val);
    } else {
        encode_dbus_string(fields, val);
    }
}

fn encode_method_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::with_capacity(128);
    encode_header_field_str(&mut fields, HDR_PATH, "o", path);
    encode_header_field_str(&mut fields, HDR_INTERFACE, "s", iface);
    encode_header_field_str(&mut fields, HDR_MEMBER, "s", member);
    encode_header_field_str(&mut fields, HDR_DESTINATION, "s", dest);
    if !sig.is_empty() {
        encode_header_field_str(&mut fields, HDR_SIGNATURE, "g", sig);
    }

    let mut msg = Vec::with_capacity(16 + fields.len() + 8 + body.len());
    msg.push(b'l');
    msg.push(MSG_METHOD_CALL);
    msg.push(0); // flags
    msg.push(1); // protocol version
    msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    msg.extend_from_slice(&fields);
    pad_to(&mut msg, 8);
    msg.extend_from_slice(body);
    msg
}

fn read_dbus_message(stream: &mut UnixStream) -> Result<DbusReply, SourceError> {
    let mut fixed = [0u8; 16];
    stream.read_exact(&mut fixed)?;
    let le = match fixed[0] {
        b'l' => true,
        b'B' => false,
        other => {
            return Err(SourceError::Parse(format!(
                "unsupported D-Bus endianness byte {other:#x}"
            )));
        }
    };
    if !le {
        return Err(SourceError::Parse("big-endian D-Bus not supported".into()));
    }
    let msg_type = fixed[1];
    let body_len = u32::from_le_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]) as usize;
    let fields_len = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]) as usize;
    if fields_len > 1024 * 1024 || body_len > 4 * 1024 * 1024 {
        return Err(SourceError::Parse("oversized D-Bus message".into()));
    }
    let pad = (8 - (fields_len % 8)) % 8;
    let mut rest = vec![0u8; fields_len + pad + body_len];
    stream.read_exact(&mut rest)?;

    let fields = &rest[..fields_len];
    let reply_serial = parse_reply_serial(fields)?;
    let body = rest[fields_len + pad..].to_vec();
    Ok(DbusReply {
        msg_type,
        reply_serial,
        body,
    })
}

fn parse_reply_serial(fields: &[u8]) -> Result<Option<u32>, SourceError> {
    let mut pos = 0usize;
    let mut reply_serial = None;
    while pos < fields.len() {
        align_pos(&mut pos, 8);
        if pos >= fields.len() {
            break;
        }
        let code = fields[pos];
        pos += 1;
        let sig = decode_dbus_signature(fields, &mut pos)?;
        match sig.as_str() {
            "u" => {
                let v = decode_u32(fields, &mut pos)?;
                if code == HDR_REPLY_SERIAL {
                    reply_serial = Some(v);
                }
            }
            "s" | "o" => {
                let _ = decode_dbus_string(fields, &mut pos)?;
            }
            "g" => {
                let _ = decode_dbus_signature(fields, &mut pos)?;
            }
            other => {
                return Err(SourceError::Parse(format!(
                    "unsupported D-Bus header variant signature '{other}'"
                )));
            }
        }
    }
    Ok(reply_serial)
}

fn decode_dbus_signature(buf: &[u8], pos: &mut usize) -> Result<String, SourceError> {
    if *pos >= buf.len() {
        return Err(SourceError::Parse("truncated D-Bus signature".into()));
    }
    let len = buf[*pos] as usize;
    *pos += 1;
    if *pos + len + 1 > buf.len() {
        return Err(SourceError::Parse("truncated D-Bus signature bytes".into()));
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len])
        .map_err(|_| SourceError::Parse("invalid UTF-8 in D-Bus signature".into()))?
        .to_string();
    *pos += len + 1;
    Ok(s)
}

fn decode_u32(buf: &[u8], pos: &mut usize) -> Result<u32, SourceError> {
    align_pos(pos, 4);
    if *pos + 4 > buf.len() {
        return Err(SourceError::Parse("truncated D-Bus u32".into()));
    }
    let v = u32::from_le_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(v)
}

fn decode_u64(buf: &[u8], pos: &mut usize) -> Result<u64, SourceError> {
    align_pos(pos, 8);
    if *pos + 8 > buf.len() {
        return Err(SourceError::Parse("truncated D-Bus u64".into()));
    }
    let v = u64::from_le_bytes([
        buf[*pos],
        buf[*pos + 1],
        buf[*pos + 2],
        buf[*pos + 3],
        buf[*pos + 4],
        buf[*pos + 5],
        buf[*pos + 6],
        buf[*pos + 7],
    ]);
    *pos += 8;
    Ok(v)
}

fn decode_dbus_string(buf: &[u8], pos: &mut usize) -> Result<String, SourceError> {
    let len = decode_u32(buf, pos)? as usize;
    if *pos + len + 1 > buf.len() {
        return Err(SourceError::Parse("truncated D-Bus string".into()));
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len])
        .map_err(|_| SourceError::Parse("invalid UTF-8 in D-Bus string".into()))?
        .to_string();
    *pos += len + 1;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn encode_reply(reply_serial: u32, sig: &str, body: &[u8]) -> Vec<u8> {
        let mut fields = Vec::new();
        pad_to(&mut fields, 8);
        fields.push(HDR_REPLY_SERIAL);
        encode_dbus_sig(&mut fields, "u");
        pad_to(&mut fields, 4);
        fields.extend_from_slice(&reply_serial.to_le_bytes());
        if !sig.is_empty() {
            encode_header_field_str(&mut fields, HDR_SIGNATURE, "g", sig);
        }

        let mut msg = vec![b'l', MSG_METHOD_RETURN, 0, 1];
        msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
        msg.extend_from_slice(&(reply_serial + 100).to_le_bytes());
        msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        msg.extend_from_slice(&fields);
        pad_to(&mut msg, 8);
        msg.extend_from_slice(body);
        msg
    }

    #[test]
    fn mock_dbus_server_reads_unit_state_and_restarts() {
        let dir = std::env::temp_dir().join(format!("pilotd-dbus-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("system_bus_socket");
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut nul = [0u8; 1];
            stream.read_exact(&mut nul).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("AUTH EXTERNAL "));
            stream.write_all(b"OK 1234567890abcdef\r\n").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "BEGIN\r\n");
            drop(reader);

            // 1. Hello -> ":1.42"
            let _ = read_dbus_message(&mut stream).unwrap();
            let mut b1 = Vec::new();
            encode_dbus_string(&mut b1, ":1.42");
            stream.write_all(&encode_reply(1, "s", &b1)).unwrap();

            // 2. GetUnit -> "/org/freedesktop/systemd1/unit/pilotd_2dagent_2eservice"
            let _ = read_dbus_message(&mut stream).unwrap();
            let mut b2 = Vec::new();
            encode_dbus_string(
                &mut b2,
                "/org/freedesktop/systemd1/unit/pilotd_2dagent_2eservice",
            );
            stream.write_all(&encode_reply(2, "o", &b2)).unwrap();

            // 3. ActiveState -> variant("s", "active")
            let _ = read_dbus_message(&mut stream).unwrap();
            let mut b3 = Vec::new();
            encode_dbus_sig(&mut b3, "s");
            encode_dbus_string(&mut b3, "active");
            stream.write_all(&encode_reply(3, "v", &b3)).unwrap();

            // 4. StateChangeTimestamp -> variant("t", 1700000000123000)
            let _ = read_dbus_message(&mut stream).unwrap();
            let mut b4 = Vec::new();
            encode_dbus_sig(&mut b4, "t");
            pad_to(&mut b4, 8);
            b4.extend_from_slice(&1_700_000_000_123_000u64.to_le_bytes());
            stream.write_all(&encode_reply(4, "v", &b4)).unwrap();

            // 5. NRestarts -> variant("u", 3)
            let _ = read_dbus_message(&mut stream).unwrap();
            let mut b5 = Vec::new();
            encode_dbus_sig(&mut b5, "u");
            pad_to(&mut b5, 4);
            b5.extend_from_slice(&3u32.to_le_bytes());
            stream.write_all(&encode_reply(5, "v", &b5)).unwrap();
        });

        let src = DbusSystemdSource::new(sock_path.clone());
        let snap = src.read_unit("pilotd-agent.service").unwrap();
        assert_eq!(snap.active_state, "active");
        assert_eq!(snap.restart_count, 3);
        assert_eq!(snap.state_since_ms, 1_700_000_000_123);

        srv.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
