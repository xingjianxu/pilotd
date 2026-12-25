use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn resolve_git_dir(manifest_dir: &Path) -> Option<PathBuf> {
    let out = git_output(&["-C", manifest_dir.to_str()?, "rev-parse", "--git-dir"])?;
    let path = PathBuf::from(out);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(manifest_dir.join(path))
    }
}

fn emit_rerun_for_dir(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                emit_rerun_for_dir(&p);
            } else {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
}

fn resolve_web_dist_dir() -> PathBuf {
    println!("cargo:rerun-if-env-changed=PILOTD_WEB_DIST");
    if let Ok(raw) = std::env::var("PILOTD_WEB_DIST") {
        let p = PathBuf::from(raw.trim());
        if p.join("index.html").is_file() {
            emit_rerun_for_dir(&p);
            return p;
        }
    }
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set"));
    let fallback = out_dir.join("web-fallback");
    let _ = fs::create_dir_all(&fallback);
    let idx = fallback.join("index.html");
    let content = "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>pilotd</title></head><body><main id=\"app\"><h1>pilotd</h1></main></body></html>\n";
    let needs_write = fs::read_to_string(&idx)
        .map(|s| s != content)
        .unwrap_or(true);
    if needs_write {
        let _ = fs::write(&idx, content);
    }
    fallback
}

fn main() {
    println!("cargo:rerun-if-env-changed=PILOTD_GIT_SHA");
    println!("cargo:rerun-if-env-changed=PILOTD_GIT_DIRTY");
    println!("cargo:rerun-if-env-changed=PILOTD_BUILD_TIME");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    if let Some(git_dir) = resolve_git_dir(&manifest_dir) {
        let head = git_dir.join("HEAD");
        if head.exists() {
            println!("cargo:rerun-if-changed={}", head.display());
            if let Ok(head_text) = std::fs::read_to_string(&head) {
                if let Some(r) = head_text.trim().strip_prefix("ref: ") {
                    let ref_path = git_dir.join(r);
                    if ref_path.exists() {
                        println!("cargo:rerun-if-changed={}", ref_path.display());
                    }
                    if let Some(common_out) = git_output(&[
                        "-C",
                        manifest_dir.to_str().unwrap_or("."),
                        "rev-parse",
                        "--git-common-dir",
                    ]) {
                        let common = PathBuf::from(common_out);
                        let common_ref = if common.is_absolute() {
                            common.join(r)
                        } else {
                            manifest_dir.join(common).join(r)
                        };
                        if common_ref.exists() && common_ref != ref_path {
                            println!("cargo:rerun-if-changed={}", common_ref.display());
                        }
                    }
                }
            }
        }
    }

    let manifest_str = manifest_dir.to_str().unwrap_or(".");
    let git_sha = std::env::var("PILOTD_GIT_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| git_output(&["-C", manifest_str, "rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());

    let git_dirty = std::env::var("PILOTD_GIT_DIRTY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            match git_output(&["-C", manifest_str, "status", "--porcelain"]) {
                Some(_) => "true",
                None => "false",
            }
            .to_string()
        });

    let build_time = std::env::var("PILOTD_BUILD_TIME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| "unknown".to_string())
        });

    let web_dist = resolve_web_dist_dir();

    println!("cargo:rustc-env=PILOTD_GIT_SHA={git_sha}");
    println!("cargo:rustc-env=PILOTD_GIT_DIRTY={git_dirty}");
    println!("cargo:rustc-env=PILOTD_BUILD_TIME={build_time}");
    println!(
        "cargo:rustc-env=PILOTD_EMBED_WEB_DIR={}",
        web_dist.display()
    );
}
