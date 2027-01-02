use super::*;
use crate::git::testing;
use std::process::Command;

struct Rig {
    store: Store,
    project: Project,
    main: PathBuf,
    _dir: tempfile::TempDir,
}

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    sh(dir, &["add", "."]);
    sh(dir, &["commit", "-qm", file]);
    sh(dir, &["rev-parse", "HEAD"])
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("r");
    testing::repo(&main);
    commit(&main, "base.txt", "base\n");
    let store = Store::memory().unwrap();
    let project = crate::projects::add(&store, &main, None, false).unwrap();
    Rig { store, project, main, _dir: dir }
}

impl Rig {
    fn tree(&self, branch: &str) -> Worktree {
        crate::projects::add_worktree(&self.store, self.project.id, branch, None).unwrap()
    }

    fn issue(&self, title: &str) -> Id {
        self.store.add_issue(&NewIssue { project_id: self.project.id, title: title.into(), ..Default::default() }).unwrap().id
    }

    fn scan(&self, remove: bool) -> Vec<(Id, String)> {
        let busy = |_: &Session| false;
        scan(&self.store, &Scan { now: now() + 7_200_000, grace_ms: 1_000, busy: &busy, remove, hosts: Vec::new() })
    }

    fn entry(&self, name: &str) -> Entry {
        self.store.branch_entry(self.project.id, name).unwrap().unwrap_or_else(|| panic!("{name} is not tracked"))
    }

    fn done(&self, issue: Id) -> std::result::Result<(), String> {
        let patch = IssuePatch { state: Some(IssueState::Done), ..Default::default() };
        self.store.update_issue(issue, &patch).map(|_| ()).map_err(|e| e.0)
    }

    fn has(&self, branch: &str) -> bool {
        git::branch_exists(&self.main, branch)
    }
}

#[test]
fn work_that_landed_by_merge_rebase_or_squash_counts_as_merged() {
    let r = rig();
    type Landing<'a> = (&'a str, &'a dyn Fn(&str));
    let land: [Landing; 4] = [
        ("merge", &|b| drop(sh(&r.main, &["merge", "-q", "--no-ff", "--no-edit", b]))),
        ("rebase", &|b| drop(sh(&r.main, &["cherry-pick", &format!("main..{b}")]))),
        ("squash", &|b| {
            sh(&r.main, &["merge", "-q", "--squash", b]);
            sh(&r.main, &["commit", "-qm", "squashed"]);
        }),
        ("squash-then-edited", &|b| {
            sh(&r.main, &["merge", "-q", "--squash", b]);
            sh(&r.main, &["commit", "-qm", "squashed"]);
            commit(&r.main, "squash-then-edited.txt", "someone changed it later\n");
        }),
    ];
    for (name, landing) in land {
        let t = r.tree(name);
        commit(Path::new(&t.path), &format!("{name}.txt"), "one\n");
        let tip = commit(Path::new(&t.path), &format!("{name}.txt"), "one\ntwo\n");
        commit(&r.main, &format!("unrelated-{name}.txt"), "x");
        assert!(!git::landed(&r.main, &tip, None), "{name} before it lands");
        landing(name);
        assert!(git::landed(&r.main, &tip, None), "{name} after it lands");
    }
    let partly = r.tree("partly");
    let first = commit(Path::new(&partly.path), "p1.txt", "1");
    let tip = commit(Path::new(&partly.path), "p2.txt", "2");
    sh(&r.main, &["cherry-pick", &first]);
    assert!(!git::landed(&r.main, &tip, None), "one of two commits landed");
}

#[test]
fn an_empty_commit_is_not_called_merged() {
    let r = rig();
    let t = r.tree("empty");
    sh(Path::new(&t.path), &["commit", "-q", "--allow-empty", "-m", "note"]);
    assert!(!git::landed(&r.main, "empty", None));
}

