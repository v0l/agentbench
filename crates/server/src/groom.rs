use crate::autopilot::{self, Autopilot, clip, number};
use crate::runner::Origin;
use crate::store::{Store, StoreError, Worker};
use agentbench_core::{Id, Issue, IssueState, Project, SessionStatus, Vision, span};
use sha2::{Digest, Sha256};
use std::path::Path;

const BACKLOG_SHOWN: usize = 40;
const DONE_SHOWN: usize = 10;
const BODY_CHARS: usize = 200;
pub const SOURCE: &str = "idle";
pub(crate) const IDLE_MINUTES: &str = "autopilot_idle_minutes";
pub const DEFAULT_IDLE_MINUTES: u64 = 60;

pub(crate) fn groom_on(store: &Store) -> bool {
    store.setting(autopilot::GROOM).ok().flatten().as_deref() != Some("0")
}

pub(crate) fn groom_hours(store: &Store) -> u64 {
    number(store, autopilot::GROOM_HOURS, autopilot::DEFAULT_GROOM_HOURS)
}

pub(crate) fn idle_minutes(store: &Store) -> u64 {
    number(store, IDLE_MINUTES, DEFAULT_IDLE_MINUTES).max(1)
}

fn since_key(project: Id) -> String {
    format!("idle_since_{project}")
}

fn told_key(project: Id) -> String {
    format!("idle_told_{project}")
}

pub fn idle_since(store: &Store, project: Id) -> Option<i64> {
    store.setting(&since_key(project)).ok().flatten().and_then(|v| v.trim().parse().ok())
}

fn groomed_key(project: Id) -> String {
    format!("idle_groomed_{project}")
}

fn fingerprint(store: &Store, project: &Project, issues: &[Issue]) -> String {
    let path = Path::new(&project.path);
    let commit = crate::git::default_branch(path, project.default_branch.as_deref()).and_then(|b| crate::gitfs::branch_sha(path, &b));
    let issues: Vec<(Id, &str, i64)> =
        issues.iter().filter(|i| i.project_id == project.id).map(|i| (i.id, i.state.as_str(), i.updated_at)).collect();
    let vision = store.vision(project.id).ok().flatten().map(|v| v.body);
    let pulls: Vec<_> = store
        .pull_requests(project.id)
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let checks: Vec<_> = p.checks.into_iter().map(|c| (c.name, c.status, c.conclusion)).collect();
            (p.number, p.state, p.head_sha, checks)
        })
        .collect();
    let seen = serde_json::json!([commit, issues, vision, pulls]).to_string();
    format!("{:x}", Sha256::digest(seen.as_bytes()))
}

fn unchanged_since_groomed(store: &Store, project: &Project, issues: &[Issue]) -> bool {
    store.setting(&groomed_key(project.id)).ok().flatten().is_some_and(|seen| seen == fingerprint(store, project, issues))
}

pub(crate) fn forget_groomed(store: &Store, project: Id) -> Result<(), StoreError> {
    store.delete_setting(&groomed_key(project))
}

fn in_flight(workers: &[Worker], issues: &[Issue], sessions: &[agentbench_core::Session]) -> Vec<Id> {
    let live = |s: &agentbench_core::Session| matches!(s.status, SessionStatus::Running | SessionStatus::Waiting | SessionStatus::Idle);
    workers
        .iter()
        .filter(|w| w.reworks > 0 || matches!(w.state.as_str(), "working" | "asking"))
        .filter(|w| sessions.iter().any(|s| s.id == w.session && live(s)))
        .filter(|w| issues.iter().any(|i| i.id == w.issue && matches!(i.state, IssueState::Doing | IssueState::Review)))
        .map(|w| w.issue)
        .collect()
}

fn backlog_of(issues: &[Issue], project: Id) -> Vec<&Issue> {
    let mut backlog: Vec<&Issue> =
        issues.iter().filter(|i| i.project_id == project && i.state == IssueState::Backlog).collect();
    backlog.sort_by_key(|i| (i.created_at, i.id));
    backlog
}

pub fn done(store: &Store, project: &Project, summary: &str, now: i64) -> Result<(), StoreError> {
    store.set_setting(&told_key(project.id), &now.to_string())?;
    store.set_setting(&groomed_key(project.id), &fingerprint(store, project, &store.issues()?))?;
    let line = match summary.trim() {
        "" => format!("groomed {}", project.name),
        s => format!("groomed {}: {}", project.name, clip(s, 300)),
    };
    store.log_autopilot(Some(project.id), None, &line)
}

