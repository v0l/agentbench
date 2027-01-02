use crate::store::{Closing, NewLogItem, OpenItem, Store};
use agentbench_core::supervisor_log::{LOG_CLIP, LOG_DAYS_DEFAULT, LOG_DAYS_SETTING, clip_chars, first_sentence};
use agentbench_core::{Entry, IssueState, SessionId};
use serde_json::Value;
use std::path::Path;

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;

pub const MAX_NUDGES: u32 = 3;
const PENDING_AFTER_MS: i64 = 60_000;
const CLIP: usize = 160;

fn nudges_key(session: SessionId) -> String {
    format!("open_nudges_{session}")
}

fn kind_of(source: &str) -> &str {
    match source.split_whitespace().next().unwrap_or(source) {
        "main_checkout" => "main_dirty",
        other => other,
    }
}

fn is_tracked(kind: &str) -> bool {
    matches!(kind, CHILD | "judge" | "check_in" | "watch" | "groom" | "idle" | "judge_issues" | "main_dirty" | "question" | "user")
}

fn clip(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    match line.char_indices().nth(CLIP) {
        Some((at, _)) => format!("{}...", &line[..at]),
        None => line.to_string(),
    }
}

fn short(text: &str) -> String {
    clip_chars(text.trim(), LOG_CLIP).0
}

pub fn delivered(store: &Store, supervisor: SessionId, source: &str, worker: Option<SessionId>, text: &str) {
    let kind = kind_of(source);
    if kind == crate::groom::SOURCE {
        return;
    }
    if matches!(kind, "question" | "judge") && worker.is_some_and(|w| user_owns(store, supervisor, w, None)) {
        return;
    }
    if kind == "judge"
        && worker
            .and_then(|w| store.session(w).ok())
            .is_some_and(|s| crate::autopilot::human_ahead_of_supervisor(store, &s))
    {
        return;
    }
    let tracked = is_tracked(kind);
    let target = worker.map(|w| w.to_string());
    if matches!(kind, "watch" | "judge") && target.is_some() {
        close_where(store, supervisor, &Closing::new("superseded").outcome(NEWER_STATE_OUTCOME), |i| {
            i.kind == "watch" && i.target == target
        });
    }
    let already = tracked
        && store.open_items(supervisor).unwrap_or_default().iter().any(|i| {
            i.kind == kind && i.target == target && (kind != "user" && i.text == clip(text) || kind == "judge")
        });
    if already {
        if kind == "judge" {
            let stale: Vec<OpenItem> = store
                .open_items(supervisor)
                .unwrap_or_default()
                .into_iter()
                .filter(|i| i.kind == kind && i.target == target)
                .collect();
            close_items(store, &stale, &Closing::new("superseded").outcome("a newer judge request replaced this one"));
        } else {
            return;
        }
    }
    let log_id = log_arrival(store, supervisor, source, kind, worker, text, tracked);
    if !tracked {
        return;
    }
    let head = (kind == "judge")
        .then(|| worker.and_then(|w| store.session(w).ok()).and_then(|s| crate::autopilot::head_of(store, &s)))
        .flatten();
    let _ = store.add_open_item(supervisor, kind, target.as_deref(), head.as_deref(), &clip(text), log_id);
}

const NEWER_STATE_OUTCOME: &str = "a newer notice about that session replaced this one";

pub fn idle_delivered(store: &Store, supervisor: SessionId, projects: &[(agentbench_core::Id, String)]) {
    prune(store);
    for (id, name) in projects {
        let target = id.to_string();
        close_where(store, supervisor, &Closing::new("superseded").outcome("a newer idle message replaced this one"), |i| {
            i.kind == crate::groom::SOURCE && i.target.as_deref() == Some(target.as_str())
        });
        let line = format!("{name} is idle: promote, scope or pause it");
        let item = NewLogItem {
            supervisor: Some(supervisor),
            kind: crate::groom::SOURCE,
            asker: "autopilot",
            project_id: Some(*id),
            question: &line,
            needs_answer: true,
            ..Default::default()
        };
        let log_id = store.add_log(&item).ok();
        let _ = store.add_open_item(supervisor, crate::groom::SOURCE, Some(&target), None, &line, log_id);
    }
}

