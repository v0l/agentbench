use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;
use crate::mergegate::{Gate, Merge, check};

const OK: &str = "test result: ok. 3 passed; 0 failed; 0 ignored; 0 filtered out\n\n[exit 0 in 1.0s]";

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    project: agentbench_core::Project,
    session: SessionId,
    repo: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(ok.success(), "{args:?}");
}

fn commit(repo: &Path, file: &str) {
    std::fs::write(repo.join(file), file).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", file]);
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    commit(&repo, "a");
    git(&repo, &["checkout", "-qb", "work"]);
    commit(&repo, "b");
    let store = Store::open(&dir.path().join("db")).unwrap();
    let (project, tree) = crate::store::testing::project(&store, repo.to_str().unwrap());
    let session = store.add_session(tree.id, "native", "t", None, None).unwrap().id;
    Fixture { _dir: dir, store, project, session, repo }
}

impl Fixture {
    fn ran(&self, command: &str, output: &str, error: bool) {
        let input = json!({ "command": command });
        tool_started(&self.store, self.session, "c1", "bash", &input);
        tool_ended(&self.store, self.session, "c1", "bash", &input, output, error);
    }

    fn reused(&self) -> bool {
        reusable(&self.store, self.project.id, &self.repo, "main", "refs/heads/work", "cargo test").is_some()
    }
}

#[test]
fn a_tree_that_passed_is_merged_without_a_second_run() {
    let f = fixture();
    let repo = f.repo.display();
    f.ran(&format!("cd {repo} && env -u AGENTBENCH_SESSION CARGO_TARGET_DIR=/x cargo test --no-fail-fast 2>&1"), OK, false);
    git(&f.repo, &["checkout", "-q", "main"]);
    let tip = crate::git::log_one(&f.repo, &["rev-parse", "work"]).unwrap();
    let merge = Merge { project: &f.project, main: &f.repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    assert_eq!(check(&f.store, &merge, "cargo test").unwrap(), Gate::Green(Vec::new()));
    assert!(f.store.autopilot_log(5).unwrap().iter().any(|a| a.text.contains("reused")));
}

#[test]
fn a_background_run_counts_once_its_job_exits_cleanly() {
    let f = fixture();
    f.ran("cargo test", "started in the background as job-1. bash_output job-1 reads it", false);
    assert!(!f.reused());
    tool_ended(&f.store, f.session, "c2", "bash_output", &json!({ "handle": "job-1" }), "[job-1 exited 0]", false);
    assert!(f.reused());
}

#[test]
fn a_shell_that_keeps_its_folder_counts_only_when_the_command_names_the_worktree() {
    let mut f = fixture();
    let tree = f.store.session(f.session).unwrap().worktree_id;
    f.session = f.store.add_session(tree, "claude", "t", None, None).unwrap().id;
    f.ran("cargo test", OK, false);
    assert!(!f.reused());
    f.ran(&format!("cd {} && cargo test", f.repo.display()), OK, false);
    assert!(f.reused());
}

#[test]
fn a_moved_main_runs_again_until_the_worker_merges_it() {
    let f = fixture();
    f.ran("cargo test", OK, false);
    git(&f.repo, &["checkout", "-q", "main"]);
    commit(&f.repo, "c");
    assert!(!f.reused());
    git(&f.repo, &["checkout", "-q", "work"]);
    git(&f.repo, &["merge", "-q", "--no-edit", "main"]);
    f.ran("cargo test", OK, false);
    assert!(f.reused());
}

#[test]
fn a_dirty_run_never_counts() {
    let f = fixture();
    std::fs::write(f.repo.join("loose"), "x").unwrap();
    f.ran("cargo test", OK, false);
    std::fs::remove_file(f.repo.join("loose")).unwrap();
    assert!(!f.reused());
}

#[test]
fn a_tree_dirtied_during_the_run_never_counts() {
    let f = fixture();
    let input = json!({ "command": "cargo test" });
    tool_started(&f.store, f.session, "c1", "bash", &input);
    std::fs::write(f.repo.join("loose"), "x").unwrap();
    tool_ended(&f.store, f.session, "c1", "bash", &input, OK, false);
    std::fs::remove_file(f.repo.join("loose")).unwrap();
    assert!(!f.reused());
}

#[test]
fn a_failed_or_partial_run_never_counts() {
    let f = fixture();
    let red = "test result: FAILED. 2 passed; 1 failed\n[exit 101 in 1.0s]";
    f.ran("cargo test", red, true);
    f.ran("cargo test", red, false);
    f.ran("cargo test", "Command running in background", false);
    for command in [
        "cargo test -p demo",
        "cargo test one_name",
        "cargo test -- --skip slow",
        "cargo test --lib",
        "cargo test | tail -5",
        "cargo test; true",
        "cargo test || true",
        "cd /elsewhere && cargo test",
    ] {
        f.ran(command, OK, false);
        assert!(!f.reused(), "{command}");
    }
    f.ran("cargo test", "started in the background as job-1. x", false);
    tool_ended(&f.store, f.session, "c2", "bash_output", &json!({ "handle": "job-1" }), "[job-1 exited 101]", false);
    assert!(!f.reused());
}
