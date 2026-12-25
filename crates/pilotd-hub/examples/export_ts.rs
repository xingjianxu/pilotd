use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("web/src/generated"));

    match pilotd_hub::api::dto::export_all_ts_types(&out_dir) {
        Ok(()) => {
            println!("exported TypeScript DTOs to {}", out_dir.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error exporting TypeScript DTOs: {e}");
            ExitCode::FAILURE
        }
    }
}