fn close_idle(store: &Store, supervisor: SessionId, closing: &Closing, project: Option<agentbench_core::Id>) {
    let Some(project) = project else { return };
    let target = project.to_string();
    close_where(store, supervisor, closing, |i| i.kind == crate::groom::SOURCE && i.target.as_deref() == Some(target.as_str()));
}

fn named_project(store: &Store, args: &Value) -> Option<agentbench_core::Id> {
    let v = args.get("project")?;
    let projects = store.projects().ok()?;
    match v {
        Value::Number(n) => n.as_i64().filter(|id| projects.iter().any(|p| p.id == *id)),
        Value::String(s) => {
            let s = s.trim();
            s.parse::<agentbench_core::Id>()
                .ok()
                .filter(|id| projects.iter().any(|p| p.id == *id))
                .or_else(|| projects.iter().find(|p| p.name.eq_ignore_ascii_case(s)).map(|p| p.id))
        }
        _ => None,
    }
}

fn log_arrival(
    store: &Store,
    supervisor: SessionId,
    source: &str,
    kind: &str,
    worker: Option<SessionId>,
    text: &str,
    needs_answer: bool,
) -> Option<agentbench_core::Id> {
    prune(store);
    let asking = worker.and_then(|w| store.session(w).ok());
    let named = source.split_once(' ').map(|(_, name)| name.trim()).filter(|n| !n.is_empty());
    let project_id = asking.as_ref().map(|s| s.project_id).or_else(|| {
        named.and_then(|n| store.projects().ok()?.into_iter().find(|p| p.name == n).map(|p| p.id))
    });
    let asker = match (kind, &asking) {
        ("user", _) => "user".to_string(),
        (_, Some(s)) => s.id.to_string(),
        _ => "autopilot".to_string(),
    };
    let item = NewLogItem {
        supervisor: Some(supervisor),
        kind,
        asker: &asker,
        asker_title: asking.as_ref().map(|s| s.title.as_str()).unwrap_or_default(),
        session: worker,
        project_id,
        issue_id: asking.as_ref().and_then(|s| s.issue_id),
        question: text.trim(),
        needs_answer,
    };
    store.add_log(&item).ok()
}

pub fn log_days(store: &Store) -> i64 {
    store
        .setting(LOG_DAYS_SETTING)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(LOG_DAYS_DEFAULT)
}

fn prune(store: &Store) {
    let days = log_days(store);
    if days > 0 {
        let _ = store.prune_log(crate::store::now() - days * 86_400_000);
    }
}

fn close_items(store: &Store, items: &[OpenItem], closing: &Closing) {
    if items.is_empty() {
        return;
    }
    for item in items {
        if let Some(log) = item.log_id {
            let _ = store.close_log(log, closing);
        }
    }
    let ids: Vec<_> = items.iter().map(|i| i.id).collect();
    let _ = store.close_open_items(&ids);
}

pub fn duplicate_judge(store: &Store, worker: SessionId) -> bool {
    match store.session(worker) {
        Ok(s) => crate::autopilot::already_judged(store, &s) || crate::autopilot::human_ahead_of_supervisor(store, &s),
        Err(e) if e.is_missing() => true,
        Err(e) => {
            let _ = store.log_autopilot(None, None, &format!("could not read session {worker} to check a judge request: {e}"));
            false
        }
    }
}

fn sweep_judged_judges(store: &Store, supervisor: SessionId) {
    let judged: Vec<OpenItem> = store
        .open_items(supervisor)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.kind == "judge")
        .filter(|i| {
            i.target
                .as_deref()
                .and_then(|t| t.parse::<SessionId>().ok())
                .is_some_and(|w| {
                    store
                        .session(w)
                        .is_ok_and(|s| crate::autopilot::already_judged(store, &s) && judged_head(store, &s, i.head.as_deref()))
                })
        })
        .collect();
    if !judged.is_empty() {
        let _ = store.log_autopilot(None, None, "dropped judge items for a head that was already judged");
    }
    close_items(store, &judged, &Closing::new("judged").outcome(JUDGED_HEAD_OUTCOME));
}

const JUDGED_HEAD_OUTCOME: &str = "that head was already judged; a new turn ends with a new judge request";

