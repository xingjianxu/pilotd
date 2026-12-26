use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::time::Instant;

use pilotd_proto::v1::{SystemdOperation, SystemdService};
use prost::Message as _;

use crate::config::SystemdConfig;
use crate::source::SystemdUnitSnapshot;

use super::native::{self, Api, SdBus, SdBusError, SdBusMessage, SdBusSlot};
use super::{check_errno, service_name, Result, LIST_BUDGET};

const DESTINATION: &CStr = c"org.freedesktop.systemd1";
const MANAGER_PATH: &CStr = c"/org/freedesktop/systemd1";
const MANAGER_IFACE: &CStr = c"org.freedesktop.systemd1.Manager";
const UNIT_IFACE: &CStr = c"org.freedesktop.systemd1.Unit";
const MATCH_JOB_REMOVED: &CStr = c"type='signal',sender='org.freedesktop.systemd1',path='/org/freedesktop/systemd1',interface='org.freedesktop.systemd1.Manager',member='JobRemoved'";
const TEXT_LIMIT: usize = 512;

pub(super) struct Bus {
    api: &'static Api,
    raw: *mut SdBus,
    deadline: Instant,
}

impl Drop for Bus {
    fn drop(&mut self) {
        unsafe { (self.api.sd_bus_close_unref)(self.raw) };
    }
}

struct Message {
    api: &'static Api,
    raw: *mut SdBusMessage,
}

impl Drop for Message {
    fn drop(&mut self) {
        unsafe { (self.api.sd_bus_message_unref)(self.raw) };
    }
}

struct Slot {
    api: &'static Api,
    raw: *mut SdBusSlot,
}

impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { (self.api.sd_bus_slot_unref)(self.raw) };
    }
}

enum Arguments<'a> {
    Empty,
    String(&'a CStr),
    Property(&'a CStr, &'a CStr),
    ServicePatterns,
}

impl Message {
    fn enter(&self, ty: u8, contents: &CStr) -> Result<bool> {
        let status = unsafe {
            (self.api.sd_bus_message_enter_container)(self.raw, ty as c_char, contents.as_ptr())
        };
        Ok(check_errno(status)? > 0)
    }

    fn exit(&self) -> Result<()> {
        check_errno(unsafe { (self.api.sd_bus_message_exit_container)(self.raw) })?;
        Ok(())
    }

    fn read_text(&self, ty: &CStr) -> Result<&CStr> {
        let mut text: *const c_char = null();
        let status = unsafe { (self.api.sd_bus_message_read)(self.raw, ty.as_ptr(), &mut text) };
        if check_errno(status)? == 0 || text.is_null() {
            return Err("failed");
        }
        // The message owns the NUL-terminated value until it is unreferenced.
        Ok(unsafe { CStr::from_ptr(text) })
    }
}

fn bounded_text(value: &CStr) -> String {
    let bytes = value.to_bytes();
    let end = bytes.len().min(TEXT_LIMIT);
    let text = String::from_utf8_lossy(&bytes[..end]);
    let limit = text.floor_char_boundary(TEXT_LIMIT.min(text.len()));
    text[..limit].to_owned()
}

fn bus_error(status: c_int, name: *const c_char) -> &'static str {
    let name = if name.is_null() {
        c""
    } else {
        unsafe { CStr::from_ptr(name) }
    };
    match name.to_bytes() {
        b"org.freedesktop.systemd1.NoSuchUnit" | b"org.freedesktop.DBus.Error.UnknownObject" => {
            "not_found"
        }
        b"org.freedesktop.DBus.Error.ServiceUnknown"
        | b"org.freedesktop.DBus.Error.NameHasNoOwner"
        | b"org.freedesktop.DBus.Error.UnknownMethod" => "unsupported",
        b"org.freedesktop.DBus.Error.AccessDenied"
        | b"org.freedesktop.DBus.Error.InteractiveAuthorizationRequired" => "permission_denied",
        b"org.freedesktop.DBus.Error.NoReply" | b"org.freedesktop.DBus.Error.Timeout" => "timeout",
        _ if matches!(
            -status,
            libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN | libc::ESHUTDOWN
        ) =>
        {
            "timeout"
        }
        _ => check_errno(status).err().unwrap_or("failed"),
    }
}

