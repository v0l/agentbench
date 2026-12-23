use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use agentbench_core::Project;

use crate::store::Store;

const MINUTES_SETTING: &str = "merge_gate_minutes";
const DEFAULT_MINUTES: u64 = 60;
const TAIL_LINES: usize = 40;

static RUNNING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    tip: String,
    base: String,
    red: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Gate {
    Green,
    Running(String),
    Red(String),
}

pub struct Merge<'a> {
    pub project: &'a Project,
    pub main: &'a Path,
    pub main_name: &'a str,
    pub branch: &'a str,
    pub source: &'a str,
    pub tip: &'a str,
}

fn running() -> std::sync::MutexGuard<'static, HashSet<PathBuf>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn check(store: &Store, merge: &Merge, command: &str) -> Result<Gate, String> {
    let base = crate::git::log_one(merge.main, &["rev-parse", merge.main_name]).ok_or_else(|| format!("{} has no head", merge.main_name))?;
    let key = format!("merge_gate/{}/{}", merge.project.id, merge.branch);
    let known = store
        .setting(&key)
        .map_err(|e| e.0)?
        .and_then(|v| serde_json::from_str::<Record>(&v).ok())
        .filter(|r| r.tip == merge.tip && r.base == base);
    if let Some(record) = known {
        let Some(why) = record.red else { return Ok(Gate::Green) };
        store.set_setting(&key, "").map_err(|e| e.0)?;
        return Ok(Gate::Red(why));
    }
    if !running().insert(merge.main.to_path_buf()) {
        return Ok(Gate::Running(format!("the whole test run for {} waits its turn", merge.branch)));
    }
    let started = start(store, merge, command, base, key);
    if started.is_err() {
        running().remove(merge.main);
    }
    started.map(|()| Gate::Running(format!("running `{command}` on {} merged into {} before the merge", merge.branch, merge.main_name)))
}

fn target_dir(store: &Store, merge: &Merge) -> PathBuf {
    let root = crate::target_dirs::root(store);
    if root.is_dir() { root.join(format!("{}-merge", merge.project.name)) } else { merge.main.join("target") }
}

fn start(store: &Store, merge: &Merge, command: &str, base: String, key: String) -> Result<(), String> {
    let tree = crate::git::TempTree::detached(merge.main, &base)?;
    crate::git::merge_branch_signing(&tree.path, merge.source, false)?;
    let minutes = store.setting(MINUTES_SETTING).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_MINUTES);
    let target = target_dir(store, merge);
    let log = std::env::temp_dir().join(format!("agentbench-merge-gate-{}-{}.log", merge.project.id, merge.tip));
    let store = store.clone();
    let main = merge.main.to_path_buf();
    let command = narrowed(&tree.path, &base, command);
    let record = Record { tip: merge.tip.to_string(), base, red: None };
    std::thread::Builder::new()
        .name("merge-gate".into())
        .spawn(move || {
            let began = Instant::now();
            tracing::info!("merge gate: `{command}` started for {}, log {}", record.tip, log.display());
            let red = run(&tree.path, &command, &target, &log, Duration::from_secs(minutes * 60)).err();
            match &red {
                Some(why) => tracing::warn!("merge gate: red for {} after {:?}: {why}", record.tip, began.elapsed()),
                None => tracing::info!("merge gate: green for {} after {:?}", record.tip, began.elapsed()),
            }
            drop(tree);
            let saved = serde_json::to_string(&Record { red, ..record }).map_err(|e| e.to_string());
            if let Err(e) = saved.and_then(|v| store.set_setting(&key, &v).map_err(|e| e.0)) {
                tracing::error!("merge gate: the result could not be saved: {e}");
            }
            running().remove(&main);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn narrowed(tree: &Path, base: &str, command: &str) -> String {
    if !crate::gatescope::applies(tree, command) {
        return command.to_string();
    }
    match crate::gatescope::of_tree(tree, base) {
        Ok(scope) => scope.gate(command),
        Err(e) => {
            tracing::warn!("merge gate: the whole workspace is tested: {e}");
            command.to_string()
        }
    }
}

fn run(dir: &Path, command: &str, target: &Path, log: &Path, limit: Duration) -> Result<(), String> {
    let out = std::fs::File::create(log).map_err(|e| format!("could not write {}: {e}", log.display()))?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let status = runtime.block_on(async {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(format!("exec 2>&1; unset AGENTBENCH_SESSION AGENTBENCH_TOKEN AGENTBENCH_URL AGENTBENCH_PROJECT; {command}"))
            .current_dir(dir)
            .env("CARGO_TARGET_DIR", target);
        if agent_core::jobs::scope::available()
            && let Some(mb) = agent_core::cap::effective_mb(None)
        {
            cmd = agent_core::jobs::scope::wrap_in(cmd, mb, agent_core::cap::slice_for("merge-gate").as_deref());
        }
        let errors = out.try_clone().map_err(|e| e.to_string())?;
        cmd.stdin(Stdio::null()).stdout(out).stderr(errors).kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| format!("could not run {command}: {e}"))?;
        match tokio::time::timeout(limit, child.wait()).await {
            Ok(done) => done.map_err(|e| e.to_string()),
            Err(_) => {
                agent_core::spawn::kill_tree(&mut child).await;
                Err(format!("`{command}` ran past {} minutes and was stopped", limit.as_secs() / 60))
            }
        }
    })?;
    if status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned();
    Err(format!("`{command}` exited with {status}; full log {}:\n{}", log.display(), failures(&text)))
}

fn failures(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    let named = lines.iter().filter(|l| {
        let l = l.trim_start();
        l.starts_with("FAIL ") || l.starts_with("TIMEOUT ") || l.starts_with("error[") || l.ends_with("... FAILED")
    });
    let mut kept: Vec<&str> = named.take(TAIL_LINES).copied().collect();
    kept.extend_from_slice(&lines[lines.len().saturating_sub(TAIL_LINES)..]);
    kept.join("\n")
}

#[cfg(all(test, unix))]
#[path = "mergegate_tests.rs"]
mod tests;
