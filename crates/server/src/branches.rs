use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agentbench_core::branches::{BranchReport, BranchRow, DROPPED, MERGED, OPEN};
use agentbench_core::{Id, IssuePatch, IssueSource, IssueState, NewComment, NewIssue, Project, Session, SessionId, SessionStatus, Worktree};
use rusqlite::{OptionalExtension, params};

use crate::git;
use crate::store::{Store, StoreError, now};

#[cfg(test)]
#[path = "branches_tests.rs"]
mod tests;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS branch_ledger (
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    reason TEXT NOT NULL DEFAULT '',
    problem TEXT NOT NULL DEFAULT '',
    unpushed INTEGER NOT NULL DEFAULT 0,
    head TEXT NOT NULL DEFAULT '',
    ahead INTEGER NOT NULL DEFAULT 0,
    owned INTEGER NOT NULL DEFAULT 0,
    idle INTEGER NOT NULL DEFAULT 0,
    node INTEGER NOT NULL DEFAULT 0,
    path TEXT NOT NULL DEFAULT '',
    issue_id INTEGER,
    filed INTEGER NOT NULL DEFAULT 0,
    told TEXT NOT NULL DEFAULT '',
    session TEXT,
    dirty TEXT NOT NULL DEFAULT '[]',
    last_commit_at INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    ended_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, name)
);
CREATE INDEX IF NOT EXISTS branch_ledger_issue ON branch_ledger(issue_id);
";

const AUTHOR: &str = "branches";
const SCANNED_AT: &str = "branches_scanned_at";
const TOLD: &str = "branches_told";
const TELL_AGAIN_MS: i64 = 24 * 60 * 60_000;
const NOTICE_ROWS: usize = 30;
const DIRTY_ROWS: usize = 20;
const DROPPED_REFS: &str = "refs/agentbench/dropped/";
const KEPT_REFS: &str = "refs/agentbench/kept/";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub project_id: Id,
    pub name: String,
    pub state: String,
    pub reason: String,
    pub problem: String,
    pub unpushed: bool,
    pub head: String,
    pub ahead: i64,
    pub owned: bool,
    pub idle: bool,
    pub node: Id,
    pub path: String,
    pub issue_id: Option<Id>,
    pub filed: bool,
    pub told: String,
    pub session: Option<SessionId>,
    pub dirty: Vec<String>,
    pub last_commit_at: i64,
    pub created_at: i64,
    pub ended_at: i64,
}

fn entry_row(r: &rusqlite::Row) -> rusqlite::Result<Entry> {
    Ok(Entry {
        project_id: r.get("project_id")?,
        name: r.get("name")?,
        state: r.get("state")?,
        reason: r.get("reason")?,
        problem: r.get("problem")?,
        unpushed: r.get("unpushed")?,
        head: r.get("head")?,
        ahead: r.get("ahead")?,
        owned: r.get("owned")?,
        idle: r.get("idle")?,
        node: r.get("node")?,
        path: r.get("path")?,
        issue_id: r.get("issue_id")?,
        filed: r.get("filed")?,
        told: r.get("told")?,
        session: r.get("session")?,
        dirty: serde_json::from_str(&r.get::<_, String>("dirty")?).unwrap_or_default(),
        last_commit_at: r.get("last_commit_at")?,
        created_at: r.get("created_at")?,
        ended_at: r.get("ended_at")?,
    })
}

type Result<T> = std::result::Result<T, StoreError>;