impl Bus {
    pub(super) fn open(socket: &std::path::Path, deadline: Instant) -> Result<Self> {
        let api = native::api()?;
        let mut bus = Self {
            api,
            raw: null_mut(),
            deadline,
        };
        let mut address = String::from("unix:path=");
        // D-Bus escapes address separators and non-portable Unix path bytes with percent encoding.
        for byte in socket.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/_-.".contains(byte) {
                address.push(char::from(*byte));
            } else {
                let _ = write!(address, "%{byte:02X}");
            }
        }
        let address = CString::new(address).map_err(|_| "invalid")?;
        unsafe {
            check_errno((api.sd_bus_new)(&mut bus.raw))?;
            check_errno((api.sd_bus_set_address)(bus.raw, address.as_ptr()))?;
            check_errno((api.sd_bus_set_bus_client)(bus.raw, 1))?;
            check_errno((api.sd_bus_set_allow_interactive_authorization)(bus.raw, 0))?;
            if let Err(code) = check_errno((api.sd_bus_start)(bus.raw)) {
                return Err(if code == "not_found" {
                    "unsupported"
                } else {
                    code
                });
            }
        }
        Ok(bus)
    }

    fn remaining(&self) -> Result<u64> {
        let micros = self
            .deadline
            .saturating_duration_since(Instant::now())
            .as_micros() as u64;
        if micros == 0 {
            Err("timeout")
        } else {
            Ok(micros)
        }
    }

    fn set_call_timeout(&self) -> Result<()> {
        let micros = self.remaining()?;
        check_errno(unsafe { (self.api.sd_bus_set_method_call_timeout)(self.raw, micros) })?;
        Ok(())
    }

    fn call(
        &self,
        destination: &CStr,
        path: &CStr,
        interface: &CStr,
        method: &CStr,
        arguments: Arguments<'_>,
    ) -> Result<Message> {
        self.set_call_timeout()?;
        let mut error = SdBusError::default();
        let mut reply = Message {
            api: self.api,
            raw: null_mut(),
        };
        let call = self.api.sd_bus_call_method;
        macro_rules! call_method {
            ($sig:literal $(, $arg:expr)*) => {
                call(
                    self.raw,
                    destination.as_ptr(),
                    path.as_ptr(),
                    interface.as_ptr(),
                    method.as_ptr(),
                    &mut error,
                    &mut reply.raw,
                    $sig.as_ptr()
                    $(, $arg)*
                )
            };
        }
        let status = unsafe {
            match arguments {
                Arguments::Empty => call_method!(c""),
                Arguments::String(s) => call_method!(c"s", s.as_ptr()),
                Arguments::Property(interface, prop) => {
                    call_method!(c"ss", interface.as_ptr(), prop.as_ptr())
                }
                Arguments::ServicePatterns => {
                    call_method!(c"asas", 0 as c_int, 1 as c_int, c"*.service".as_ptr())
                }
            }
        };
        let result = if status < 0 {
            Err(bus_error(status, error.name))
        } else {
            Ok(reply)
        };
        unsafe { (self.api.sd_bus_error_free)(&mut error) };
        result
    }

    fn manager(&self, method: &CStr, arguments: Arguments<'_>) -> Result<Message> {
        self.call(DESTINATION, MANAGER_PATH, MANAGER_IFACE, method, arguments)
    }

    fn property(&self, path: &CStr, name: &CStr) -> Result<CString> {
        let reply = self.call(
            DESTINATION,
            path,
            c"org.freedesktop.DBus.Properties",
            c"Get",
            Arguments::Property(UNIT_IFACE, name),
        )?;
        if !reply.enter(b'v', c"s")? {
            return Err("failed");
        }
        Ok(reply.read_text(c"s")?.to_owned())
    }

    pub(super) fn canonical_path(&self, unit: &CStr) -> Result<CString> {
        let loaded = match self.manager(c"GetUnit", Arguments::String(unit)) {
            Err("not_found") => self.manager(c"LoadUnit", Arguments::String(unit)),
            reply => reply,
        }?;
        let path = loaded.read_text(c"o")?.to_owned();
        if self.property(&path, c"Id")?.as_c_str() != unit {
            return Err("denied");
        }
        let load_state = self.property(&path, c"LoadState")?;
        if load_state.as_c_str() == c"not-found" {
            return Err("not_found");
        }
        Ok(path)
    }

    pub(super) fn read_service(
        &self,
        unit: &CStr,
        policy: &SystemdConfig,
    ) -> Result<SystemdService> {
        let path = self.canonical_path(unit)?;
        let field = |name| self.property(&path, name).map(|s| bounded_text(&s));
        let name = unit.to_str().map_err(|_| "invalid")?.to_owned();
        Ok(SystemdService {
            description: field(c"Description")?,
            active_state: field(c"ActiveState")?,
            sub_state: field(c"SubState")?,
            unit_file_state: field(c"UnitFileState")?,
            can_control: policy.can_control(&name),
            can_log: policy.can_log(&name),
            name,
        })
    }

    // One connection and one deadline for the entire sample. Only loaded units
    // have an object path. Never LoadUnit merely to collect an inactive service.
    pub(super) fn snapshots(
        &self,
        include: &[String],
        exclude: &[String],
    ) -> Result<Vec<SystemdUnitSnapshot>> {
        let mut paths = BTreeMap::new();
        let services = self.inventory(
            |name| {
                service_name(name, false)
                    && super::pattern::any(include, name)
                    && !super::pattern::any(exclude, name)
            },
            |name, path| {
                paths.insert(name.to_owned(), path.to_owned());
            },
        )?;
        let mut snapshots = Vec::with_capacity(services.len());
        for service in services
            .into_values()
            .filter(|s| s.unit_file_state != "alias")
        {
            let mut restart_count = 0u32;
            let mut since_us = 0u64;
            if let Some(path) = paths.get(&service.name) {
                let get = |interface, name| {
                    self.call(
                        DESTINATION,
                        path,
                        c"org.freedesktop.DBus.Properties",
                        c"Get",
                        Arguments::Property(interface, name),
                    )
                };
                if let Ok(reply) = get(UNIT_IFACE, c"StateChangeTimestamp") {
                    if reply.enter(b'v', c"t")? {
                        check_errno(unsafe {
                            (self.api.sd_bus_message_read)(
                                reply.raw,
                                c"t".as_ptr(),
                                &mut since_us as *mut u64,
                            )
                        })?;
                    }
                }
                if let Ok(reply) = get(c"org.freedesktop.systemd1.Service", c"NRestarts") {
                    if reply.enter(b'v', c"u")? {
                        check_errno(unsafe {
                            (self.api.sd_bus_message_read)(
                                reply.raw,
                                c"u".as_ptr(),
                                &mut restart_count as *mut u32,
                            )
                        })?;
                    }
                }
                self.remaining()?;
            }
            snapshots.push(SystemdUnitSnapshot {
                unit: service.name,
                active_state: service.active_state,
                restart_count: u64::from(restart_count),
                state_since_ms: (since_us / 1000) as i64,
            });
        }
        Ok(snapshots)
    }

    fn inventory(
        &self,
        accept: impl Fn(&str) -> bool,
        mut on_loaded: impl FnMut(&str, &CStr),
    ) -> Result<BTreeMap<String, SystemdService>> {
        let mut list = BTreeMap::new();
        let mut budget = LIST_BUDGET - 64;
        // Unit file paths expose installed services that have no in-memory unit object.
        let installed = self.manager(c"ListUnitFilesByPatterns", Arguments::ServicePatterns)?;
        if !installed.enter(b'a', c"(ss)")? {
            return Err("failed");
        }
        while installed.enter(b'r', c"ss")? {
            self.remaining()?;
            let path = installed.read_text(c"s")?.to_str().map_err(|_| "failed")?;
            let name = path.rsplit('/').next().unwrap_or(path);
            let state = installed.read_text(c"s")?;
            if service_name(name, true) && accept(name) {
                let service = SystemdService {
                    name: name.to_owned(),
                    active_state: "inactive".to_owned(),
                    sub_state: "dead".to_owned(),
                    unit_file_state: bounded_text(state),
                    ..Default::default()
                };
                put_service(&mut list, &mut budget, service)?;
            }
            installed.exit()?;
        }
        drop(installed);

        let loaded = self.manager(c"ListUnitsByPatterns", Arguments::ServicePatterns)?;
        if !loaded.enter(b'a', c"(ssssssouso)")? {
            return Err("failed");
        }
        while loaded.enter(b'r', c"ssssssouso")? {
            self.remaining()?;
            let mut fields = [null::<c_char>(); 9];
            let mut job: u32 = 0;
            let [name, description, load, active, sub, following, path, job_kind, job_path] =
                &mut fields;
            let status = unsafe {
                (self.api.sd_bus_message_read)(
                    loaded.raw,
                    c"ssssssouso".as_ptr(),
                    name as *mut _,
                    description as *mut _,
                    load as *mut _,
                    active as *mut _,
                    sub as *mut _,
                    following as *mut _,
                    path as *mut _,
                    &mut job as *mut u32,
                    job_kind as *mut _,
                    job_path as *mut _,
                )
            };
            if check_errno(status)? == 0 || fields.iter().any(|ptr| ptr.is_null()) {
                return Err("failed");
            }
            let [name, description, _, active, sub, following, path, _, _] =
                fields.map(|ptr| unsafe { CStr::from_ptr(ptr) });
            let name = name.to_str().map_err(|_| "failed")?;
            if service_name(name, true) && accept(name) {
                on_loaded(name, path);
                let unit_file_state = list
                    .get(name)
                    .map(|unit| unit.unit_file_state.clone())
                    .unwrap_or_default();
                let service = SystemdService {
                    name: name.to_owned(),
                    description: bounded_text(description),
                    active_state: bounded_text(active),
                    sub_state: bounded_text(sub),
                    unit_file_state,
                    ..Default::default()
                };
                put_service(&mut list, &mut budget, service)?;
                if !following.is_empty() {
                    // A following alias remains visible but never gains capabilities.
                    if let Some(unit) = list.get_mut(name) {
                        unit.unit_file_state = "alias".to_owned();
                    }
                }
            }
            loaded.exit()?;
        }
        Ok(list)
    }

    pub(super) fn list(&self, policy: &SystemdConfig) -> Result<Vec<SystemdService>> {
        Ok(self
            .inventory(|name| !policy.excluded(name), |_, _| {})?
            .into_values()
            .map(|mut unit| {
                if service_name(&unit.name, false) && unit.unit_file_state != "alias" {
                    unit.can_control = policy.can_control(&unit.name);
                    unit.can_log = policy.can_log(&unit.name);
                }
                unit
            })
            .collect())
    }

    pub(super) fn action(&self, unit: &CStr, operation: SystemdOperation) -> Result<()> {
        let path = self.canonical_path(unit)?;
        let method = match operation {
            SystemdOperation::Start => c"Start",
            SystemdOperation::Stop => c"Stop",
            _ => return Err("invalid"),
        };
        let owner = self.call(
            c"org.freedesktop.DBus",
            c"/org/freedesktop/DBus",
            c"org.freedesktop.DBus",
            c"GetNameOwner",
            Arguments::String(DESTINATION),
        )?;
        let mut jobs = JobWatcher {
            api: self.api,
            unit,
            owner: owner.read_text(c"s")?,
            completions: Vec::new(),
        };
        let mut slot = Slot {
            api: self.api,
            raw: null_mut(),
        };
        self.set_call_timeout()?;
        // The callback is synchronous. Its slot is unreferenced before its context is dropped.
        unsafe {
            check_errno((self.api.sd_bus_add_match)(
                self.raw,
                &mut slot.raw,
                MATCH_JOB_REMOVED.as_ptr(),
                Some(on_job_removed),
                (&mut jobs as *mut JobWatcher<'_>).cast(),
            ))?;
        }
        self.manager(c"Subscribe", Arguments::Empty)?;
        let response = self.call(
            jobs.owner,
            &path,
            UNIT_IFACE,
            method,
            Arguments::String(c"fail"),
        )?;
        let job_path = response.read_text(c"o")?;
        loop {
            if let Some((_, done)) = jobs.completions.iter().find(|(path, _)| path == job_path) {
                return if *done { Ok(()) } else { Err("failed") };
            }
            let remaining = self.remaining()?;
            // The job is already queued. Loss of the bus leaves its result unknown.
            unsafe {
                let processed = (self.api.sd_bus_process)(self.raw, null_mut());
                if processed < 0
                    || (processed == 0 && (self.api.sd_bus_wait)(self.raw, remaining) < 0)
                {
                    return Err("timeout");
                }
            }
        }
    }
}

