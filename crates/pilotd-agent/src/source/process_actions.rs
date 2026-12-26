use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use pilotd_proto::v1::ProcessRequest;
use rand::{rngs::OsRng, TryRngCore};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::config::AgentConfig;
use crate::source::process::{ProcessDir, ProcessStat};

const TICKET_TTL: Duration = Duration::from_secs(10);
const OBSERVATION_TTL: Duration = Duration::from_secs(10);
const MAX_TICKETS: usize = 16;
const CAP_KILL_BIT: u64 = 1 << 5;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Term,
    Kill,
    Stop,
    Cont,
}

impl Signal {
    const ALL: [Self; 4] = [Self::Term, Self::Kill, Self::Stop, Self::Cont];

    fn name(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Kill => "KILL",
            Self::Stop => "STOP",
            Self::Cont => "CONT",
        }
    }

    fn number(self) -> libc::c_int {
        match self {
            Self::Term => libc::SIGTERM,
            Self::Kill => libc::SIGKILL,
            Self::Stop => libc::SIGSTOP,
            Self::Cont => libc::SIGCONT,
        }
    }

    fn allowed(self, cfg: &AgentConfig, state: &str) -> bool {
        let correct_state = match self {
            Self::Stop => state != "T",
            Self::Cont => state == "T",
            Self::Term | Self::Kill => true,
        };
        correct_state && cfg.process.allowed_signals.iter().any(|s| s == self.name())
    }
}

/// A handle to the target's proc directory and pidfd from the same instance.
struct Target {
    dir: ProcessDir,
    pidfd: OwnedFd,
}

#[derive(PartialEq, Eq)]
struct Identity {
    uid: u32,
    name: String,
    executable: (libc::dev_t, libc::ino_t),
    cgroup: Vec<u8>,
}

impl Target {
    fn open(
        pid: u32,
        start_ticks: u64,
        cfg: &AgentConfig,
    ) -> Result<(Self, ProcessStat, Identity)> {
        if pid <= 1 || pid == std::process::id() {
            return Err("protected");
        }
        let pid = libc::pid_t::try_from(pid).map_err(|_| "invalid_request")?;
        // Flags 0 restrict the handle to a process (thread-group leader).
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        if fd < 0 {
            return Err(proc_error(io::Error::last_os_error()));
        }
        // SAFETY: a successful pidfd_open returns an owned close-on-exec descriptor.
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
        check_pidfd_pid(pidfd.as_fd(), pid)?;
        let dir = ProcessDir::open(pid as u32).map_err(proc_error)?;
        let target = Self { dir, pidfd };
        let (stat, identity) = target.identity(cfg, pid as u32, start_ticks)?;
        // The proc read must have been from a still-live instance associated
        // with the pidfd. Signal 0 also probes the ordinary kernel permissions.
        require_ordinary_signal_permissions()?;
        send_signal(target.pidfd.as_fd(), 0)?;
        Ok((target, stat, identity))
    }

    fn identity(
        &self,
        cfg: &AgentConfig,
        pid: u32,
        start_ticks: u64,
    ) -> Result<(ProcessStat, Identity)> {
        let stat = self.dir.stat().map_err(proc_error)?;
        if stat.pid != pid || stat.start_ticks != start_ticks {
            return Err("target_changed");
        }
        let ids = self.dir.ids().map_err(proc_error)?;
        if stat.kernel_thread
            || ids.tgid != pid
            || !matches!(stat.state.as_str(), "R" | "S" | "D" | "I" | "T")
        {
            return Err("protected");
        }
        // Keep the control feature within one unprivileged service account.
        // A UID allowlist remains mandatory even in the same account.
        let agent_uid = unsafe { libc::geteuid() };
        if agent_uid == 0
            || unsafe { libc::getuid() } != agent_uid
            || [ids.uid, ids.euid, ids.suid, ids.fsuid]
                .iter()
                .any(|&id| id != agent_uid)
            || !cfg.process.allowed_target_uids.contains(&agent_uid)
        {
            return Err("denied");
        }
        let cgroup = self.dir.read(c"cgroup", 16_384).map_err(proc_error)?;
        let placement = self.dir.placement(&cfg.systemd).map_err(proc_error)?;
        if placement.excluded {
            return Err("protected");
        }
        if placement.managed || placement.unit.is_some() {
            return Err("managed");
        }
        if self.dir.read(c"cgroup", 16_384).map_err(proc_error)? != cgroup {
            return Err("target_changed");
        }
        let executable = executable_identity(self.dir.as_fd())?;
        let identity = Identity {
            uid: ids.uid,
            name: stat.name.clone(),
            executable,
            cgroup,
        };
        Ok((stat, identity))
    }
}

