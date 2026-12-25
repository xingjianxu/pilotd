use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct BuildInfo {
    pub service: &'static str,
    pub version: &'static str,
    pub git_sha: &'static str,
    pub dirty: bool,
    pub build_time: &'static str,
    pub protocol_version: u32,
}

impl BuildInfo {
    pub fn current() -> Self {
        Self {
            service: "pilotd-agent",
            version: env!("CARGO_PKG_VERSION"),
            git_sha: env!("PILOTD_GIT_SHA"),
            dirty: env!("PILOTD_GIT_DIRTY") == "true",
            build_time: env!("PILOTD_BUILD_TIME"),
            protocol_version: pilotd_proto::PROTOCOL_VERSION,
        }
    }

    pub fn print_text(&self) {
        let suffix = if self.dirty { "-dirty" } else { "" };
        println!(
            "{} {} ({}{}) proto=v{} built={}",
            self.service,
            self.version,
            self.git_sha,
            suffix,
            self.protocol_version,
            self.build_time
        );
    }

    pub fn print_json(&self) -> Result<(), serde_json::Error> {
        println!("{}", serde_json::to_string(self)?);
        Ok(())
    }
}