fn judged_head(store: &Store, session: &agentbench_core::Session, item_head: Option<&str>) -> bool {
    let Some(head) = item_head.filter(|h| !h.is_empty()) else { return true };
    crate::autopilot::head_of(store, session).as_deref() == Some(head)
}

fn close_where(store: &Store, supervisor: SessionId, closing: &Closing, pick: impl Fn(&OpenItem) -> bool) {
    let items: Vec<OpenItem> =
        store.open_items(supervisor).unwrap_or_default().into_iter().filter(|i| pick(i)).collect();
    close_items(store, &items, closing);
}

fn arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).map(str::trim).unwrap_or_default()
}

pub fn closing_for(tool: &str, args: &Value, out: &Value) -> Closing {
    let summary = arg(args, "answer_summary");
    let mut c = match tool {
        "judge_session" => {
            let mut outcome = arg(args, "reason").to_string();
            let followup = arg(args, "followup");
            if !followup.is_empty() {
                outcome = format!("{outcome}. Followup: {followup}");
            }
            Closing::new(tool).detail(arg(args, "verdict")).outcome(short(&outcome))
        }
        "check_in" => Closing::new(tool).detail(arg(args, "action").to_lowercase()).outcome(short(arg(args, "text"))),
        "answer_session" => Closing::new(tool).outcome(short(arg(args, "answer"))),
        "escalate_question" => Closing::new(tool).outcome(short(arg(args, "recommendation"))),
        "file_issue" => {
            let n = out.get("filed").and_then(Value::as_i64);
            let mut c = Closing::new(tool)
                .detail(n.map(|n| format!("#{n}")).unwrap_or_default())
                .outcome(short(arg(args, "title")));
            c.issue_id = n;
            c
        }
        "start_session" => {
            let id = out.get("session").and_then(Value::as_str).unwrap_or_default();
            let title = out.get("title").and_then(Value::as_str).unwrap_or_default();
            let mut c = Closing::new(tool).detail(id.chars().take(8).collect::<String>()).outcome(short(title));
            c.issue_id = args.get("issue").and_then(Value::as_i64);
            c
        }
        "groom_done" => Closing::new(tool).outcome(short(arg(args, "summary"))),
        "pause_project" => Closing::new(tool).outcome(short(arg(args, "reason"))),
        "judge_issue" => Closing::new(tool).outcome(short(arg(args, "reason"))),
        "main_checkout" => Closing::new(tool).detail(arg(args, "action")).outcome(short(arg(args, "message"))),
        other => Closing::new(other),
    };
    if !summary.is_empty() {
        c.outcome = short(summary);
    }
    c
}

const ASK: &str = "user_ask";

pub(crate) fn supervisor_of(store: &Store) -> Option<SessionId> {
    let p = store.supervisor_project().ok().flatten()?;
    store.sessions().ok()?.into_iter().filter(|s| s.project_id == p.id).min_by_key(|s| s.created_at).map(|s| s.id)
}

pub fn open_asks(store: &Store, issue: agentbench_core::Id) -> Vec<agentbench_core::LogItem> {
    store.log_for_issue(ASK, issue).unwrap_or_default().into_iter().filter(|i| i.open()).collect()
}

pub fn waiting_on_user(store: &Store) -> std::collections::HashSet<agentbench_core::Id> {
    let q = agentbench_core::LogQuery {
        kind: Some(ASK.into()),
        state: Some("open".into()),
        limit: Some(agentbench_core::supervisor_log::LOG_PAGE_MAX),
        ..Default::default()
    };
    store.log_items(&q).map(|l| l.items.into_iter().filter_map(|i| i.issue_id).collect()).unwrap_or_default()
}

