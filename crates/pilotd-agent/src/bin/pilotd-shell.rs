//! Socket-activated Zellij bridge. systemd selects the unprivileged account
//! and owns the listening socket. The collector never forks or changes UID.
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::net::UnixListener as StdListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pilotd_proto::shell::*;
use tokio::io::unix::AsyncFd;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::time::timeout;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

const SESSION: &str = "pilotd";
const WAIT: Duration = Duration::from_secs(10);
type Connection = Framed<UnixStream, LengthDelimitedCodec>;

struct Account {
    user: String,
    shell: String,
}

fn allowed(uid: u32, user: &str, shell: &str) -> bool {
    (1000..65534).contains(&uid)
        && !matches!(
            user,
            "root" | "pilotd-agent" | "pilotd-hub" | "nobody" | "pilotd-shell-disabled"
        )
        && !user.is_empty()
        && user.len() <= 64
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && Path::new(shell).is_absolute()
        && !shell.ends_with("/nologin")
        && !shell.ends_with("/false")
}

fn account() -> Option<Account> {
    let mut buf = [0u8; 16384];
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes the record and its strings into local
    // storage. Copy the strings before dropping either buffer.
    let (uid, user, shell) = unsafe {
        let uid = libc::geteuid();
        if libc::getpwuid_r(
            uid,
            record.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        ) != 0
            || found.is_null()
        {
            return None;
        }
        let pw = record.assume_init();
        (
            uid,
            CStr::from_ptr(pw.pw_name).to_str().ok()?.to_owned(),
            CStr::from_ptr(pw.pw_shell).to_str().ok()?.to_owned(),
        )
    };
    if !allowed(uid, &user, &shell)
        || !std::fs::read_to_string("/etc/shells")
            .ok()?
            .lines()
            .any(|s| s.trim() == shell)
    {
        return None;
    }
    Some(Account { user, shell })
}

fn zellij(account: &Account) -> io::Result<Command> {
    let dir = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(io::ErrorKind::InvalidInput)
    };
    let home = dir("HOME")?;
    let runtime = dir("RUNTIME_DIRECTORY")?;
    let cache = dir("CACHE_DIRECTORY")?;
    let config = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut cmd = Command::new("zellij");
    cmd.env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("SHELL", &account.shell)
        .env("HOME", &home)
        .env("USER", &account.user)
        .env("LOGNAME", &account.user)
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("TMPDIR", &runtime)
        .env("ZELLIJ_SOCKET_DIR", runtime.join("sockets"))
        .env("XDG_CACHE_HOME", cache)
        .current_dir(home)
        .arg("--config-dir")
        .arg(&runtime)
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

fn size(data: &[u8]) -> Option<libc::winsize> {
    let &[a, b, c, d] = data else { return None };
    let cols = u16::from_be_bytes([a, b]);
    let rows = u16::from_be_bytes([c, d]);
    valid_size(cols.into(), rows.into()).then_some(libc::winsize {
        ws_col: cols,
        ws_row: rows,
        ws_xpixel: 0,
        ws_ypixel: 0,
    })
}

fn attach(account: &Account, dimensions: libc::winsize) -> io::Result<(AsyncFd<File>, Child)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes both descriptors on success. Each is
    // immediately transferred to one File. The client gets only the slave.
    let (master, slave) = unsafe {
        if libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &dimensions,
        ) < 0
        {
            return Err(io::Error::last_os_error());
        }
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    let mut cmd = zellij(account)?;
    cmd.args(["attach", "--create", SESSION])
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    // SAFETY: valid owned descriptors. Only async-signal-safe syscalls run
    // after fork, with the slave already installed at stdin by Command.
    unsafe {
        if libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0
            || libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // SAFETY: AsyncFd exclusively owns the File until it unregisters it.
    let pty = unsafe { AsyncFd::register(master)? };
    Ok((pty, cmd.spawn()?))
}

async fn write_input(pty: &AsyncFd<File>, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let n = pty
            .async_io(tokio::io::Interest::WRITABLE, |mut file| file.write(data))
            .await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
    }
    Ok(())
}