fn check_pidfd_pid(fd: BorrowedFd<'_>, pid: libc::pid_t) -> Result<()> {
    // Pid and NSpid use the procfs mount's view. Refuse mismatched views
    // and targets in descendant PID namespaces (which may be their PID 1).
    let path = format!("/proc/self/fdinfo/{}", fd.as_raw_fd());
    let mut info = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(4097).read_to_string(&mut info))
        .map_err(proc_error)?;
    if info.len() > 4096 {
        return Err("unsupported");
    }
    let visible_pid = info
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|value| value.trim().parse::<libc::pid_t>().ok());
    let namespace_pid = info
        .lines()
        .find_map(|line| line.strip_prefix("NSpid:"))
        .and_then(|value| value.trim().parse::<libc::pid_t>().ok());
    if visible_pid == Some(-1) {
        return Err("target_changed");
    }
    if visible_pid != Some(pid) || namespace_pid != Some(pid) {
        return Err("unsupported");
    }
    Ok(())
}

fn executable_identity(dir: BorrowedFd<'_>) -> Result<(libc::dev_t, libc::ino_t)> {
    let mut path = [0_u8; 4096];
    // proc's 'exe' is a kernel-provided link, always relative to the open
    // process directory. Its value only informs policy and stays on the node.
    let len = unsafe {
        libc::readlinkat(
            dir.as_raw_fd(),
            c"exe".as_ptr(),
            path.as_mut_ptr().cast(),
            path.len(),
        )
    };
    if len < 0 {
        return Err(proc_error(io::Error::last_os_error()));
    }
    if len as usize >= path.len() {
        return Err("protected");
    }
    let path = &path[..len as usize];
    let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    if matches!(
        name,
        b"pilotd-agent"
            | b"pilotd-hub"
            | b"systemd"
            | b"sshd"
            | b"sshd-auth"
            | b"sshd-session"
            | b"login"
    ) {
        return Err("protected");
    }

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: stat points to writable storage and exe resolves through the
    // process directory held by dir. fstatat initializes stat on success.
    if unsafe { libc::fstatat(dir.as_raw_fd(), c"exe".as_ptr(), stat.as_mut_ptr(), 0) } != 0 {
        return Err(proc_error(io::Error::last_os_error()));
    }
    let stat = unsafe { stat.assume_init() };
    Ok((stat.st_dev, stat.st_ino))
}

fn require_ordinary_signal_permissions() -> Result<()> {
    // The real signal and its permission probe must use ordinary UID checks.
    let mut status = String::new();
    std::fs::File::open("/proc/thread-self/status")
        .and_then(|file| file.take(32_769).read_to_string(&mut status))
        .map_err(proc_error)?;
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|field| u64::from_str_radix(field.trim(), 16).ok());
    if status.len() > 32_768 || !effective.is_some_and(|mask| mask & CAP_KILL_BIT == 0) {
        return Err("denied");
    }
    Ok(())
}

fn send_signal(fd: BorrowedFd<'_>, signal: libc::c_int) -> Result<()> {
    // SAFETY: fd stays open for this call. Use the kernel's own signal info.
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    } == 0
    {
        return Ok(());
    }
    Err(proc_error(io::Error::last_os_error()))
}

fn has_exited(fd: BorrowedFd<'_>) -> Result<bool> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: event is a writable array of one pollfd and timeout 0 never waits.
    if unsafe { libc::poll(&mut event, 1, 0) } < 0 {
        return Err(proc_error(io::Error::last_os_error()));
    }
    Ok(event.revents & (libc::POLLIN | libc::POLLHUP) != 0)
}

fn proc_error(error: io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::ESRCH) => "target_changed",
        Some(libc::EACCES | libc::EPERM) => "permission_denied",
        Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL) => "unsupported",
        Some(libc::EMFILE | libc::ENFILE) => "busy",
        _ => "unavailable",
    }
}

struct Ticket {
    token: String,
    signal: Signal,
    pid: u32,
    start_ticks: u64,
    target: Target,
    identity: Identity,
    expires: Instant,
    sent: bool,
}

impl Ticket {
    fn matches(&self, request: &ProcessRequest) -> bool {
        self.token == request.ticket
            && self.pid == request.pid
            && self.start_ticks == request.start_ticks
            && self.signal.name() == request.signal
    }

