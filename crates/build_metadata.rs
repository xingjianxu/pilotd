//! Build metadata shared by the Agent and Hub build scripts.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn watch_git_path(name: &str) {
    // Git resolves both the worktree-specific HEAD and shared branch refs.
    if let Some(path) = git(&["rev-parse", "--git-path", name]) {
        println!("cargo:rerun-if-changed={path}");
    }
}

fn setting(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

pub fn emit() {
    let git_sha = setting("PILOTD_GIT_SHA")
        .or_else(|| {
            let sha = git(&["rev-parse", "--verify", "HEAD"])?;
            watch_git_path("HEAD");
            if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
                watch_git_path(&branch);
            }
            Some(sha)
        })
        .unwrap_or_else(|| "unknown".into());
    let dirty = setting("PILOTD_GIT_DIRTY").unwrap_or_else(|| {
        git(&["status", "--porcelain"])
            .is_some_and(|s| !s.is_empty())
            .to_string()
    });
    let build_time = setting("PILOTD_BUILD_TIME").unwrap_or_else(|| {
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "unknown".into())
    });

    println!("cargo:rustc-env=PILOTD_GIT_SHA={git_sha}");
    println!("cargo:rustc-env=PILOTD_GIT_DIRTY={dirty}");
    println!("cargo:rustc-env=PILOTD_BUILD_TIME={build_time}");
}