#[test]
fn a_branch_pushed_to_its_own_remote_is_not_deleted_as_merged() {
    let r = rig();
    let bare = r._dir.path().join("bare");
    sh(r._dir.path(), &["init", "-q", "--bare", bare.to_str().unwrap()]);
    sh(&r.main, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let t = r.tree("pushed");
    commit(Path::new(&t.path), "p.txt", "p");
    sh(Path::new(&t.path), &["push", "-q", "-u", "origin", "pushed"]);
    let closed = crate::projects::remove_worktree(&r.store, t.id, false).unwrap();
    assert!(!closed.deleted && closed.kept.is_some(), "{closed:?}");
    assert!(r.has("pushed"));
}

#[test]
fn a_branch_with_no_issue_gets_one_that_finishes_when_the_branch_ends() {
    let r = rig();
    let t = r.tree("loose");
    commit(Path::new(&t.path), "l.txt", "l");
    let closed = crate::projects::remove_worktree(&r.store, t.id, false).unwrap();
    let issue = closed.issue.expect("an issue was filed");
    assert!(r.store.issue(issue).unwrap().title.contains("loose"));
    assert!(r.done(issue).unwrap_err().contains("loose"));
    sh(&r.main, &["merge", "-q", "--no-edit", "loose"]);
    assert_eq!(r.scan(true), [(r.project.id, "loose".to_string())]);
    assert!(!r.has("loose"));
    assert_eq!(r.entry("loose").state, MERGED);
    assert_eq!(r.store.issue(issue).unwrap().state, IssueState::Done);
}

#[test]
fn dropping_needs_a_reason_and_keeps_the_commit() {
    let r = rig();
    let issue = r.issue("try it");
    let name = format!("issue-{issue}-try-it");
    let t = r.tree(&name);
    let tip = commit(Path::new(&t.path), "t.txt", "t");
    let drop = |why: &str| drop_branch(&r.store, r.project.id, &name, why, "test");
    assert!(drop(" ").unwrap_err().contains("reason"));
    assert!(drop("no").unwrap_err().contains("checked out"));
    crate::projects::remove_worktree(&r.store, t.id, false).unwrap();
    assert!(r.done(issue).is_err());
    let row = drop("the idea was wrong").unwrap();
    assert_eq!(row.state, DROPPED);
    assert!(row.reason.contains("the idea was wrong"));
    assert!(!r.has(&name));
    sh(&r.main, &["gc", "-q", "--prune=now"]);
    assert!(git::has_commit(&r.main, &tip), "the dropped commit can still be read");
    r.done(issue).unwrap();
    r.scan(true);
    assert_eq!(r.entry(&name).state, DROPPED, "a scan does not open it again");
}

#[test]
fn a_branch_deleted_by_hand_stays_listed_with_its_commit() {
    let r = rig();
    let issue = r.issue("gone");
    let name = format!("issue-{issue}-gone");
    let t = r.tree(&name);
    let tip = commit(Path::new(&t.path), "g.txt", "g");
    crate::projects::remove_worktree(&r.store, t.id, false).unwrap();
    sh(&r.main, &["branch", "-D", &name]);
    assert!(r.done(issue).is_err(), "deleting the branch does not finish the issue");
    r.scan(true);
    let rows = rows(&r.store, false);
    assert!(rows[0].problem.contains("deleted outside agentbench"), "{rows:?}");
    sh(&r.main, &["gc", "-q", "--prune=now"]);
    assert!(git::has_commit(&r.main, &tip));
    r.scan(true);
    assert!(r.done(issue).is_err());
}

#[test]
fn a_renamed_branch_is_followed() {
    let r = rig();
    let issue = r.issue("rename");
    let name = format!("issue-{issue}-rename");
    let t = r.tree(&name);
    commit(Path::new(&t.path), "n.txt", "n");
    r.scan(true);
    sh(&r.main, &["branch", "-m", &name, "other"]);
    crate::projects::sync(&r.store, r.project.id, None).unwrap();
    r.scan(true);
    assert_eq!(r.entry(&name).state, MERGED);
    assert_eq!(r.entry("other").issue_id, Some(issue));
    assert!(r.done(issue).unwrap_err().contains("other"));
}

#[test]
fn commits_on_a_detached_head_are_rescued_when_the_tree_goes() {
    let r = rig();
    let t = r.tree("detach");
    sh(Path::new(&t.path), &["checkout", "-q", "--detach"]);
    let tip = commit(Path::new(&t.path), "d.txt", "d");
    let closed = crate::projects::remove_worktree(&r.store, t.id, false).unwrap();
    assert!(closed.kept.unwrap().contains("rescued-"), "the commit has a branch");
    assert_eq!(git::branches_with(&r.main, &tip), [format!("rescued-{}", &tip[..9])]);
}

#[test]
fn uncommitted_work_is_reported_and_never_deleted() {
    let r = rig();
    let t = r.tree("dirty");
    std::fs::write(Path::new(&t.path).join("draft.txt"), "draft").unwrap();
    let out = crate::projects::tidy_worktree(&r.store, t.id, false, None).unwrap();
    assert!(out.kept.unwrap().contains("draft.txt"));
    r.scan(true);
    let no = |_: SessionId| false;
    let sweep = crate::worktree_sweep::Sweep { remove: true, now: now() + 7_200_000, grace_ms: 1_000, running: &no, worked: &no };
    let done = crate::worktree_sweep::sweep(&r.store, &sweep);
    crate::worktree_sweep::save_kept(&r.store, &done.kept);
    assert!(Path::new(&t.path).join("draft.txt").exists());
    assert_eq!(done.kept[0].dirty, ["draft.txt"]);
    let report = report(&r.store);
    assert_eq!(report.branches[0].dirty, ["draft.txt"]);
    assert!(report_text(&report, now()).contains("draft.txt"));
    let told = notice(&r.store, now() + 7_200_000).unwrap();
    assert!(told.contains("draft.txt"), "{told}");
    assert!(notice(&r.store, now() + 7_300_000).is_none(), "said once");
    assert!(notice(&r.store, now() + 7_300_000 + TELL_AGAIN_MS).is_some(), "and again each day");
}

#[test]
fn a_clean_idle_worktree_goes_but_its_unmerged_branch_stays_tracked() {
    let r = rig();
    let issue = r.issue("idle");
    let name = format!("issue-{issue}-idle");
    let t = r.tree(&name);
    commit(Path::new(&t.path), "i.txt", "i");
    let no = |_: SessionId| false;
    let sweep = crate::worktree_sweep::Sweep { remove: true, now: now() + 7_200_000, grace_ms: 1_000, running: &no, worked: &no };
    crate::worktree_sweep::sweep(&r.store, &sweep);
    assert!(!Path::new(&t.path).exists());
    assert!(r.has(&name));
    assert_eq!(r.entry(&name).state, OPEN);
    assert!(r.store.comments(issue).unwrap().iter().any(|c| c.body.contains(&name)));
}

#[test]
fn a_branch_the_user_made_is_listed_but_never_deleted() {
    let r = rig();
    sh(&r.main, &["branch", "mine"]);
    sh(&r.main, &["checkout", "-q", "-b", "mine-too"]);
    commit(&r.main, "m.txt", "m");
    sh(&r.main, &["checkout", "-q", "main"]);
    assert!(r.scan(true).is_empty());
    assert!(!r.entry("mine-too").owned);
    sh(&r.main, &["merge", "-q", "--no-edit", "mine-too"]);
    assert!(r.scan(true).is_empty());
    assert!(r.has("mine") && r.has("mine-too"));
    assert_eq!(r.entry("mine-too").state, MERGED);
}

#[test]
#[ignore = "scans the clone named by BRANCH_SCAN_REPO and deletes its merged branches"]
fn a_scan_of_a_real_clone_deletes_only_landed_branches() {
    let main = PathBuf::from(std::env::var("BRANCH_SCAN_REPO").unwrap());
    let store = Store::memory().unwrap();
    let project = crate::projects::add(&store, &main, None, false).unwrap();
    let default = git::default_branch(&main, None).unwrap();
    let before: BTreeMap<String, String> = git::refs_under(&main, "refs/heads/").unwrap().into_iter().collect();
    for name in before.keys().filter(|n| **n != default) {
        store.save_branch(&Entry { owned: true, ..fresh(&store, project.id, name) }).unwrap();
    }
    let busy = |_: &Session| false;
    let began = std::time::Instant::now();
    let gone = scan(&store, &Scan { now: now(), grace_ms: 1_000, busy: &busy, remove: true, hosts: Vec::new() });
    println!("{} branches, {} deleted in {:?}", before.len(), gone.len(), began.elapsed());
    for (_, name) in &gone {
        let sha = &before[name];
        if !Command::new("git").arg("-C").arg(&main).args(["merge-base", "--is-ancestor", sha, &default]).status().unwrap().success() {
            println!("landed by patch: {name} {sha}");
        }
    }
    println!("{}", report_text(&report(&store), now()));
    let left = git::refs_under(&main, "refs/heads/").unwrap().len();
    assert_eq!(left, before.len() - gone.len());
    assert_eq!(rows(&store, false).len(), left - 1, "every branch left is listed");
}

#[test]
fn a_node_head_whose_copy_failed_is_never_deleted_as_merged() {
    let r = rig();
    let issue = r.issue("node");
    let name = format!("issue-{issue}-node");
    let stale = commit(&r.main, "stale.txt", "stale\n");
    sh(&r.main, &[
        "branch", &name, &stale,
    ]);
    sh(&r.main, &["merge", "-q", "--no-edit", &name]);
    let fresh_tip = commit(&r.main, "unmerged.txt", "unmerged\n");
    let node_main = r._dir.path().join("node");
    sh(r._dir.path(), &["clone", "-q", r.main.to_str().unwrap(), node_main.to_str().unwrap()]);
    sh(&node_main, &["update-ref", &format!("refs/heads/{name}"), &fresh_tip]);
    let kept = kept_ref(7, &name);
    git::keep_ref(&r.main, &kept, &stale).unwrap();
    let repo = Repo::open(r.project.clone()).unwrap();
    assert!(repo.kept.contains_key(&format!("7/{name}")));
    let clone = Clone {
        node: 7,
        main: node_main,
        heads: [(name.clone(), fresh_tip.clone())].into_iter().collect(),
        uncopied: [fresh_tip.clone()].into_iter().collect(),
    };
    let busy = |_: &Session| false;
    let s = Scan { now: now() + 7_200_000, grace_ms: 1_000, busy: &busy, remove: true, hosts: Vec::new() };
    assert!(!look(&r.store, &s, &repo, &[clone], &[], &[], &name));
    let e = r.entry(&name);
    assert_eq!(e.state, OPEN, "{e:?}");
    assert!(e.problem.contains("not copied"), "{e:?}");
    assert_eq!(e.head, fresh_tip);
}

#[test]
fn after_close_keeps_a_node_branch_whose_head_was_not_copied() {
    let r = rig();
    let name = "issue-1-node";
    let landed = commit(&r.main, "landed.txt", "landed\n");
    sh(&r.main, &["branch", name, &landed]);
    sh(&r.main, &["merge", "-q", "--no-edit", name]);
    let uncopied = commit(&r.main, "uncopied.txt", "uncopied\n");
    let tree = Worktree { id: 99, project_id: r.project.id, path: "/node".into(), branch: Some(name.into()), head: Some(uncopied.clone()), main: false, missing: false, owned: true, node: 7, node_name: String::new(), base: None, created_at: now() };
    let mut e = fresh(&r.store, r.project.id, name);
    e.head = landed.clone();
    e.owned = true;
    r.store.save_branch(&e).unwrap();
    let closed = after_close(&r.store, &tree, None);
    assert!(!closed.deleted, "{closed:?}");
    assert_eq!(r.entry(name).state, OPEN);
    assert_eq!(git::branch_tip(&r.main, name).unwrap(), landed);
}

#[test]
fn delete_refuses_a_head_that_moved_after_it_was_judged() {
    let r = rig();
    let name = "issue-1-moved";
    let judged = commit(&r.main, "judged.txt", "judged\n");
    sh(&r.main, &["branch", name, &judged]);
    let moved = commit(&r.main, "moved.txt", "moved\n");
    sh(&r.main, &["branch", "-f", name, &moved]);
    let repo = Repo::open(r.project.clone()).unwrap();
    let clone = Clone { node: 7, main: r.main.clone(), heads: [(name.to_string(), moved.clone())].into_iter().collect(), uncopied: BTreeSet::new() };
    let mut judged_set = BTreeSet::new();
    judged_set.insert(judged.clone());
    assert!(!delete(&repo, &[clone], name, &judged_set));
    assert_eq!(git::branch_tip(&r.main, name).unwrap(), moved);
    assert_eq!(git::refs_under(&r.main, "refs/agentbench/kept/").unwrap().len(), 0);
}

#[test]
fn done_is_refused_when_the_repo_cannot_be_opened() {
    let r = rig();
    let issue = r.issue("unopenable");
    let name = format!("issue-{issue}-unopenable");
    let mut e = fresh(&r.store, r.project.id, &name);
    e.state = OPEN.into();
    e.issue_id = Some(issue);
    e.head = "deadbeef".repeat(5);
    r.store.save_branch(&e).unwrap();
    std::fs::remove_dir_all(&r.main).unwrap();
    let err = r.done(issue).unwrap_err();
    assert!(err.contains("cannot be opened"), "{err}");
    assert_eq!(r.store.issue(issue).unwrap().state, IssueState::Todo);
}

#[test]
fn a_scan_that_may_not_remove_deletes_nothing() {
    let r = rig();
    let issue = r.issue("keep");
    let name = format!("issue-{issue}-keep");
    sh(&r.main, &["branch", &name]);
    assert!(r.scan(false).is_empty());
    assert!(r.has(&name));
    assert_eq!(r.scan(true).len(), 1);
    assert!(!r.has(&name));
}
