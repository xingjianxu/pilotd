use std::fs;
use std::path::PathBuf;

use crate::source::{HwmonSource, SourceError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwmonReading {
    pub chip: String,
    pub sensor: String,
    pub temp_millicelsius: i64,
}

#[derive(Debug, Clone)]
pub struct FsHwmonSource {
    root: PathBuf,
}

impl FsHwmonSource {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl HwmonSource for FsHwmonSource {
    fn probe(&self) -> Result<usize, SourceError> {
        let readings = self.read_temps()?;
        if readings.is_empty() {
            return Err(SourceError::Unavailable(format!(
                "no hwmon temperature sensors found under {}",
                self.root.display()
            )));
        }
        Ok(readings.len())
    }

    fn read_temps(&self) -> Result<Vec<HwmonReading>, SourceError> {
        let entries = fs::read_dir(&self.root).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                SourceError::Unavailable(format!("hwmon root missing: {}", self.root.display()))
            }
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(format!(
                "hwmon root unreadable: {}",
                self.root.display()
            )),
            _ => SourceError::Io(e),
        })?;

        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();

        let mut out = Vec::new();
        for dir in dirs {
            let dir_name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("hwmon")
                .to_string();
            let chip = fs::read_to_string(dir.join("name"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or(dir_name);

            let Ok(files) = fs::read_dir(&dir) else {
                continue;
            };
            let mut temp_inputs: Vec<String> = files
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.starts_with("temp") && name.ends_with("_input"))
                .collect();
            temp_inputs.sort();

            for input_name in temp_inputs {
                let prefix = input_name.trim_end_matches("_input");
                let Ok(raw_val) = fs::read_to_string(dir.join(&input_name)) else {
                    continue;
                };
                let Ok(temp_mc) = raw_val.trim().parse::<i64>() else {
                    continue;
                };
                let sensor = fs::read_to_string(dir.join(format!("{prefix}_label")))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| prefix.to_string());
                out.push(HwmonReading {
                    chip: chip.clone(),
                    sensor,
                    temp_millicelsius: temp_mc,
                });
            }
        }
        Ok(out)
    }
}