    fn observation(&self, cfg: &AgentConfig) -> Result<Value> {
        if !self.sent {
            return Err("invalid_request");
        }
        let status = if has_exited(self.target.pidfd.as_fd())? {
            "exited"
        } else if matches!(self.signal, Signal::Stop | Signal::Cont) {
            let (stat, identity) = self.target.identity(cfg, self.pid, self.start_ticks)?;
            if identity != self.identity {
                return Err("target_changed");
            }
            match (self.signal, stat.state.as_str()) {
                (Signal::Stop, "T") => "stopped",
                (Signal::Cont, "R" | "S" | "D" | "I") => "continued",
                _ => "sent",
            }
        } else {
            "sent"
        };
        Ok(
            json!({ "status": status, "pid": self.pid, "start_ticks": self.start_ticks.to_string(), "signal": self.signal.name() }),
        )
    }
}

/// One instance per authenticated Agent connection. Dropping it closes all pidfds.
#[derive(Default)]
pub(crate) struct Actions {
    tickets: HashMap<String, Ticket>,
}

impl Actions {
    pub(crate) fn next_expiry(&self) -> Option<Instant> {
        self.tickets.values().map(|ticket| ticket.expires).min()
    }

    pub(crate) fn expire(&mut self) {
        let now = Instant::now();
        self.tickets.retain(|_, ticket| ticket.expires > now);
    }

    pub(crate) fn handle(
        &mut self,
        cfg: &AgentConfig,
        request: &ProcessRequest,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        self.expire();
        if request.actor.is_empty() || request.actor.len() > 128 || !request.actor.is_ascii() {
            return Err("invalid_request");
        }
        if !cfg.process.allow_list || !cfg.process.allow_actions {
            self.tickets.clear();
            return Err("denied");
        }
        let actor = request.actor.as_str();
        match request.scope.as_str() {
            "permissions" => {
                let (_, stat, _) = Target::open(request.pid, request.start_ticks, cfg)?;
                let signals: Vec<_> = Signal::ALL
                    .into_iter()
                    .filter(|&signal| signal.allowed(cfg, &stat.state))
                    .map(Signal::name)
                    .collect();
                Ok(json!({ "signals": signals, "state": stat.state }))
            }
            "prepare" => self.prepare(cfg, request),
            "commit" => self.commit(cfg, request, cancel),
            "observe" => self.ticket(request)?.observation(cfg),
            "cancel" => {
                self.ticket(request)?;
                self.tickets.remove(actor);
                Ok(json!({ "status": "cancelled" }))
            }
            _ => Err("invalid_request"),
        }
    }

    fn ticket(&self, request: &ProcessRequest) -> Result<&Ticket> {
        self.tickets
            .get(&request.actor)
            .filter(|ticket| ticket.matches(request))
            .ok_or("ticket_expired")
    }

