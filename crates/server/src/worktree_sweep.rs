use crate::git;
use crate::store::Store;
use agentbench_core::{Id, KeptWorktree, Session, SessionId, SessionStatus, Worktree};
use std::path::Path;

pub const KEPT_SETTING: &str = "worktree_sweep_kept";
pub const SWEEP_EVERY_MS: i64 = 10 * 60_000;
pub const GRACE_MS: i64 = 30 * 60_000;

const BUILD_OUTPUT: [&str; 14] = [
    "target", "node_modules", "dist", "build", "out", ".venv", "venv", "__pycache__", ".pytest_cache",
    ".gradle", ".next", ".cache", ".turbo", "coverage",
];

#[derive(Debug, Default)]
pub struct Swept {
    pub removed: Vec<(Id, String)>,
    pub ended: Vec<SessionId>,
    pub pruned: Vec<(Id, String)>,
    pub kept: Vec<KeptWorktree>,
}

pub struct Sweep<'a> {
    pub now: i64,
    pub grace_ms: i64,
    pub running: &'a dyn Fn(SessionId) -> bool,
    pub worked: &'a dyn Fn(SessionId) -> bool,
    pub remove: bool,
}

pub(crate) fn is_build_output(file: &str) -> bool {
    let first = file.trim_end_matches('/').split('/').next().unwrap_or("");
    BUILD_OUTPUT.contains(&first)
}

fn kept(project: &agentbench_core::Project, tree: &Worktree, why: String) -> KeptWorktree {
    KeptWorktree {
        project_id: project.id,
        project: project.name.clone(),
        path: tree.path.clone(),
        branch: tree.branch.clone(),
        why,
        ..Default::default()
    }
}

enum Use {
    Busy(String),
    Chat(String),
}

fn in_use(sessions: &[&Session], s: &Sweep, tree: &Worktree) -> Option<Use> {
    if s.now - tree.created_at < s.grace_ms {
        return Some(Use::Busy("it was made less than 30 minutes ago".into()));
    }
    let mut chat = None;
    for o in sessions {
        if (s.running)(o.id) || o.status == SessionStatus::Running {
            return Some(Use::Busy(format!("session {} is running in it", o.id)));
        }
        if o.status == SessionStatus::Waiting {
            return Some(Use::Busy(format!("session {} is waiting on an answer", o.id)));
        }
        if (s.worked)(o.id) {
            return Some(Use::Busy(format!("session {} is an autopilot worker", o.id)));
        }
        if s.now - o.updated_at < s.grace_ms {
            return Some(Use::Busy(format!("session {} was active in the last 30 minutes", o.id)));
        }
        if o.parent.is_none() {
            chat = Some(Use::Chat(format!("the user's chat {} uses it", o.id)));
        }
    }
    chat
}

pub fn sweep(store: &Store, s: &Sweep) -> Swept {
    let mut out = Swept::default();
    let sessions = store.sessions().unwrap_or_default();
    for project in store.projects().unwrap_or_default().iter().filter(|p| p.has_worktrees()) {
        let main = Path::new(&project.path);
        if !main.is_dir() {
            continue;
        }
        let gone: Vec<Worktree> = store
            .worktrees(Some(project.id))
            .unwrap_or_default()
            .into_iter()
            .filter(|w| !w.main && w.node == 0 && !Path::new(&w.path).exists())
            .collect();
        let listed_gone: Vec<String> = git::worktrees(main)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !t.bare && !t.locked && !t.path.exists())
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect();
        if s.remove && !listed_gone.is_empty() && git::prune_worktrees(main).is_ok() {
            out.pruned.extend(listed_gone.into_iter().map(|p| (project.id, p)));
        }
        for w in gone.iter().filter(|_| s.remove) {
            agent_core::leftovers::stop_in_dir(Path::new(&w.path));
            let users: Vec<&Session> = sessions.iter().filter(|o| o.worktree_id == w.id).collect();
            if users.iter().all(|o| !(s.running)(o.id) && o.parent.is_some() && !(s.worked)(o.id)) {
                out.ended.extend(users.iter().map(|o| o.id));
                let _ = store.forget_worktree(w.id);
                if !out.pruned.iter().any(|(_, p)| *p == w.path) {
                    out.pruned.push((project.id, w.path.clone()));
                }
            }
        }
        let _ = crate::projects::sync(store, project.id, None);
        let Some(default) = git::default_branch(main, project.default_branch.as_deref()) else { continue };
        let locked: Vec<std::path::PathBuf> =
            git::worktrees(main).unwrap_or_default().into_iter().filter(|t| t.locked).map(|t| t.path).collect();
        for tree in store.worktrees(Some(project.id)).unwrap_or_default() {
            if tree.main || tree.missing || locked.iter().any(|l| Path::new(&tree.path) == l) {
                continue;
            }
            if !tree.owned {
                tracing::debug!(path = %tree.path, "worktree sweep skips a worktree agentbench did not create");
                continue;
            }
            let users: Vec<&Session> = sessions.iter().filter(|o| o.worktree_id == tree.id).collect();
            if let Some(mut k) = check(store, project, &tree, &default, &users, s, &mut out) {
                let last = users.iter().max_by_key(|o| o.created_at);
                let entry = tree.branch.as_deref().and_then(|b| store.branch_entry(project.id, b).ok().flatten());
                let verdict = last.map(|o| o.id).or(entry.as_ref().and_then(|e| e.session));
                k.busy = matches!(in_use(&users, s, &tree), Some(Use::Busy(_)));
                k.since = users.iter().map(|o| o.updated_at).chain([tree.created_at]).max().unwrap_or_default();
                k.issue_id = last.and_then(|o| o.issue_id).or(entry.and_then(|e| e.issue_id));
                k.verdict = crate::branches::verdict_text(store, verdict);
                out.kept.push(k);
            }
        }
    }
    out
}

