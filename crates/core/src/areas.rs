use crate::{Id, PressureState, SessionId};
use serde::{Deserialize, Serialize};

pub const API_PRESSURE_AREAS: u32 = 37;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureArea {
    Cpu,
    Memory,
    Io,
    Swap,
    Disk,
    #[default]
    #[serde(other)]
    Unknown,
}

impl PressureArea {
    pub fn as_str(self) -> &'static str {
        match self {
            PressureArea::Cpu => "cpu",
            PressureArea::Memory => "memory",
            PressureArea::Io => "io",
            PressureArea::Swap => "swap",
            PressureArea::Disk => "disk",
            PressureArea::Unknown => "unknown",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            PressureArea::Cpu => "CPU",
            PressureArea::Memory => "MEM",
            PressureArea::Io => "IO",
            PressureArea::Swap => "SWAP",
            PressureArea::Disk => "DISK",
            PressureArea::Unknown => "?",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContributorKind {
    Session,
    Process,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Contributor {
    #[serde(default)]
    pub kind: ContributorKind,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub issue: Option<Id>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub share: f32,
    #[serde(default)]
    pub value_text: String,
    #[serde(default)]
    pub detail: String,
}

pub const SERVER_PROCESS: &str = "the agentbench server";

impl Contributor {
    pub fn is_session(&self) -> bool {
        self.kind == ContributorKind::Session
    }

    pub fn is_server(&self) -> bool {
        self.kind == ContributorKind::Process && self.name == SERVER_PROCESS
    }

    pub fn short_label(&self) -> String {
        match (self.kind, self.issue) {
            (ContributorKind::Session, Some(issue)) => format!("#{issue} {}", self.value_text),
            (ContributorKind::Session, None) => format!("{} {}", self.name, self.value_text),
            _ => format!("{} {}", self.name, self.value_text),
        }
    }

    pub fn long_label(&self) -> String {
        match self.kind {
            ContributorKind::Session => {
                let issue = self.issue.map(|i| format!("#{i} ")).unwrap_or_default();
                format!(
                    "session {issue}{}",
                    if self.title.is_empty() { &self.name } else { &self.title }
                )
            }
            _ if self.is_server() => match self.pid {
                Some(pid) => format!("{} (pid {pid})", self.name),
                None => self.name.clone(),
            },
            _ => match self.pid {
                Some(pid) => format!("{} (pid {pid}, not ours)", self.name),
                None => format!("{} (not ours)", self.name),
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AreaReading {
    #[serde(default)]
    pub area: PressureArea,
    #[serde(default)]
    pub level: f32,
    #[serde(default)]
    pub state: PressureState,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub of: String,
    #[serde(default)]
    pub ours: f32,
    #[serde(default)]
    pub top: Vec<Contributor>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_area_or_kind_decodes_to_unknown() {
        let a: AreaReading = serde_json::from_str(
            r#"{"area":"gpu","state":"ok","top":[{"kind":"container","name":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(a.area, PressureArea::Unknown);
        assert_eq!(a.top[0].kind, ContributorKind::Unknown);
    }
}
