//! Typed package operations shared by the Web API, node and local service.
//! Only the socket-activated binary depends on Arch's libalpm.
use serde::{Deserialize, Serialize};

pub const LIMIT: usize = 2 * 1024 * 1024;
pub const SOCKET: &str = "/run/pilotd-packages.sock";

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub allow_query: bool,
    pub allow_manage: bool,
    pub allow_aur: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            allow_query: true,
            allow_manage: true,
            allow_aur: true,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub actor: String,
    pub connection: String,
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {
        #[serde(flatten)]
        filter: Filter,
    },
    Search {
        #[serde(flatten)]
        filter: Filter,
    },
    Detail {
        name: String,
        source: String,
    },
    Updates,
    Prepare {
        plan: PackagePlan,
    },
    Build {
        id: String,
        ticket: String,
    },
    Commit {
        id: String,
        ticket: String,
    },
    Tasks,
    Task {
        id: String,
    },
    Cancel {
        id: String,
    },
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub q: String,
    pub source: String,
    pub reason: String,
    pub sort: String,
    pub page: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PackageAction {
    Install,
    Remove,
    Upgrade,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct PackagePlan {
    pub action: PackageAction,
    pub name: String,
    pub source: String,
    pub recursive: bool,
}

pub fn package_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with(['-', '.'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b))
}
pub fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Request {
    pub fn write(&self) -> bool {
        matches!(
            self,
            Self::Prepare { .. } | Self::Build { .. } | Self::Commit { .. } | Self::Cancel { .. }
        )
    }
    pub fn valid(&self) -> bool {
        match self {
            Self::List { filter: f } | Self::Search { filter: f } => {
                f.page < 10000
                    && f.q.len() <= 128
                    && !f.q.chars().any(char::is_control)
                    && (!matches!(self, Self::Search { .. }) || f.q.trim().chars().count() >= 2)
                    && (f.source.is_empty() || package_name(&f.source))
                    && matches!(f.reason.as_str(), "" | "explicit" | "dependency" | "orphan")
                    && matches!(f.sort.as_str(), "" | "name" | "size" | "date")
            }
            Self::Detail { name, source } => package_name(name) && package_name(source),
            Self::Prepare { plan: p } => match p.action {
                PackageAction::Upgrade => p.source == "repo" && p.name.is_empty() && !p.recursive,
                PackageAction::Remove => p.source == "local" && package_name(&p.name),
                PackageAction::Install => {
                    package_name(&p.source) && package_name(&p.name) && !p.recursive
                }
            },
            Self::Build { id, ticket } | Self::Commit { id, ticket } => {
                valid_id(id) && valid_id(ticket)
            }
            Self::Cancel { id } | Self::Task { id } => valid_id(id),
            _ => true,
        }
    }
    pub fn allowed(&self, policy: Policy) -> bool {
        policy.allow_query
            && (!self.write() || policy.allow_manage)
            && (policy.allow_aur
                || match self {
                    Self::Build { .. } => false,
                    Self::Prepare { plan } => plan.source != "aur",
                    Self::Detail { source, .. } => source != "aur",
                    Self::Search { filter } => filter.source != "aur",
                    _ => true,
                })
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
pub struct PackageRow {
    pub name: String,
    pub source: String,
    pub version: String,
    pub installed: String,
    pub description: String,
    pub size: f64,
    pub download: f64,
    pub date: f64,
    pub dependency: bool,
    pub orphan: bool,
    pub aur_match: bool,
    pub licenses: Vec<String>,
    pub url: String,
    pub depends: Vec<String>,
    pub required_by: Vec<String>,
    pub maintainer: String,
    pub votes: u32,
    pub popularity: f64,
    pub outdated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
pub struct PackageChange {
    pub name: String,
    pub source: String,
    pub before: String,
    pub after: String,
    pub download: f64,
    pub held: bool,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
pub struct PackageFile {
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
pub struct PackageTask {
    pub id: String,
    pub title: String,
    pub stage: String,
    pub detail: String,
    pub progress: u32,
    pub ticket: String,
    pub started: f64,
    pub files: Vec<PackageFile>,
    pub changes: Vec<PackageChange>,
    pub aur: bool,
    pub cancellable: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "web", derive(ts_rs::TS))]
pub struct PackageReply {
    pub error: String,
    pub warning: String,
    pub total: u32,
    pub installed: u32,
    pub foreign: u32,
    pub size: f64,
    pub manage: bool,
    pub aur: bool,
    pub repos: Vec<String>,
    pub rows: Vec<PackageRow>,
    pub tasks: Vec<PackageTask>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_and_restricted() {
        for name in [
            "--root", "-", "../x", "/tmp/a", "x;y", "a\nb", "a b", "pkg=2",
        ] {
            assert!(!package_name(name));
        }
        let mut policy = Policy::default();
        let mut req = Request::Prepare {
            plan: PackagePlan {
                action: PackageAction::Install,
                name: "foo-git".into(),
                source: "aur".into(),
                recursive: false,
            },
        };
        assert!(req.valid() && req.allowed(policy));
        policy.allow_aur = false;
        assert!(!req.allowed(policy));
        policy.allow_manage = false;
        policy.allow_aur = true;
        assert!(!req.allowed(policy));
        req = Request::List {
            filter: Filter::default(),
        };
        assert!(req.allowed(policy));
        policy.allow_query = false;
        assert!(!req.allowed(policy));
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"commit","id":"x","ticket":"y","cmd":"x"}"#
        )
        .is_err());
        assert!(serde_json::from_slice::<Request>(&serde_json::to_vec(&req).unwrap()).is_ok());
    }
}
