mod bus;
mod events;
mod journal;
mod native;
pub(crate) use bus::login_sessions;
pub(crate) use journal::{firewall_events, login_events};
pub(crate) mod pattern;

use std::ffi::CString;
use std::time::{Duration, Instant};

use pilotd_proto::v1::{SystemdOperation, SystemdRequest, SystemdResponse};

use crate::config::AgentConfig;

type Result<T> = std::result::Result<T, &'static str>;

const LIST_BUDGET: usize = 3 * 1024 * 1024;
const JOURNAL_BUDGET: usize = 256 * 1024;
const MAX_CURSOR: usize = 1024;

pub(crate) use pilotd_proto::validate::valid_systemd_service_name as service_name;

fn check_errno(result: libc::c_int) -> Result<libc::c_int> {
    match -result {
        libc::EACCES | libc::EPERM => Err("permission_denied"),
        libc::ENOENT => Err("not_found"),
        libc::ENXIO | libc::ECONNREFUSED => Err("unsupported"),
        libc::ETIMEDOUT | libc::ETIME => Err("timeout"),
        _ if result < 0 => Err("failed"),
        _ => Ok(result),
    }
}

pub(crate) fn snapshots(
    socket: &std::path::Path,
    timeout: Duration,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<crate::source::SystemdUnitSnapshot>> {
    bus::Bus::open(socket, Instant::now() + timeout)?.snapshots(include, exclude)
}

pub fn execute(cfg: &AgentConfig, request: &SystemdRequest) -> SystemdResponse {
    let mut response = SystemdResponse {
        request_id: request.request_id,
        ..Default::default()
    };
    if let Err(code) = handle(cfg, request, &mut response) {
        return SystemdResponse {
            request_id: request.request_id,
            error: code.into(),
            ..Default::default()
        };
    }
    response
}

fn handle(
    cfg: &AgentConfig,
    request: &SystemdRequest,
    response: &mut SystemdResponse,
) -> Result<()> {
    let operation = SystemdOperation::try_from(request.operation).map_err(|_| "invalid")?;
    let deadline = Instant::now()
        + if matches!(operation, SystemdOperation::Start | SystemdOperation::Stop) {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(5)
        };
    if matches!(
        operation,
        SystemdOperation::SystemLogs | SystemdOperation::SystemFollow
    ) {
        let filter = request.system_filter.as_ref().ok_or("invalid")?;
        if !filter.valid()
            || !request.unit.is_empty()
            || request.cursor.len() > MAX_CURSOR
            || !request.cursor.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("invalid");
        }
        if !cfg.systemd.system_logs_enabled || cfg.systemd.log_allowlist.is_empty() {
            return Err("denied");
        }
        let cursor = CString::new(request.cursor.as_str()).map_err(|_| "invalid")?;
        return journal::read_system(
            &cfg.systemd,
            filter,
            &cursor,
            operation == SystemdOperation::SystemFollow,
            deadline,
            response,
        );
    }
    if request.system_filter.is_some() {
        return Err("invalid");
    }
    if operation == SystemdOperation::List {
        if !(request.unit.is_empty() && request.cursor.is_empty()) {
            return Err("invalid");
        }
        response.services = bus::Bus::open(&cfg.dbus_socket(), deadline)?.list(&cfg.systemd)?;
        return Ok(());
    }
    if !service_name(&request.unit, false) {
        return Err("invalid");
    }
    let unit = CString::new(request.unit.as_str()).map_err(|_| "invalid")?;
    match operation {
        SystemdOperation::Start | SystemdOperation::Stop => {
            if !request.cursor.is_empty() {
                return Err("invalid");
            }
            if !cfg.systemd.can_control(&request.unit) {
                return Err("denied");
            }
            let bus = bus::Bus::open(&cfg.dbus_socket(), deadline)?;
            bus.action(&unit, operation)?;
            if let Ok(state) = bus.read_service(&unit, &cfg.systemd) {
                response.services.push(state);
            }
        }
        SystemdOperation::Logs | SystemdOperation::Follow => {
            if request.cursor.len() > MAX_CURSOR || !request.cursor.is_ascii() {
                return Err("invalid");
            }
            let cursor = CString::new(request.cursor.as_str()).map_err(|_| "invalid")?;
            if !cfg.systemd.can_log(&request.unit) {
                return Err("denied");
            }
            bus::Bus::open(&cfg.dbus_socket(), deadline)?.canonical_path(&unit)?;
            let forward = operation == SystemdOperation::Follow && !request.cursor.is_empty();
            (response.entries, response.has_more) =
                journal::read(&request.unit, &cursor, forward, deadline)?;
        }
        _ => return Err("invalid"),
    }
    Ok(())
}
