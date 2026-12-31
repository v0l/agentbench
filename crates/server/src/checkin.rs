use crate::autopilot::{self, Autopilot, clip, flag, number};
use crate::runner::{Origin, Runner};
use crate::store::{Store, StoreError, Worker};
use agentbench_core::{Entry, Id, Message, NewSession, Place, Session, SessionId, clock_hm, span};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub command: String,
    pub exit: Option<i32>,
    pub failed: bool,
    pub results: Vec<String>,
    pub edits_before: usize,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub turn_started: i64,
    pub runs: Vec<Run>,
    pub compactions: u32,
    pub last_tool_at: i64,
    pub reasoned: usize,
    pub wrote: usize,
}

fn key(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_check(command: &str) -> bool {
    ["test", "build", "check", "clippy", "make"].iter().any(|w| command.contains(w))
}

fn is_test(command: &str) -> bool {
    command.contains("test")
}

fn exit_code(output: &str) -> Option<i32> {
    let at = output.rfind("[exit ")?;
    output[at + 6..].split(|c: char| !(c.is_ascii_digit() || c == '-')).next()?.parse().ok()
}

fn is_edit(name: &str, input: &serde_json::Value) -> bool {
    if ["edit_file", "write_file", "replace_in_files"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
        return true;
    }
    let command = input.get("command").and_then(|c| c.as_str()).unwrap_or_default();
    name.eq_ignore_ascii_case("bash")
        && (command.contains("sed -i")
            || ["git apply", "git checkout", "git restore", "git stash", "git reset", "git merge", "git rebase", "git pull"]
                .iter()
                .any(|g| command.contains(g)))
}

fn run_of(input: &serde_json::Value, output: Option<&str>, error: bool) -> Option<Run> {
    let command = key(input.get("command")?.as_str()?);
    let out = output.unwrap_or_default();
    let exit = exit_code(out);
    let results: Vec<String> = out
        .lines()
        .filter(|l| l.contains("test result:"))
        .map(|l| l.trim().chars().take(200).collect())
        .collect();
    let failed = error
        || exit.is_some_and(|c| c != 0)
        || results.iter().any(|l| l.contains("FAILED"));
    Some(Run { command, exit, failed, results, edits_before: 0, fingerprint: fingerprint(out) })
}

fn fingerprint(output: &str) -> String {
    output
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("FAILED") || l.contains("panicked") || l.starts_with("error") || l.contains("failed"))
        .filter(|l| !l.starts_with("[exit "))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn read_session(store: &Store, session: &Session) -> Transcript {
    read(&agentbench_core::shown(&store.messages(session.id, 0).unwrap_or_default()), session.created_at)
}

pub fn read(messages: &[Message], fallback: i64) -> Transcript {
    let turn_at = messages
        .iter()
        .rposition(|m| matches!(&m.entry, Entry::User { from, .. } if from.is_empty()));
    let turn_started = turn_at.map(|i| messages[i].created_at).unwrap_or(fallback);
    let mut runs = Vec::new();
    let mut compactions = 0;
    let mut last_tool_at = 0;
    let mut edits = 0;
    let mut reasoned = 0;
    let mut wrote = 0;
    for (i, m) in messages.iter().enumerate() {
        if turn_at.is_none_or(|t| i > t) {
            match &m.entry {
                Entry::Thinking { text } => {
                    reasoned += text.chars().count();
                    wrote += text.chars().count();
                }
                Entry::Assistant { text } => wrote += text.chars().count(),
                Entry::Tool { input, .. } => wrote += input.to_string().chars().count(),
                _ => {}
            }
        }
        if let Entry::Tool { name, input, .. } = &m.entry
            && is_edit(name, input)
        {
            edits += 1;
        }
        match &m.entry {
            Entry::Tool { name, input, output, error, .. } if name.eq_ignore_ascii_case("bash") => {
                last_tool_at = last_tool_at.max(m.created_at);
                if output.is_some()
                    && let Some(mut run) = run_of(input, output.as_deref(), *error)
                {
                    run.edits_before = edits;
                    runs.push(run);
                }
            }
            Entry::Summary { .. } | Entry::Section { .. } if turn_at.is_none_or(|t| i > t) => {
                compactions += 1;
            }
            _ => {}
        }
    }
    Transcript { turn_started, runs, compactions, last_tool_at, reasoned, wrote }
}

impl Transcript {
    pub fn last_runs(&self, n: usize) -> &[Run] {
        &self.runs[self.runs.len().saturating_sub(n)..]
    }

    pub fn reasoning_share(&self) -> String {
        if self.wrote == 0 {
            return "the model has written nothing".into();
        }
        format!(
            "{:.0}% of what the model wrote ({} of {} characters)",
            self.reasoned as f64 * 100.0 / self.wrote as f64,
            self.reasoned,
            self.wrote
        )
    }

    pub fn last_results(&self, n: usize) -> Vec<String> {
        let all: Vec<&String> = self.runs.iter().flat_map(|r| r.results.iter()).collect();
        all[all.len().saturating_sub(n)..].iter().map(|s| s.to_string()).collect()
    }

    pub fn repeated_failure(&self, times: u32) -> Option<String> {
        if times == 0 {
            return None;
        }
        let last = self.runs.iter().rev().find(|r| is_check(&r.command))?;
        let streak = self
            .runs
            .iter()
            .rev()
            .filter(|r| r.command == last.command)
            .take_while(|r| r.failed && r.fingerprint == last.fingerprint)
            .count() as u32;
        (streak >= times).then(|| last.command.clone())
    }

    pub fn regression(&self) -> Option<String> {
        let last = self.runs.iter().rev().find(|r| is_test(&r.command))?;
        let earlier_pass = self
            .runs
            .iter()
            .any(|r| r.command == last.command && !r.failed && r.edits_before == last.edits_before);
        (last.failed && earlier_pass).then(|| last.command.clone())
    }
}

#[derive(Default)]
pub struct Check {
    turn: i64,
    next_at: i64,
    early: HashSet<&'static str>,
    baseline: Option<(i64, usize)>,
}

#[derive(Clone, Debug)]
pub struct StuckSignal {
    pub session: SessionId,
    pub issue: Option<Id>,
    pub reasons: Vec<String>,
}

pub type StuckHook = Arc<dyn Fn(&StuckSignal) + Send + Sync>;

pub fn level_key(id: SessionId) -> String {
    format!("session_level_{id}")
}

fn stuck_key(id: SessionId) -> String {
    format!("check_in_stuck_{id}")
}

pub fn looping_key(id: SessionId) -> String {
    format!("looping_{id}")
}

pub fn looping(store: &crate::store::Store, id: SessionId) -> Option<String> {
    store.setting(&looping_key(id)).ok().flatten().filter(|t| !t.is_empty())
}

pub fn is_stuck(store: &crate::store::Store, id: SessionId) -> bool {
    store.setting(&stuck_key(id)).ok().flatten().as_deref() == Some("1")
}

pub fn waited_ms(store: &crate::store::Store, id: SessionId, now: i64) -> i64 {
    let rows = store.messages(id, 0).unwrap_or_default();
    let p = crate::phases::phase_times(&agentbench_core::shown(&rows), now);
    p.provider_wait_ms + p.harness_wait_ms
}

pub fn resume_time(text: &str) -> Option<String> {
    let at = text.find("resumes at ").map(|i| i + 11).or_else(|| text.find("next at ").map(|i| i + 8))?;
    let word = text[at..].split_whitespace().next()?;
    let ok = word.len() == 5 && word.as_bytes()[2] == b':' && word.bytes().enumerate().all(|(i, b)| i == 2 || b.is_ascii_digit());
    ok.then(|| word.to_string())
}

pub fn model_route_wait(store: &crate::store::Store, id: SessionId) -> Option<String> {
    let rows = agentbench_core::shown(&store.messages(id, 0).unwrap_or_default());
    let last = rows.iter().rev().find(|m| !matches!(m.entry, Entry::Diagnostics { .. }))?;
    match &last.entry {
        Entry::Warning { text } if crate::phases::is_provider_text(text) => {
            let until = resume_time(text).map(|t| format!(" until {t} UTC")).unwrap_or_default();
            Some(format!("waiting on the model route{until}"))
        }
        _ => None,
    }
}

pub fn planning_hint(store: &crate::store::Store, session: &Session) -> Option<String> {
    let issue = session.issue_id?;
    store.issue_work(issue).ok()?.times.slow_planning.filter(|s| s.starts_with("slow planning"))
}

struct Facts {
    commits_this_turn: usize,
    last_commit: i64,
    dirty: usize,
    last_edit: i64,
}

fn facts(path: &Path, turn_started: i64) -> Facts {
    let commits = crate::git::commit_times(path, 200);
    Facts {
        commits_this_turn: commits.iter().filter(|t| **t + 1000 > turn_started).count(),
        last_commit: commits.first().copied().unwrap_or(0),
        dirty: crate::git::dirty_count(path).unwrap_or(0),
        last_edit: crate::git::newest_dirty_edit(path),
    }
}

fn report(
    session: &Session,
    first_on_issue: i64,
    t: &Transcript,
    f: &Facts,
    now: i64,
    reasons: &[String],
    note: &str,
) -> String {
    let mut out = format!(
        "\"{title}\"{issue}, model {model}{stuck}\n",
        title = session.title,
        issue = session.issue_id.map(|i| format!(", issue #{i}")).unwrap_or_default(),
        model = session.model.as_deref().unwrap_or("default"),
        stuck = if reasons.is_empty() { String::new() } else { " STUCK".to_string() },
    );
    for r in reasons {
        out.push_str(&format!("- stuck: {r}\n"));
    }
    if !note.is_empty() {
        out.push_str(&format!("{note}\n"));
    }
    out.push_str(&format!(
        "Time in this turn: {}. Total time on the issue: {}.\n",
        span(now - t.turn_started),
        span(now - first_on_issue)
    ));
    out.push_str(&format!(
        "Commits this turn: {}, last commit {}. Dirty files: {}. Compactions this turn: {}.\n",
        f.commits_this_turn,
        if f.last_commit == 0 { "none".to_string() } else { clock_hm(f.last_commit) },
        f.dirty,
        t.compactions
    ));
    out.push_str(&format!("Reasoning this turn: {}.\n", t.reasoning_share()));
    out.push_str("Last bash commands:\n");
    let runs = t.last_runs(3);
    if runs.is_empty() {
        out.push_str("  (none)\n");
    }
    for r in runs {
        let exit = r.exit.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into());
        out.push_str(&format!("  $ {} (exit {exit})\n", clip(&r.command, 160)));
    }
    out.push_str("Last test results:\n");
    let results = t.last_results(3);
    if results.is_empty() {
        out.push_str("  (none)\n");
    }
    for l in results {
        out.push_str(&format!("  {l}\n"));
    }
    out
}

