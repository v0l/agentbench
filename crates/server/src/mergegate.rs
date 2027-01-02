use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use agentbench_core::{Id, IssueState, NewIssue, Project};

use crate::store::Store;

const MINUTES_SETTING: &str = "merge_gate_minutes";
const SETUP_SETTING_PREFIX: &str = "merge_gate_setup/";
const REQUIRED_VARS_SETTING_PREFIX: &str = "merge_gate_required_vars/";
const SETUP_ERRORS: [&str; 5] = [
    "VarError(NotPresent)",
    "VarError(NotUnicode",
    "environment variable not found",
    "environment variable is not set",
    "Connection refused",
];
const DEFAULT_MINUTES: u64 = 60;
const TAIL_LINES: usize = 40;
const LEAST_SAID: usize = 4;
const UNREACHABLE: [&str; 4] = ["PoolTimedOut", "pool timed out while waiting", "Connection refused", "ECONNREFUSED"];
const GPU_STARVED: [&str; 9] = [
    "Device(OutOfMemory)",
    "Device(Lost)",
    "wgpu error: Out of Memory",
    "GPU is out of memory",
    "ERROR_OUT_OF_DEVICE_MEMORY",
    "ERROR_DEVICE_LOST",
    "CUDA_ERROR_OUT_OF_MEMORY",
    "CUDA error: out of memory",
    "CUDA out of memory",
];

static RUNNING: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    tip: String,
    base: String,
    red: Option<String>,
    #[serde(default)]
    setup_failed: Option<String>,
    #[serde(default)]
    old: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Gate {
    Green(Vec<String>),
    Running(String),
    Queued(String),
    Red(String),
    SetupFailed(String),
}

pub fn setup_command(store: &Store, project: Id) -> Option<String> {
    store
        .setting(&format!("{SETUP_SETTING_PREFIX}{project}"))
        .ok()
        .flatten()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

pub fn required_test_vars(store: &Store, project: Id) -> Vec<String> {
    store.setting(&format!("{REQUIRED_VARS_SETTING_PREFIX}{project}")).ok().flatten().unwrap_or_default().split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect()
}

pub fn set_required_test_vars(store: &Store, project: Id, vars: &str) -> crate::store::Result<Vec<String>> {
    let key = format!("{REQUIRED_VARS_SETTING_PREFIX}{project}");
    let names: Vec<String> = vars.split(',').map(|v| v.trim().to_string()).filter(|v| {
        !v.is_empty() && v.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }).collect();
    if names.is_empty() { store.delete_setting(&key)?; } else { store.set_setting(&key, &names.join(", "))?; }
    Ok(names)
}

pub fn set_setup_command(store: &Store, project: Id, command: &str) -> crate::store::Result<()> {
    let key = format!("{SETUP_SETTING_PREFIX}{project}");
    let trimmed = command.trim();
    if trimmed.is_empty() {
        store.delete_setting(&key)
    } else {
        store.set_setting(&key, trimmed)
    }
}

pub struct Merge<'a> {
    pub project: &'a Project,
    pub main: &'a Path,
    pub main_name: &'a str,
    pub branch: &'a str,
    pub source: &'a str,
    pub tip: &'a str,
}