impl Store {
    pub fn branch_entries(&self, project: Option<Id>) -> Result<Vec<Entry>> {
        let db = self.read_db();
        let mut stmt = db.prepare("SELECT * FROM branch_ledger WHERE ?1 IS NULL OR project_id = ?1 ORDER BY project_id, last_commit_at, name")?;
        let rows = stmt.query_map([project], entry_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn branch_entry(&self, project: Id, name: &str) -> Result<Option<Entry>> {
        Ok(self.read_db().query_row("SELECT * FROM branch_ledger WHERE project_id = ?1 AND name = ?2", params![project, name], entry_row).optional()?)
    }

    pub fn save_branch(&self, e: &Entry) -> Result<()> {
        let db = self.db();
        db.execute(
            "INSERT OR REPLACE INTO branch_ledger (project_id, name, state, reason, problem, unpushed, head, ahead, owned, idle, node, path, issue_id, filed, told, session, dirty, last_commit_at, created_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                e.project_id,
                e.name,
                e.state,
                e.reason,
                e.problem,
                e.unpushed,
                e.head,
                e.ahead,
                e.owned,
                e.idle,
                e.node,
                e.path,
                e.issue_id,
                e.filed,
                e.told,
                e.session,
                serde_json::to_string(&e.dirty).unwrap_or_else(|_| "[]".into()),
                e.last_commit_at,
                e.created_at,
                e.ended_at
            ],
        )?;
        Ok(())
    }

    pub fn idle_branches(&self) -> u32 {
        self.read_db()
            .query_row("SELECT COUNT(*) FROM branch_ledger WHERE state = 'open' AND idle = 1 AND owned = 1", [], |r| r.get(0))
            .unwrap_or(0)
    }
}

fn log_failure<T>(what: &str, name: &str, done: std::result::Result<T, StoreError>) -> Option<T> {
    done.inspect_err(|e| tracing::error!("branch ledger: {what} {name}: {}", e.0)).ok()
}

fn save(store: &Store, e: &Entry) {
    log_failure("could not record", &e.name, store.save_branch(e));
}

fn issue_in_name(store: &Store, project: Id, name: &str) -> Option<Id> {
    let n: i64 = name.strip_prefix("issue-")?.split('-').next()?.parse().ok()?;
    store
        .read_db()
        .query_row(
            "SELECT id FROM issues WHERE project_id = ?1 AND ((source != 'github' AND id = ?2) OR (source = 'github' AND external_number = ?2)) LIMIT 1",
            params![project, n],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

fn fresh(store: &Store, project: Id, name: &str) -> Entry {
    let issue_id = issue_in_name(store, project, name);
    Entry {
        project_id: project,
        name: name.into(),
        state: OPEN.into(),
        owned: issue_id.is_some() || name.starts_with("swarm-"),
        issue_id,
        created_at: now(),
        ..Default::default()
    }
}

pub fn track(store: &Store, tree: &Worktree, session: Option<&Session>) {
    let Some(name) = tree.branch.as_deref().filter(|_| !tree.main) else { return };
    let Some(known) = log_failure("could not read", name, store.branch_entry(tree.project_id, name)) else { return };
    let before = known.clone();
    let mut e = known.unwrap_or_else(|| fresh(store, tree.project_id, name));
    if session.is_some() && e.state != OPEN {
        e = Entry { issue_id: e.issue_id, ..fresh(store, tree.project_id, name) };
    }
    if e.head.is_empty() {
        e.head = tree.head.clone().unwrap_or_default();
    }
    e.owned |= tree.owned;
    e.node = tree.node;
    e.path = tree.path.clone();
    if let Some(s) = session {
        e.session = Some(s.id);
        if s.issue_id.is_some() && s.issue_id != e.issue_id {
            e.issue_id = s.issue_id;
            e.filed = false;
        }
    }
    if before.as_ref() != Some(&e) {
        save(store, &e);
    }
}

pub fn track_session(store: &Store, session: SessionId) {
    let Ok(session) = store.session(session) else { return };
    if let Ok(tree) = store.worktree(session.worktree_id) {
        track(store, &tree, Some(&session));
    }
}

fn of_session(store: &Store, session: &Session) -> Option<Entry> {
    let tree = store.worktree(session.worktree_id).ok()?;
    let name = tree.branch.as_deref().filter(|_| !tree.main)?;
    if !store.branch_entry(tree.project_id, name).ok()?.is_some_and(|e| e.state == OPEN) {
        track(store, &tree, Some(session));
    }
    store.branch_entry(tree.project_id, name).ok().flatten()
}

pub fn merge_problem(store: &Store, session: &Session, problem: &str, unpushed: bool) {
    let Some(e) = of_session(store, session) else { return };
    let head = crate::autopilot::head_of(store, session).unwrap_or_else(|| e.head.clone());
    let ahead = if head == e.head { e.ahead } else { 0 };
    let next = Entry { problem: problem.into(), unpushed, head, ahead, ..e.clone() };
    if next != e {
        save(store, &next);
    }
}

pub fn kept_ref(node: Id, name: &str) -> String {
    format!("{KEPT_REFS}{node}/{name}")
}

fn is_landed(store: &Store, project: &Project, default: &str, name: &str, sha: &str) -> bool {
    name == default
        || git::merged_into_default(Path::new(&project.path), sha, default)
        || store
            .pull_requests(project.id)
            .unwrap_or_default()
            .iter()
            .any(|p| p.head_ref == name && p.head_sha == sha && p.state == "merged")
}

struct Repo {
    project: Project,
    main: PathBuf,
    default: String,
    heads: BTreeMap<String, String>,
    held: BTreeMap<String, String>,
    kept: BTreeMap<String, String>,
    dropped: BTreeSet<String>,
}

impl Repo {
    fn open(project: Project) -> std::result::Result<Repo, String> {
        let main = PathBuf::from(&project.path);
        let default = git::default_branch(&main, project.default_branch.as_deref()).ok_or("the project has no default branch")?;
        let refs = |prefix: &str| git::refs_under(&main, prefix).map(|r| r.into_iter().collect::<BTreeMap<_, _>>());
        Ok(Repo {
            heads: refs("refs/heads/")?,
            held: refs(&crate::node_git::node_ref(""))?,
            kept: refs(KEPT_REFS)?,
            dropped: refs(DROPPED_REFS)?.into_keys().collect(),
            project,
            main,
            default,
        })
    }

    fn of(store: &Store, project: Id) -> std::result::Result<Repo, String> {
        Repo::open(store.project(project).map_err(|e| e.0)?)
    }

    fn kept_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'a String, &'a String)> {
        self.kept.iter().filter(move |(k, _)| k.split_once('/').is_some_and(|(_, n)| n == name))
    }

    fn tips(&self, name: &str) -> BTreeSet<String> {
        self.heads.get(name).into_iter().chain(self.held.get(name)).chain(self.kept_of(name).map(|(_, sha)| sha)).cloned().collect()
    }

    fn unlanded(&self, store: &Store, name: &str) -> Vec<String> {
        let mut left: Vec<String> = self.tips(name).into_iter().filter(|t| !is_landed(store, &self.project, &self.default, name, t)).collect();
        if left.len() > 1 {
            left.sort_by_key(|t| std::cmp::Reverse(git::commits_ahead(&self.main, t, &self.default)));
        }
        left
    }

    fn open_tips(&self, store: &Store, e: &Entry) -> Vec<String> {
        let mut left = self.unlanded(store, &e.name);
        if self.tips(&e.name).is_empty() && !e.head.is_empty() && !is_landed(store, &self.project, &self.default, &e.name, &e.head) {
            left.push(e.head.clone());
        }
        left
    }

    fn forget_copies(&self, name: &str) {
        for (k, _) in self.kept_of(name) {
            if let Err(e) = git::delete_ref(&self.main, &format!("{KEPT_REFS}{k}")) {
                tracing::error!("could not delete the kept copy of {name}: {e}");
            }
        }
        if self.held.contains_key(name)
            && let Err(e) = git::delete_ref(&self.main, &crate::node_git::node_ref(name))
        {
            tracing::error!("could not delete the node copy of {name}: {e}");
        }
    }

    fn measure(&self, e: &mut Entry, tip: &str) {
        if e.head != tip || e.ahead == 0 {
            e.head = tip.into();
            e.ahead = git::commits_ahead(&self.main, tip, &self.default).max(1) as i64;
            e.last_commit_at = git::last_commit_at(&self.main, Some(tip)).unwrap_or_default();
        }
    }
}

fn comment(store: &Store, issue: Id, body: &str) {
    let note = NewComment { author: Some(AUTHOR.into()), body: body.into() };
    log_failure("could not comment on the issue of", body, store.add_comment(issue, &note));
}

fn settle(store: &Store, mut e: Entry, state: &str, reason: &str) {
    e.state = state.into();
    e.reason = reason.into();
    e.problem.clear();
    e.unpushed = false;
    e.idle = false;
    e.dirty.clear();
    e.ended_at = now();
    save(store, &e);
    tracing::info!("branch {} is {state}: {reason}", e.name);
    if let Some(issue) = e.issue_id.filter(|_| e.filed)
        && store.issue(issue).is_ok_and(|i| i.state != IssueState::Done)
    {
        comment(store, issue, &format!("{} is {state}: {reason}.", e.name));
        log_failure("could not finish the issue of", &e.name, store.update_issue(issue, &IssuePatch { state: Some(IssueState::Done), ..Default::default() }));
    }
}

pub fn carried(store: &Store, project: Id, name: &str, into: &str) {
    if let Some(mut e) = log_failure("could not read", name, store.branch_entry(project, name)).flatten().filter(|e| e.state == OPEN) {
        if let Ok(repo) = Repo::of(store, project)
            && let Some(tip) = repo.unlanded(store, name).into_iter().next()
        {
            e.head = tip;
        }
        settle(store, e, MERGED, &format!("its commits are on {into}"));
    }
}

pub(crate) fn verdict_text(store: &Store, session: Option<SessionId>) -> String {
    session
        .and_then(|s| store.latest_verdict(s).ok().flatten())
        .map(|v| if v.no_ship { format!("{}, held", v.verdict) } else { v.verdict })
        .unwrap_or_default()
}

#[derive(Debug, Default, PartialEq)]
pub struct Closed {
    pub deleted: bool,
    pub kept: Option<String>,
    pub issue: Option<Id>,
}

pub fn after_close(store: &Store, tree: &Worktree, left: Option<&str>) -> Closed {
    let Some(name) = tree.branch.as_deref().filter(|_| !tree.main) else { return Closed::default() };
    track(store, tree, None);
    let Some(mut e) = log_failure("could not read", name, store.branch_entry(tree.project_id, name)).flatten() else { return Closed::default() };
    let repo = match Repo::of(store, tree.project_id) {
        Ok(r) => r,
        Err(why) => return Closed { kept: Some(format!("{name}: {why}")), ..Default::default() },
    };
    if left.is_none() {
        e.node = 0;
    }
    if e.state != OPEN {
        if repo.unlanded(store, name).iter().all(|t| *t == e.head) {
            return Closed::default();
        }
        e = Entry { issue_id: e.issue_id, session: e.session, owned: e.owned, path: e.path, ..fresh(store, tree.project_id, name) };
    }
    let unlanded = repo.open_tips(store, &e);
    if tree.node != 0 && unlanded.is_empty() && left.is_none() && tree.head.as_deref() == Some(e.head.as_str()) && git::has_commit(&repo.main, &e.head) && !repo.heads.get(name).is_some_and(|tip| tip != &e.head) {
        let mut out = Closed::default();
        if repo.heads.contains_key(name) && repo.heads[name] == e.head {
            match git::drop_branch_at(&repo.main, name, &e.head) {
                Ok(()) => out.deleted = true,
                Err(why) => out.kept = Some(format!("{name}: {why}")),
            }
        }
        repo.forget_copies(name);
        let waits = e.unpushed && !git::pushed(&repo.main, &e.head, &repo.default);
        if waits { save(store, &e) } else { settle(store, e, MERGED, &format!("in {}", repo.default)) }
        return out;
    }
    if unlanded.is_empty() && left.is_none() && tree.node == 0 {
        let mut out = Closed::default();
        if let Some(tip) = repo.heads.get(name).filter(|tip| git::has_commit(&repo.main, tip)) {
            match git::drop_branch_at(&repo.main, name, tip) {
                Ok(()) => out.deleted = true,
                Err(why) => out.kept = Some(format!("{name}: {why}")),
            }
        }
        repo.forget_copies(name);
        let waits = e.unpushed && !git::pushed(&repo.main, &e.head, &repo.default);
        if waits { save(store, &e) } else { settle(store, e, MERGED, &format!("in {}", repo.default)) }
        return out;
    }
    if let Some(tip) = unlanded.first() {
        repo.measure(&mut e, tip);
    }
    let mut said = match unlanded.is_empty() {
        true => format!("{name}: everything committed is in {}", repo.default),
        false => format!("{name}: not merged into the default branch, {} commits are not in {} (last commit {})", e.ahead, repo.default, short(&e.head)),
    };
    if let Some(left) = left {
        said.push_str(&format!("; {left}"));
    }
    let verdict = verdict_text(store, e.session);
    let body = format!(
        "The session of branch {said}. Verdict: {}. The branch is tracked until it is merged, or dropped with a reason (`drop_branch`, or `agentbench-server branches drop`).",
        if verdict.is_empty() { "none" } else { &verdict }
    );
    let mark = format!("{} {}", e.head, left.unwrap_or_default());
    if e.told != mark {
        record_on_issue(store, &mut e, &body);
        e.told = mark;
    }
    save(store, &e);
    Closed { deleted: false, issue: e.issue_id, kept: Some(said) }
}

fn record_on_issue(store: &Store, e: &mut Entry, body: &str) {
    let known = e.issue_id.and_then(|i| store.issue(i).ok());
    if let Some(issue) = known {
        comment(store, issue.id, body);
        if issue.state == IssueState::Done && issue.source != IssueSource::Github && e.ahead > 0 {
            let back = IssuePatch { state: Some(IssueState::Review), ..Default::default() };
            log_failure("could not reopen the issue of", &e.name, store.update_issue(issue.id, &back));
        }
        return;
    }
    let new = NewIssue {
        project_id: e.project_id,
        title: format!("Unmerged branch {}: merge it or drop it", e.name),
        body: body.into(),
        state: Some(IssueState::Backlog),
        ..Default::default()
    };
    if let Some(issue) = log_failure("could not file an issue for", &e.name, store.add_issue(&new)) {
        e.issue_id = Some(issue.id);
        e.filed = true;
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(9)]
}

pub fn secure(store: &Store, tree: &Worktree) -> std::result::Result<Worktree, String> {
    let path = Path::new(&tree.path);
    if tree.node != 0 {
        crate::node_git::fetch_back(store, tree)?;
        return store.worktree(tree.id).map_err(|e| e.0);
    }
    let project = store.project(tree.project_id).map_err(|e| e.0)?;
    let main = Path::new(&project.path);
    let mut tree = tree.clone();
    match (git::current_branch(path), git::head(path)) {
        (Some(b), _) => tree.branch = Some(b),
        (None, Some(head)) if git::branches_with(main, &head).is_empty() && !git::landed(main, &head, project.default_branch.as_deref()) => {
            let name = format!("rescued-{}", short(&head));
            git::keep_ref(main, &format!("refs/heads/{name}"), &head)?;
            tree.branch = Some(name);
            tree.head = Some(head);
        }
        _ => {}
    }
    Ok(tree)
}

pub fn unmerged_of(store: &Store, issue: Id) -> Vec<String> {
    let rows: Vec<Entry> = store.branch_entries(None).unwrap_or_default().into_iter().filter(|e| e.issue_id == Some(issue) && e.state == OPEN).collect();
    if rows.is_empty() {
        return Vec::new();
    }
    if rows.iter().any(|e| Repo::of(store, e.project_id).is_err()) {
        return vec!["its repo cannot be opened".to_string()];
    }
    let trees = store.worktrees(None).unwrap_or_default();
    let mut out = Vec::new();
    for e in rows {
        let tree = trees.iter().find(|t| t.project_id == e.project_id && t.branch.as_deref() == Some(e.name.as_str()) && !t.main);
        if let Some(t) = tree.filter(|t| t.node != 0) {
            let asked = match crate::node_git::remote(Path::new(&t.path)) {
                Some(_) => crate::node_git::fetch_back(store, t).map(|_| ()),
                None => Err("it is offline".into()),
            };
            if let Err(why) = asked {
                out.push(format!("{} (its node could not be asked: {why})", e.name));
                continue;
            }
        }
        let Ok(repo) = Repo::of(store, e.project_id) else { continue };
        if let Some(tip) = repo.open_tips(store, &e).first() {
            out.push(format!("{} ({} commits)", e.name, git::commits_ahead(&repo.main, tip, &repo.default).max(1)));
        }
    }
    out
}

pub fn done_refusal(store: &Store, issue: Id) -> Option<String> {
    let open = unmerged_of(store, issue);
    (!open.is_empty()).then(|| {
        format!("#{issue} cannot be done: unmerged work on {}. Merge it, or drop it with a reason (drop_branch, or `agentbench-server branches drop`)", open.join(", "))
    })
}

pub fn project_named(store: &Store, named: &str) -> std::result::Result<Id, String> {
    let named = named.trim();
    let all = store.projects().map_err(|e| e.0)?;
    all.iter().find(|p| p.name == named || p.id.to_string() == named).map(|p| p.id).ok_or_else(|| format!("no project {named}"))
}

pub fn drop_branch(store: &Store, project: Id, name: &str, reason: &str, by: &str) -> std::result::Result<BranchRow, String> {
    let (name, reason) = (name.trim(), reason.trim());
    if reason.is_empty() {
        return Err("dropping a branch needs a reason".into());
    }
    let repo = Repo::of(store, project)?;
    if name == repo.default {
        return Err(format!("{name} is the default branch"));
    }
    let tips = repo.tips(name);
    let known = store.branch_entry(project, name).map_err(|e| e.0)?;
    let Some(mut e) = known.or_else(|| (!tips.is_empty()).then(|| fresh(store, project, name))) else {
        return Err(format!("no branch {name} in {}", repo.project.name));
    };
    let in_tree = store.worktrees(Some(project)).map_err(|e| e.0)?.into_iter().find(|t| t.branch.as_deref() == Some(name) && !t.missing);
    if let Some(t) = in_tree {
        return Err(format!("{name} is checked out in {}; close its session and worktree first", t.path));
    }
    if e.state != OPEN && tips.is_empty() {
        return Err(format!("{name} already ended: {}, {}", e.state, e.reason));
    }
    let mut pins: BTreeSet<String> = tips;
    if pins.is_empty() && git::has_commit(&repo.main, &e.head) {
        pins.insert(e.head.clone());
    }
    for tip in &pins {
        git::keep_ref(&repo.main, &format!("{DROPPED_REFS}{tip}"), tip)?;
    }
    if let Some(tip) = repo.heads.get(name).filter(|tip| git::has_commit(&repo.main, tip)) {
        e.head = tip.clone();
        git::drop_branch_at(&repo.main, name, tip)?;
    } else if let Some(tip) = pins.first() {
        e.head = tip.clone();
    }
    repo.forget_copies(name);
    let (issue, filed) = (e.issue_id, e.filed);
    let held: Vec<&str> = pins.iter().map(|p| short(p)).collect();
    let why = format!("{reason} (by {by}; {} stays under {DROPPED_REFS})", if held.is_empty() { "no commit".into() } else { held.join(", ") });
    settle(store, e, DROPPED, &why);
    if let Some(issue) = issue.filter(|_| !filed) {
        comment(store, issue, &format!("Branch {name} was dropped: {why}."));
    }
    let _ = store.log_autopilot(Some(project), issue, &format!("dropped branch {name}: {why}"));
    rows(store, true).into_iter().find(|r| r.project_id == project && r.name == name).ok_or_else(|| format!("{name} was dropped but is not listed"))
}

pub struct Scan<'a> {
    pub now: i64,
    pub grace_ms: i64,
    pub busy: &'a dyn Fn(&Session) -> bool,
    pub remove: bool,
    pub hosts: Vec<(Id, std::sync::Arc<agent_native::remote::RemoteHost>)>,
}

struct Clone {
    node: Id,
    main: PathBuf,
    heads: BTreeMap<String, String>,
    uncopied: BTreeSet<String>,
}

fn clones(repo: &mut Repo, s: &Scan) -> Vec<Clone> {
    let mut out = Vec::new();
    for (node, host) in &s.hosts {
        let found = crate::node_git::clone_heads(host, &repo.project);
        let (main, heads) = match found {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(why) => {
                tracing::warn!("branch scan: node {node} did not list the branches of {}: {why}", repo.project.name);
                continue;
            }
        };
        let heads: BTreeMap<String, String> = heads.into_iter().collect();
        let mut uncopied = BTreeSet::new();
        for (name, sha) in heads.iter().filter(|(n, _)| **n != repo.default) {
            let here = kept_ref(*node, name);
            let key = format!("{node}/{name}");
            if repo.kept.get(&key) == Some(sha) {
                continue;
            }
            let known = repo.heads.get(name) == Some(sha) || repo.held.get(name) == Some(sha) || repo.dropped.contains(sha);
            let there = known || git::has_commit(&repo.main, sha);
            if known || there && git::merged_into_default(&repo.main, sha, &repo.default) {
                if repo.kept.remove(&key).is_some()
                    && let Err(why) = git::delete_ref(&repo.main, &here)
                {
                    tracing::error!("branch scan: the old copy of {name} could not be deleted: {why}");
                }
                continue;
            }
            let brought = match there {
                true => git::keep_ref(&repo.main, &here, sha),
                false => crate::node_git::bring(host, &main, &format!("refs/heads/{name}"), &repo.default, &repo.main, &here).map(|_| ()),
            };
            match brought {
                Ok(()) => {
                    repo.kept.insert(key, sha.clone());
                }
                Err(why) => {
                    tracing::error!("branch scan: {name} could not be copied from node {node}: {why}");
                    uncopied.insert(sha.clone());
                }
            }
        }
        out.push(Clone { node: *node, main, heads, uncopied });
    }
    out
}

pub fn scan(store: &Store, s: &Scan) -> Vec<(Id, String)> {
    let mut deleted = Vec::new();
    let began = std::time::Instant::now();
    let sessions = store.sessions().unwrap_or_default();
    for project in store.projects().unwrap_or_default().into_iter().filter(|p| p.has_worktrees() && Path::new(&p.path).is_dir()) {
        let (id, label) = (project.id, project.name.clone());
        let mut repo = match Repo::open(project) {
            Ok(r) => r,
            Err(why) => {
                tracing::warn!("branch scan of {label}: {why}");
                continue;
            }
        };
        let clones = clones(&mut repo, s);
        let trees = store.worktrees(Some(id)).unwrap_or_default();
        for t in trees.iter().filter(|t| !t.main && !t.missing) {
            let last = sessions.iter().filter(|o| o.worktree_id == t.id).max_by_key(|o| o.created_at);
            let same = last.is_some_and(|l| {
                t.branch.as_deref().and_then(|b| store.branch_entry(id, b).ok().flatten()).is_some_and(|e| e.session == Some(l.id))
            });
            track(store, t, last.filter(|_| !same));
        }
        let mut names: BTreeSet<String> = repo.heads.keys().chain(repo.held.keys()).cloned().collect();
        names.extend(repo.kept.keys().filter_map(|k| k.split_once('/')).map(|(_, n)| n.to_string()));
        names.extend(clones.iter().flat_map(|c| c.heads.keys().cloned()));
        names.extend(store.branch_entries(Some(id)).unwrap_or_default().into_iter().filter(|e| e.state == OPEN).map(|e| e.name));
        names.remove(&repo.default);
        for name in names {
            if look(store, s, &repo, &clones, &trees, &sessions, &name) {
                deleted.push((id, name));
            }
        }
    }
    let _ = store.set_setting(SCANNED_AT, &s.now.to_string());
    tracing::info!("branch scan took {:?}, {} merged branches deleted", began.elapsed(), deleted.len());
    deleted
}

fn look(store: &Store, s: &Scan, repo: &Repo, clones: &[Clone], trees: &[Worktree], sessions: &[Session], name: &str) -> bool {
    let known = store.branch_entry(repo.project.id, name).ok().flatten();
    let tree = trees.iter().find(|t| t.branch.as_deref() == Some(name) && !t.main && !t.missing);
    let here = trees.iter().any(|t| t.main && t.branch.as_deref() == Some(name));
    let tips = repo.tips(name);
    let unlanded = repo.unlanded(store, name);
    let node_heads: Vec<(Id, &String)> = clones.iter().filter_map(|c| c.heads.get(name).map(|sha| (c.node, sha))).collect();
    let uncopied = |sha: &str| clones.iter().any(|c| c.uncopied.contains(sha));
    if known.is_none() && unlanded.is_empty() && issue_in_name(store, repo.project.id, name).is_none() {
        return false;
    }
    let mut e = known.clone().unwrap_or_else(|| fresh(store, repo.project.id, name));
    let dirty = tree.map(|t| dirty_of(Path::new(&t.path))).unwrap_or_default();
    if e.state != OPEN {
        if dirty.is_empty() && unlanded.iter().all(|t| *t == e.head || repo.dropped.contains(t)) && node_heads.iter().all(|(_, sha)| **sha == e.head && !uncopied(sha)) {
                let judged: BTreeSet<String> = std::iter::once(e.head.clone()).collect();
            if !s.remove {
                return false;
            }
            return s.remove && e.owned && !here && tree.is_none() && delete(repo, clones, name, &judged);
        }
        e = Entry { issue_id: e.issue_id, session: e.session, owned: e.owned, ..fresh(store, repo.project.id, name) };
    }
    if let Some((node, sha)) = clones.iter().find_map(|c| Some((c.node, c.heads.get(name)?))).filter(|_| !repo.heads.contains_key(name)) {
        e.node = node;
        if tips.is_empty() && e.head != *sha {
            e.head = sha.clone();
            e.ahead = 0;
        }
    }
    if tips.is_empty() && tree.is_none() {
        vanished(store, s, repo, e, known.as_ref());
        return false;
    }
    if e.unpushed && unlanded.is_empty() && git::pushed(&repo.main, &e.head, &repo.default) {
        e.unpushed = false;
        e.problem.clear();
    }
    if node_heads.iter().any(|(_, sha)| !tips.contains(*sha) || uncopied(sha)) {
        let sha = node_heads.first().map(|(_, s)| (*s).clone()).unwrap_or_default();
        e.head = sha.clone();
        e.problem = format!("the node head {} of {name} was not copied to the primary, so it is not known to be merged", short(&sha));
        if known.as_ref() != Some(&e) {
            save(store, &e);
        }
        return false;
    }
    if unlanded.is_empty() && tree.is_none() && !here && !e.unpushed {
        let owned = e.owned;
        if e.head.is_empty() || !tips.contains(&e.head) {
            e.head = tips.first().cloned().unwrap_or_default();
        }
        settle(store, e, MERGED, &format!("in {}", repo.default));
        return s.remove && owned && delete(repo, clones, name, &tips);
    }
    match unlanded.first() {
        Some(tip) => repo.measure(&mut e, tip),
        None => e.ahead = 0,
    }
    e.dirty = dirty;
    let busy = tree.is_some_and(|t| sessions.iter().any(|o| o.worktree_id == t.id && (s.now - o.updated_at < s.grace_ms || (s.busy)(o))));
    let latest = e.last_commit_at.max(tree.map_or(0, |t| t.created_at));
    e.idle = !busy && s.now - latest >= s.grace_ms && (e.ahead > 0 || !e.dirty.is_empty() || !e.problem.is_empty());
    if known.as_ref() != Some(&e) {
        save(store, &e);
    }
    false
}

fn vanished(store: &Store, s: &Scan, repo: &Repo, mut e: Entry, known: Option<&Entry>) {
    if e.node != 0 && !s.hosts.iter().any(|(n, _)| *n == e.node) {
        let why = match store.node(e.node) {
            Ok(_) => "its node is offline, so its commits could not be checked",
            Err(_) => "its node was removed before its commits were copied here",
        };
        if e.problem != why {
            save(store, &Entry { problem: why.into(), idle: true, ..e });
        }
        return;
    }
    if e.head.is_empty() {
        settle(store, e, MERGED, "it never had a commit");
        return;
    }
    if is_landed(store, &repo.project, &repo.default, &e.name, &e.head) {
        if e.unpushed && !git::pushed(&repo.main, &e.head, &repo.default) {
            e.idle = true;
            if known != Some(&e) {
                save(store, &e);
            }
            return;
        }
        settle(store, e, MERGED, &format!("in {}", repo.default));
        return;
    }
    let on = git::branches_with(&repo.main, &e.head);
    if let Some(other) = on.first() {
        let mut next = store.branch_entry(e.project_id, other).ok().flatten().unwrap_or_else(|| fresh(store, e.project_id, other));
        if next.issue_id.is_none() {
            next.issue_id = e.issue_id;
            next.filed = e.filed;
            next.owned |= e.owned;
            save(store, &next);
            e.filed = false;
        }
        settle(store, e, MERGED, &format!("its commits are on {other}"));
        return;
    }
    let there = git::has_commit(&repo.main, &e.head);
    if there && let Err(why) = git::keep_ref(&repo.main, &kept_ref(0, &e.name), &e.head) {
        tracing::error!("the last commit of {} could not be kept: {why}", e.name);
    }
    e.problem = match there {
        true => format!("the branch was deleted outside agentbench, its last commit {} is kept", short(&e.head)),
        false => format!("the branch is gone and its last commit {} is not in this repo", short(&e.head)),
    };
    e.ahead = e.ahead.max(1);
    e.idle = true;
    if known != Some(&e) {
        save(store, &e);
    }
}

fn delete(repo: &Repo, clones: &[Clone], name: &str, judged: &BTreeSet<String>) -> bool {
    let mut gone = false;
    if let Some(tip) = repo.heads.get(name) {
        if judged.contains(tip) {
            match git::drop_branch_at(&repo.main, name, tip) {
                Ok(()) => gone = true,
                Err(why) => tracing::warn!("merged branch {name} could not be deleted: {why}"),
            }
        } else {
            tracing::warn!("merged branch {name} moved from a judged head and was kept");
        }
    }
    for c in clones.iter().filter(|c| c.heads.contains_key(name)).filter(|c| c.heads.get(name).is_some_and(|sha| judged.contains(sha))) {
        let sha = c.heads[name].clone();
        match git::drop_branch_at(&c.main, name, &sha) {
            Ok(()) => gone = true,
            Err(why) => tracing::warn!("merged branch {name} could not be deleted on node {}: {why}", c.node),
        }
    }
    repo.forget_copies(name);
    gone
}

fn dirty_of(path: &Path) -> Vec<String> {
    match git::tracked_and_untracked(path) {
        Ok((tracked, untracked)) => tracked.into_iter().chain(untracked.into_iter().filter(|f| !crate::worktree_sweep::is_build_output(f))).take(DIRTY_ROWS).collect(),
        Err(why) => vec![format!("git status failed: {why}")],
    }
}

pub fn scan_now(runner: &crate::runner::Runner, at: i64, remove: bool) -> Vec<(Id, String)> {
    let store = runner.store();
    let busy = |s: &Session| {
        runner.is_running(s.id)
            || matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
            || crate::merging::shown(store, s).is_some_and(|m| m.phase != agentbench_core::MergePhase::Failed)
    };
    let nodes = store.nodes().unwrap_or_default().into_iter().filter(|n| !n.revoked);
    let hosts = nodes.filter_map(|n| Some((n.id, runner.links.remote(n.id)?))).collect();
    scan(store, &Scan { now: at, grace_ms: crate::worktree_sweep::GRACE_MS, busy: &busy, remove, hosts })
}

pub fn rows(store: &Store, ended: bool) -> Vec<BranchRow> {
    let projects: BTreeMap<Id, String> = store.projects().unwrap_or_default().into_iter().map(|p| (p.id, p.name)).collect();
    let nodes: BTreeMap<Id, String> = store.nodes().unwrap_or_default().into_iter().map(|n| (n.id, n.name)).collect();
    let trees = store.worktrees(None).unwrap_or_default();
    store
        .branch_entries(None)
        .unwrap_or_default()
        .into_iter()
        .map(|e| {
            let worktree = trees.iter().find(|t| t.project_id == e.project_id && !t.main && t.branch.as_deref() == Some(e.name.as_str()));
            BranchRow {
                project: projects.get(&e.project_id).cloned().unwrap_or_default(),
                node_name: nodes.get(&e.node).cloned().unwrap_or_default(),
                issue_state: e.issue_id.and_then(|i| store.issue(i).ok()).map(|i| i.state.as_str().to_string()).unwrap_or_default(),
                session_open: e.session.is_some_and(|s| store.session(s).is_ok()),
                verdict: verdict_text(store, e.session),
                worktree: worktree.map(|t| t.path.clone()).unwrap_or_default(),
                project_id: e.project_id,
                name: e.name,
                state: e.state,
                reason: e.reason,
                problem: e.problem,
                head: e.head,
                ahead: e.ahead.max(0) as u64,
                owned: e.owned,
                idle: e.idle,
                node: e.node,
                issue_id: e.issue_id,
                session: e.session,
                dirty: e.dirty,
                last_commit_at: e.last_commit_at,
                created_at: e.created_at,
                ended_at: e.ended_at,
            }
        })
        .filter(|r| ended || r.listed())
        .collect()
}

pub fn report(store: &Store) -> BranchReport {
    BranchReport {
        at: store.setting(SCANNED_AT).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0),
        branches: rows(store, false),
        worktrees: crate::worktree_sweep::load_kept(store),
    }
}

