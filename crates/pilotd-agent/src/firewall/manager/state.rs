use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

use super::{now, token, valid_token, Config, FAILED};

const MAX_STATE_BYTES: u64 = 512 * 1024;
const MAX_AUDIT: usize = 64;
const FILE_VERSION: u32 = 1;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Network {
    boot: String,
    namespace: u64,
}

impl Network {
    fn read() -> Result<Self, &'static str> {
        Ok(Self {
            boot: fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .map_err(|_| FAILED)?
                .trim()
                .to_owned(),
            namespace: fs::metadata("/proc/self/ns/net").map_err(|_| FAILED)?.ino(),
        })
    }

    pub(super) fn same_boot(&self, other: &Self) -> bool {
        self.boot == other.boot
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Fingerprint {
    pub handle: u64,
    pub rules: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Installed {
    pub config: Config,
    pub marker: String,
    /// Missing only during the durable window between preparing and observing a kernel batch.
    pub fingerprint: Option<Fingerprint>,
}

impl Installed {
    fn validate(&self) -> Result<(), &'static str> {
        self.config.validate().map_err(|_| FAILED)?;
        if !valid_token(&self.marker) {
            return Err(FAILED);
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Pending {
    #[serde(default)]
    pub recreate: bool,
    pub candidate: Installed,
    pub rollback_marker: String,
    pub confirm_by: i64,
    pub from_backup: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Audit {
    action: String,
    at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<Counts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<Counts>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct Counts {
    rules: usize,
    forwards: usize,
    allowlist: usize,
    denylist: usize,
}

impl From<&Config> for Counts {
    fn from(config: &Config) -> Self {
        Self {
            rules: config.rules.len(),
            forwards: config.forwards.len(),
            allowlist: config.allowlist.len(),
            denylist: config.denylist.len(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct State {
    version: u32,
    pub network: Network,
    pub current: Option<Installed>,
    pub backup: Option<Config>,
    pub pending: Option<Pending>,
    pub audit: Vec<Audit>,
}

impl State {
    fn initial(network: Network) -> Self {
        Self {
            version: FILE_VERSION,
            network,
            current: None,
            backup: None,
            pending: None,
            audit: Vec::new(),
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.version != FILE_VERSION || self.audit.len() > MAX_AUDIT {
            return Err(FAILED);
        }
        if let Some(current) = &self.current {
            current.validate()?;
            if current.fingerprint.is_none() {
                return Err(FAILED);
            }
        }
        if let Some(pending) = &self.pending {
            pending.candidate.validate()?;
            if !valid_token(&pending.rollback_marker) {
                return Err(FAILED);
            }
        }
        if let Some(backup) = &self.backup {
            backup.validate().map_err(|_| FAILED)?;
        }
        Ok(())
    }

    pub(super) fn record(
        &mut self,
        action: &str,
        from_backup: Option<bool>,
        range: Option<(Counts, Counts)>,
    ) {
        if self.audit.len() == MAX_AUDIT {
            self.audit.remove(0);
        }
        self.audit.push(Audit {
            action: action.into(),
            at: now(),
            source: from_backup.map(|restore| if restore { "backup" } else { "editor" }.into()),
            before: range.map(|(before, _)| before),
            after: range.map(|(_, after)| after),
        });
    }

    pub(super) fn config(&self) -> Config {
        self.current
            .as_ref()
            .map(|installed| installed.config.clone())
            .unwrap_or_default()
    }
}

pub(super) struct Store {
    _lock: File,
    path: PathBuf,
    directory: File,
    pub network: Network,
    pub state: State,
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self, &'static str> {
        let network = Network::read()?;
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {
                // The state directory must survive reboot before a staged mutation can run.
                let parent = path.parent().ok_or(FAILED)?;
                File::open(parent)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|_| FAILED)?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(FAILED),
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&path)
            .map_err(|_| FAILED)?;
        check_ownership(&directory)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.join("manager.lock"))
            .map_err(|_| FAILED)?;
        check_regular(&lock)?;
        // SAFETY: the descriptor stays open for the lifetime of Store.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("busy");
        }
        let state = read_state(&path.join("state.json"))?
            .unwrap_or_else(|| State::initial(network.clone()));
        Ok(Self {
            _lock: lock,
            path,
            directory,
            network,
            state,
        })
    }

    pub fn save(&mut self, state: State) -> Result<(), &'static str> {
        let data = serde_json::to_vec(&state).map_err(|_| FAILED)?;
        if data.len() as u64 > MAX_STATE_BYTES {
            return Err(FAILED);
        }
        // A fixed temporary name works under the exclusive lock. Replacing it also recovers a
        // partial file left by a crash before rename.
        let temp = self.path.join("state.tmp");
        let _ = fs::remove_file(&temp);
        let write = || -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temp)?;
            file.write_all(&data)?;
            file.sync_all()?;
            fs::rename(&temp, self.path.join("state.json"))?;
            Ok(())
        };
        if write().is_err() {
            let _ = fs::remove_file(&temp);
            return Err(FAILED);
        }
        self.state = state;
        self.directory.sync_all().map_err(|_| FAILED)
    }
}

fn read_state(path: &Path) -> Result<Option<State>, &'static str> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(FAILED),
    };
    check_regular(&file)?;
    let mut data = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| FAILED)?;
    if data.len() as u64 > MAX_STATE_BYTES {
        return Err(FAILED);
    }
    let state: State = serde_json::from_slice(&data).map_err(|_| FAILED)?;
    state.validate()?;
    Ok(Some(state))
}

fn check_ownership(file: &File) -> Result<(), &'static str> {
    let metadata = file.metadata().map_err(|_| FAILED)?;
    // SAFETY: geteuid has no arguments or side effects.
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
        return Err(FAILED);
    }
    Ok(())
}

fn check_regular(file: &File) -> Result<(), &'static str> {
    check_ownership(file)?;
    let m = file.metadata().map_err(|_| FAILED)?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(FAILED);
    }
    Ok(())
}

pub(super) fn installation(config: Config) -> Result<Installed, &'static str> {
    Ok(Installed {
        config,
        marker: token()?,
        fingerprint: None,
    })
}
