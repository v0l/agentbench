use super::outbox::{self, Ask, sanitize};
use super::ship::ships;
use crate::store::Store;
use agentbench_core::{Id, IssueSource};
use std::path::Path;

const APPROVER: &str = "ship level";
const SUBJECTS: usize = 8;
const UNTRIED_LINES: usize = 5;

pub struct Landing {
    pub key: String,
    pub commit: String,
    pub what: Vec<String>,
    pub released: String,
    pub untried: Vec<String>,
}

pub fn untried(reply: &str) -> Vec<String> {
    const MARKS: [&str; 7] = ["not tried", "not tested", "untested", "unverified", "not verified", "could not", "not run"];
    reply
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("DONE #") && !l.starts_with("BLOCKED #"))
        .filter(|l| MARKS.iter().any(|m| l.to_ascii_lowercase().contains(m)))
        .take(UNTRIED_LINES)
        .map(|l| sanitize(l.trim_start_matches(['-', '*', ' '])))
        .filter(|l| !l.is_empty())
        .collect()
}

pub fn subjects(main: &Path, base: &str, tip: &str) -> Vec<String> {
    let range = format!("{base}..{tip}");
    crate::git::log_one(main, &["log", "--no-merges", "--format=%s", &range])
        .unwrap_or_default()
        .lines()
        .take(SUBJECTS)
        .map(str::to_string)
        .collect()
}

pub fn released(main: &Path, commit: &str, deployed: bool) -> String {
    if deployed {
        return "Deployed.".into();
    }
    let tag = crate::git::log_one(main, &["tag", "--contains", commit])
        .and_then(|t| t.lines().next().map(str::to_string))
        .filter(|t| !t.is_empty());
    match tag {
        Some(t) => format!("Released in {t}."),
        None => "Not released yet.".into(),
    }
}

fn text(l: &Landing) -> String {
    let mut out = String::from("This has landed.\n\nWhat landed:\n");
    for line in &l.what {
        out.push_str(&format!("- {}\n", sanitize(line)));
    }
    out.push_str(&format!("\nCommit: {}\n{}\n\nNot tried: ", l.commit, l.released));
    if l.untried.is_empty() {
        out.push_str("nothing was reported as untried.");
    } else {
        for line in &l.untried {
            out.push_str(&format!("\n- {line}"));
        }
    }
    out
}

fn done_key(issue: Id, landing: &str) -> String {
    format!("gh_landed_{issue}_{landing}")
}

pub fn skip(store: &Store, issue: Id, landing: &str) {
    let _ = store.set_setting(&done_key(issue, landing), "old");
}

pub fn comment(store: &Store, issue: Id, landing: &Landing) {
    let Ok(i) = store.issue(issue) else { return };
    let Some(number) = i.external_number.filter(|_| i.source == IssueSource::Github) else { return };
    if !ships(store, i.project_id) {
        return;
    }
    let _ = store.mark_landed(issue);
    let key = done_key(issue, &landing.key);
    if store.setting(&key).ok().flatten().is_some() {
        return;
    }
    let ask = Ask {
        project: i.project_id,
        kind: "comment".into(),
        number,
        text: text(landing),
        params: serde_json::json!({"issue_id": issue, "commit": landing.commit}),
        asked_by: super::flow::BOT_AUTHOR.into(),
        trusted: super::flow::trusted_target(store, &i),
    };
    let close = Ask {
        kind: "issue_state".into(),
        text: String::new(),
        params: serde_json::json!({"state": "closed", "reason": "completed", "issue_id": issue}),
        ..ask.clone()
    };
    match post(store, ask).and_then(|row| post(store, close).map(|_| row)) {
        Ok(row) => {
            let _ = store.set_setting(&key, &row.to_string());
        }
        Err(e) => {
            let _ = store.log_autopilot(Some(i.project_id), Some(issue), &format!("the comment for GitHub #{number} could not be queued: {e}"));
        }
    }
}

fn post(store: &Store, ask: Ask) -> Result<Id, String> {
    let (row, status) = outbox::propose(store, ask)?;
    if status == "proposed" {
        outbox::approve(store, row, None, APPROVER)?;
    } else if status == "approved" {
        store.outbox_set_approver(row, APPROVER).map_err(|e| e.0)?;
    }
    Ok(row)
}