pub fn ask_user(store: &Store, issue: agentbench_core::Id, question: &str, asker: Option<SessionId>) -> bool {
    let question = question.trim();
    let Ok(i) = store.issue(issue) else { return false };
    if question.is_empty() || open_asks(store, issue).iter().any(|a| a.question == question) {
        return false;
    }
    let supervisor = supervisor_of(store);
    let asking = asker.and_then(|s| store.session(s).ok());
    let asker_id = asking.as_ref().map(|s| s.id.to_string()).unwrap_or_else(|| "autopilot".into());
    let item = NewLogItem {
        supervisor,
        kind: ASK,
        asker: &asker_id,
        asker_title: asking.as_ref().map(|s| s.title.as_str()).unwrap_or_default(),
        session: asker,
        project_id: Some(i.project_id),
        issue_id: Some(issue),
        question,
        needs_answer: true,
    };
    let Ok(log_id) = store.add_log(&item) else { return false };
    if let Some(sup) = supervisor {
        let line = format!("#{issue}: {question}");
        let _ = store.add_open_item(sup, ASK, Some(&issue.to_string()), None, &clip(&line), Some(log_id));
        let _ = store.add_message(
            sup,
            &Entry::Notice { text: format!("#{issue} {} needs you: {}", clip(&i.title), clip(question)) },
        );
    }
    true
}

pub fn close_asks(store: &Store, issue: agentbench_core::Id, open: &[agentbench_core::LogItem], closing: &Closing) {
    for a in open {
        let _ = store.close_log(a.id, closing);
    }
    let items = store.open_items_targeting(ASK, &issue.to_string()).unwrap_or_default();
    let ids: Vec<_> = items.iter().map(|i| i.id).collect();
    let _ = store.close_open_items(&ids);
}

pub fn settle_asks(store: &Store, issue: agentbench_core::Id, closing: &Closing) -> usize {
    let open = open_asks(store, issue);
    close_asks(store, issue, &open, closing);
    open.len()
}

pub fn answered(store: &Store, issue: agentbench_core::Id, answer: &str) -> usize {
    let mut closing = Closing::new("answered").outcome(short(answer));
    closing.reply = answer.trim().to_string();
    let n = settle_asks(store, issue, &closing);
    if n > 0 && store.issue(issue).is_ok_and(|i| crate::judging::unset(&i)) {
        let _ = store.set_judge_mark(issue, "", 0);
    }
    n
}

pub fn asks_text(store: &Store, issue: agentbench_core::Id) -> String {
    let asks = store.log_for_issue(ASK, issue).unwrap_or_default();
    if asks.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nQuestions put to the user about this issue, and their answers:\n");
    for a in &asks {
        out.push_str(&format!("- Asked: {}\n", a.question.trim()));
        let said = if a.reply.trim().is_empty() { a.outcome.trim() } else { a.reply.trim() };
        match (a.open(), said.is_empty()) {
            (true, _) => out.push_str("  Answer: none yet.\n"),
            (false, true) => out.push_str(&format!("  Closed: {}\n", a.answer())),
            (false, false) => out.push_str(&format!("  Answer: {said}\n")),
        }
    }
    out
}

fn sweep_asks(store: &Store, supervisor: SessionId) {
    let done: Vec<agentbench_core::Id> = store
        .open_items(supervisor)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.kind == ASK)
        .filter_map(|i| i.target?.parse().ok())
        .filter(|id| store.issue(*id).map_or(true, |i| i.state == IssueState::Done))
        .collect();
    for id in done {
        settle_asks(store, id, &Closing::new("settled").outcome("the issue is done"));
    }
}

pub fn worker_resumed(store: &Store, worker: SessionId) {
    let target = worker.to_string();
    let mut stale = store.open_items_targeting("judge", &target).unwrap_or_default();
    stale.extend(store.open_items_targeting("watch", &target).unwrap_or_default());
    close_items(store, &stale, &Closing::new("resumed").outcome(RESUMED_OUTCOME));
}

const RESUMED_OUTCOME: &str = "worker resumed, judge on next turn end";

pub fn rewound(store: &Store, supervisor: SessionId, at: i64, typed: &[String]) {
    let mut removed: Vec<String> = typed.iter().map(|t| clip(if t.is_empty() { "(files)" } else { t })).collect();
    let mut open = store.open_items(supervisor).unwrap_or_default();
    open.reverse();
    let stale: Vec<OpenItem> = open
        .into_iter()
        .filter(|i| {
            let queued = (i.kind == "user").then(|| removed.iter().position(|t| *t == i.text)).flatten();
            if let Some(at) = queued {
                removed.remove(at);
            }
            queued.is_some() || i.delivered_at > at
        })
        .collect();
    close_items(store, &stale, &Closing::new("rewound").outcome(REWOUND_OUTCOME));
}