fn resize(pty: &AsyncFd<File>, data: &[u8]) -> io::Result<()> {
    let dimensions = size(data).ok_or(io::ErrorKind::InvalidData)?;
    // SAFETY: the descriptor and winsize outlive ioctl.
    if unsafe { libc::ioctl(pty.as_raw_fd(), libc::TIOCSWINSZ, &dimensions) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn end_session(account: &Account) -> io::Result<&'static str> {
    let mut cmd = zellij(account)?;
    let result = timeout(
        Duration::from_secs(7),
        cmd.args(["delete-session", "--force", SESSION]).status(),
    )
    .await;
    Ok(if matches!(result,Ok(Ok(status)) if status.success()) {
        "ended"
    } else {
        "end_failed"
    })
}

async fn forward(
    io: &mut Connection,
    pty: &AsyncFd<File>,
    account: &Account,
) -> io::Result<&'static str> {
    let mut buf = [0u8; MAX_DATA];
    loop {
        tokio::select! {
            frame = io.next() => {
                let Some(frame) = frame else { return Ok("closed") };
                match &frame?[..] {
                    [INPUT, data @ ..] if !data.is_empty() => timeout(WAIT, write_input(pty, data)).await??,
                    [RESIZE, data @ ..] => resize(pty, data)?,
                    [END] => return end_session(account).await,
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                }
            }
            result = pty.async_io(tokio::io::Interest::READABLE, |mut file| file.read(&mut buf)) => {
                let n = match result {
                    Ok(0) => return Ok("exited"),
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok("exited"),
                    other => other?,
                };
                timeout(WAIT, io.send(packet(OUTPUT, &buf[..n]).as_slice())).await??;
            }
        }
    }
}

async fn serve(io: &mut Connection) -> io::Result<&'static str> {
    let frame = timeout(WAIT, io.next())
        .await?
        .ok_or(io::ErrorKind::UnexpectedEof)??;
    let [OPEN, data @ ..] = &frame[..] else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let dimensions = size(data).ok_or(io::ErrorKind::InvalidData)?;
    let Some(account) = account() else {
        return Ok("account");
    };
    let (pty, mut child) = match attach(&account, dimensions) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("missing"),
        result => result?,
    };
    io.send(packet(READY, account.user.as_bytes()).as_slice())
        .await?;
    let result = forward(io, &pty, &account).await;
    // Hang up only the PTY client. Zellij owns the shell and its children.
    drop(pty);
    // Zellij may not have serialized short-lived attachments yet. Save
    // the layout only, without pane contents or forced command execution.
    // Older installations can still reattach to a live session.
    if matches!(result, Ok("closed") | Err(_)) {
        let mut save = zellij(&account)?;
        save.args(["--session", SESSION, "action", "save-session"]);
        let _ = timeout(Duration::from_secs(2), save.status()).await;
    }
    if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    result
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // stdin must be the systemd-provided listening Unix socket.
    // Duplicate it so the standard handle stays owned by the runtime.
    let fd = std::io::stdin().as_fd().try_clone_to_owned()?;
    let listener = StdListener::from(fd);
    listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(listener)?;
    let lock = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
    loop {
        let (stream, _) = listener.accept().await?;
        let mut io = Framed::new(stream, codec());
        // The previous PTY client may still be reacting to SIGHUP. Let it
        // finish before opening the next one, without queuing extra tasks.
        let Ok(Ok(permit)) = timeout(Duration::from_secs(5), lock.clone().acquire_owned()).await
        else {
            let _ = timeout(WAIT, io.send(packet(STATUS, b"busy").as_slice())).await;
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            let status = serve(&mut io).await.unwrap_or("pty");
            let _ = timeout(WAIT, io.send(packet(STATUS, status.as_bytes()).as_slice())).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_service_accounts_and_invalid_sizes() {
        for (uid, user, shell) in [
            (0, "alias", "/bin/sh"),
            (991, "service", "/bin/sh"),
            (1000, "pilotd-agent", "/bin/sh"),
            (1000, "user", "/bin/false"),
            (1000, "user", "/usr/bin/nologin"),
            (65534, "nobody", "/bin/sh"),
        ] {
            assert!(!allowed(uid, user, shell));
        }
        assert!(allowed(1000, "operator", "/bin/sh"));
        assert!(size(&[0, 80, 0, 24]).is_some());
        for d in [&[0, 0, 0, 1][..], &[4, 0, 0, 1], &[0, 80, 0, 24, 1]] {
            assert!(size(d).is_none())
        }
    }
}