    fn prepare(&mut self, cfg: &AgentConfig, request: &ProcessRequest) -> Result<Value> {
        if self.tickets.len() >= MAX_TICKETS && !self.tickets.contains_key(&request.actor) {
            return Err("busy");
        }
        let signal = Signal::ALL
            .into_iter()
            .find(|s| s.name() == request.signal)
            .ok_or("invalid_request")?;
        let (target, stat, identity) = Target::open(request.pid, request.start_ticks, cfg)?;
        if !signal.allowed(cfg, &stat.state) {
            return Err("denied");
        }
        let mut bytes = [0_u8; 24];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| "unavailable")?;
        let token = bytes.map(|byte| format!("{byte:02x}")).concat();
        let summary = json!({
            "ticket": token,
            "expires_in_ms": TICKET_TTL.as_millis() as u64,
            "pid": stat.pid,
            "start_ticks": stat.start_ticks.to_string(),
            "name": stat.name,
            "uid": identity.uid,
            "signal": signal.name(),
        });
        self.tickets.insert(
            request.actor.clone(),
            Ticket {
                token,
                signal,
                pid: request.pid,
                start_ticks: request.start_ticks,
                target,
                identity,
                expires: Instant::now() + TICKET_TTL,
                sent: false,
            },
        );
        Ok(summary)
    }

    fn commit(
        &mut self,
        cfg: &AgentConfig,
        request: &ProcessRequest,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        if self.ticket(request)?.sent {
            return Err("ticket_expired");
        }
        // Once confirmation starts, consume the ticket even if revalidation fails.
        let mut ticket = self.tickets.remove(&request.actor).expect("ticket checked");
        let (stat, identity) = ticket
            .target
            .identity(cfg, ticket.pid, ticket.start_ticks)?;
        if identity != ticket.identity {
            return Err("target_changed");
        }
        if !ticket.signal.allowed(cfg, &stat.state) {
            return Err("denied");
        }
        require_ordinary_signal_permissions()?;
        if ticket.expires <= Instant::now() {
            return Err("ticket_expired");
        }
        if cancel.is_cancelled() {
            return Err("result_unknown");
        }
        send_signal(ticket.target.pidfd.as_fd(), ticket.signal.number())?;
        let response = json!({ "status": "sent", "pid": ticket.pid, "start_ticks": ticket.start_ticks.to_string(), "signal": ticket.signal.name() });
        ticket.expires = Instant::now() + OBSERVATION_TTL;
        ticket.sent = true;
        self.tickets.insert(request.actor.clone(), ticket);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::thread;

    struct TestChild(Child);

    impl Drop for TestChild {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn configured() -> AgentConfig {
        let mut cfg: AgentConfig = toml::from_str(
            r#"
[node]
node_id = "process-actions-test"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
"#,
        )
        .unwrap();
        cfg.process.allow_list = true;
        cfg.process.allow_actions = true;
        cfg.process.allowed_target_uids = vec![unsafe { libc::geteuid() }];
        cfg.process.allowed_signals = Signal::ALL.map(|signal| signal.name().into()).to_vec();
        cfg
    }

    fn request(scope: &str, signal: &str, pid: u32, start_ticks: u64) -> ProcessRequest {
        ProcessRequest {
            scope: scope.into(),
            actor: "web-session-fixture".into(),
            signal: signal.into(),
            pid,
            start_ticks,
            ..Default::default()
        }
    }

    fn isolated_task(cfg: &AgentConfig) -> Option<(TestChild, ProcessRequest)> {
        // Real signaling requires an unprivileged test user and unmanaged cgroup.
        if unsafe { libc::geteuid() } == 0
            || ProcessDir::open(std::process::id())
                .unwrap()
                .placement(&cfg.systemd)
                .is_ok_and(|placement| placement.managed)
        {
            eprintln!("real signal tests require an unprivileged user outside a systemd service");
            return None;
        }
        let child = TestChild(
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        let stat = ProcessDir::open(pid).unwrap().stat().unwrap();
        assert!(
            Target::open(pid, stat.start_ticks, cfg).is_ok(),
            "real signal tests require pidfd and a visible same-UID child"
        );
        Some((child, request("prepare", "TERM", pid, stat.start_ticks)))
    }

    fn prepare(
        actions: &mut Actions,
        cfg: &AgentConfig,
        request: &mut ProcessRequest,
        signal: Signal,
    ) {
        request.scope = "prepare".into();
        request.signal = signal.name().into();
        request.ticket.clear();
        let result = actions
            .handle(cfg, request, &CancellationToken::new())
            .unwrap();
        request.ticket = result["ticket"].as_str().unwrap().into();
        request.scope = "commit".into();
    }

    fn observed(
        actions: &mut Actions,
        cfg: &AgentConfig,
        request: &mut ProcessRequest,
        want: &str,
    ) {
        request.scope = "observe".into();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let state = actions
                .handle(cfg, request, &CancellationToken::new())
                .unwrap();
            if state["status"] == want {
                return;
            }
            assert!(Instant::now() < deadline, "expected {want}, got {state}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn denies_disabled_actions_and_protected_processes() {
        let mut cfg = configured();
        let mut actions = Actions::default();
        let pid1 = request("permissions", "", 1, 0);
        cfg.process.allow_actions = false;
        assert_eq!(
            actions.handle(&cfg, &pid1, &CancellationToken::new()),
            Err("denied")
        );
        cfg.process.allow_actions = true;
        assert_eq!(
            actions.handle(&cfg, &pid1, &CancellationToken::new()),
            Err("protected")
        );
        assert_eq!(
            actions.handle(
                &cfg,
                &request("permissions", "", std::process::id(), 0),
                &CancellationToken::new()
            ),
            Err("protected")
        );
        assert_eq!(
            actions.handle(
                &cfg,
                &request("prepare", "HUP", 42, 0),
                &CancellationToken::new()
            ),
            Err("invalid_request")
        );
    }

    #[test]
    fn ticket_expires_and_rejects_other_actor_and_instance() {
        let cfg = configured();
        let Some((mut child, mut request)) = isolated_task(&cfg) else {
            return;
        };
        let mut actions = Actions::default();
        let mut wrong_identity = request.clone();
        wrong_identity.start_ticks += 1;
        assert_eq!(
            actions.handle(&cfg, &wrong_identity, &CancellationToken::new()),
            Err("target_changed")
        );
        prepare(&mut actions, &cfg, &mut request, Signal::Kill);
        assert!(actions.next_expiry().is_some());

        let mut wrong_actor = request.clone();
        wrong_actor.actor = "other-web-session".into();
        assert_eq!(
            actions.handle(&cfg, &wrong_actor, &CancellationToken::new()),
            Err("ticket_expired")
        );
        let mut wrong_signal = request.clone();
        wrong_signal.signal = "TERM".into();
        assert_eq!(
            actions.handle(&cfg, &wrong_signal, &CancellationToken::new()),
            Err("ticket_expired")
        );
        actions.tickets.get_mut(&request.actor).unwrap().expires = Instant::now();
        assert_eq!(
            actions.handle(&cfg, &request, &CancellationToken::new()),
            Err("ticket_expired")
        );
        assert!(actions.next_expiry().is_none());
        assert!(child.0.try_wait().unwrap().is_none());

        prepare(&mut actions, &cfg, &mut request, Signal::Term);
        request.scope = "cancel".into();
        assert_eq!(
            actions
                .handle(&cfg, &request, &CancellationToken::new())
                .unwrap()["status"],
            "cancelled"
        );
        request.scope = "commit".into();
        assert_eq!(
            actions.handle(&cfg, &request, &CancellationToken::new()),
            Err("ticket_expired")
        );
        assert!(child.0.try_wait().unwrap().is_none());
    }

    #[test]
    fn sends_stop_continue_and_termination_once_to_isolated_child() {
        let cfg = configured();
        let Some((mut child, mut request)) = isolated_task(&cfg) else {
            return;
        };
        let mut actions = Actions::default();

        prepare(&mut actions, &cfg, &mut request, Signal::Stop);
        assert_eq!(
            actions
                .handle(&cfg, &request, &CancellationToken::new())
                .unwrap()["status"],
            "sent"
        );
        assert_eq!(
            actions.handle(&cfg, &request, &CancellationToken::new()),
            Err("ticket_expired")
        );
        observed(&mut actions, &cfg, &mut request, "stopped");

        prepare(&mut actions, &cfg, &mut request, Signal::Cont);
        assert_eq!(
            actions
                .handle(&cfg, &request, &CancellationToken::new())
                .unwrap()["status"],
            "sent"
        );
        observed(&mut actions, &cfg, &mut request, "continued");

        prepare(&mut actions, &cfg, &mut request, Signal::Term);
        assert_eq!(
            actions
                .handle(&cfg, &request, &CancellationToken::new())
                .unwrap()["status"],
            "sent"
        );
        observed(&mut actions, &cfg, &mut request, "exited");
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn rechecks_policy_and_rejects_a_reaped_target() {
        let mut cfg = configured();
        let Some((mut child, mut request)) = isolated_task(&cfg) else {
            return;
        };
        let mut actions = Actions::default();
        prepare(&mut actions, &cfg, &mut request, Signal::Kill);
        cfg.process.allowed_signals.clear();
        assert_eq!(
            actions.handle(&cfg, &request, &CancellationToken::new()),
            Err("denied")
        );
        assert!(child.0.try_wait().unwrap().is_none());

        cfg.process.allowed_signals = vec!["KILL".into()];
        prepare(&mut actions, &cfg, &mut request, Signal::Kill);
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert_eq!(
            actions.handle(&cfg, &request, &CancellationToken::new()),
            Err("target_changed")
        );
    }

    #[test]
    fn force_kill_observes_exit_through_the_original_pidfd() {
        let cfg = configured();
        let Some((mut child, mut request)) = isolated_task(&cfg) else {
            return;
        };
        let mut actions = Actions::default();
        prepare(&mut actions, &cfg, &mut request, Signal::Kill);
        assert_eq!(
            actions
                .handle(&cfg, &request, &CancellationToken::new())
                .unwrap()["status"],
            "sent"
        );
        observed(&mut actions, &cfg, &mut request, "exited");
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn cancelled_connection_consumes_confirmation_without_signaling() {
        let cfg = configured();
        let Some((mut child, mut request)) = isolated_task(&cfg) else {
            return;
        };
        let mut actions = Actions::default();
        prepare(&mut actions, &cfg, &mut request, Signal::Kill);
        let disconnected = CancellationToken::new();
        disconnected.cancel();
        assert_eq!(
            actions.handle(&cfg, &request, &disconnected),
            Err("result_unknown")
        );
        assert!(actions.next_expiry().is_none());
        assert!(child.0.try_wait().unwrap().is_none());
    }
}
