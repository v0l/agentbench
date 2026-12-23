use crate::agent::Api;
use crate::runner::{Origin, Runner};
use crate::store::Store;
use crate::tools::StoreApi;
use agentbench_core::{Id, PressureState, Project, Session, SessionId, Worktree};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::hash::{Hash, Hasher};
use std::path::Path;

const REPLY_MAX: usize = 1500;
const WAIT_HOLD_MS: i64 = 10_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Child {
    pub base: String,
    #[serde(default)]
    pub each: bool,
    #[serde(default)]
    pub told: u64,
}

fn key(id: SessionId) -> String {
    format!("swarm_child_{id}")
}

pub(crate) fn child(store: &Store, id: SessionId) -> Option<Child> {
    store.setting(&key(id)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

fn remember(store: &Store, id: SessionId, child: &Child) -> Result<(), String> {
    store.set_setting(&key(id), &serde_json::to_string(child).map_err(|e| e.to_string())?).map_err(|e| e.0)
}

fn text<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    v.get(name).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
}

fn running_on(store: &Store, me: SessionId, node: Id) -> u32 {
    store
        .sessions()
        .unwrap_or_default()
        .iter()
        .filter(|s| s.id != me && s.parent.is_some() && s.status.busy())
        .filter(|s| store.worktree(s.worktree_id).is_ok_and(|w| w.node == node))
        .count() as u32
}

fn primary_cap(runner: &Runner, running: u32) -> (u32, String) {
    let store = runner.store();
    let configured = crate::autopilot::number(store, "autopilot_cap", crate::autopilot::DEFAULT_CAP);
    if !crate::pressure::enabled(store) {
        return (configured, format!("the worker cap is {configured}"));
    }
    let limits = crate::pressure::limits(store);
    let m = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
    let cap = m.decision(configured, running, m.last_at(), &limits).effective_cap;
    let why = if cap < configured {
        format!("host pressure holds the worker cap at {cap} of {configured}")
    } else {
        format!("the worker cap is {configured}")
    };
    (cap, why)
}

fn node_room(runner: &Runner, me: SessionId, node: Id, name: &str) -> Result<(), String> {
    let cap = crate::placing::node_host_caps(runner).into_iter().find(|h| h.name == name).map_or(0, |h| h.cap);
    let running = running_on(runner.store(), me, node);
    if running < cap {
        return Ok(());
    }
    let state = runner.links.state(node).pressure;
    Err(if state == PressureState::Ok {
        format!("node {name} is full: {running} running, its cap is {cap}")
    } else {
        format!("node {name} is under {} and takes no more", state.as_str())
    })
}

fn free_branch(main: &Path, me: SessionId, from: usize) -> String {
    let parent: String = me.to_string().chars().take(8).collect();
    (from..)
        .map(|n| format!("swarm-{parent}-{n}"))
        .find(|b| !crate::git::branch_exists(main, b))
        .unwrap_or_default()
}

struct Parent {
    project: Project,
    tree: Worktree,
    branch: Option<String>,
    head: String,
}

fn parent_of(store: &Store, me: &Session) -> Result<Parent, String> {
    let project = store.project(me.project_id).map_err(|e| e.0)?;
    if !project.has_worktrees() {
        return Err("this project is not a git repo, so children cannot get worktrees".into());
    }
    let tree = store.worktree(me.worktree_id).map_err(|e| e.0)?;
    if tree.node != 0 {
        crate::node_git::fetch_back(store, &tree)?;
    }
    let at = Path::new(&tree.path);
    let head = crate::git::head(at).ok_or_else(|| format!("{} has no commit to branch from", tree.path))?;
    let branch = crate::git::current_branch(at);
    Ok(Parent { project, tree, branch, head })
}

fn place(
    api: &StoreApi,
    runner: &Runner,
    me: &Session,
    parent: &Parent,
    spec: &Value,
    node: Option<&str>,
    index: usize,
) -> Result<Worktree, String> {
    let store = runner.store();
    let main = Path::new(&parent.project.path);
    let branch = match text(spec, "branch") {
        Some(b) if crate::git::branch_exists(main, b) => return Err(format!("branch {b} already exists; name a new one")),
        Some(b) => b.to_string(),
        None => free_branch(main, me.id, index + 1),
    };
    let Some(name) = node else {
        if parent.tree.node != 0 && parent.branch.is_none() {
            return Err("this worktree is on a node with no branch checked out; check out a branch first".into());
        }
        return crate::projects::add_worktree(store, parent.project.id, &branch, Some(&parent.head)).map_err(|e| e.0);
    };
    let node = api.linked_node(name)?;
    node_room(runner, me.id, node.id, &node.name)?;
    let host = runner.links.remote(node.id).ok_or_else(|| format!("node {} is offline", node.name))?;
    if let Some(b) = &parent.branch {
        crate::node_git::send_branch(&host, &parent.project, b)?;
    }
    crate::node_git::add_worktree(store, &host, node.id, &parent.project, &branch, Some(&parent.head))
}

fn start_one(
    api: &StoreApi,
    me: &Session,
    tree: &Worktree,
    args: &Value,
    spec: &Value,
) -> Result<Value, String> {
    let mut call = json!({ "worktree": tree.id });
    for name in ["prompt", "title", "agent", "model"] {
        if let Some(v) = text(spec, name).or_else(|| (name == "agent" || name == "model").then(|| text(args, name)).flatten()) {
            call[name] = json!(v);
        }
    }
    for name in ["issue", "force"] {
        if let Some(v) = spec.get(name).filter(|v| !v.is_null()) {
            call[name] = v.clone();
        }
    }
    if call.get("model").is_none() && call.get("issue").is_none() {
        call["model"] = json!("low");
    }
    api.call("start_session", &call, me.id)
}

pub(crate) fn start(api: &StoreApi, me: &Session, args: &Value) -> Result<Value, String> {
    let runner = api.runner.get()?;
    let store = runner.store();
    let specs = args
        .get("children")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
        .ok_or("give `children`: a list of {prompt, title, branch, model, node, agent, issue}")?;
    let each = match text(args, "report") {
        None | Some("all") => false,
        Some("next") => true,
        Some(other) => return Err(format!("`report` is all or next, not {other}")),
    };
    if let Some(i) = specs.iter().position(|c| text(c, "prompt").is_none() && c.get("issue").and_then(Value::as_i64).is_none()) {
        return Err(format!("child {} has no `prompt` and no `issue`", i + 1));
    }
    let parent = parent_of(store, me)?;
    let mut running = running_on(store, me.id, 0);
    let (mut started, mut refused) = (Vec::new(), Vec::new());
    for (i, spec) in specs.iter().enumerate() {
        let node = text(spec, "node").or_else(|| text(args, "node"));
        let room = match node {
            Some(_) => Ok(()),
            None => {
                let (cap, why) = primary_cap(&runner, running);
                if running < cap { Ok(()) } else { Err(format!("no room: {running} child sessions are running and {why}")) }
            }
        };
        let done = room.and_then(|()| place(api, &runner, me, &parent, spec, node, i)).and_then(|tree| {
            match start_one(api, me, &tree, args, spec) {
                Ok(v) => Ok((tree, v)),
                Err(why) => {
                    let _ = crate::projects::tidy_worktree(store, tree.id, true, Some(me.worktree_id));
                    Err(why)
                }
            }
        });
        match done {
            Ok((tree, v)) => {
                let id: SessionId = serde_json::from_value(v["session"].clone()).map_err(|e| e.to_string())?;
                remember(store, id, &Child { base: parent.head.clone(), each, told: 0 })?;
                if node.is_none() {
                    running += 1;
                }
                started.push(json!({
                    "session": id,
                    "title": v["title"],
                    "model": v["model"],
                    "branch": tree.branch,
                    "cwd": tree.path,
                    "node": tree.node_name,
                }));
            }
            Err(why) => refused.push(json!({ "child": i + 1, "title": text(spec, "title"), "why": why })),
        }
    }
    if started.is_empty() {
        let why: Vec<String> = refused.iter().filter_map(|r| r["why"].as_str().map(str::to_string)).collect();
        return Err(format!("no child was started: {}", why.join("; ")));
    }
    let mut out = json!({ "started": started, "base": parent.head });
    if !refused.is_empty() {
        out["not_started"] = json!(refused);
    }
    if crate::git::is_dirty(Path::new(&parent.tree.path)).unwrap_or(false) {
        out["note"] = json!("children start from your last commit; your uncommitted changes are not in their worktrees");
    }
    Ok(out)
}

fn children(store: &Store, parent: SessionId) -> Vec<(Session, Child)> {
    let mut found: Vec<(Session, Child)> = store
        .sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.parent == Some(parent))
        .filter_map(|s| child(store, s.id).map(|c| (s, c)))
        .collect();
    found.sort_by_key(|(s, _)| (s.created_at, s.id.to_string()));
    found
}

