mod native;
mod ruleset;

use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

type Reply = Result<Value, &'static str>;

const REQUEST_LIMIT: usize = 512 * 1024;
const REPLY_LIMIT: usize = 480 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Deserialize)]
enum Query {
    Snapshot,
    Run { input: String, dry_run: bool },
}

struct Work {
    query: Query,
    reply: mpsc::Sender<Reply>,
}

struct Worker {
    child: Child,
    stream: UnixStream,
}

impl Worker {
    fn start() -> io::Result<Self> {
        let (stream, child_socket) = UnixStream::pair()?;
        let stdin = OwnedFd::from(child_socket.try_clone()?);
        let stdout = OwnedFd::from(child_socket);
        let parent = std::process::id() as libc::pid_t;
        let mut command = Command::new("/proc/self/exe");
        command
            .arg("--firewall-worker")
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::null());
        // The child inherits the Agent's network namespace and capabilities. Kill
        // it on parent exit even if libnftables is waiting on a Netlink socket.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(io::Error::from(io::ErrorKind::BrokenPipe));
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Self { child, stream })
    }

    fn request(&mut self, query: &Query) -> io::Result<Reply> {
        let mut stream = TimedStream {
            stream: &self.stream,
            until: Instant::now() + IO_TIMEOUT,
        };
        write_frame(&mut stream, query, REQUEST_LIMIT)?;
        let raw = read_frame(&mut stream, REPLY_LIMIT)?;
        let reply: Result<Value, String> =
            serde_json::from_slice(&raw).map_err(io::Error::other)?;
        Ok(reply.map_err(|error| match error.as_str() {
            "not_found" => "not_found",
            "permission_denied" => "permission_denied",
            "unsupported" => "unsupported",
            "too_large" => "too_large",
            _ => "failed",
        }))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct TimedStream<'a> {
    stream: &'a UnixStream,
    until: Instant,
}

impl TimedStream<'_> {
    fn remaining(&self) -> io::Result<Option<Duration>> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        } else {
            Ok(Some(remaining))
        }
    }
}

impl Read for TimedStream<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.remaining()?)?;
        self.stream.read(bytes)
    }
}

impl Write for TimedStream<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.remaining()?)?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn exchanges(rx: mpsc::Receiver<Work>) {
    let mut worker = None;
    loop {
        let work = if worker.is_some() {
            match rx.recv_timeout(IDLE_TIMEOUT) {
                Ok(work) => work,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    worker = None;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(work) => work,
                Err(_) => break,
            }
        };
        if worker.is_none() {
            worker = Worker::start().ok();
        }
        let failure = if matches!(work.query, Query::Run { dry_run: false, .. }) {
            // The child may have sent the batch to the kernel before failing.
            "uncertain"
        } else {
            "failed"
        };
        let response = match worker.as_mut().map(|worker| worker.request(&work.query)) {
            Some(Ok(reply)) => reply,
            Some(Err(_)) => {
                worker = None;
                Err(failure)
            }
            None => Err("failed"),
        };
        let _ = work.reply.send(response);
    }
}

fn exchange(query: Query) -> Reply {
    // Do not queue operations behind a blocked request. In particular, a write
    // should not wait in a queue and reach the kernel after its session expires.
    static IN_FLIGHT: Mutex<()> = Mutex::new(());
    let _slot = IN_FLIGHT.try_lock().map_err(|_| "busy")?;
    static CHANNEL: OnceLock<Option<mpsc::Sender<Work>>> = OnceLock::new();
    let channel = CHANNEL
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("pilotd-nftables".to_owned())
                .spawn(move || exchanges(rx))
                .ok()?;
            Some(tx)
        })
        .as_ref()
        .ok_or("failed")?;
    let (reply, rx) = mpsc::channel();
    channel.send(Work { query, reply }).map_err(|_| "failed")?;
    rx.recv().map_err(|_| "failed")?
}

fn read_frame(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let length = u32::from_le_bytes(header) as usize;
    if length > limit {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn write_frame(mut writer: impl Write, value: &impl Serialize, limit: usize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > limit {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

pub(super) fn snapshot() -> Reply {
    exchange(Query::Snapshot)
}

// Callers must pass only Agent-generated nftables operations built from validated
// local types. This module does not accept user-provided command text or files.
pub(super) fn run(input: &str, dry_run: bool) -> Reply {
    if input.len() > 128 * 1024 {
        return Err("too_large");
    }
    exchange(Query::Run {
        input: input.to_owned(),
        dry_run,
    })
}

/// Internal entry point for the Agent's isolated Netlink worker.
#[doc(hidden)]
pub fn worker_main() -> ExitCode {
    let data = libc::rlimit {
        rlim_cur: 24 * 1024 * 1024,
        rlim_max: 24 * 1024 * 1024,
    };
    let core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // libnftables may allocate a Netlink cache before emitting any JSON and may
    // exit or abort on internal errors. Apply limits in the isolated process.
    if unsafe {
        libc::setrlimit(libc::RLIMIT_DATA, &data) != 0
            || libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
    } {
        return ExitCode::FAILURE;
    }

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let api = native::Api::load();
    loop {
        let frame = match read_frame(&mut input, REQUEST_LIMIT) {
            Ok(frame) => frame,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return ExitCode::SUCCESS,
            Err(_) => return ExitCode::FAILURE,
        };
        let reply = match (api.as_ref(), serde_json::from_slice::<Query>(&frame)) {
            (Some(api), Ok(Query::Snapshot)) => api
                .run("list ruleset", false, 1024 * 1024)
                .and_then(ruleset::snapshot),
            (Some(api), Ok(Query::Run { input, dry_run })) => {
                api.run(&input, dry_run, REPLY_LIMIT - 32)
            }
            (None, _) => Err("unsupported"),
            (_, Err(_)) => Err("failed"),
        };
        if write_frame(&mut output, &reply, REPLY_LIMIT).is_err() {
            return ExitCode::FAILURE;
        }
    }
}
