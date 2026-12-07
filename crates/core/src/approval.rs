use crate::{Id, Risky};
use serde::{Deserialize, Serialize};

pub const API_APPROVALS: u32 = 33;
pub const CHOICE_PREFIX: &str = "choice:";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalKind {
    RestartServer,
    RiskyAction {
        action: Risky,
    },
    MergeBranch,
    StartInOtherProject,
    SetAutomation,
    Other,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    #[default]
    Normal,
    High,
    Severe,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceKind {
    AllowOnce,
    AllowSession,
    #[default]
    Deny,
    DenyWithReason,
    #[serde(other)]
    Unknown,
}

impl ChoiceKind {
    pub fn allows(self) -> bool {
        matches!(self, ChoiceKind::AllowOnce | ChoiceKind::AllowSession)
    }

    pub fn takes_reason(self) -> bool {
        self == ChoiceKind::DenyWithReason
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalChoice {
    #[serde(default)]
    pub kind: ChoiceKind,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub scope: String,
}

impl ApprovalChoice {
    pub fn new(kind: ChoiceKind, label: &str) -> ApprovalChoice {
        ApprovalChoice { kind, label: label.into(), scope: String::new() }
    }

    pub fn scoped(kind: ChoiceKind, label: &str, scope: &str) -> ApprovalChoice {
        ApprovalChoice { kind, label: label.into(), scope: scope.into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
}

impl Fact {
    pub fn new(label: &str, value: impl Into<String>) -> Fact {
        Fact { label: label.into(), value: value.into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FactList {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub items: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    #[serde(default)]
    pub kind: ApprovalKind,
    #[serde(default)]
    pub project: Option<Id>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub facts: Vec<Fact>,
    #[serde(default)]
    pub list: FactList,
    #[serde(default)]
    pub risk: Risk,
    #[serde(default)]
    pub choices: Vec<ApprovalChoice>,
}

impl Approval {
    pub fn standard_choices() -> Vec<ApprovalChoice> {
        vec![
            ApprovalChoice::new(ChoiceKind::AllowOnce, "Allow once"),
            ApprovalChoice::new(ChoiceKind::Deny, "Deny"),
            ApprovalChoice::new(ChoiceKind::DenyWithReason, "Deny and tell the agent why"),
        ]
    }

    pub fn with_session(mut self, label: &str, scope: &str) -> Approval {
        let at = self
            .choices
            .iter()
            .position(|c| c.kind == ChoiceKind::Deny)
            .unwrap_or(self.choices.len());
        self.choices.insert(at, ApprovalChoice::scoped(ChoiceKind::AllowSession, label, scope));
        self
    }

    pub fn primary(&self) -> Option<usize> {
        self.choices.iter().position(|c| c.kind.allows())
    }

    pub fn deny(&self) -> Option<usize> {
        self.choices.iter().position(|c| c.kind == ChoiceKind::Deny)
    }

    pub fn fact(&self, label: &str) -> Option<&str> {
        self.facts.iter().find(|f| f.label == label).map(|f| f.value.as_str())
    }

    pub fn decide(
        &self,
        choice: usize,
        reason: &str,
        by: &str,
        at: i64,
    ) -> Option<ApprovalDecision> {
        let picked = self.choices.get(choice)?.clone();
        let reason =
            if picked.kind.takes_reason() { reason.trim().to_string() } else { String::new() };
        Some(ApprovalDecision { choice: picked, reason, by: by.into(), at })
    }

    pub fn from_answer(&self, answer: &str, by: &str, at: i64) -> ApprovalDecision {
        let said = answer.trim();
        let found = self
            .choices
            .iter()
            .position(|c| c.label == said)
            .or_else(|| said.parse::<usize>().ok().filter(|i| *i < self.choices.len()));
        let index = found.or_else(|| self.deny()).unwrap_or(0);
        self.decide(index, "", by, at).unwrap_or_default()
    }

    pub fn from_reply(&self, reply: &[String], by: &str, at: i64) -> ApprovalDecision {
        let picked = reply
            .first()
            .and_then(|r| r.strip_prefix(CHOICE_PREFIX))
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| {
                self.decide(n, reply.get(1).map(String::as_str).unwrap_or_default(), by, at)
            });
        picked.unwrap_or_else(|| self.denied(by, at))
    }

    pub fn denied(&self, by: &str, at: i64) -> ApprovalDecision {
        let choice = self
            .deny()
            .and_then(|i| self.choices.get(i).cloned())
            .unwrap_or_else(|| ApprovalChoice::new(ChoiceKind::Deny, "Deny"));
        ApprovalDecision { choice, reason: String::new(), by: by.into(), at }
    }

    pub fn text(&self) -> String {
        let mut out = self.title.clone();
        for f in &self.facts {
            out.push_str(&format!("\n{}: {}", f.label, f.value));
        }
        if !self.list.items.is_empty() {
            out.push_str(&format!(
                "\n{} ({}): {}",
                self.list.label,
                self.list.items.len(),
                self.list.items.join("; ")
            ));
        }
        if !self.reason.is_empty() {
            out.push_str(&format!("\nThe agent says: {}", self.reason));
        }
        out
    }
}

pub fn risk_of(action: Risky) -> Risk {
    match action {
        Risky::Publish | Risky::SpendMoney => Risk::Severe,
        Risky::Deploy | Risky::ProdData | Risky::ExternalMessages => Risk::High,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    #[serde(default)]
    pub choice: ApprovalChoice,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenApproval {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub session_title: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub approval: Approval,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Decide {
    #[serde(default)]
    pub choice: usize,
    #[serde(default)]
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_kind_and_risk_still_decode() {
        let a: Approval = serde_json::from_str(
            r#"{"kind":{"kind":"teleport"},"risk":"cosmic","choices":[{"kind":"maybe"}]}"#,
        )
        .unwrap();
        assert_eq!(a.kind, ApprovalKind::Unknown);
        assert_eq!(a.risk, Risk::Unknown);
        assert_eq!(a.choices[0].kind, ChoiceKind::Unknown);
    }

    #[test]
    fn the_session_choice_sits_before_deny() {
        let a = Approval { choices: Approval::standard_choices(), ..Default::default() }
            .with_session("Raise x", "raise");
        let kinds: Vec<ChoiceKind> = a.choices.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [
                ChoiceKind::AllowOnce,
                ChoiceKind::AllowSession,
                ChoiceKind::Deny,
                ChoiceKind::DenyWithReason
            ]
        );
        assert_eq!(a.primary(), Some(0));
        assert_eq!(a.deny(), Some(2));
    }
}
