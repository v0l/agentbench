use std::path::Path;

use agentbench_core::{Automation, Id, Issue, IssueState, MergePhase, Merging, Session, SessionId, SessionStatus};
use serde_json::{Value, json};

use crate::store::{Store, now};

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    #[serde(flatten)]
    state: Merging,
    head: Option<String>,
}

fn key(session: SessionId) -> String {
    format!("merging/{session}")
}

fn record(store: &Store, session: SessionId) -> Option<Record> {
    store.setting(&key(session)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

fn save(store: &Store, session: SessionId, text: String) {
    if let Err(e) = store.set_setting(&key(session), &text).and_then(|()| store.touch_session(session)) {
        tracing::error!("the merge state of {session} could not be saved: {}", e.0);
    }
}

fn set(store: &Store, session: &Session, phase: MergePhase, why: Option<String>) {
    let head = crate::autopilot::head_of(store, session);
    let held = record(store, session.id).filter(|r| r.state.phase == phase && r.head == head);
    if held.as_ref().is_some_and(|r| r.state.why == why) {
        return;
    }
    let since = held.map_or_else(now, |r| r.state.since);
    tracing::info!("session {} merge gate: {phase:?}", session.id);
    match serde_json::to_string(&Record { state: Merging { phase, since, why }, head }) {
        Ok(text) => save(store, session.id, text),
        Err(e) => tracing::error!("the merge state of {} could not be written: {e}", session.id),
    }
}

pub(crate) fn enter(store: &Store, session: &Session, phase: MergePhase) {
    set(store, session, phase, None);
    if phase == MergePhase::Merging {
        crate::branches::merge_problem(store, session, "a merge started and has not finished", true);
    }
}

pub(crate) fn failed(store: &Store, session: &Session, why: &str) {
    set(store, session, MergePhase::Failed, Some(why.chars().take(600).collect()));
}

pub(crate) fn abandon(store: &Store, session: SessionId, why: &str) {
    if record(store, session).is_some_and(|r| r.state.phase != MergePhase::Failed)
        && let Ok(session) = store.session(session)
    {
        failed(store, &session, why);
        crate::branches::merge_problem(store, &session, &format!("merge failed: {why}"), false);
    }
}

pub(crate) fn clear(store: &Store, session: SessionId) {
    if record(store, session).is_some() {
        save(store, session, String::new());
    }
}

fn to_be_shipped(store: &Store, session: &Session) -> bool {
    crate::autopilot::level(store, session.project_id) >= Automation::Ship
        && store
            .latest_verdict(session.id)
            .ok()
            .flatten()
            .is_some_and(|v| !v.no_ship && v.verdict == crate::autopilot::Verdict::ConcludedPass.as_str())
}

fn cited(text: &str) -> std::collections::BTreeSet<Id> {
    text.split('#').skip(1).filter_map(|rest| rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()).collect()
}

pub(crate) fn unshipped_cited(store: &Store, issue: &Issue) -> Vec<Id> {
    cited(&format!("{}\n{}", issue.title, issue.body))
        .into_iter()
        .filter(|n| *n != issue.id && still_to_be_merged(store, issue.project_id, *n))
        .collect()
}

fn still_to_be_merged(store: &Store, project: Id, issue: Id) -> bool {
    if !store.issue(issue).is_ok_and(|i| i.project_id == project && i.state != IssueState::Done) {
        return false;
    }
    let Ok(project) = store.project(project) else { return false };
    store.sessions().unwrap_or_default().iter().filter(|s| s.issue_id == Some(issue) && to_be_shipped(store, s)).any(|s| {
        crate::autopilot::head_of(store, s).is_some_and(|head| !crate::git::landed(Path::new(&project.path), &head, project.default_branch.as_deref()))
    })
}

pub(crate) fn shown(store: &Store, session: &Session) -> Option<Merging> {
    if session.status != SessionStatus::Idle {
        return None;
    }
    let found = record(store, session.id)?;
    if found.state.phase != MergePhase::Failed && !crate::pendingmerge::waiting(store, session.id) && !to_be_shipped(store, session) {
        return None;
    }
    (found.head == crate::autopilot::head_of(store, session)).then_some(found.state)
}

pub(crate) fn mark(store: &Store, session: &Session, mut row: Value) -> Value {
    if let Some(m) = shown(store, session) {
        if m.phase != MergePhase::Failed {
            row["status"] = json!("merging");
        }
        row["merge"] = json!(m.label(now()));
    }
    row
}
