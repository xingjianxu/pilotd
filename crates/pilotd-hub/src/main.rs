use std::path::PathBuf;
use std::process::ExitCode;

use pilotd_hub::config::HubConfig;
use pilotd_hub::version::BuildInfo;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path: Option<PathBuf> = None;
    let mut check_config = false;
    let mut syntax_only = false;
    let mut show_version = false;
    let mut show_version_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => show_version = true,
            "--version-json" => show_version_json = true,
            "--check-config" => check_config = true,
            "--syntax-only" => syntax_only = true,
            "--config" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --config requires a path");
                    return ExitCode::from(2);
                }
                config_path = Some(PathBuf::from(&args[i]));
            }
            "--help" | "-h" => {
                println!(
                    "usage: pilotd-hub [--version | --version-json] [--config <path>] [--check-config [--syntax-only]]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("error: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let build = BuildInfo::current();
    if show_version_json {
        if let Err(e) = build.print_json() {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if show_version {
        build.print_text();
        return ExitCode::SUCCESS;
    }

    let cfg_path = config_path.unwrap_or_else(|| PathBuf::from("/etc/pilotd/hub.toml"));
    let cfg = match HubConfig::load(&cfg_path, check_config && syntax_only) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    if check_config {
        if let Err(e) = cfg.validate(syntax_only) {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
        if !syntax_only {
            if let Err(e) = pilotd_hub::load_tls_config(&cfg.server.tls_cert, &cfg.server.tls_key) {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
        println!("config ok: {}", cfg_path.display());
        return ExitCode::SUCCESS;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to build tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(pilotd_hub::run(cfg)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