pub(crate) fn issue_line(i: &Issue, now: i64) -> String {
    let mut line = if i.trust.is_untrusted() {
        format!("- #{} {}", i.id, agentbench_core::untrusted_block(i.external_author.as_deref().unwrap_or("unknown"), &clip(i.title.trim(), 200)))
    } else {
        format!("- #{} {}", i.id, i.title.trim())
    };
    if !i.labels.is_empty() {
        line.push_str(&format!(" [{}]", i.labels.join(", ")));
    }
    line.push_str(&format!(" priority {}", i.priority));
    line.push_str(&format!(", goal {}", i.goal.as_deref().unwrap_or("none")));
    line.push_str(&format!(", age {}", span(now - i.created_at)));
    if !i.depends_on.is_empty() {
        let ids: Vec<String> = i.depends_on.iter().map(|d| format!("#{d}")).collect();
        line.push_str(&format!(", depends_on {}", ids.join(" ")));
    }
    let body = i.body.split_whitespace().collect::<Vec<_>>().join(" ");
    if !body.is_empty() {
        let shown = clip(&body, BODY_CHARS);
        let shown = if i.trust.is_untrusted() {
            agentbench_core::untrusted_block(i.external_author.as_deref().unwrap_or("unknown"), &shown)
        } else {
            shown
        };
        line.push_str(&format!("\n    {shown}"));
    }
    line
}

pub(crate) struct Idle<'a> {
    pub project: &'a Project,
    pub vision: Option<Vision>,
    pub backlog: Vec<&'a Issue>,
    pub finished: Vec<&'a Issue>,
    pub last_commit: Option<i64>,
    pub idle_ms: i64,
}

fn entry(n: usize, e: &Idle, now: i64) -> String {
    let p = e.project;
    let commit = e.last_commit.map(crate::maindirty::date_of).unwrap_or_else(|| "unknown".into());
    let mut out = format!(
        "{n}. {} (id {}): idle {} minutes, no todo or doing issue and no worker. Last commit on {}: {commit}.\n",
        p.name,
        p.id,
        e.idle_ms / 60_000,
        crate::git::default_branch(Path::new(&p.path), p.default_branch.as_deref()).as_deref().unwrap_or("the default branch"),
    );
    match &e.vision {
        Some(v) => {
            out.push_str(&format!("Vision: {}\nActive goals:\n", v.body.summary.trim()));
            let mut any = false;
            for g in v.active_goals() {
                any = true;
                out.push_str(&format!("- {}: {}\n", g.id, g.text.trim()));
            }
            if !any {
                out.push_str("- (none)\n");
            }
            if !v.body.non_goals.is_empty() {
                out.push_str("Non goals:\n");
                for g in &v.body.non_goals {
                    out.push_str(&format!("- {}\n", g.trim()));
                }
            }
        }
        None => out.push_str(&format!(
            "This project has no vision. Ask the user for one (tell them in this chat, then use set_vision for what they confirm), and pause it with pause_project project={} reason \"no vision\". Promote and scope nothing until it exists.\n",
            p.name
        )),
    }
    out.push_str(&format!("Backlog, oldest first ({} shown of {}):\n", e.backlog.len().min(BACKLOG_SHOWN), e.backlog.len()));
    if e.backlog.is_empty() {
        out.push_str("- (empty)\n");
    }
    for i in e.backlog.iter().take(BACKLOG_SHOWN) {
        out.push_str(&issue_line(i, now));
        out.push('\n');
    }
    if e.backlog.len() > BACKLOG_SHOWN {
        out.push_str(&format!("...and {} more, not shown.\n", e.backlog.len() - BACKLOG_SHOWN));
    }
    out.push_str("Last done:\n");
    if e.finished.is_empty() {
        out.push_str("- (none)\n");
    }
    for i in &e.finished {
        out.push_str(&format!("- #{} {}\n", i.id, i.title.trim()));
    }
    out
}