fn busy(runner: &Runner, s: &Session) -> bool {
    s.status.busy() || runner.is_running(s.id)
}

fn mark_of(store: &Store, s: &Session) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.status.as_str().hash(&mut h);
    crate::autopilot::last_reply(store, s.id).hash(&mut h);
    h.finish().max(1)
}

fn row(store: &Store, s: &Session, c: &Child) -> Value {
    let tree = store.worktree(s.worktree_id).ok();
    let at = tree.as_ref().map(|t| Path::new(t.path.as_str()));
    let stat = at.and_then(|at| crate::git::diff_stat(at, &c.base).ok()).unwrap_or_default();
    json!({
        "session": s.id,
        "title": s.title,
        "state": s.status.as_str(),
        "branch": tree.as_ref().and_then(|t| t.branch.clone()),
        "last_reply": crate::autopilot::last_reply(store, s.id),
        "diff_stat": stat,
        "uncommitted": at.is_some_and(|at| crate::git::is_dirty(at).unwrap_or(false)),
    })
}

fn told(store: &Store, rows: &[&(Session, Child)]) {
    for (s, c) in rows {
        let _ = remember(store, s.id, &Child { told: mark_of(store, s), ..c.clone() });
    }
}

fn waiting_key(parent: SessionId) -> String {
    format!("swarm_waiting_{parent}")
}