fn answer_line(id: SessionId, level: agentbench_core::ModelLevel, model: &str) -> String {
    format!(
        "Answer with the check_in tool, id={id}, action continue, message (with `text`, sent to the worker) or escalate (stops it and starts a takeover on the {} level, model {model}, in the same worktree; the autopilot setting escalate_level picks it).",
        level.as_str()
    )
}

const STOP_POLLS_PER_LIMIT: u32 = 100;

fn wait_stopped(runner: &Runner, id: SessionId) -> bool {
    let limit = crate::restart::drain_limit(runner.store(), None);
    let poll = (limit / STOP_POLLS_PER_LIMIT).max(std::time::Duration::from_millis(1));
    let wait = || {
        let start = std::time::Instant::now();
        while runner.is_running(id) && start.elapsed() < limit {
            std::thread::sleep(poll);
        }
        !runner.is_running(id)
    };
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(wait),
        Ok(_) => !runner.is_running(id),
        Err(_) => wait(),
    }
}

pub struct Takeover<'a> {
    pub level: agentbench_core::ModelLevel,
    pub why: &'a str,
}

fn takeover_model(runner: &Runner, session: &Session, level: agentbench_core::ModelLevel) -> (Option<String>, String) {
    match runner.level_choice(&session.agent, session.project_id, level) {
        Ok(c) if !c.quota.is_empty() => (c.session, c.quota),
        _ => (Some(level.as_str().to_string()), level.as_str().to_string()),
    }
}