fn put_service(
    list: &mut BTreeMap<String, SystemdService>,
    budget: &mut usize,
    service: SystemdService,
) -> Result<()> {
    // Budget includes the repeated-message tag, length prefix and capability flags.
    const OVERHEAD: usize = 16;
    if let Some(previous) = list.get(&service.name) {
        *budget += previous.encoded_len() + OVERHEAD;
    }
    *budget = budget
        .checked_sub(service.encoded_len() + OVERHEAD)
        .ok_or("failed")?;
    list.insert(service.name.clone(), service);
    Ok(())
}

struct JobWatcher<'a> {
    api: &'static Api,
    unit: &'a CStr,
    owner: &'a CStr,
    completions: Vec<(CString, bool)>,
}

unsafe extern "C" fn on_job_removed(
    message: *mut SdBusMessage,
    userdata: *mut c_void,
    _error: *mut SdBusError,
) -> c_int {
    let state = unsafe { &mut *userdata.cast::<JobWatcher<'_>>() };
    let sender = unsafe { (state.api.sd_bus_message_get_sender)(message) };
    if sender.is_null() || unsafe { CStr::from_ptr(sender) } != state.owner {
        return 0;
    }
    let mut id = 0u32;
    let (mut path, mut unit, mut outcome) = (null::<c_char>(), null::<c_char>(), null::<c_char>());
    let status = unsafe {
        (state.api.sd_bus_message_read)(
            message,
            c"uoss".as_ptr(),
            &mut id as *mut u32,
            &mut path as *mut *const c_char,
            &mut unit as *mut *const c_char,
            &mut outcome as *mut *const c_char,
        )
    };
    if status > 0 && !path.is_null() && !unit.is_null() && !outcome.is_null() {
        let unit = unsafe { CStr::from_ptr(unit) };
        if unit == state.unit {
            let path = unsafe { CStr::from_ptr(path) };
            let outcome = unsafe { CStr::from_ptr(outcome) };
            if state.completions.len() == 16 {
                state.completions.remove(0);
            }
            state
                .completions
                .push((path.to_owned(), outcome == c"done"));
        }
    }
    0
}

const LOGIN: &CStr = c"org.freedesktop.login1";

pub(crate) fn login_sessions(
    socket: &std::path::Path,
    deadline: Instant,
    s: &mut pilotd_proto::v1::UsersSnapshot,
) -> Result<()> {
    let bus = Bus::open(socket, deadline)?;
    let list = bus.call(
        LOGIN,
        c"/org/freedesktop/login1",
        c"org.freedesktop.login1.Manager",
        c"ListSessions",
        Arguments::Empty,
    )?;
    if !list.enter(b'a', c"(susso)")? {
        return Err("failed");
    }
    s.source = "logind".into();
    let mut scanned = 0;
    while list.enter(b'r', c"susso")? {
        if scanned >= 256 || Instant::now() >= deadline {
            s.truncated = true;
            break;
        }
        scanned += 1;
        list.skip(c"su")?;
        let user = bounded_text(list.read_text(c"s")?);
        list.skip(c"s")?;
        let path = list.read_text(c"o")?;
        match bus.login_session(path, user, s.collected_at_secs) {
            Ok(Some(row)) => s.sessions.push(row),
            Ok(None) | Err("not_found") => {}
            Err(_) if !s.sessions.is_empty() => {
                s.warnings.push("sessions_partial".into());
                break;
            }
            Err(code) => return Err(code),
        }
        list.exit()?;
    }
    s.sessions.sort_by_key(|r| std::cmp::Reverse(r.login));
    Ok(())
}

impl Message {
    fn skip(&self, signature: &CStr) -> Result<()> {
        if check_errno(unsafe { (self.api.sd_bus_message_skip)(self.raw, signature.as_ptr()) })?
            == 0
        {
            return Err("failed");
        }
        Ok(())
    }
}

impl Bus {
    fn login_session(
        &self,
        path: &CStr,
        user: String,
        now: i64,
    ) -> Result<Option<pilotd_proto::v1::users_snapshot::Session>> {
        let props = self.call(
            LOGIN,
            path,
            c"org.freedesktop.DBus.Properties",
            c"GetAll",
            Arguments::String(c"org.freedesktop.login1.Session"),
        )?;
        if !props.enter(b'a', c"{sv}")? {
            return Err("failed");
        }
        let mut row = pilotd_proto::v1::users_snapshot::Session {
            user,
            ..Default::default()
        };
        let mut class = String::new();
        let mut state = String::new();
        let mut idle = 0i32;
        let mut since = 0;
        while props.enter(b'e', c"sv")? {
            let name = props.read_text(c"s")?.to_bytes();
            match name {
                b"Class" | b"State" | b"TTY" | b"RemoteHost" => {
                    if !props.enter(b'v', c"s")? {
                        return Err("failed");
                    }
                    let value = bounded_text(props.read_text(c"s")?);
                    match name {
                        b"Class" => class = value,
                        b"State" => state = value,
                        b"TTY" => row.tty = value,
                        _ => row.host = value,
                    }
                    props.exit()?;
                }
                b"Timestamp" | b"IdleSinceHint" => {
                    let mut value = 0u64;
                    if !props.enter(b'v', c"t")?
                        || check_errno(unsafe {
                            (props.api.sd_bus_message_read)(props.raw, c"t".as_ptr(), &mut value)
                        })? == 0
                    {
                        return Err("failed");
                    }
                    let seconds = (value / 1_000_000) as i64;
                    if name == b"Timestamp" {
                        row.login = seconds;
                    } else {
                        since = seconds;
                    }
                    props.exit()?;
                }
                b"IdleHint" => {
                    if !props.enter(b'v', c"b")?
                        || check_errno(unsafe {
                            (props.api.sd_bus_message_read)(props.raw, c"b".as_ptr(), &mut idle)
                        })? == 0
                    {
                        return Err("failed");
                    }
                    props.exit()?;
                }
                _ => props.skip(c"v")?,
            }
            props.exit()?;
        }
        if !class.starts_with("user") || state == "closing" || row.login <= 0 {
            return Ok(None);
        }
        if idle != 0 && (row.login..=now).contains(&since) {
            row.idle_secs = Some(now - since);
        }
        Ok(Some(row))
    }
}
