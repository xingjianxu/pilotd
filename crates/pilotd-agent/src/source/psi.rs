use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::source::{procfs::map_io_err, SourceError};

const MAX_FILE_BYTES: u64 = 4096;
const WINDOWS: [&str; 3] = ["avg10", "avg60", "avg300"];

#[derive(Debug, Clone, Copy)]
pub enum PsiResource {
    Cpu,
    Memory,
    Io,
}

impl PsiResource {
    pub(crate) const ALL: [Self; 3] = [Self::Cpu, Self::Memory, Self::Io];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Io => "io",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PsiReading {
    pub some: [Option<f64>; 3],
    pub full: [Option<f64>; 3],
}

pub(super) fn read_pressure(
    proc_root: &Path,
    resource: PsiResource,
) -> Result<PsiReading, SourceError> {
    let path = proc_root.join("pressure").join(resource.name());
    let file = File::open(&path).map_err(|err| map_io_err(&path, err))?;
    let mut raw = String::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|err| map_io_err(&path, err))?;
    if raw.len() as u64 > MAX_FILE_BYTES {
        return Err(SourceError::Parse("oversized PSI file".into()));
    }
    Ok(parse_pressure(&raw))
}

fn parse_pressure(raw: &str) -> PsiReading {
    let parse_row = |stall| {
        let mut rows = raw.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(stall)).then_some(fields)
        });
        let Some(fields) = rows.next() else {
            return [None; 3];
        };
        if rows.next().is_some() {
            return [None; 3];
        }
        WINDOWS.map(|window| {
            let mut values = fields.clone().filter_map(|field| {
                let (key, value) = field.split_once('=')?;
                (key == window).then_some(value)
            });
            let value = values.next()?.parse::<f64>().ok()?;
            (values.next().is_none() && (0.0..=100.0).contains(&value)).then_some(value)
        })
    };
    PsiReading {
        some: parse_row("some"),
        full: parse_row("full"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_named_windows_in_any_order_and_retains_zero() {
        assert_eq!(
            parse_pressure(
                "\t some avg300=100.00 avg60=2.50 avg10=0.00 unknown=1 total=20\n\
                 full avg10=0.10 avg60=0.25 avg300=1.10 total=3\n",
            ),
            PsiReading {
                some: [Some(0.0), Some(2.5), Some(100.0)],
                full: [Some(0.1), Some(0.25), Some(1.1)],
            },
        );
    }

    #[test]
    fn missing_and_invalid_fields_remain_unavailable() {
        assert_eq!(
            parse_pressure("some avg10=NaN avg60=21.39 total=0\n"),
            PsiReading {
                some: [None, Some(21.39), None],
                full: [None; 3],
            },
        );
        assert_eq!(
            parse_pressure("some avg10=inf avg60=-0.01 avg300=100.01\n"),
            PsiReading::default(),
        );
        assert_eq!(
            parse_pressure(
                "some avg10=5 avg10=6 avg60=4 avg300=7\n\
                 full avg10=15 avg60=7\nfull avg10=4\n",
            ),
            PsiReading {
                some: [None, Some(4.0), Some(7.0)],
                full: [None; 3],
            },
        );
    }
}