pub fn escalate(runner: &Runner, session: &Session, brief: &str, takeover: &Takeover) -> Result<Session, StoreError> {
    let store = runner.store();
    runner.refuse_lost_node(session.worktree_id)?;
    if runner.is_running(session.id) {
        runner.interrupt_by(session.id, crate::runner::StopBy::Escalation);
        if !wait_stopped(runner, session.id) {
            return Err(StoreError(format!(
                "session {} is still running after {}s, the restart drain limit the runner allows a turn to stop in, so no takeover was started in its worktree",
                session.id,
                crate::restart::drain_limit(store, None).as_secs()
            )));
        }
    }
    let (model, model_name) = takeover_model(runner, session, takeover.level);
    let worker: Option<Worker> = store.workers()?.into_iter().find(|w| w.session == session.id);
    if worker.is_some() {
        store.remove_worker(session.id)?;
    }
    store.work_end(session.id, "takeover");
    let parent = session.parent.or_else(|| runner.supervisor_session().map(|s| s.id));
    let prompt = format!(
        "You take over from session {id} in this worktree. You run on the {model_name} model because {why}. Session {id} was stopped before you started. Run git log and git status first, keep what works, and finish the job. Do not repeat what failed.\n\n{brief}",
        id = session.id,
        why = takeover.why
    );
    let new = runner.start_session(NewSession {
        parent,
        project_id: session.project_id,
        agent: session.agent.clone(),
        place: Place::Existing { worktree_id: session.worktree_id },
        title: Some(format!("takeover: {}", session.title)),
        model,
        issue_id: session.issue_id,
        prompt: Some(prompt),
        ..Default::default()
    })?;
    if takeover.level == agentbench_core::ModelLevel::Med {
        store.set_setting(&level_key(new.id), "med")?;
    }
    if let Some(w) = worker {
        store.add_worker(new.id, w.issue, w.project)?;
    }
    store.set_setting(&stuck_key(session.id), "0")?;
    Ok(new)
}