pub fn cleared(store: &Store, supervisor: SessionId) {
    close_where(store, supervisor, &Closing::new("cleared").outcome("the chat was cleared"), |i| i.kind == "user");
}

const REWOUND_OUTCOME: &str = "the chat was rewound past this item";

pub fn closed_by(store: &Store, tool: &str, args: &Value, supervisor: SessionId, out: &Value) {
    let target = args.get("id").and_then(Value::as_str).map(|s| s.trim().to_string());
    let closing = closing_for(tool, args, out);
    let on = |kinds: &'static [&'static str]| {
        close_where(store, supervisor, &closing, |i| {
            kinds.contains(&i.kind.as_str()) && target.as_ref().is_some_and(|t| i.target.as_ref() == Some(t))
        })
    };
    match tool {
        "judge_session" => {
            if args.get("defer_until").is_some_and(|v| v.is_string() || v.is_number()) {
                return;
            }
            on(&["judge", "watch"]);
        }
        "check_in" => {
            on(&["check_in"]);
            sweep_judged_judges(store, supervisor);
            let running = target
                .as_ref()
                .and_then(|t| t.parse::<SessionId>().ok())
                .and_then(|id| store.session(id).ok())
                .is_some_and(|s| s.status == agentbench_core::SessionStatus::Running);
            if running {
                on(&["judge"]);
            }
        }
        "answer_session" | "escalate_question" => on(&["question"]),
        "unwatch_session" | "read_session" => on(&["watch"]),
        "file_issue" | "start_session" => {
            let oldest = store.open_items(supervisor).unwrap_or_default().into_iter().find(|i| i.kind == "user");
            if let Some(item) = oldest {
                close_items(store, &[item], &closing);
            }
            let project = match tool {
                "file_issue" => out.get("filed").and_then(Value::as_i64).and_then(|n| store.issue(n).ok()).map(|i| i.project_id),
                _ => out
                    .get("session")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<SessionId>().ok())
                    .and_then(|s| store.session(s).ok())
                    .map(|s| s.project_id),
            };
            close_idle(store, supervisor, &closing, project.or_else(|| named_project(store, args)));
            if let Some(project) = project.or_else(|| named_project(store, args)) {
                close_where(store, supervisor, &closing, |i| {
                    i.kind == "main_dirty" && item_project(store, i) == Some(project)
                });
            }
        }
        "groom_done" => {
            close_where(store, supervisor, &closing, |i| i.kind == "groom");
            close_idle(store, supervisor, &closing, named_project(store, args));
            for project in args.get("projects").and_then(Value::as_array).into_iter().flatten() {
                close_idle(store, supervisor, &closing, named_project(store, &serde_json::json!({ "project": project })));
            }
        }
        "pause_project" => close_idle(store, supervisor, &closing, named_project(store, args)),
        "judge_issue" if crate::judging::all_answered(store) => {
            close_where(store, supervisor, &closing, |i| i.kind == "judge_issues")
        }
        "main_checkout" => close_where(store, supervisor, &closing, |i| i.kind == "main_dirty"),
        "comment_on_issue" => {
            if let (Some(issue), body) = (args.get("id").and_then(Value::as_i64), arg(args, "body"))
                && !body.is_empty()
            {
                answered(store, issue, body);
            }
        }
        _ => {}
    }
}

fn target_settled(store: &Store, target: SessionId, kind: &str) -> bool {
    let Ok(session) = store.session(target) else { return true };
    if session.issue_id.is_some_and(|i| store.issue(i).is_ok_and(|i| i.state == IssueState::Done)) {
        return true;
    }
    if !matches!(kind, "judge" | "main_dirty") {
        return false;
    }
    let (Ok(tree), Ok(project)) = (store.worktree(session.worktree_id), store.project(session.project_id)) else {
        return false;
    };
    let Some(branch) = tree.branch.as_deref().filter(|_| !tree.main) else { return false };
    crate::git::landed(Path::new(&project.path), branch, project.default_branch.as_deref())
}

fn settled_why(store: &Store, target: SessionId) -> &'static str {
    match store.session(target) {
        Err(_) => "the session is gone",
        Ok(s) if s.issue_id.is_some_and(|i| store.issue(i).is_ok_and(|i| i.state == IssueState::Done)) => {
            "the issue is done"
        }
        Ok(_) => "the branch is merged",
    }
}