fn running() -> std::sync::MutexGuard<'static, HashMap<PathBuf, String>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn check(store: &Store, merge: &Merge, command: &str) -> Result<Gate, String> {
    let base = crate::git::log_one(merge.main, &["rev-parse", merge.main_name]).ok_or_else(|| format!("{} has no head", merge.main_name))?;
    let key = format!("merge_gate/{}/{}", merge.project.id, merge.branch);
    let ci = crate::ciplan::of(merge.main, merge.source);
    report_uncovered(store, merge.project.id, &ci.uncovered)?;
    let mut command = command;
    if let Some(tree) = crate::gatepass::reusable(store, merge.project.id, merge.main, &base, merge.source, command) {
        if ci.lint.is_empty() {
            reused(store, merge, &tree)?;
            return Ok(Gate::Green(Vec::new()));
        }
        command = "";
    }
    let mut busy = running();
    let known = store
        .setting(&key)
        .map_err(|e| e.0)?
        .and_then(|v| serde_json::from_str::<Record>(&v).ok())
        .filter(|r| r.tip == merge.tip && r.base == base);
    if let Some(record) = known {
        if let Some(why) = record.setup_failed {
            store.set_setting(&key, "").map_err(|e| e.0)?;
            return Ok(Gate::SetupFailed(why));
        }
        let Some(why) = record.red else { return Ok(Gate::Green(record.old)) };
        store.set_setting(&key, "").map_err(|e| e.0)?;
        return Ok(Gate::Red(why));
    }
    let turn = format!("{key}@{}", merge.tip);
    let going = match command {
        "" => format!("running the CI lint steps on {} merged into {} before the merge", merge.branch, merge.main_name),
        _ => format!("running `{command}` on {} merged into {} before the merge", merge.branch, merge.main_name),
    };
    match busy.get(merge.main) {
        Some(held) if *held == turn => return Ok(Gate::Running(going)),
        Some(_) => return Ok(Gate::Queued(format!("the whole test run for {} waits its turn", merge.branch))),
        None => busy.insert(merge.main.to_path_buf(), turn),
    };
    drop(busy);
    if command.is_empty() {
        store.log_autopilot(Some(merge.project.id), None, &format!("merge gate: tests of {} passed before, running only the CI lint steps", merge.branch)).map_err(|e| e.0)?;
    }
    let started = start(store, merge, command, ci, base, key);
    if started.is_err() {
        running().remove(merge.main);
    }
    started.map(|()| Gate::Running(going))
}

fn reused(store: &Store, merge: &Merge, tree: &str) -> Result<(), String> {
    let text = format!("merge gate: reused the passed run on tree {tree} for {}, tests not run again", merge.branch);
    tracing::info!("{text}");
    store.log_autopilot(Some(merge.project.id), None, &text).map_err(|e| e.0)
}

fn report_uncovered(store: &Store, project: Id, platforms: &[String]) -> Result<(), String> {
    let key = format!("merge_gate_uncovered/{project}");
    let now = platforms.join(", ");
    if store.setting(&key).map_err(|e| e.0)?.unwrap_or_default() == now {
        return Ok(());
    }
    store.set_setting(&key, &now).map_err(|e| e.0)?;
    if now.is_empty() {
        return Ok(());
    }
    let text = format!("merge gate: CI also runs on {now}, which this gate cannot cover");
    tracing::warn!("{text}");
    store.log_autopilot(Some(project), None, &text).map_err(|e| e.0)
}

fn target_dir(store: &Store, merge: &Merge) -> PathBuf {
    let root = crate::target_dirs::root(store);
    if root.is_dir() { root.join(format!("{}-merge", merge.project.name)) } else { merge.main.join("target") }
}