pub(crate) fn takeover_level(runner: &Runner, session: &Session) -> agentbench_core::ModelLevel {
    use agentbench_core::ModelLevel;
    let wanted = match runner.store().setting(autopilot::ESCALATE_LEVEL).ok().flatten().as_deref().and_then(ModelLevel::parse) {
        Some(ModelLevel::Low) => ModelLevel::Low,
        _ => ModelLevel::Med,
    };
    match crate::models::barred(runner, &session.agent, session.project_id, wanted.as_str()) {
        Some(_) => ModelLevel::Low,
        None => wanted,
    }
}

impl Autopilot {
    pub(crate) fn escalate_after_rework(&self, w: &Worker, session: &Session, followup: &str, line: &str) -> bool {
        let store = self.store();
        let t = read_session(store, session);
        let tried: Vec<String> = t.runs.iter().rev().take(5).map(|r| format!("- `{}` {}", clip(&r.command, 100), if r.failed { "failed" } else { "passed" })).collect();
        let brief = format!(
            "The session was sent back {} time(s) and the judge still wanted more: {}\nJudge: {line}\nLast commands it ran:\n{}",
            w.reworks + 1,
            followup.trim(),
            tried.join("\n")
        );
        let level = takeover_level(&self.runner, session);
        let why = format!("the setting {} is on and the judge asked for a second follow-up", autopilot::ESCALATE_AFTER_REWORK);
        match escalate(&self.runner, session, &brief, &Takeover { level, why: &why }) {
            Ok(new) => {
                self.log(Some(w.project), Some(w.issue), &format!("escalated #{} to the {} level after a second follow-up (setting {}), in session {}", w.issue, level.as_str(), autopilot::ESCALATE_AFTER_REWORK, new.id));
                true
            }
            Err(e) => {
                self.log(Some(w.project), Some(w.issue), &format!("could not escalate #{}: {}", w.issue, clip(&e.0, 160)));
                false
            }
        }
    }
}

