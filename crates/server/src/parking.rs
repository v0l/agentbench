use crate::runner::{Origin, Runner};
use crate::store::{Result, Store};
use agentbench_core::{Id, IssuePatch, IssueState};

pub const LABELS: [&str; 7] = ["needs-user", "needs-hardware", "needs-gpu", "needs-spark", "needs-both-gpus", "blocked", "parked"];
pub const REFUSAL: &str = "the autopilot cannot take an issue with this label; leave it open and ask the user in chat";
const MIGRATED: &str = "parking_labels_stripped";

pub const WAITING_GPU: &str = "waiting-gpu";

pub fn is_waiting_gpu(label: &str) -> bool {
    label.trim().eq_ignore_ascii_case(WAITING_GPU)
}

pub fn has_waiting_gpu(labels: &[String]) -> bool {
    labels.iter().any(|l| is_waiting_gpu(l))
}

pub fn is_gate(labels: &[String]) -> bool {
    labels.iter().any(|l| l.trim().eq_ignore_ascii_case("gate"))
}

pub fn needs_gpu_window(title: &str, body: &str, labels: &[String]) -> bool {
    let said = |t: &str| {
        let t = t.to_lowercase();
        t.contains("gpu window") || t.contains("needs the gpus") || t.contains("needs a gpu")
    };
    said(title) || said(body) || labels.iter().any(|l| said(l))
}

pub fn is_parking(label: &str) -> bool {
    LABELS.iter().any(|l| l.eq_ignore_ascii_case(label.trim()))
}

pub fn refuse(labels: &[String]) -> std::result::Result<(), String> {
    match labels.iter().find(|l| is_parking(l)) {
        Some(l) => Err(format!("`{}`: {REFUSAL}", l.trim())),
        None => Ok(()),
    }
}

pub struct Stripped {
    pub id: Id,
    pub project: String,
    pub title: String,
    pub labels: Vec<String>,
}

pub fn strip(store: &Store) -> Result<Vec<Stripped>> {
    let names: std::collections::HashMap<Id, String> = store.projects()?.into_iter().map(|p| (p.id, p.name)).collect();
    let mut out = Vec::new();
    for i in store.issues()? {
        if i.state == IssueState::Done {
            continue;
        }
        let (gone, kept): (Vec<String>, Vec<String>) = i.labels.iter().cloned().partition(|l| is_parking(l));
        if gone.is_empty() {
            continue;
        }
        store.update_issue(i.id, &IssuePatch { labels: Some(kept), ..Default::default() })?;
        out.push(Stripped { id: i.id, project: names.get(&i.project_id).cloned().unwrap_or_default(), title: i.title, labels: gone });
    }
    out.sort_by_key(|s| s.id);
    Ok(out)
}

pub fn message(stripped: &[Stripped]) -> String {
    let mut out = format!(
        "One-time change: issues can no longer carry parking labels ({}), so the autopilot can take every open issue. \
         I removed them from {} open issue{} and closed none:\n",
        LABELS.join(", "),
        stripped.len(),
        if stripped.len() == 1 { "" } else { "s" }
    );
    for s in stripped {
        out.push_str(&format!("- #{} in {}: {} (was {})\n", s.id, s.project, s.title.trim(), s.labels.join(", ")));
    }
    out.push_str(
        "Queue each one with a goal, or if one needs a decision from the user, ask them in chat and write the answer on the issue with comment_on_issue.",
    );
    out
}

pub fn migrate(runner: &Runner) -> Result<usize> {
    let store = runner.store();
    if store.setting(MIGRATED)?.is_some() {
        return Ok(0);
    }
    let Some(sup) = runner.supervisor_session() else { return Ok(0) };
    let stripped = strip(store)?;
    store.set_setting(MIGRATED, "1")?;
    if !stripped.is_empty() {
        runner.tell(&sup, &message(&stripped), Origin::new("autopilot", None))?;
    }
    Ok(stripped.len())
}