pub fn refusal_is_structural(why: &str) -> bool {
    const STRUCTURAL: [&str; 4] = ["not one of yours", "they are driving it", "not found", "is not a session id"];
    STRUCTURAL.iter().any(|s| why.contains(s))
}

pub fn refused(store: &Store, supervisor: SessionId, target: SessionId, why: &str) {
    if !refusal_is_structural(why) {
        return;
    }
    let id = target.to_string();
    close_where(
        store,
        supervisor,
        &Closing::new("refused").outcome("the tool refused: the session is not the supervisor's to steer"),
        |i| matches!(i.kind.as_str(), "question" | "judge" | "check_in") && i.target.as_deref() == Some(id.as_str()),
    );
}

fn user_owns(store: &Store, supervisor: SessionId, worker: SessionId, since: Option<i64>) -> bool {
    let Ok(session) = store.session(worker) else { return false };
    if session.parent != Some(supervisor) {
        return true;
    }
    since.is_some_and(|at| crate::autopilot::human_wrote_after(store, &session, at))
}

fn item_project(store: &Store, item: &OpenItem) -> Option<agentbench_core::Id> {
    let session: SessionId = item.target.as_deref()?.parse().ok()?;
    store.session(session).ok().map(|s| s.project_id)
}

fn main_dirty_is_users(store: &Store, supervisor: SessionId, blocked: SessionId, at: i64) -> bool {
    if user_owns(store, supervisor, blocked, Some(at)) {
        return true;
    }
    let Ok(session) = store.session(blocked) else { return false };
    let owners = crate::maindirty::owners(store, session.project_id, Some(&session), crate::store::now());
    !owners.is_empty() && owners.iter().all(|s| user_owns(store, supervisor, s.id, Some(at)))
}

fn sweep_user_owned(store: &Store, supervisor: SessionId) {
    let owned: Vec<OpenItem> = store
        .open_items(supervisor)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| {
            let Some(w) = i.target.as_deref().and_then(|t| t.parse::<SessionId>().ok()) else { return false };
            match i.kind.as_str() {
                "question" | "judge" => user_owns(store, supervisor, w, Some(i.delivered_at)),
                "main_dirty" => main_dirty_is_users(store, supervisor, w, i.delivered_at),
                _ => false,
            }
        })
        .collect();
    close_items(store, &owned, &Closing::new("user_owned").outcome(USER_OWNED_OUTCOME));
}

const USER_OWNED_OUTCOME: &str = "the user drives that session, so it is theirs to answer";

pub const CHILD: &str = "child";

pub fn child_stopped(store: &Store, parent: SessionId, child: SessionId, text: &str) {
    child_handled(store, parent, child);
    let _ = store.add_open_item(parent, CHILD, Some(&child.to_string()), None, &clip(text), None);
}

pub fn child_handled(store: &Store, parent: SessionId, child: SessionId) {
    let id = child.to_string();
    close_where(store, parent, &Closing::new("handled"), |i| i.kind == CHILD && i.target.as_deref() == Some(id.as_str()));
}

pub fn open_children(store: &Store, parent: SessionId) -> Vec<SessionId> {
    store
        .open_items(parent)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.kind == CHILD)
        .filter_map(|i| i.target?.parse().ok())
        .collect()
}

fn child_settled(store: &Store, parent: SessionId, child: SessionId) -> bool {
    let Ok(session) = store.session(child) else { return true };
    let asked_the_user = session.issue_id.is_some()
        && crate::autopilot::current_verdict(store, &session).is_some_and(|v| {
            [crate::autopilot::Verdict::WaitingOnUser, crate::autopilot::Verdict::Blocked].iter().any(|k| v.verdict == k.as_str())
        });
    session.parent != Some(parent)
        || session.status.busy()
        || asked_the_user
        || crate::autopilot::human_ahead_of_supervisor(store, &session)
}

fn sweep_children(store: &Store, parent: SessionId) {
    for child in open_children(store, parent) {
        if child_settled(store, parent, child) {
            child_handled(store, parent, child);
        }
    }
}