impl Autopilot {
    pub fn on_stuck(&self, hook: StuckHook) {
        *self.stuck_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub(crate) fn is_top(&self, session: &Session) -> bool {
        let Some(model) = session.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) else {
            return false;
        };
        let store = self.store();
        let base = self.runner.model();
        model.eq_ignore_ascii_case("high")
            || self.runner.quotas.level_model(&base, "high").as_deref() == Some(model)
            || crate::providers::level_model(store, &session.agent, "high").as_deref() == Some(model)
    }

    pub(crate) fn provider_stall(&self, now: i64) {
        let store = self.store();
        let waiting: Vec<(Session, i64)> = store
            .sessions()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| crate::quota::paused_until(store, s.id).filter(|u| *u > now).map(|u| (s, u)))
            .collect();
        let Some(until) = waiting.iter().map(|w| w.1).max() else {
            let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
            said.retain(|k| !k.contains("provider_stall"));
            return;
        };
        let text = format!(
            "{} session{} waiting on the model route until {}",
            waiting.len(),
            if waiting.len() == 1 { "" } else { "s" },
            clock_hm(until)
        );
        let key = format!("None/provider_stall {}", clock_hm(until));
        if !self.said.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
            return;
        }
        self.log(None, None, &text);
        let Some(sup) = self.runner.supervisor_session() else { return };
        let list: Vec<String> = waiting
            .iter()
            .map(|(s, u)| format!("- {} \"{}\"{} until {}", s.id, s.title, s.issue_id.map(|i| format!(" (#{i})")).unwrap_or_default(), clock_hm(*u)))
            .collect();
        let body = format!(
            "provider_stall: {text}. They are waiting, not stuck. You can restart them on another model; nothing is switched automatically.\n{}",
            list.join("\n")
        );
        let _ = self.runner.tell(&sup, &body, Origin::new("provider_stall", None));
    }

    pub(crate) fn check_in(&self, w: &Worker, session: &Session, now: i64) -> bool {
        let store = self.store();
        if (self.is_top(session) && !flag(store, autopilot::CHECK_IN_ALL))
            || crate::quota::paused_until(store, session.id).is_some()
        {
            return false;
        }
        let Some(sup) = self.runner.supervisor_session() else { return false };
        let Ok(tree) = store.worktree(session.worktree_id) else { return false };
        let minutes = |key, default| number::<u64>(store, key, default) as i64 * 60_000;
        let interval = minutes(autopilot::CHECK_IN_MINUTES, autopilot::DEFAULT_CHECK_IN_MINUTES);
        let quiet_limit = minutes(autopilot::STUCK_NO_COMMIT_MINUTES, autopilot::DEFAULT_STUCK_NO_COMMIT_MINUTES);
        let failed_limit = number(store, autopilot::STUCK_FAILED_RUNS, autopilot::DEFAULT_STUCK_FAILED_RUNS);
        let compaction_limit = number(store, autopilot::STUCK_COMPACTIONS, autopilot::DEFAULT_STUCK_COMPACTIONS);
        let t = read_session(store, session);
        let f = facts(Path::new(&tree.path), t.turn_started);

        let mut signals: Vec<(&'static str, String)> = Vec::new();
        if let Some(what) = looping(store, session.id) {
            signals.push(("looping", what));
        }
        if let Some(cmd) = t.repeated_failure(failed_limit) {
            signals.push(("failed_runs", format!("`{}` failed {failed_limit} or more times in a row with the identical output: {}", clip(&cmd, 120), clip(t.runs.iter().rev().find(|r| r.command == cmd).map(|r| r.fingerprint.as_str()).unwrap_or_default(), 160))));
        }
        if let Some(cmd) = t.regression() {
            signals.push(("regression", format!("`{}` passed earlier in this session and now fails", clip(&cmd, 120))));
        }
        if compaction_limit > 0 && t.compactions >= compaction_limit {
            signals.push(("compactions", format!("{} compactions in one turn", t.compactions)));
        }

        let (due, fresh) = {
            let mut checks = self.checks.lock().unwrap_or_else(|e| e.into_inner());
            let c = checks.entry(session.id).or_default();
            if c.turn != t.turn_started {
                *c = Check { turn: t.turn_started, next_at: t.turn_started + interval, ..Default::default() };
            }
            if c.baseline.is_none_or(|b| b.0 != f.last_commit) {
                c.baseline = Some((f.last_commit, f.dirty));
            }
            let grown = c.baseline.is_some_and(|b| f.dirty > b.1);
            let quiet_since = f.last_commit.max(t.turn_started);
            let active_at = quiet_since.max(f.last_edit).max(t.last_tool_at);
            let queued = self.runner.model_wait(session.id).map_or(0, |since| (now - since).max(0));
            let waited = waited_ms(store, session.id, now) + queued;
            if quiet_limit > 0 && grown && now - active_at - waited >= quiet_limit {
                signals.push(("no_commit", format!("no commit for {} and no file edited or tool run for {} while the dirty files grew to {}", span((now - quiet_since - waited).max(0)), span((now - active_at - waited).max(0)), f.dirty)));
            }
            let due = interval > 0 && now >= c.next_at;
            if due {
                c.next_at = now + interval;
            }
            let fresh: Vec<&'static str> =
                signals.iter().map(|s| s.0).filter(|k| c.early.insert(k)).collect();
            (due, fresh)
        };
        let stuck = !signals.is_empty();
        let _ = store.set_setting(&stuck_key(session.id), if stuck { "1" } else { "0" });
        if !due && fresh.is_empty() {
            return false;
        }

        let reasons: Vec<String> = signals.iter().map(|s| s.1.clone()).collect();
        let first_on_issue = session
            .issue_id
            .and_then(|i| {
                store.sessions().ok()?.iter().filter(|s| s.issue_id == Some(i)).map(|s| s.created_at).min()
            })
            .unwrap_or(session.created_at);
        let escalating = stuck && !fresh.is_empty() && flag(store, autopilot::AUTO_ESCALATE);
        let level = takeover_level(&self.runner, session);
        let note = if escalating {
            format!("Auto-escalate is on (setting {}): the session was stopped and a takeover started on the {} level because it was stuck: {}.", autopilot::AUTO_ESCALATE, level.as_str(), reasons.join("; "))
        } else {
            String::new()
        };
        let mut hints: Vec<String> = Vec::new();
        if let Some(h) = model_route_wait(store, session.id) {
            hints.push(h);
        }
        let queued = self.runner.model_wait(session.id).map(|since| now - since).filter(|waited| *waited >= 60_000);
        if let Some(h) = queued.map(crate::phases::queued_text).or_else(|| planning_hint(store, session)) {
            hints.push(h);
        }
        let note = hints.iter().fold(note, |n, h| if n.is_empty() { format!("- {h}") } else { format!("{n}\n- {h}") });
        let mut body = report(session, first_on_issue, &t, &f, now, &reasons, &note);
        body.push_str(&answer_line(session.id, level, &takeover_model(&self.runner, session, level).1));
        if stuck {
            if !fresh.is_empty() {
                crate::process::stuck(store, session, &reasons);
            }
            let hook = self.stuck_hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(hook) = hook {
                hook(&StuckSignal { session: session.id, issue: session.issue_id, reasons: reasons.clone() });
            }
        }
        let origin = Origin::new("check_in", Some(session.id));
        let told = self.runner.tell(&sup, &body, origin);
        self.log(
            Some(w.project),
            Some(w.issue),
            &format!(
                "check_in on #{}{}{}",
                w.issue,
                if stuck { ": stuck" } else { "" },
                if told.is_err() { " (the supervisor could not be told)" } else { "" }
            ),
        );
        if escalating {
            let why = format!("the setting {} is on and the session was stuck", autopilot::AUTO_ESCALATE);
            match escalate(&self.runner, session, &body, &Takeover { level, why: &why }) {
                Ok(new) => {
                    self.log(Some(w.project), Some(w.issue), &format!("auto-escalated #{} to the {} level in session {}", w.issue, level.as_str(), new.id));
                    return true;
                }
                Err(e) => self.log(Some(w.project), Some(w.issue), &format!("could not escalate #{}: {}", w.issue, clip(&e.0, 160))),
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(id: i64, command: &str, output: &str, error: bool) -> Message {
        Message {
            id,
            session_id: Default::default(),
            created_at: id * 1000,
            rewound: None, reply: None, client_ids: Vec::new(),
            entry: Entry::Tool {
                call_id: id.to_string(),
                name: "bash".into(),
                input: json!({ "command": command }),
                output: Some(output.into()),
                error, live: None, media: Vec::new()
            },
        }
    }

    fn said(id: i64, from: &[&str]) -> Message {
        Message {
            id,
            session_id: Default::default(),
            created_at: id * 1000,
            rewound: None, reply: None, client_ids: Vec::new(),
            entry: Entry::User { text: "go".into(), attachments: vec![], from: from.iter().map(|s| s.to_string()).collect() },
        }
    }

    fn fails(id: i64, command: &str) -> Message {
        bash(id, command, "test result: FAILED. 0 passed\n[exit 101 in 2.0s]", true)
    }

    fn passes(id: i64, command: &str) -> Message {
        bash(id, command, "test result: ok. 4 passed\n[exit 0 in 2.0s]", false)
    }

    #[test]
    fn the_check_in_says_how_much_of_the_turn_was_reasoning() {
        let thought = |id, text: &str| Message { entry: Entry::Thinking { text: text.into() }, ..said(id, &[]) };
        let answer = |id, text: &str| Message { entry: Entry::Assistant { text: text.into() }, ..said(id, &[]) };
        let session = Store::memory().map(|s| {
            let dir = tempfile::tempdir().unwrap();
            let main = dir.path().join("r");
            crate::git::testing::repo(&main);
            let p = crate::projects::add(&s, &main, None, false).unwrap();
            let tree = s.main_worktree(p.id).unwrap();
            s.add_session(tree.id, "w", "w", None, None).unwrap()
        }).unwrap();
        let line = |messages: &[Message]| {
            let f = Facts { commits_this_turn: 0, last_commit: 0, dirty: 0, last_edit: 0 };
            report(&session, 0, &read(messages, 0), &f, 0, &[], "")
                .lines()
                .find(|l| l.starts_with("Reasoning"))
                .unwrap()
                .to_string()
        };
        let old = "o".repeat(500);
        let call = bash(5, "ls", &"not written by the model".repeat(100), false);
        let turn = [thought(1, &old), said(2, &[]), thought(3, &"t".repeat(172)), answer(4, "done"), call];
        assert_eq!(line(&turn), "Reasoning this turn: 90% of what the model wrote (172 of 192 characters).");
        assert_eq!(line(&[said(1, &[])]), "Reasoning this turn: the model has written nothing.");
    }

    #[test]
    fn exit_codes_and_test_results_are_read_from_bash_output() {
        let t = read(&[said(1, &[]), fails(2, "cargo  test"), passes(3, "cargo test -p x")], 0);
        assert_eq!(t.runs[0].command, "cargo test");
        assert_eq!((t.runs[0].exit, t.runs[0].failed), (Some(101), true));
        assert_eq!((t.runs[1].exit, t.runs[1].failed), (Some(0), false));
        assert_eq!(t.last_results(1), vec!["test result: ok. 4 passed".to_string()]);
        assert_eq!(t.turn_started, 1000);
    }

    #[test]
    fn three_failures_of_one_command_in_a_row_are_repeated_failure() {
        let m = [said(1, &[]), fails(2, "cargo test"), fails(3, "cargo test"), bash(4, "ls", "x", false)];
        assert_eq!(read(&m, 0).repeated_failure(3), None);
        let m = [said(1, &[]), fails(2, "cargo test"), fails(3, "cargo test"), bash(4, "ls", "x", false), fails(5, "cargo test")];
        assert_eq!(read(&m, 0).repeated_failure(3).as_deref(), Some("cargo test"));
        let m = [fails(2, "cargo test"), fails(3, "cargo test"), passes(4, "cargo test"), fails(5, "cargo test")];
        assert_eq!(read(&m, 0).repeated_failure(3), None, "a pass breaks the streak");
    }

    #[test]
    fn a_test_that_passed_and_now_fails_is_a_regression() {
        let m = [passes(1, "cargo test"), fails(2, "cargo test")];
        assert_eq!(read(&m, 0).regression().as_deref(), Some("cargo test"));
        let m = [fails(1, "cargo test"), fails(2, "cargo test")];
        assert_eq!(read(&m, 0).regression(), None);
        let m = [passes(1, "cargo test"), fails(2, "cargo test"), passes(3, "cargo test")];
        assert_eq!(read(&m, 0).regression(), None);
    }

    fn edit(id: i64) -> Message {
        Message {
            entry: Entry::Tool {
                call_id: id.to_string(),
                name: "edit_file".into(),
                input: json!({ "path": "a.rs" }),
                output: Some("ok".into()),
                error: false, live: None, media: Vec::new()
            },
            ..said(id, &[])
        }
    }

    #[test]
    fn a_failure_after_an_edit_is_not_a_regression() {
        let m = [passes(1, "cargo test"), edit(2), fails(3, "cargo test")];
        assert_eq!(read(&m, 0).regression(), None);
        let m = [passes(1, "cargo test"), edit(2), fails(3, "cargo test"), passes(4, "cargo test"), fails(5, "cargo test")];
        assert_eq!(read(&m, 0).regression().as_deref(), Some("cargo test"));
    }

    #[test]
    fn a_failure_with_no_edit_since_the_pass_is_a_regression() {
        let m = [edit(1), passes(2, "cargo test"), bash(3, "ls", "x", false), fails(4, "cargo test")];
        assert_eq!(read(&m, 0).regression().as_deref(), Some("cargo test"));
    }

    #[test]
    fn repeated_failure_after_an_edit_still_counts() {
        let m = [passes(1, "cargo test"), edit(2), fails(3, "cargo test"), fails(4, "cargo test"), fails(5, "cargo test")];
        let t = read(&m, 0);
        assert_eq!(t.regression(), None);
        assert_eq!(t.repeated_failure(3).as_deref(), Some("cargo test"));
    }

    #[test]
    fn compactions_count_only_from_the_last_typed_message() {
        let s = |id| Message { entry: Entry::Summary { text: "s".into() }, ..said(id, &[]) };
        let m = [said(1, &[]), s(2), said(3, &["judge"]), s(4), said(5, &[]), s(6), s(7)];
        assert_eq!(read(&m, 0).compactions, 2);
    }

    #[test]
    fn a_wire_logged_typed_message_starts_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        let tree = store.main_worktree(p.id).unwrap();
        let s = store.add_session(tree.id, "w", "w", None, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        crate::test_support::wire_user(&store, s.id, "go");
        let rows = store.messages(s.id, 0).unwrap();
        let at = rows[0].created_at;
        assert_eq!(read_session(&store, &s).turn_started, at);
    }
}