fn start(store: &Store, merge: &Merge, command: &str, ci: crate::ciplan::Plan, base: String, key: String) -> Result<(), String> {
    let tree = crate::git::TempTree::detached(merge.main, &base)?;
    crate::git::merge_branch_signing(&tree.path, merge.source, false)?;
    let minutes = store.setting(MINUTES_SETTING).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_MINUTES);
    let target = target_dir(store, merge);
    let log = std::env::temp_dir().join(format!("agentbench-merge-gate-{}-{}.log", merge.project.id, merge.tip));
    let store = store.clone();
    let main = merge.main.to_path_buf();
    let command = narrowed(&tree.path, &base, command);
    let setup = setup_command(&store, merge.project.id);
    let (lint, drivers) = (ci.lint, crate::ciplan::installed_drivers(ci.drivers));
    let record = Record { tip: merge.tip.to_string(), base, red: None, setup_failed: None, old: Vec::new() };
    let (project, branch, required_vars) = (merge.project.id, merge.branch.to_string(), required_test_vars(&store, merge.project.id));
    std::thread::Builder::new()
        .name("merge-gate".into())
        .spawn(move || {
            let ctx = crate::target_dirs::Ctx::system(&store);
            if let Some(r) = crate::disk::cap_merge_dir(&store, &ctx, &target, &agent_core::builds::size) {
                let text = crate::disk::log_line(&r);
                tracing::info!("{text}");
                if let Err(e) = store.log_autopilot(Some(project), None, &text) {
                    tracing::error!("merge gate: the deleted build dir could not be noted: {e}");
                }
            }
            let began = Instant::now();
            tracing::info!("merge gate: `{command}` started for {}, log {}, graphics drivers from CI {drivers:?}", record.tip, log.display());
            let limit = Duration::from_secs(minutes * 60);
            let ran = Run { main: &main, base: &record.base, dir: &tree.path, target: &target, log: &log, limit, deadline: began + limit, setup: setup.as_deref(), required_vars: &required_vars, lint: &lint, drivers: &drivers, toolchain: &RefCell::default() }.gate(&command);
            if let Some(line) = &ran.reran {
                let text = format!("merge gate: the Rust toolchain was missing files while {branch} was tested, ran the step once more: {line}");
                if let Err(e) = store.log_autopilot(Some(project), None, &text) {
                    tracing::error!("merge gate: the second run could not be noted: {e}");
                }
            }
            if let Err(e) = file_once(&store, project, &ran.old, &record.base) {
                tracing::error!("merge gate: no issue could be filed for {}: {e}", ran.old.join(", "));
            }
            for step in &ran.unchecked {
                let text = format!("merge gate: CI lint step also fails on the default branch here, so it did not check {branch}: {step}");
                tracing::warn!("{text}");
                if let Err(e) = store.log_autopilot(Some(project), None, &text) {
                    tracing::error!("merge gate: the unchecked lint step could not be noted: {e}");
                }
            }
            if !ran.flaky.is_empty() {
                let text = format!("merge gate: load flaky on {branch}, passed alone: {}", ran.flaky.join(", "));
                tracing::warn!("{text}");
                if let Err(e) = store.log_autopilot(Some(project), None, &text) {
                    tracing::error!("merge gate: the load flaky tests could not be noted: {e}");
                }
            }
            let red = ran.red;
            let setup_failed = ran.setup_failed;
            match (&setup_failed, &red) {
                (Some(why), _) => tracing::warn!("merge gate: setup failed for {} after {:?}: {why}", record.tip, began.elapsed()),
                (None, Some(why)) => tracing::warn!("merge gate: red for {} after {:?}: {why}", record.tip, began.elapsed()),
                (None, None) => tracing::info!("merge gate: green for {} after {:?}", record.tip, began.elapsed()),
            }
            drop(tree);
            let saved = serde_json::to_string(&Record { red, setup_failed, old: ran.old, ..record }).map_err(|e| e.to_string());
            if let Err(e) = saved.and_then(|v| store.set_setting(&key, &v).map_err(|e| e.0)) {
                tracing::error!("merge gate: the result could not be saved: {e}");
            }
            running().remove(&main);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

const FILED_BODY: &str = "The merge gate ran ";

fn file_once(store: &Store, project: Id, names: &[String], base: &str) -> Result<(), String> {
    let issues = store.issues().map_err(|e| e.0)?;
    let one_title = |name: &str| format!("Test fails on the default branch: {name}");
    let filed = |name: &str| {
        let (title, quoted) = (one_title(name), format!("`{name}`"));
        issues.iter().any(|i| i.project_id == project && (i.title == title || i.body.starts_with(FILED_BODY) && i.body.contains(&quoted)))
    };
    let new: Vec<&str> = names.iter().map(String::as_str).filter(|n| !filed(n)).collect();
    let (title, body) = match new[..] {
        [] => return Ok(()),
        [name] => (one_title(name), format!("{FILED_BODY}`{name}` alone at {base} and it failed there too, so it did not block the merge.")),
        [first, ..] => (
            format!("{} tests fail on the default branch: {first} and {} more", new.len(), new.len() - 1),
            format!(
                "{FILED_BODY}each of these alone at {base} and each failed there too, so they did not block the merge.\n\n{}",
                new.iter().map(|n| format!("- `{n}`")).collect::<Vec<_>>().join("\n")
            ),
        ),
    };
    let new = NewIssue {
        project_id: project,
        title,
        body,
        state: Some(IssueState::Backlog),
        labels: vec!["bug".into()],
        ..Default::default()
    };
    store.add_issue(&new).map(|_| ()).map_err(|e| e.0)
}

pub(crate) fn narrowed(tree: &Path, base: &str, command: &str) -> String {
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

const STEP_PASSED: &str = "agentbench-gate-step-passed";
const TEST_HEADS: [&str; 2] = ["cargo nextest run", "cargo test"];
const NEXTEST_BAD: [&str; 6] = ["FAIL [", "TIMEOUT [", "SIGSEGV [", "SIGABRT [", "ABORT [", "LEAK-FAIL ["];

#[derive(Default)]
struct Ran {
    unchecked: Vec<String>,
    reran: Option<String>,
    red: Option<String>,
    setup_failed: Option<String>,
    flaky: Vec<String>,
    old: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Failed {
    binary: Option<String>,
    name: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.binary {
            Some(b) => write!(f, "{b} {}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

fn test_head(part: &str) -> Option<(usize, &'static str)> {
    let at = part.rfind(';').map_or(0, |i| i + 1);
    let last = &part[at..];
    let start = at + last.len() - last.trim_start().len();
    let plain = !last.contains(['|', '>', '<']);
    TEST_HEADS.into_iter().find(|h| plain && part[start..].starts_with(h)).map(|h| (start, h))
}

fn keep_going(part: &str) -> String {
    match test_head(part) {
        Some((at, head)) if !part.contains("--no-fail-fast") => {
            let end = at + head.len();
            format!("{} --no-fail-fast{}", &part[..end], &part[end..])
        }
        _ => part.to_string(),
    }
}

fn failed_tests(text: &str) -> Vec<Failed> {
    let mut found: Vec<Failed> = Vec::new();
    for line in text.lines().map(str::trim) {
        let failed = if let Some(rest) = line.strip_prefix("test ").and_then(|l| l.strip_suffix(" ... FAILED")) {
            Some(Failed { binary: None, name: rest.trim_end_matches(" - should panic").to_string() })
        } else if NEXTEST_BAD.iter().any(|s| line.starts_with(s)) {
            line.split_once(']').and_then(|(_, rest)| {
                let rest = rest.trim_start();
                let rest = match rest.strip_prefix('(') {
                    Some(counted) => counted.split_once(')')?.1.trim_start(),
                    None => rest,
                };
                let (binary, name) = rest.split_once(' ')?;
                Some(Failed { binary: Some(binary.to_string()), name: name.trim().to_string() })
            })
        } else {
            None
        };
        let known = |f: &Failed| found.iter().any(|k| k == f || (f.binary.is_none() && k.name == f.name));
        if let Some(failed) = failed.filter(|f| !known(f)) {
            found.push(failed);
        }
    }
    found
}

fn output_of<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let status = |l: &str| NEXTEST_BAD.iter().chain(&["PASS [", "SLOW ["]).any(|s| l.trim_start().starts_with(s));
    let header = format!("---- {name} stdout ----");
    let lines: Vec<&str> = text.lines().collect();
    for (at, line) in lines.iter().enumerate() {
        let body = lines[at + 1..].iter().copied();
        let body: Vec<&str> = if *line == header {
            body.take_while(|l| !(l.starts_with("---- ") && l.ends_with(" ----")) && *l != "failures:").collect()
        } else if status(line) && line.trim_end().ends_with(&format!(" {name}")) {
            body.take_while(|l| !status(l) && !l.starts_with("────")).collect()
        } else {
            continue;
        };
        let body: Vec<&str> = body.into_iter().map(str::trim).filter(|l| !l.is_empty()).collect();
        if !body.is_empty() {
            return body;
        }
    }
    Vec::new()
}

fn assertion(text: &str, name: &str, most: usize) -> Vec<String> {
    let body = output_of(text, name);
    let begins = |l: &&str| l.contains(" panicked at ") || l.starts_with("Error: ") || l.starts_with("note: test did not panic");
    let kept: Vec<&str> = match body.iter().position(begins) {
        Some(at) => body[at..].iter().copied().take_while(|l| *l != "stack backtrace:").filter(|l| !l.starts_with("note: run with `RUST_BACKTRACE")).take(most).collect(),
        None => body[body.len().saturating_sub(most)..].to_vec(),
    };
    kept.into_iter().map(str::to_string).collect()
}

fn assertions<'a>(failed: impl ExactSizeIterator<Item = (&'a Failed, &'a str)>) -> String {
    let most = (TAIL_LINES / failed.len().max(1)).max(LEAST_SAID);
    failed
        .map(|(test, text)| (test, assertion(text, &test.name, most)))
        .filter(|(_, said)| !said.is_empty())
        .map(|(test, said)| format!("{test} said:\n{}\n", said.join("\n")))
        .collect()
}

fn broke_outside_a_test(text: &str) -> bool {
    text.lines().map(str::trim_start).any(|l| l.starts_with("error[") || l.starts_with("error: could not compile") || l.contains("process didn't exit successfully"))
}

fn toolchain_missing(text: &str) -> Option<&str> {
    if !failed_tests(text).is_empty() {
        return None;
    }
    text.lines().map(str::trim).find(|l| {
        l.starts_with("sccache: ") && l.contains("cannot find binary path")
            || l.starts_with("error: the self-contained linker was requested, but it wasn't found")
            || l.contains("could not exec rust-lld")
            || l.starts_with("error: the '") && l.contains("' binary, normally provided by the '")
            || l.contains("librustc_driver") && (l.contains("error while loading shared libraries") || l.contains("Library not loaded"))
            || l.starts_with("error[E0463]: can't find crate for `std`")
            || l.starts_with("error[E0463]: can't find crate for `core`")
            || l.starts_with("error[E0514]: found crate ")
    })
}

fn alone(part: &str, head: &str, test: &Failed) -> String {
    let quoted = |s: &str| s.replace('\'', r"'\''");
    match &test.binary {
        Some(binary) if head.contains("nextest") => {
            format!("{part} -E 'binary_id(={}) & test(={})'", quoted(binary), quoted(&test.name))
        }
        _ => {
            let dashes = if part.split_whitespace().any(|w| w == "--") { "" } else { " --" };
            format!("{part}{dashes} '{}' --exact", quoted(&test.name))
        }
    }
}

fn setup_error(text: &str) -> bool {
    if UNREACHABLE.iter().any(|said| text.contains(said)) { return true; }
    let lower = text.to_lowercase();
    lower.contains("connection refused") || lower.contains("connection reset") || lower.contains("connection timed out") || lower.contains("connection timeout") || lower.contains("pool timed out") || lower.contains("cannot connect") || lower.contains("could not connect") || lower.contains("failed to connect") || SETUP_ERRORS.iter().any(|said| text.contains(said)) || (lower.contains("environment variable") && (lower.contains("not set") || lower.contains("not found") || lower.contains("missing")))
}

fn unreachable(text: &str) -> bool {
    setup_error(text)
}

fn gpu_starved(text: &str, test: &Failed) -> bool {
    output_of(text, &test.name).iter().any(|l| GPU_STARVED.iter().any(|said| l.contains(said)))
}

fn passed(text: &str, test: &Failed) -> bool {
    text.lines().map(str::trim).any(|l| l.contains(&test.name) && (l.starts_with("PASS [") || l.ends_with("... ok")))
}

struct Run<'a> {
    main: &'a Path,
    base: &'a str,
    dir: &'a Path,
    target: &'a Path,
    log: &'a Path,
    limit: Duration,
    deadline: Instant,
    setup: Option<&'a str>,
    required_vars: &'a [String],
    lint: &'a [String],
    drivers: &'a [(String, String)],
    toolchain: &'a RefCell<Toolchain>,
}

#[derive(Default)]
struct Toolchain {
    reran: Option<String>,
    still_missing: Option<String>,
}

fn parse_exports(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("export ") else { continue };
        let Some((name, value)) = rest.split_once('=') else { continue };
        let name = name.trim();
        if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            continue;
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = ["\"", "'"].into_iter().find_map(|q| value.strip_prefix(q).and_then(|v| v.strip_suffix(q))).unwrap_or(value);
        out.push((name.to_string(), value.to_string()));
    }
    out
}

impl Run<'_> {
    fn gate(&self, command: &str) -> Ran {
        let mut ran = self.steps(command);
        let seen = self.toolchain.take();
        ran.reran = seen.reran;
        if let Some(line) = seen.still_missing.filter(|_| ran.setup_failed.is_none())
            && let Some(why) = ran.red.take()
        {
            ran.setup_failed = Some(format!("the Rust toolchain is missing files or is being replaced, seen in two runs: {line}\n{why}"));
        }
        ran
    }

    fn steps(&self, command: &str) -> Ran {
        let mut ran = Ran::default();
        let mut env: Vec<(String, String)> = self.drivers.to_vec();
        if let Some(setup) = self.setup {
            let log = self.log.with_extension("setup.log");
            let (status, text) = match self.shell(setup, &log, &env) {
                Ok(done) => done,
                Err(e) => {
                    ran.setup_failed = Some(format!("the gate setup `{setup}` failed: {e}"));
                    return ran;
                }
            };
            if !status.success() {
                ran.setup_failed = Some(format!("the gate setup `{setup}` exited with {status}; log {}:\n{}", log.display(), failures(&text)));
                return ran;
            }
            env.extend(parse_exports(&text));
        }
        let missing: Vec<&str> = self.required_vars.iter().filter(|v| !env.iter().any(|(k, _)| k == *v) && std::env::var(v).is_err()).map(String::as_str).collect();
        if !missing.is_empty() {
            ran.setup_failed = Some(format!("declared test variables are not set and the gate setup did not export them: {}", missing.join(", ")));
            return ran;
        }
        for step in self.lint {
            let log = self.log.with_extension("lint.log");
            let (status, text) = match self.shell(step, &log, &env) {
                Ok(done) => done,
                Err(e) => {
                    ran.red = Some(e);
                    return ran;
                }
            };
            if status.success() {
                continue;
            }
            let here_missing = self.toolchain.borrow_mut().still_missing.take();
            let there = crate::git::TempTree::detached(self.main, self.base).is_ok_and(|t| {
                let base = Run { dir: &t.path, ..*self };
                base.shell(step, &self.log.with_extension("base.log"), &env).is_ok_and(|(status, _)| !status.success())
            });
            let base_missing = self.toolchain.borrow_mut().still_missing.take();
            if there && (here_missing.is_some() || base_missing.is_none()) {
                ran.unchecked.push(step.clone());
                continue;
            }
            self.toolchain.borrow_mut().still_missing = here_missing.or(base_missing);
            ran.red = Some(format!("the CI lint step `{step}` exited with {status}; full log on the primary, {}:\n{}", log.display(), failures(&text)));
            return ran;
        }
        if command.is_empty() {
            return ran;
        }
        let mut parts: Vec<String> = command.split("&&").map(|p| keep_going(p.trim())).collect();
        let mut log = self.log.to_path_buf();
        loop {
            let script = parts.join(&format!(" && echo {STEP_PASSED} && "));
            let (status, text) = match self.shell(&script, &log, &env) {
                Ok(done) => done,
                Err(e) => {
                    ran.red = Some(e);
                    return ran;
                }
            };
            if status.success() {
                return ran;
            }
            let at = text.lines().filter(|l| l.trim() == STEP_PASSED).count().min(parts.len() - 1);
            let red = format!("`{command}` exited with {status}; full log on the primary, not readable from a worker node, {}:\n{}", log.display(), failures(&text));
            let setup: Vec<String> = parts[..at].iter().filter(|p| test_head(p).is_none()).cloned().collect();
            let tests = failed_tests(&text);
            let Some((_, head)) = test_head(&parts[at]).filter(|_| !tests.is_empty() && !broke_outside_a_test(&text)) else {
                ran.red = Some(assertions(tests.iter().map(|t| (t, text.as_str()))) + &red);
                return ran;
            };
            let script = |test: &Failed| setup.iter().cloned().chain([alone(&parts[at], head, test)]).collect::<Vec<_>>().join(" && ");
            let mut failing = Vec::new();
            for test in tests {
                match self.shell(&script(&test), &self.log.with_extension("alone.log"), &env) {
                    Ok((status, alone)) if status.success() && passed(&alone, &test) => ran.flaky.push(test.to_string()),
                    Ok((_, alone)) => {
                        let cut_off = unreachable(&alone);
                        let from = if output_of(&alone, &test.name).is_empty() { text.clone() } else { alone };
                        failing.push((test, cut_off, from));
                    }
                    Err(_) => failing.push((test, false, text.clone())),
                }
            }
            let (mut starved, failing): (Vec<_>, Vec<_>) = failing.into_iter().partition(|(test, _, from)| gpu_starved(from, test));
            let mut real = Vec::new();
            let mut said: Vec<(Failed, String)> = Vec::new();
            let all_unreachable = failing.iter().all(|(_, cut_off, _)| *cut_off);
            let mut base_unreachable = Vec::new();
            let old_before = ran.old.len();
            if !failing.is_empty() {
                let tree = crate::git::TempTree::detached(self.main, self.base).inspect_err(|e| tracing::warn!("merge gate: no tree of {}: {e}", self.base));
                for (test, cut_off, from) in failing {
                    let mut base_starved = None;
                    let there = tree.as_ref().is_ok_and(|t| {
                        let base = Run { dir: &t.path, ..*self };
                        let Ok((status, text)) = base.shell(&script(&test), &self.log.with_extension("base.log"), &env) else { return false };
                        let failed = !status.success() && !broke_outside_a_test(&text) && failed_tests(&text).contains(&test);
                        if failed && unreachable(&text) {
                            base_unreachable.push(test.to_string());
                        }
                        if failed && gpu_starved(&text, &test) {
                            base_starved = Some(text);
                        }
                        failed
                    });
                    if let Some(text) = base_starved {
                        starved.push((test, cut_off, text));
                        continue;
                    }
                    let list = if there { &mut ran.old } else { &mut real };
                    if !list.contains(&test.to_string()) {
                        list.push(test.to_string());
                    }
                    if !there {
                        said.push((test, from));
                    }
                }
            }
            if all_unreachable && !base_unreachable.is_empty() {
                ran.old.truncate(old_before);
                ran.setup_failed = Some(format!("the tests fail for the same setup error on the default branch, so the gate proved nothing: {}\n{red}", base_unreachable.join(", ")));
                return ran;
            }
            let starved_names = starved.iter().map(|(t, ..)| t.to_string()).collect::<Vec<_>>().join(", ");
            if !starved.is_empty() {
                ran.old.truncate(old_before);
            }
            if !real.is_empty() {
                let mut why = format!("real, failed alone too: {}", real.join(", "));
                if !ran.flaky.is_empty() {
                    why += &format!("\nload flaky, passed alone: {}", ran.flaky.join(", "));
                }
                if !starved.is_empty() {
                    why += &format!("\nnot judged, the GPU was out of memory or lost: {starved_names}");
                }
                if !ran.old.is_empty() {
                    why += &format!("\nalready failing on the default branch: {}", ran.old.join(", "));
                }
                ran.red = Some(format!("{why}\n{}{red}", assertions(said.iter().map(|(t, from)| (t, from.as_str())))));
                return ran;
            }
            if !starved.is_empty() {
                let said = assertions(starved.iter().map(|(t, _, from)| (t, from.as_str())));
                ran.setup_failed = Some(format!("the GPU was out of memory or lost, which says nothing about the branch: {starved_names}\n{said}{red}"));
                return ran;
            }
            if at + 1 == parts.len() {
                return ran;
            }
            parts = setup.into_iter().chain(parts.split_off(at + 1)).collect();
            log = self.log.with_extension(format!("rest-{}.log", parts.len()));
        }
    }

    fn shell(&self, command: &str, log: &Path, env: &[(String, String)]) -> Result<(std::process::ExitStatus, String), String> {
        let missing = |(status, text): &(std::process::ExitStatus, String)| toolchain_missing(text).filter(|_| !status.success()).map(str::to_string);
        let first = self.shell_once(command, log, env)?;
        let Some(line) = missing(&first) else { return Ok(first) };
        tracing::warn!("merge gate: the Rust toolchain was missing files, running `{command}` once more: {line}");
        self.toolchain.borrow_mut().reran = Some(line);
        let second = Run { deadline: Instant::now() + self.limit, ..*self }.shell_once(command, log, env)?;
        if let Some(line) = missing(&second) {
            self.toolchain.borrow_mut().still_missing = Some(line);
        }
        Ok(second)
    }

    fn shell_once(&self, command: &str, log: &Path, env: &[(String, String)]) -> Result<(std::process::ExitStatus, String), String> {
        let Run { dir, target, limit, deadline, .. } = *self;
        let out = std::fs::File::create(log).map_err(|e| format!("could not write {}: {e}", log.display()))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let status = runtime.block_on(async {
            let mut cmd = tokio::process::Command::new("sh");
            cmd.arg("-c")
                .arg(format!("exec 2>&1; unset AGENTBENCH_SESSION AGENTBENCH_TOKEN AGENTBENCH_URL AGENTBENCH_PROJECT; {command}"))
                .current_dir(dir)
                .env("CARGO_TARGET_DIR", target);
            for (key, value) in env {
                cmd.env(key, value);
            }
            if agent_core::jobs::scope::available() {
                cmd = agent_core::jobs::scope::wrap_in(cmd, None, agent_core::cap::slice_for(agent_core::cap::MERGE_GATE_SLICE).as_deref());
            }
            let errors = out.try_clone().map_err(|e| e.to_string())?;
            cmd.stdin(Stdio::null()).stdout(out).stderr(errors).kill_on_drop(true);
            #[cfg(unix)]
            cmd.process_group(0);
            let mut child = cmd.spawn().map_err(|e| format!("could not run {command}: {e}"))?;
            match tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), child.wait()).await {
                Ok(done) => done.map_err(|e| e.to_string()),
                Err(_) => {
                    agent_core::spawn::kill_tree(&mut child).await;
                    Err(format!("`{command}` ran past {} minutes and was stopped", limit.as_secs() / 60))
                }
            }
        })?;
        Ok((status, String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned()))
    }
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
