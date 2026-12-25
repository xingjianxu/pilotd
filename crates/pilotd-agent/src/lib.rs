pub mod collector;
pub mod config;
pub mod scheduler;
pub mod source;
pub mod transport;
pub mod version;

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::Serialize;
use thiserror::Error;
use tracing::info;

use crate::config::AgentConfig;
use crate::version::BuildInfo;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Serialize)]
struct StatusSnapshot<'a> {
    pid: u32,
    service: &'static str,
    version: &'static str,
    git_sha: &'static str,
    dirty: bool,
    build_time: &'static str,
    protocol_version: u32,
    state: &'static str,
    node_id: &'a str,
    state_dir: &'a Path,
    profile: &'static str,
    cap_eff: String,
    listening_sockets: usize,
}

fn ensure_dir_0750(dir: &Path) -> Result<(), AgentError> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o750))?;
    Ok(())
}

fn write_atomic(path: &Path, content: &[u8], mode: u32) -> Result<(), AgentError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

pub fn read_cap_eff() -> String {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|line| line.strip_prefix("CapEff:").map(|v| v.trim().to_string()))
        })
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn count_listening_sockets() -> usize {
    let mut my_inodes: HashSet<String> = HashSet::new();
    if let Ok(entries) = fs::read_dir("/proc/self/fd") {
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path()) {
                let s = target.to_string_lossy();
                if let Some(inode) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    my_inodes.insert(inode.to_string());
                }
            }
        }
    }
    let mut listening = 0usize;
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() > 9 && cols[3] == "0A" && my_inodes.contains(cols[9]) {
                    listening += 1;
                }
            }
        }
    }
    if let Ok(content) = fs::read_to_string("/proc/net/unix") {
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() > 6
                && cols[5] == "01"
                && cols[3] == "00010000"
                && my_inodes.contains(cols[6])
            {
                listening += 1;
            }
        }
    }
    listening
}

pub async fn run(cfg: AgentConfig) -> Result<(), AgentError> {
    let build = BuildInfo::current();
    ensure_dir_0750(&cfg.node.state_dir)?;

    let cap_eff = read_cap_eff();
    let listening_sockets = count_listening_sockets();

    if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
        write_atomic(
            pid_file,
            format!("{}\n", std::process::id()).as_bytes(),
            0o640,
        )?;
    }
    if let Some(status_file) = cfg.runtime.status_file.as_deref() {
        let snap = StatusSnapshot {
            pid: std::process::id(),
            service: build.service,
            version: build.version,
            git_sha: build.git_sha,
            dirty: build.dirty,
            build_time: build.build_time,
            protocol_version: build.protocol_version,
            state: "ready",
            node_id: &cfg.node.node_id,
            state_dir: &cfg.node.state_dir,
            profile: cfg.profile_name(),
            cap_eff: cap_eff.clone(),
            listening_sockets,
        };
        write_atomic(status_file, serde_json::to_string(&snap)?.as_bytes(), 0o640)?;
    }

    info!(
        version = build.version,
        git_sha = build.git_sha,
        node_id = %cfg.node.node_id,
        profile = cfg.profile_name(),
        listening_sockets,
        state_dir = %cfg.node.state_dir.display(),
        "pilotd-agent ready"
    );

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }

    if let Some(status_file) = cfg.runtime.status_file.as_deref() {
        remove_if_exists(status_file);
    }
    if let Some(pid_file) = cfg.runtime.pid_file.as_deref() {
        remove_if_exists(pid_file);
    }
    info!("pilotd-agent stopped cleanly");
    Ok(())
}