fn is_waiting(store: &Store, parent: SessionId) -> bool {
    store
        .setting(&waiting_key(parent))
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .is_some_and(|until| crate::store::now() < until)
}

fn describe(row: &Value) -> String {
    let text = |name: &str| row[name].as_str().unwrap_or_default().trim().to_string();
    let mut out = format!(
        "Child {} (\"{}\", branch {}) is {}.",
        text("session"),
        text("title"),
        text("branch"),
        text("state")
    );
    if row["uncommitted"] == json!(true) {
        out.push_str(" It has uncommitted changes.");
    }
    let stat = text("diff_stat");
    out.push_str(&format!("\nDiff:\n{}", if stat.is_empty() { "no commits" } else { &stat }));
    let reply: String = text("last_reply").chars().take(REPLY_MAX).collect();
    out.push_str(&format!("\nLast reply:\n{reply}"));
    out
}

pub(crate) fn finished(runner: &Runner, done: &Session) -> bool {
    let store = runner.store();
    let Some((parent, mine)) = done.parent.zip(child(store, done.id)) else { return false };
    let Ok(parent) = store.session(parent) else { return false };
    let report = {
        let _lock = runner.claims.lock().unwrap_or_else(|e| e.into_inner());
        if is_waiting(store, parent.id) {
            return true;
        }
        let all = children(store, parent.id);
        if !mine.each && all.iter().any(|(s, _)| busy(runner, s)) {
            return true;
        }
        let fresh: Vec<&(Session, Child)> = all
            .iter()
            .filter(|(s, c)| (!mine.each || s.id == done.id) && c.told != mark_of(store, s))
            .collect();
        if fresh.is_empty() {
            return true;
        }
        told(store, &fresh);
        let rows: Vec<String> = fresh.iter().map(|(s, c)| describe(&row(store, s, c))).collect();
        let left = all.iter().filter(|(s, _)| busy(runner, s)).count();
        let head = if left == 0 {
            "Your child sessions have finished.".to_string()
        } else {
            format!("A child session finished, {left} still running.")
        };
        format!("{head} Merge with merge_child.\n\n{}", rows.join("\n\n"))
    };
    let _ = runner.tell(&parent, &report, Origin::new("watch", Some(done.id)));
    true
}

