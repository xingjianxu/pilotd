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
    let mut storage_action = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => show_version = true,
            "--version-json" => show_version_json = true,
            "--check-config" => check_config = true,
            "--syntax-only" => syntax_only = true,
            "--storage-info" | "--prepare-storage" | "--restore-storage-backup" => {
                if storage_action.replace(args[i].as_str()).is_some() {
                    eprintln!("error: select only one storage action");
                    return ExitCode::from(2);
                }
            }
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
                    "usage: pilotd-hub [--version | --version-json] [--config <path>] [--check-config [--syntax-only] | --storage-info | --prepare-storage | --restore-storage-backup]"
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

    if let Some(action) = storage_action {
        return match storage_action_result(&cfg, action) {
            Ok(info) => {
                println!("{info}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    // Protocol trace messages may contain entire terminal frames. Suppress
    // these log targets before applying user-supplied RUST_LOG directives.
    tracing_log::LogTracer::builder()
        .ignore_crate("tungstenite")
        .ignore_crate("russh")
        .init()
        .expect("install log bridge");
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("install tracing subscriber");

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

fn storage_action_result(
    cfg: &HubConfig,
    action: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    use pilotd_hub::storage::{
        metric_series_backup_path, metric_series_migrated, restore_metric_series_backup, HubDb,
    };

    let path = cfg.effective_db_path();
    if action == "--prepare-storage" {
        HubDb::open(&path, &cfg.storage.sqlite_synchronous)?;
    } else if action == "--restore-storage-backup" {
        restore_metric_series_backup(&path)?;
    }
    let resolved = path.canonicalize().unwrap_or(path);
    let backup = metric_series_backup_path(&resolved);
    Ok(serde_json::json!({
        "path": resolved,
        "database_exists": resolved.exists(),
        "metric_series": metric_series_migrated(&resolved)?,
        "backup_path": backup,
        "backup_exists": backup.exists(),
    }))
}