fn check(
    store: &Store,
    project: &agentbench_core::Project,
    tree: &Worktree,
    default: &str,
    users: &[&Session],
    s: &Sweep,
    out: &mut Swept,
) -> Option<KeptWorktree> {
    let main = Path::new(&project.path);
    let path = Path::new(&tree.path);
    if tree.branch.as_deref() == Some(default) {
        return None;
    }
    let Some(head) = git::head(path) else {
        let why = if tree.node != 0 { format!("node {} cannot be asked about it", tree.node_name) } else { "its HEAD could not be read".into() };
        return Some(kept(project, tree, why));
    };
    let merged = git::merged_into_default(main, &head, default);
    let about = match merged {
        true => "merged".to_string(),
        false => format!("not merged: {} commits are not in {default}", git::commits_ahead(main, &head, default)),
    };
    let (tracked, untracked) = match git::tracked_and_untracked(path) {
        Ok(t) => t,
        Err(e) => return Some(kept(project, tree, format!("git status failed: {e}"))),
    };
    let ignored = match git::ignored_files(path) {
        Ok(files) => files,
        Err(e) => return Some(kept(project, tree, format!("git status failed: {e}"))),
    };
    let ignored = ignored.into_iter().filter(|f| !is_build_output(f)).collect::<Vec<_>>();
    let stray: Vec<&String> = untracked.iter().filter(|f| !is_build_output(f)).collect();
    if !ignored.is_empty() {
        let mut why = about;
        why.push_str(&format!("; ignored files: {}", ignored.iter().take(5).map(|f| f.as_str()).collect::<Vec<_>>().join(", ")));
        let dirty = tracked.iter().chain(stray.iter().map(|f| *f)).chain(ignored.iter()).take(20).cloned().collect();
        return Some(KeptWorktree { dirty, ..kept(project, tree, why) });
    }
    if !tracked.is_empty() || !stray.is_empty() {
        let mut why = about;
        for (what, files) in [("uncommitted changes", tracked.iter().collect::<Vec<_>>()), ("untracked files", stray.clone())] {
            if !files.is_empty() {
                why.push_str(&format!("; {what}: {}", files.iter().take(5).map(|f| f.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
        let dirty = tracked.iter().chain(stray).take(20).cloned().collect();
        return Some(KeptWorktree { dirty, ..kept(project, tree, why) });
    }
    if let Some(Use::Busy(why) | Use::Chat(why)) = in_use(users, s, tree) {
        return Some(kept(project, tree, format!("{about} and clean, but {why}")));
    }
    if !merged && !users.is_empty() {
        return Some(kept(project, tree, format!("{about}; its session is still open")));
    }
    if !s.remove {
        return Some(kept(project, tree, format!("{about} and clean; automatic cleanup is off")));
    }
    let untracked = match git::tracked_and_untracked_fresh(path) {
        Ok((tracked, untracked)) if tracked.is_empty() && untracked.iter().all(|f| is_build_output(f)) => untracked,
        Ok(_) => return Some(kept(project, tree, "it changed while it was being checked".into())),
        Err(e) => return Some(kept(project, tree, format!("git status failed: {e}"))),
    };
    match git::ignored_files(path) {
        Err(e) => return Some(kept(project, tree, format!("git status failed: {e}"))),
        Ok(files) if files.iter().any(|f| !is_build_output(f)) => {
            return Some(kept(project, tree, "ignored files appeared while it was being checked".into()));
        }
        Ok(_) => {}
    }
    if let Err(e) = crate::projects::remove_worktree(store, tree.id, !untracked.is_empty()) {
        return Some(kept(project, tree, format!("{about} and clean, but removal failed: {}", e.0)));
    }
    out.ended.extend(users.iter().map(|o| o.id));
    out.removed.push((project.id, tree.path.clone()));
    None
}

pub fn kept_text(kept: &[KeptWorktree], limit: usize) -> String {
    let mut out = format!("Worktrees the sweep kept ({}), never removed automatically:\n", kept.len());
    for k in kept.iter().take(limit) {
        out.push_str(&format!("- {}: {}\n", k.project, k.line(crate::store::now())));
    }
    if kept.len() > limit {
        out.push_str(&format!("- and {} more\n", kept.len() - limit));
    }
    out
}

pub fn save_kept(store: &Store, kept: &[KeptWorktree]) {
    if let Ok(text) = serde_json::to_string(kept) {
        let _ = store.set_setting(KEPT_SETTING, &text);
    }
}

pub fn load_kept(store: &Store) -> Vec<KeptWorktree> {
    store
        .setting(KEPT_SETTING)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), "x").unwrap();
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-qm", file]);
    }

    fn own_all(store: &Store) {
        store.db().execute("UPDATE worktrees SET owned = 1 WHERE main = 0", []).unwrap();
    }

    #[test]
    fn the_sweep_never_touches_a_worktree_agentbench_did_not_create() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let foreign = tree(&main, "foreign");
        git_in(&main, &["merge", "-q", "--no-edit", "foreign"]);
        crate::projects::sync(&store, project.id, None).unwrap();
        let no = |_: SessionId| false;
        let later = crate::store::now() + GRACE_MS * 2;
        let done = sweep(&store, &Sweep { remove: true, now: later, grace_ms: GRACE_MS, running: &no, worked: &no });
        assert!(foreign.exists(), "an adopted worktree stays");
        assert!(git::branch_exists(&main, "foreign"), "and so does its branch");
        assert!(done.removed.is_empty());
    }

    fn tree(main: &Path, branch: &str) -> std::path::PathBuf {
        let wt = git::add_worktree(main, branch, None).unwrap();
        commit(&wt, &format!("{branch}.txt"));
        wt
    }

    #[test]
    fn the_sweep_removes_merged_clean_worktrees_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();

        let merged = tree(&main, "merged");
        std::fs::create_dir_all(merged.join("target/debug")).unwrap();
        std::fs::write(merged.join("target/debug/app"), "bin").unwrap();
        let dirty = tree(&main, "dirty");
        let stray = tree(&main, "stray");
        let busy = tree(&main, "busy");
        let unmerged = tree(&main, "unmerged");
        let gone = tree(&main, "gone");
        for b in ["merged", "dirty", "stray", "busy", "unmerged", "gone"] {
            git_in(&main, &["merge", "-q", "--no-edit", b]);
        }
        commit(&unmerged, "more.txt");
        std::fs::write(dirty.join("dirty.txt"), "changed").unwrap();
        std::fs::write(stray.join("notes.md"), "mine").unwrap();
        std::fs::remove_dir_all(&gone).unwrap();

        crate::projects::sync(&store, project.id, None).unwrap();
        own_all(&store);
        let by_path = |p: &Path| {
            store.worktrees(Some(project.id)).unwrap().into_iter().find(|w| Path::new(&w.path) == dunce::canonicalize(p).unwrap_or(p.to_path_buf())).unwrap()
        };
        let busy_tree = by_path(&busy);
        let worker = store.add_session(busy_tree.id, "echo", "busy", None, None).unwrap();
        let merged_tree = by_path(&merged);
        let finished = store.add_session(merged_tree.id, "echo", "finished", None, None).unwrap();
        let boss = store.add_session(store.main_worktree(project.id).unwrap().id, "echo", "boss", None, None).unwrap();
        store.set_parent(finished.id, Some(boss.id)).unwrap();
        store.set_parent(worker.id, Some(boss.id)).unwrap();

        let later = crate::store::now() + GRACE_MS * 2;
        let running = |id: SessionId| id == worker.id;
        let worked = |_: SessionId| false;
        let done = sweep(&store, &Sweep { remove: true, now: later, grace_ms: GRACE_MS, running: &running, worked: &worked });

        assert!(!merged.exists(), "merged and clean, with only build output: removed");
        assert!(!git::branch_exists(&main, "merged"), "its branch is deleted");
        assert_eq!(done.ended, vec![finished.id], "the finished session in it is ended");
        assert!(store.session(finished.id).is_err());
        for kept in [&dirty, &stray, &busy] {
            assert!(kept.join(".git").exists(), "{} kept", kept.display());
        }
        assert!(!unmerged.exists(), "clean and idle: the tree goes");
        assert!(git::branch_exists(&main, "unmerged"), "but not its branch");
        assert!(store.session(worker.id).is_ok());
        let why = |p: &Path| {
            let p = dunce::canonicalize(p).unwrap().to_string_lossy().into_owned();
            done.kept.iter().find(|k| k.path == p).map(|k| k.why.clone()).unwrap_or_default()
        };
        assert!(why(&dirty).contains("uncommitted changes: dirty.txt"), "{:?}", done.kept);
        assert!(why(&stray).contains("untracked files: notes.md"), "{:?}", done.kept);
        assert!(why(&busy).contains("is running in it"), "{:?}", done.kept);
        assert!(done.pruned.iter().any(|(_, p)| p.ends_with("r-gone")), "{:?}", done.pruned);
        let listed = git::worktrees(&main).unwrap();
        assert_eq!(listed.len(), 4, "main plus the three kept: {listed:?}");
        assert!(store.worktrees(Some(project.id)).unwrap().iter().all(|w| !w.path.ends_with("r-gone") && !w.path.ends_with("r-merged")));

        save_kept(&store, &done.kept);
        assert_eq!(load_kept(&store).len(), 3);
        let text = kept_text(&load_kept(&store), 20);
        assert!(text.contains("never removed automatically") && text.contains("r-dirty"), "{text}");
    }

    #[test]
    fn the_sweep_keeps_a_worktree_holding_ignored_files() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let wt = tree(&main, "ignored");
        git_in(&main, &["merge", "-q", "--no-edit", "ignored"]);
        std::fs::write(wt.join(".gitignore"), ".env\n").unwrap();
        git_in(&wt, &["add", ".gitignore"]);
        git_in(&wt, &["commit", "-qm", "ignore env"]);
        std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        std::fs::create_dir_all(wt.join("out")).unwrap();
        std::fs::write(wt.join("out").join("report.md"), "not build output\n").unwrap();
        crate::projects::sync(&store, project.id, None).unwrap();
        own_all(&store);
        let no = |_: SessionId| false;
        let done = sweep(&store, &Sweep { remove: true, now: crate::store::now() + GRACE_MS * 2, grace_ms: GRACE_MS, running: &no, worked: &no });
        assert!(wt.exists(), "ignored files survive");
        assert!(wt.join(".env").exists());
        assert!(git::branch_exists(&main, "ignored"));
        assert!(done.kept.iter().any(|k| k.why.contains(".env")), "{:?}", done.kept);
    }

    #[test]
    fn the_sweep_leaves_a_fresh_worktree_and_a_user_chat_alone() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let fresh = git::add_worktree(&main, "fresh", None).unwrap();
        let chat = git::add_worktree(&main, "chat", None).unwrap();
        crate::projects::sync(&store, project.id, None).unwrap();
        own_all(&store);
        let chat_tree = store
            .worktrees(Some(project.id))
            .unwrap()
            .into_iter()
            .find(|w| w.path.ends_with("r-chat"))
            .unwrap();
        store.add_session(chat_tree.id, "echo", "mine", None, None).unwrap();
        let no = |_: SessionId| false;
        let done = sweep(&store, &Sweep { remove: true, now: crate::store::now(), grace_ms: GRACE_MS, running: &no, worked: &no });
        assert!(fresh.exists() && chat.exists());
        assert!(done.removed.is_empty());
        let done = sweep(&store, &Sweep { remove: true, now: crate::store::now() + GRACE_MS * 2, grace_ms: GRACE_MS, running: &no, worked: &no });
        assert!(!fresh.exists(), "an old empty worktree is merged by definition");
        assert!(chat.exists(), "a user chat keeps its worktree");
        assert!(done.kept.iter().any(|k| k.why.contains("user's chat")), "{:?}", done.kept);
    }
}