fn sweep_watches(store: &Store, supervisor: SessionId) {
    close_where(store, supervisor, &Closing::new("resumed").outcome("the session is running again"), |i| {
        watched_session(i).is_some_and(|w| {
            store.session(w).is_ok_and(|s| s.status == agentbench_core::SessionStatus::Running)
        })
    });
    close_where(store, supervisor, &Closing::new("judged").outcome("the session was judged after this notice"), |i| {
        watched_session(i).is_some_and(|w| {
            store.latest_verdict(w).ok().flatten().is_some_and(|v| v.created_at >= i.delivered_at)
        })
    });
}

fn watched_session(item: &OpenItem) -> Option<SessionId> {
    item.target.as_deref().filter(|_| item.kind == "watch")?.parse().ok()
}

pub fn sweep(store: &Store, supervisor: SessionId) {
    sweep_children(store, supervisor);
    sweep_watches(store, supervisor);
    sweep_user_owned(store, supervisor);
    sweep_asks(store, supervisor);
    let settled: Vec<(OpenItem, SessionId)> = store
        .open_items(supervisor)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.kind != "user" && i.kind != ASK && i.kind != CHILD)
        .filter_map(|i| {
            let t: SessionId = i.target.as_deref()?.parse().ok()?;
            target_settled(store, t, &i.kind).then_some((i, t))
        })
        .collect();
    for (item, target) in settled {
        close_items(store, &[item], &Closing::new("settled").outcome(settled_why(store, target)));
    }
}

fn deferred_waiting(store: &Store, item: &OpenItem) -> bool {
    let Some(until) = item.defer_until else { return false };
    store.session(until).is_ok_and(|s| s.status.busy())
}

fn visible_items(store: &Store, supervisor: SessionId) -> Vec<OpenItem> {
    store.open_items(supervisor).unwrap_or_default().into_iter().filter(|i| !deferred_waiting(store, i)).collect()
}

fn replies(store: &Store, supervisor: SessionId) -> Vec<(i64, String)> {
    let rows = store.messages(supervisor, 0).unwrap_or_default();
    agentbench_core::shown(&rows)
        .into_iter()
        .filter_map(|m| match m.entry {
            Entry::Assistant { text } => Some((m.created_at, text)),
            _ => None,
        })
        .collect()
}

fn reply_after(replies: &[(i64, String)], at: i64) -> Option<&str> {
    replies.iter().find(|(t, _)| *t >= at).map(|(_, text)| text.as_str())
}

pub fn close_replied(store: &Store, supervisor: SessionId) {
    let users: Vec<OpenItem> =
        store.open_items(supervisor).unwrap_or_default().into_iter().filter(|i| i.kind == "user").collect();
    let waiting = store.log_waiting_for_reply(supervisor).unwrap_or_default();
    if users.is_empty() && waiting.is_empty() {
        return;
    }
    let said = replies(store, supervisor);
    for u in users {
        if let Some(text) = reply_after(&said, u.delivered_at) {
            let closing = Closing { reply: short(text), ..Closing::new("replied").outcome(first_sentence(text)) };
            close_items(store, &[u], &closing);
        }
    }
    for (id, arrived) in waiting {
        if let Some(text) = reply_after(&said, arrived) {
            let _ = store.set_log_outcome(id, &first_sentence(text), &short(text));
        }
    }
}

fn waited(ms: i64) -> String {
    let minutes = (ms / 60_000).max(0);
    match minutes {
        0 => "under a minute".to_string(),
        1 => "1 minute".to_string(),
        n => format!("{n} minutes"),
    }
}

fn line(n: usize, item: &OpenItem, now: i64) -> String {
    let who = match item.kind.as_str() {
        "user" => "user message".to_string(),
        "idle" => format!("idle project {}", item.target.as_deref().unwrap_or_default()),
        kind => match &item.target {
            Some(t) => format!("{kind} for session {t}"),
            None => kind.to_string(),
        },
    };
    format!("{n}. {who}, waited {}: {}", waited(now - item.delivered_at), item.text)
}