pub(crate) fn wait(api: &StoreApi, me: &Session, args: &Value) -> Result<Value, String> {
    let runner = api.runner.get()?;
    let store = runner.store();
    let each = match text(args, "until") {
        None | Some("all") => false,
        Some("next") => true,
        Some(other) => return Err(format!("`until` is all or next, not {other}")),
    };
    let last = args.get("last").and_then(Value::as_bool).unwrap_or(false);
    let _lock = runner.claims.lock().unwrap_or_else(|e| e.into_inner());
    let all = children(store, me.id);
    if all.is_empty() {
        return Err("this session has no children; start_children makes them".into());
    }
    let running: Vec<SessionId> = all.iter().filter(|(s, _)| busy(&runner, s)).map(|(s, _)| s.id).collect();
    let ready: Vec<&(Session, Child)> = if each {
        all.iter()
            .filter(|(s, c)| !busy(&runner, s) && c.told != mark_of(store, s))
            .take(1)
            .collect()
    } else if running.is_empty() {
        all.iter().collect()
    } else {
        Vec::new()
    };
    let done = !ready.is_empty() || running.is_empty();
    if done || last {
        store.delete_setting(&waiting_key(me.id)).map_err(|e| e.0)?;
    } else {
        let until = crate::store::now() + WAIT_HOLD_MS;
        store.set_setting(&waiting_key(me.id), &until.to_string()).map_err(|e| e.0)?;
    }
    told(store, &ready);
    let rows: Vec<Value> = ready.iter().map(|(s, c)| row(store, s, c)).collect();
    Ok(json!({ "ready": done, "children": rows, "running": running }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use agentbench_core::Automation;

    pub(super) struct Rig {
        pub store: Store,
        pub runner: Runner,
        pub parent: Session,
        pub _dir: tempfile::TempDir,
    }

    pub(super) fn sh(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    pub(super) fn commit(dir: &Path, file: &str, body: &str) {
        std::fs::write(dir.join(file), body).unwrap();
        sh(dir, &["add", file]);
        sh(dir, &["commit", "-q", "-m", file]);
    }

    pub(super) fn rig(script: &str) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("demo");
        crate::git::testing::repo(&repo);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "user.email", "t@t"]);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &repo, None, false).unwrap();
        let runner = Runner::new(store.clone(), vec![crate::autopilot::tests::named_agent("echo", script)]);
        store.set_setting(crate::ledger::HOLD_SETTING, "0").unwrap();
        crate::autopilot::tests::set_level(&store, project.id, Some(Automation::Ship));
        let tree = crate::projects::add_worktree(&store, project.id, "feature", None).unwrap();
        commit(Path::new(&tree.path), "parent.txt", "parent\n");
        let parent = store.add_session(tree.id, "echo", "parent", None, None).unwrap();
        Rig { store, runner, parent, _dir: dir }
    }

    impl Rig {
        pub(super) fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            self.runner.tools().call(tool, &args, self.parent.id)
        }

        pub(super) fn tree(&self, id: SessionId) -> Worktree {
            self.store.worktree(self.store.session(id).unwrap().worktree_id).unwrap()
        }

        pub(super) async fn settled(&self) {
            for _ in 0..500 {
                if self.store.sessions().unwrap().iter().all(|s| !s.status.busy() && !self.runner.is_running(s.id)) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("sessions stayed busy");
        }
    }

    pub(super) const DONE: &str = r#"cat >/dev/null; echo '{"text":"done"}'"#;

    pub(super) fn ids(out: &Value) -> Vec<SessionId> {
        out["started"].as_array().unwrap().iter().map(|s| serde_json::from_value(s["session"].clone()).unwrap()).collect()
    }

    pub(super) fn three() -> Value {
        json!({"children": [{"prompt": "one", "title": "one"}, {"prompt": "two", "title": "two"}, {"prompt": "three", "title": "three"}]})
    }

    #[tokio::test]
    async fn one_call_starts_each_child_in_its_own_worktree_from_the_parents_commit() {
        let r = rig(DONE);
        let out = r.call("start_children", three()).unwrap();
        let ids = ids(&out);
        assert_eq!(ids.len(), 3, "{out}");
        let mut trees = Vec::new();
        for id in &ids {
            let s = r.store.session(*id).unwrap();
            assert_eq!(s.parent, Some(r.parent.id));
            assert_eq!(s.model.as_deref(), Some("low"), "cheap by default");
            let tree = r.tree(*id);
            assert!(Path::new(&tree.path).join("parent.txt").is_file(), "{}", tree.path);
            trees.push(tree.path);
        }
        trees.sort();
        trees.dedup();
        assert_eq!(trees.len(), 3);
        r.settled().await;
    }

    #[tokio::test]
    async fn children_past_the_worker_cap_are_refused_and_leave_no_worktree() {
        let r = rig("cat >/dev/null; sleep 30");
        r.store.set_setting("autopilot_cap", "2").unwrap();
        let out = r.call("start_children", three()).unwrap();
        assert_eq!(ids(&out).len(), 2, "{out}");
        assert!(out["not_started"][0]["why"].as_str().unwrap().contains("worker cap is 2"), "{out}");
        assert_eq!(r.store.worktrees(Some(r.parent.project_id)).unwrap().len(), 4);
        for id in ids(&out) {
            r.runner.end(id);
        }
    }

    fn heard(r: &Rig) -> Vec<String> {
        agentbench_core::shown(&r.store.messages(r.parent.id, 0).unwrap())
            .into_iter()
            .filter_map(|m| match m.entry {
                agentbench_core::Entry::User { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn the_parent_hears_once_when_all_children_have_finished() {
        let r = rig(r#"p=$(cat); case "$p" in *three*) sleep 1;; esac; echo '{"text":"done"}'"#);
        let out = r.call("start_children", three()).unwrap();
        r.settled().await;
        let told = heard(&r);
        let reports: Vec<&String> = told.iter().filter(|t| t.contains("child sessions have finished")).collect();
        assert_eq!(reports.len(), 1, "{told:?}");
        for id in ids(&out) {
            assert!(reports[0].contains(&id.to_string()), "{reports:?}");
        }
        assert!(!told.iter().any(|t| t.contains("changed state to")), "{told:?}");
    }

    #[tokio::test]
    async fn waiting_returns_the_next_then_all_with_reply_and_diff() {
        let r = rig(r#"p=$(cat); case "$p" in one*) echo x > one.txt; git add one.txt; git commit -qm one;; *) sleep 2;; esac; echo '{"text":"done"}'"#);
        let out = r.call("start_children", three()).unwrap();
        let first = ids(&out)[0];
        let poll = |until: &str| r.call("wait_for_children", json!({"until": until})).unwrap();
        let got = loop {
            let got = poll("next");
            if got["ready"] == true {
                break got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert_eq!(got["children"][0]["session"], json!(first), "{got}");
        assert!(got["children"][0]["diff_stat"].as_str().unwrap().contains("one.txt"), "{got}");
        assert!(got["children"][0]["last_reply"].as_str().unwrap().contains("done"), "{got}");
        assert_eq!(got["running"].as_array().unwrap().len(), 2);
        assert_eq!(poll("all")["ready"], false);
        r.settled().await;
        let all = poll("all");
        assert_eq!(all["children"].as_array().unwrap().len(), 3, "{all}");
    }

    #[tokio::test]
    async fn a_child_without_a_brief_starts_nothing() {
        let r = rig(DONE);
        let e = r.call("start_children", json!({"children": [{"prompt": "one"}, {"title": "no brief"}]})).unwrap_err();
        assert!(e.contains("child 2"), "{e}");
        assert_eq!(r.store.sessions().unwrap().len(), 1);
    }
}