pub fn report_text(r: &BranchReport, now: i64) -> String {
    let mut out = match r.at {
        0 => "never scanned\n".to_string(),
        at => format!("scanned {} ago, {} unmerged branches\n", agentbench_core::span((now - at).max(0)), r.branches.len()),
    };
    for b in &r.branches {
        out.push_str(&format!("- {}: {}{}: {}\n", b.project, b.name, if b.idle { " (idle)" } else { "" }, b.line(now)));
    }
    if !r.worktrees.is_empty() {
        out.push_str(&crate::worktree_sweep::kept_text(&r.worktrees, usize::MAX));
    }
    out
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Told {
    at: i64,
    marks: BTreeSet<String>,
}

pub fn untold(store: &Store) {
    log_failure("could not reset the notice of", "all projects", store.delete_setting(TOLD));
}

fn branch_mark(r: &BranchRow) -> String {
    format!("{}/{}/{}/{}/{}", r.project_id, r.name, r.head, r.problem, r.dirty.join(","))
}

fn tree_mark(k: &agentbench_core::KeptWorktree) -> String {
    format!("{}/{}", k.path, k.dirty.join(","))
}

pub fn notice(store: &Store, now: i64) -> Option<String> {
    let mut idle: Vec<BranchRow> = rows(store, false).into_iter().filter(|r| r.idle && r.owned).collect();
    let total = idle.len();
    let mut marks: BTreeSet<String> = idle.iter().map(branch_mark).collect();
    let mut trees: Vec<_> = crate::worktree_sweep::load_kept(store)
        .into_iter()
        .filter(|k| !k.dirty.is_empty() && !idle.iter().any(|r| r.worktree == k.path))
        .filter(|k| now - k.since >= crate::worktree_sweep::GRACE_MS && !k.busy)
        .collect();
    marks.extend(trees.iter().map(tree_mark));
    let told: Told = store.setting(TOLD).ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let daily = !marks.is_empty() && now - told.at >= TELL_AGAIN_MS;
    let due = daily || !marks.is_subset(&told.marks);
    if !daily {
        idle.retain(|r| !told.marks.contains(&branch_mark(r)));
        trees.retain(|k| !told.marks.contains(&tree_mark(k)));
    }
    let at = if daily { now } else { told.at };
    if let Ok(text) = serde_json::to_string(&Told { at, marks }) {
        let _ = store.set_setting(TOLD, &text);
    }
    if !due {
        return None;
    }
    let what = if daily { "all of them" } else { "the new ones" };
    let mut out = format!("{total} branches hold unmerged work that nobody is working on, {what} are below and list_branches has every one. Each ends merged, or dropped with a reason (drop_branch).\n");
    for r in idle.iter().take(NOTICE_ROWS) {
        out.push_str(&format!("- {}: {}: {}\n", r.project, r.name, r.line(now)));
    }
    if idle.len() > NOTICE_ROWS {
        out.push_str(&format!("- and {} more\n", idle.len() - NOTICE_ROWS));
    }
    if !trees.is_empty() {
        out.push_str("Idle worktrees with uncommitted work, kept until someone commits or discards it:\n");
        for k in trees.iter().take(NOTICE_ROWS) {
            out.push_str(&format!("- {}: {} ({})\n", k.project, k.path, k.why));
        }
        if trees.len() > NOTICE_ROWS {
            out.push_str(&format!("- and {} more\n", trees.len() - NOTICE_ROWS));
        }
    }
    Some(out)
}
