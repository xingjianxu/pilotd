use std::fs;
use std::path::{Path, PathBuf};

#[path = "../build_metadata.rs"]
mod build_metadata;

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
    build_metadata::emit();
    let web_dist = resolve_web_dist_dir();
    println!(
        "cargo:rustc-env=PILOTD_EMBED_WEB_DIR={}",
        web_dist.display()
    );
}
