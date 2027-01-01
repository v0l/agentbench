use serde::{Deserialize, Serialize};

use crate::{Id, KeptWorktree, SessionId};

pub const API_BRANCHES: u32 = 53;

pub const OPEN: &str = "open";
pub const MERGED: &str = "merged";
pub const DROPPED: &str = "dropped";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BranchRow {
    #[serde(default)]
    pub project_id: Id,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub problem: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub ahead: u64,
    #[serde(default)]
    pub owned: bool,
    #[serde(default)]
    pub idle: bool,
    #[serde(default)]
    pub node: Id,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub issue_id: Option<Id>,
    #[serde(default)]
    pub issue_state: String,
    #[serde(default)]
    pub session: Option<SessionId>,
    #[serde(default)]
    pub session_open: bool,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub worktree: String,
    #[serde(default)]
    pub dirty: Vec<String>,
    #[serde(default)]
    pub last_commit_at: i64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub ended_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BranchReport {
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub branches: Vec<BranchRow>,
    #[serde(default)]
    pub worktrees: Vec<KeptWorktree>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DropBranch {
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub project_id: Id,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

impl BranchRow {
    pub fn listed(&self) -> bool {
        self.state == OPEN && (self.ahead > 0 || !self.dirty.is_empty() || !self.problem.is_empty())
    }

    pub fn line(&self, now: i64) -> String {
        let mut out = vec![match self.ahead {
            0 => "no unmerged commits".to_string(),
            1 => "1 unmerged commit".to_string(),
            n => format!("{n} unmerged commits"),
        }];
        let since = self.last_commit_at.max(0);
        if since > 0 {
            out.push(format!("last commit {} ago", crate::span((now - since).max(0))));
        }
        match self.issue_id {
            Some(i) if self.issue_state.is_empty() => out.push(format!("#{i}")),
            Some(i) => out.push(format!("#{i} {}", self.issue_state)),
            None => out.push("no issue".into()),
        }
        out.push(if self.verdict.is_empty() { "no verdict".into() } else { self.verdict.clone() });
        if self.node != 0 {
            out.push(format!("on node {}", if self.node_name.is_empty() { self.node.to_string() } else { self.node_name.clone() }));
        }
        if !self.owned {
            out.push("not made by agentbench".into());
        }
        if !self.problem.is_empty() {
            out.push(self.problem.clone());
        }
        if !self.dirty.is_empty() {
            let at = if self.worktree.is_empty() { String::new() } else { format!(" in {}", self.worktree) };
            out.push(format!("uncommitted{at}: {}", self.dirty.join(", ")));
        }
        out.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_names_age_issue_verdict_and_dirty_files() {
        let row = BranchRow {
            state: OPEN.into(),
            ahead: 2,
            owned: true,
            issue_id: Some(7),
            issue_state: "review".into(),
            verdict: "concluded_pass, held".into(),
            worktree: "/w".into(),
            dirty: vec!["a.rs".into()],
            last_commit_at: 1_000,
            ..Default::default()
        };
        let line = row.line(7_201_000);
        for part in ["2 unmerged commits", "ago", "#7 review", "concluded_pass, held", "uncommitted in /w: a.rs"] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert!(row.listed());
        assert!(!BranchRow { state: OPEN.into(), ..Default::default() }.listed());
        assert!(!BranchRow { state: MERGED.into(), ahead: 2, ..Default::default() }.listed());
    }
}