pub(crate) fn message(entries: &[Idle], minutes: u64, now: i64) -> String {
    let n = entries.len();
    let mut out = format!(
        "{n} project{} at autowork or above {} been idle for at least {minutes} minutes. The goal is workers running all the time, so put one todo line per numbered project and end each with exactly one of:\n\
         - promote: move backlog issues that serve an active goal and are still wanted to todo (update_issue state todo, with goal and priority), then groom_done with the project and a one line summary;\n\
         - scope: file 1 or more concrete todo issues (file_issue with project, state todo, an active goal, and the implementation steps in the body) that the user would want, never busywork and never off vision. For a large or unfamiliar repo, start_session a read only scoping worker in that project that reads the repo and the vision and files the issues itself;\n\
         - pause: pause_project with the project and a reason, when there is nothing worth doing now. That is the honest answer, better than busywork. A new todo issue, a vision change or the user resumes it.\n\
         When nothing is worth doing and you may not pause, groom_done is enough: a groomed project is not listed again until a commit, an issue, a pull request check or the vision changes there. Close several projects in one call with groom_done projects=[...].\n\n",
        if n == 1 { "" } else { "s" },
        if n == 1 { "has" } else { "have" },
    );
    for (k, e) in entries.iter().enumerate() {
        out.push_str(&entry(k + 1, e, now));
        out.push('\n');
    }
    out.trim_end().to_string()
}

impl Autopilot {
    pub(crate) fn idle_projects(&self, now: i64) {
        let store = self.store();
        if !groom_on(store) {
            return;
        }
        let issues = store.issues().unwrap_or_default();
        let workers = store.workers().unwrap_or_default();
        let all_sessions = store.sessions().unwrap_or_default();
        let window = idle_minutes(store) as i64 * 60_000;
        let projects = store.projects().unwrap_or_default();
        let mut due: Vec<(&Project, i64)> = Vec::new();
        for p in &projects {
            if p.builtin() || !autopilot::enabled_for(store, p.id) {
                continue;
            }
            let running = all_sessions
                .iter()
                .filter(|s| s.project_id == p.id)
                .any(|s| matches!(s.status, SessionStatus::Running | SessionStatus::Waiting));
            let reworking = in_flight(&workers, &issues, &all_sessions)
                .into_iter()
                .filter(|i| issues.iter().any(|x| x.id == *i && x.project_id == p.id))
                .count();
            let busy = running
                || reworking > 0
                || issues.iter().any(|i| i.project_id == p.id && matches!(i.state, IssueState::Todo | IssueState::Doing))
                || workers.iter().any(|w| w.project == p.id && autopilot::is_active(&w.state));
            if busy {
                if idle_since(store, p.id).is_some() {
                    let _ = store.delete_setting(&since_key(p.id));
                }
                continue;
            }
            let since = match idle_since(store, p.id) {
                Some(t) => t,
                None => {
                    let _ = store.set_setting(&since_key(p.id), &now.to_string());
                    now
                }
            };
            if p.paused.is_some() || now - since < window {
                continue;
            }
            let told: i64 = number(store, &told_key(p.id), 0);
            if told > 0 && now - told < window || unchanged_since_groomed(store, p, &issues) {
                continue;
            }
            due.push((p, now - since));
        }
        if due.is_empty() {
            return;
        }
        let Some(sup) = self.runner.supervisor_session() else { return };
        let entries: Vec<Idle> = due
            .iter()
            .map(|(p, idle_ms)| {
                let mut finished: Vec<&Issue> =
                    issues.iter().filter(|i| i.project_id == p.id && i.state == IssueState::Done).collect();
                finished.sort_by_key(|i| std::cmp::Reverse(i.updated_at));
                finished.truncate(DONE_SHOWN);
                Idle {
                    project: p,
                    vision: store.vision(p.id).ok().flatten(),
                    backlog: backlog_of(&issues, p.id),
                    finished,
                    last_commit: crate::git::last_commit_at(Path::new(&p.path), crate::git::default_branch(Path::new(&p.path), p.default_branch.as_deref()).as_deref()),
                    idle_ms: *idle_ms,
                }
            })
            .collect();
        let text = message(&entries, idle_minutes(store), now);
        let open = crate::replies::open_count(store);
        let text = if open > 0 { format!("{text}\n\nThe user also has {open} open messages in the supervisor chat: reply_to each.") } else { text };
        let names: Vec<String> = entries.iter().map(|e| e.project.name.clone()).collect();
        match self.runner.tell(&sup, &text, Origin::named(SOURCE.into(), None)) {
            Ok(()) => {
                let listed: Vec<(Id, String)> = entries.iter().map(|e| (e.project.id, e.project.name.clone())).collect();
                crate::ledger::idle_delivered(store, sup.id, &listed);
                for e in &entries {
                    let _ = store.set_setting(&told_key(e.project.id), &now.to_string());
                    self.log(Some(e.project.id), None, &format!("{} is idle, asked the supervisor to promote, scope or pause it", e.project.name));
                }
            }
            Err(e) => self.log(None, None, &format!("could not tell the supervisor about idle projects {}: {}", names.join(", "), clip(&e.0, 160))),
        }
    }
}
