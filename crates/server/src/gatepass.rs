use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard};

use agentbench_core::{Id, SessionId, commands};

use crate::store::Store;

const PREFIX: &str = "gate_pass/";

type Pending = HashMap<(SessionId, String), Started>;

static PENDING: LazyLock<Mutex<Pending>> = LazyLock::new(Default::default);

struct Started {
    project: Id,
    path: String,
    tree: String,
    command: String,
}

fn pending() -> MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

fn clean_tree(path: &Path) -> Option<String> {
    if crate::git::is_dirty(path).ok()? {
        return None;
    }
    crate::git::log_one(path, &["rev-parse", "HEAD^{tree}"])
}

pub fn merged_tree(main: &Path, base: &str, source: &str) -> Option<String> {
    let out = crate::git::log_one(main, &["merge-tree", "--write-tree", "--no-messages", base, source])?;
    out.lines().next().map(str::to_string)
}

fn bare(part: &str) -> String {
    let mut words: Vec<&str> = part.split_whitespace().filter(|w| !matches!(*w, "--no-fail-fast" | "2>&1")).collect();
    loop {
        match words.as_slice() {
            ["env", "-u", _, ..] => {
                words.drain(1..3);
            }
            ["env", next, ..] if next.contains('=') => {
                words.remove(0);
            }
            ["env", "cargo", ..] => {
                words.remove(0);
            }
            [first, ..] if first.contains('=') && !first.starts_with('-') => {
                words.remove(0);
            }
            _ => return words.join(" "),
        }
    }
}

pub fn normalized(command: &str, tree: &str) -> String {
    let here = |part: &str| part.strip_prefix("cd ").is_some_and(|to| to.trim().trim_matches(['"', '\'']).trim_end_matches('/') == tree);
    command
        .split("&&")
        .map(str::trim)
        .filter(|p| !here(p) && !(p.starts_with("export ") && !p.contains([';', '|', '\n'])))
        .map(bare)
        .collect::<Vec<_>>()
        .join(" && ")
}

fn started(store: &Store, session: SessionId, input: &serde_json::Value) -> Option<Started> {
    let command = input.get("command")?.as_str()?;
    if commands::tested_packages(command).is_empty() {
        return None;
    }
    let session = store.session(session).ok()?;
    let tree = store.worktree(session.worktree_id).ok().filter(|t| t.node == 0)?;
    let shell_keeps_its_folder = session.agent != "native";
    if shell_keeps_its_folder && !command.trim_start().strip_prefix("cd ").is_some_and(|to| to.trim_start().starts_with(&tree.path)) {
        return None;
    }
    let hash = clean_tree(Path::new(&tree.path))?;
    Some(Started { project: session.project_id, command: normalized(command, &tree.path), tree: hash, path: tree.path })
}

pub fn tool_started(store: &Store, session: SessionId, call: &str, name: &str, input: &serde_json::Value) {
    if !name.eq_ignore_ascii_case("bash") {
        return;
    }
    if let Some(run) = started(store, session, input) {
        pending().insert((session, call.to_string()), run);
    }
}

pub fn tool_ended(store: &Store, session: SessionId, call: &str, name: &str, input: &serde_json::Value, output: &str, error: bool) {
    let text = |key: &str| input.get(key).and_then(|v| v.as_str());
    let run = if name == "bash_output" {
        let Some(handle) = text("handle").or_else(|| text("id")) else { return };
        let exit = format!("[{handle} exited ");
        let Some(code) = output.lines().rev().find_map(|l| l.strip_prefix(&exit)?.strip_suffix(']')) else { return };
        pending().remove(&(session, handle.to_string())).filter(|_| code == "0" && !error)
    } else {
        let Some(run) = pending().remove(&(session, call.to_string())) else { return };
        if let Some((handle, _)) = output.strip_prefix("started in the background as ").and_then(|r| r.split_once('.')) {
            pending().insert((session, handle.to_string()), run);
            return;
        }
        let summed = output.lines().map(str::trim_start).any(|l| l.starts_with("test result: ok") || l.starts_with("Summary ["));
        (!error && summed).then_some(run)
    };
    let Some(run) = run.filter(|_| !crate::finish::is_red(output)) else { return };
    if clean_tree(Path::new(&run.path)).as_ref() != Some(&run.tree) {
        return;
    }
    if let Err(e) = record(store, &run) {
        tracing::error!("merge gate: the passed run on tree {} could not be saved: {e}", run.tree);
    }
}

fn key(project: Id, tree: &str) -> String {
    format!("{PREFIX}{project}/{tree}")
}

fn passed(store: &Store, project: Id, tree: &str) -> Vec<String> {
    store.setting(&key(project, tree)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

fn record(store: &Store, run: &Started) -> Result<(), String> {
    let mut known = passed(store, run.project, &run.tree);
    if known.contains(&run.command) {
        return Ok(());
    }
    known.push(run.command.clone());
    let saved = serde_json::to_string(&known).map_err(|e| e.to_string())?;
    store.set_setting(&key(run.project, &run.tree), &saved).map_err(|e| e.0)?;
    tracing::info!("merge gate: `{}` passed on tree {}", run.command, run.tree);
    Ok(())
}

pub fn reusable(store: &Store, project: Id, main: &Path, base: &str, source: &str, gate: &str) -> Option<String> {
    let tree = merged_tree(main, base, source)?;
    let known = passed(store, project, &tree);
    if known.is_empty() {
        return None;
    }
    if known.contains(&normalized(gate, "")) {
        return Some(tree);
    }
    let merged = crate::git::TempTree::detached(main, base).ok()?;
    crate::git::merge_branch_signing(&merged.path, source, false).ok()?;
    let narrowed = crate::mergegate::narrowed(&merged.path, base, gate);
    known.contains(&normalized(&narrowed, "")).then_some(tree)
}

#[cfg(all(test, unix))]
#[path = "gatepass_tests.rs"]
mod tests;
