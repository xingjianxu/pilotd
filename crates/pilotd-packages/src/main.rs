//! Local package manager. The systemd socket is the only entry point.
//! Keep libalpm and any privileged children outside the monitoring process.
mod arch;
mod aur;
mod jobs;

use jobs::Jobs;
use pilotd_packages::*;
use std::{
    io::{Read, Write},
    os::{
        fd::FromRawFd,
        unix::net::{UnixListener, UnixStream},
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn policy() -> Result<Policy> {
    #[derive(serde::Deserialize)]
    struct Settings {
        #[serde(default)]
        packages: Policy,
    }
    let config = std::fs::read_to_string("/etc/pilotd/agent.toml")?;
    Ok(toml::from_str::<Settings>(&config)?.packages)
}

fn handle(socket: &mut UnixStream, jobs: &mut Jobs) -> Result<PackageReply> {
    let mut body = Vec::new();
    socket.take(8193).read_to_end(&mut body)?;
    let env: Envelope = serde_json::from_slice(&body)?;
    if body.len() > 8192
        || env.actor.len() != 43
        || env.connection.is_empty()
        || !env.request.valid()
    {
        return Err("invalid_request".into());
    }
    let policy = policy().map_err(|_| "denied")?;
    if !env.request.allowed(policy) {
        return Err("denied".into());
    }
    let mut reply = match &env.request {
        Request::List { .. } | Request::Search { .. } | Request::Detail { .. } => {
            arch::query(&env.request, policy, jobs)?
        }
        _ => jobs.apply(env, policy)?,
    };
    reply.aur = policy.allow_aur;
    reply.manage = policy.allow_manage;
    Ok(reply)
}
fn main() -> Result<()> {
    if std::env::var("LISTEN_PID")? != std::process::id().to_string()
        || std::env::var("LISTEN_FDS")? != "1"
    {
        return Err("systemd socket required".into());
    }
    // SAFETY: systemd hands this process precisely one owned socket, at fd 3.
    let listener = unsafe { UnixListener::from_raw_fd(3) };
    if listener.local_addr()?.as_pathname() != Some(std::path::Path::new(SOCKET)) {
        return Err("wrong socket".into());
    }
    // Never pass the listener to a subprocess.
    let owned = listener.try_clone()?;
    drop(listener);
    let mut jobs = Jobs::default();
    let mut activity = Instant::now();
    loop {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: owned.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of this call.
        let n = unsafe { libc::poll(&mut pfd, 1, 60_000) };
        if n <= 0 {
            if !jobs.running() && activity.elapsed().as_secs() >= 900 {
                return Ok(());
            }
            continue;
        }
        let (mut socket, _) = owned.accept()?;
        activity = Instant::now();
        socket.set_read_timeout(Some(Duration::from_secs(2)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let reply = handle(&mut socket, &mut jobs).unwrap_or_else(|e| {
            let code = e.to_string();
            let error = match code.as_str() {
                "busy" | "denied" | "not_found" | "invalid_request" | "stale" | "expired"
                | "committing" | "aur_unavailable" => code,
                _ => "failed".into(),
            };
            PackageReply {
                error,
                ..Default::default()
            }
        });
        let mut bytes = serde_json::to_vec(&reply)?;
        if bytes.len() > LIMIT {
            bytes = serde_json::to_vec(&PackageReply {
                error: "too_large".into(),
                ..Default::default()
            })?;
        }
        let _ = socket.write_all(&bytes);
    }
}