pub fn pending_block(store: &Store, supervisor: SessionId, now: i64) -> String {
    sweep(store, supervisor);
    sweep_judged_judges(store, supervisor);
    close_replied(store, supervisor);
    let old: Vec<OpenItem> = visible_items(store, supervisor)
        .into_iter()
        .filter(|i| i.kind != ASK && now - i.delivered_at >= PENDING_AFTER_MS)
        .collect();
    if old.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = old.iter().enumerate().map(|(n, i)| line(n + 1, i, now)).collect();
    format!(
        "{}\nThese items reached you earlier and are still open, oldest first. Close each with its action before you end the turn.\n{}\n{}",
        agentbench_core::notice::PENDING_OPEN,
        lines.join("\n"),
        agentbench_core::notice::PENDING_CLOSE
    )
}

pub enum Hold {
    Nudge(String),
    GiveUp(Vec<String>),
    Clear,
}

pub const HOLD_SETTING: &str = "supervisor_hold_open_items";

fn holds(kind: &str) -> bool {
    matches!(kind, CHILD | "judge" | "check_in" | "main_dirty" | "question" | "user")
}

const CHILD_ACTIONS: &str = "For each child session give it more work (send_message), merge it (judge_session then merge_branch, which closes it) or close it (close_session).";

pub const TODO_CONTINUE: &str = agentbench_core::notice::TODO_CONTINUE;

fn todo_key(session: SessionId) -> String {
    format!("todo_nudged_{session}")
}

pub fn pending_todos(store: &Store, session: SessionId) -> Vec<String> {
    let rows = agentbench_core::shown(&store.messages(session, 0).unwrap_or_default());
    let cleared = |e: &Entry| matches!(e, Entry::Summary { text } if text.is_empty());
    let last = rows.into_iter().rev().take_while(|m| !cleared(&m.entry)).find_map(|m| match m.entry {
        Entry::Tool { name, input, .. } if matches!(name.as_str(), "todo_write" | "TodoWrite") => Some(input),
        _ => None,
    });
    let Some(input) = last else { return Vec::new() };
    agent_core::todo::items(&input)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.check != agent_core::todo::Check::Done)
        .map(|i| i.text)
        .collect()
}

pub fn todo_continuation(store: &Store, session: SessionId) -> Option<String> {
    let key = todo_key(session);
    let pending = pending_todos(store, session);
    if pending.is_empty() {
        let _ = store.set_setting(&key, "");
        return None;
    }
    let signature = pending.join("\n");
    if store.setting(&key).ok().flatten().as_deref() == Some(signature.as_str()) {
        return None;
    }
    let _ = store.set_setting(&key, &signature);
    let list: Vec<String> = pending.iter().map(|p| format!("- {p}")).collect();
    Some(format!("{TODO_CONTINUE}\n{}", list.join("\n")))
}

pub fn at_turn_end(store: &Store, supervisor: SessionId, now: i64) -> Hold {
    close_replied(store, supervisor);
    sweep(store, supervisor);
    sweep_judged_judges(store, supervisor);
    let off = store.setting(HOLD_SETTING).ok().flatten().is_some_and(|v| v == "0");
    let open: Vec<OpenItem> = visible_items(store, supervisor).into_iter().filter(|i| holds(&i.kind)).collect();
    let key = nudges_key(supervisor);
    if open.is_empty() || off {
        let _ = store.set_setting(&key, "0");
        return Hold::Clear;
    }
    let sent: u32 = store.setting(&key).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
    let lines: Vec<String> = open.iter().enumerate().map(|(n, i)| line(n + 1, i, now)).collect();
    if sent >= MAX_NUDGES {
        let _ = store.set_setting(&key, "0");
        close_items(store, &open, &Closing::new("stale").outcome(format!("still open after {MAX_NUDGES} reminders")));
        return Hold::GiveUp(lines);
    }
    let _ = store.set_setting(&key, &(sent + 1).to_string());
    let children = open.iter().filter(|i| i.kind == CHILD).count();
    let how = if children == open.len() {
        CHILD_ACTIONS.to_string()
    } else {
        let children = if children > 0 { format!(" {CHILD_ACTIONS}") } else { String::new() };
        format!("Close each one by calling one of: judge_session, check_in, answer_session, escalate_question, file_issue or start_session (each closes the oldest user ask), or by replying. A comment on an issue (comment_on_issue) or update_issue does not close an ask. Or write what blocks it into a tracker issue, then end the turn.{children}")
    };
    Hold::Nudge(format!("{}{} open items:\n{}\n{how}", agentbench_core::notice::STILL_OPEN, open.len(), lines.join("\n")))
}
