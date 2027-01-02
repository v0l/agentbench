use crate::{Config, DEFAULT_LISTEN, home, saved_model, serve_config, store::Store, token};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

pub fn version_text() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| format!("{} (api {})", env!("CARGO_PKG_VERSION"), agentbench_core::API_VERSION))
}

#[derive(Parser)]
#[command(version = version_text(), about)]
pub struct Cli {
    #[arg(long)]
    pub home: Option<PathBuf>,
    #[arg(long, env = "AGENTBENCH_LISTEN")]
    pub listen: Option<SocketAddr>,
    #[arg(long)]
    pub web: Option<PathBuf>,
    #[arg(long, env = "AGENTBENCH_NO_RESUME", global = true, value_parser = clap::builder::BoolishValueParser::new(), default_value = "false", num_args = 0..=1, default_missing_value = "true")]
    pub no_agents: bool,
    #[arg(long, env = "AGENTBENCH_ADOPT_STORE", global = true, value_parser = clap::builder::BoolishValueParser::new(), default_value = "false", num_args = 0..=1, default_missing_value = "true")]
    pub adopt_store: bool,
    #[arg(long, env = "AGENTBENCH_FINGERPRINT", global = true)]
    pub fingerprint: Option<String>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum GithubAction {
    /// The GitHub state of a project: gh, repo, sync, webhook and rate limit.
    Status {
        project: String,
    },
    /// Sync a project's issues and pull requests from GitHub now.
    Sync {
        project: String,
    },
    #[command(about = "List each GitHub issue and its state here")]
    Issues {
        project: Option<String>,
    },
    #[command(about = "Work on an issue from an outside author. Its text stays untrusted")]
    Work {
        issue: i64,
    },
    #[command(about = "Leave an issue from an outside author alone")]
    Ignore {
        issue: i64,
    },
    /// Show or set the model for reviews, tags and pull request text. An empty name goes back to the default.
    Model { name: Option<String> },
    /// Stop everything in the outbox from being posted.
    Pause,
    /// Let the outbox post again.
    Resume,
    /// List the outbox rows, newest last.
    Outbox {
        #[arg(long)]
        project: Option<String>,
        /// Only rows with this status: proposed, approved, done, failed, rejected, local.
        #[arg(long)]
        status: Option<String>,
    },
    /// Approve one row (optionally with edited text) or every proposed row of a project.
    Approve {
        id: Option<i64>,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        all: Option<String>,
    },
    Reject {
        id: i64,
    },
    Pulls {
        #[arg(long)]
        project: String,
    },
    Review {
        pr: i64,
        #[arg(long)]
        project: String,
    },
    Merge {
        pr: i64,
        #[arg(long)]
        project: String,
    },
    /// Show or set up the webhook of a project. --secret makes a new secret and prints it once.
    Webhook {
        project: String,
        /// The public address of this server, such as https://bench.example.com.
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        secret: bool,
        /// Create or update the webhook on GitHub through gh (needs admin rights on the repo).
        #[arg(long)]
        create: bool,
    },
}

#[derive(Subcommand)]
pub enum WorkAction {
    /// Median, quartiles and max of what completed issues took, per group.
    Summary {
        #[arg(long, help = "Only this project, by name or id.")]
        project: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, help = "Only issues completed since a span (30m, 2h, 1d, 1w) or a time in ms.")]
        since: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long, default_value = "label", help = "Group by label, model, goal, project, kind or all.")]
        by: String,
        #[arg(long, help = "Print CSV.")]
        csv: bool,
    },
}

#[derive(Subcommand)]
pub enum AutopilotAction {
    #[command(about = "Change the pressure lines. A line is a percent from 1 to 100; 100 means that measure never counts as pressure.")]
    Set {
        #[arg(long, help = "Disk busy percent line.")]
        pressure_disk: Option<f32>,
        #[arg(long, help = "CPU busy percent line.")]
        pressure_cpu: Option<f32>,
        #[arg(long, help = "Memory used percent line.")]
        pressure_ram: Option<f32>,
        #[arg(long, help = "Seconds a measure stays over its line before it counts.")]
        pressure_hold: Option<u64>,
        #[arg(long, help = "Put every pressure line and the hold time back to the default.")]
        reset_pressure: bool,
        #[arg(long, value_delimiter = ',', num_args = 0.., help = "Process names whose load is intentional, comma separated; their load never scales the cap or messages workers. Give it empty to clear.")]
        intentional: Option<Vec<String>>,
    },
}

impl AutopilotAction {
    pub fn patch(&self) -> agentbench_core::AutopilotPatch {
        let AutopilotAction::Set { pressure_disk, pressure_cpu, pressure_ram, pressure_hold, reset_pressure, intentional } = self;
        agentbench_core::AutopilotPatch {
            pressure_disk_pct: *pressure_disk,
            pressure_cpu_pct: *pressure_cpu,
            pressure_ram_pct: *pressure_ram,
            pressure_hold_secs: *pressure_hold,
            reset_pressure_lines: *reset_pressure,
            pressure_intentional: intentional.clone(),
            ..Default::default()
        }
    }
}

#[derive(Subcommand)]
pub enum CtxAction {
    #[command(about = "Context size, bytes stored, saved, searched and resumed, and the stored results of a session.")]
    Stats { session: String },
    #[command(about = "Ranked passages of a session's stored results.")]
    Search {
        session: String,
        query: String,
        #[arg(long, help = "Only this handle, like r3.")]
        handle: Option<String>,
        #[arg(long, help = "Most bytes of passages to print.")]
        budget: Option<usize>,
    },
    #[command(about = "One stored result, whole or a line range. HANDLE is SESSION:rN.")]
    Show {
        handle: String,
        #[arg(long, help = "First and last line, like 120-180.")]
        range: Option<String>,
    },
    #[command(about = "Re-measure bytes per token and results per compaction cycle over the stored sessions, the numbers the limit is derived from.")]
    Measure {
        #[arg(long, default_value_t = 40, help = "Skip sessions with fewer live messages than this.")]
        min_messages: usize,
    },
    #[command(about = "The snapshot compaction would carry for a session: what the user asked, notices folded, open items.")]
    Snapshot {
        session: String,
        #[arg(long, help = "Context window in tokens; default the one the session reported.")]
        window: Option<u64>,
        #[arg(long, help = "Compaction line in percent; default the setting.")]
        compact_at: Option<u64>,
    },
    #[command(about = "Replay a recorded session through the limit: context and bytes read before and after, and whether search still finds what was stored.")]
    Replay {
        session: String,
        #[arg(long, default_value_t = 3, help = "Lines probed per stored result.")]
        probes: usize,
        #[arg(long, help = "Context window in tokens; default the one the session reported.")]
        window: Option<u64>,
        #[arg(long, help = "Compaction line in percent; default the setting.")]
        compact_at: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Print every key with its value, its default and why.
    Get { key: Option<String> },
    /// Change one key; a share is a percent from 0 to 100, 0 turns it off.
    Set { key: String, value: u64 },
}

struct ConfigKey {
    name: &'static str,
    default: u64,
    max: u64,
    reason: &'static str,
}

const CONFIG_KEYS: [ConfigKey; 3] = [
    ConfigKey {
        name: "context_warn_share",
        default: agentbench_core::DEFAULT_CONTEXT_WARN_SHARE,
        max: 100,
        reason: "percent of the window at which a worker is told once to commit and write a handover; leaves room to finish before the stop",
    },
    ConfigKey {
        name: "context_stop_share",
        default: agentbench_core::DEFAULT_CONTEXT_STOP_SHARE,
        max: 100,
        reason: "percent of the window at which the turn ends as needs a fresh session; above the compaction line, below the provider error",
    },
    ConfigKey {
        name: "degenerate_completions",
        default: agentbench_core::DEFAULT_DEGENERATE_COMPLETIONS,
        max: 1000,
        reason: "identical or empty completions in a row that end the turn as route misbehaving",
    },
];

fn config_value(model: &crate::agent::native::Model, key: &str) -> Option<u64> {
    match key {
        "context_warn_share" => Some(model.context_warn_share),
        "context_stop_share" => Some(model.context_stop_share),
        "degenerate_completions" => Some(model.degenerate_completions),
        _ => None,
    }
}

pub fn config_command(store: &Store, fallback: &crate::agent::native::Model, action: ConfigAction) -> Result<String, String> {
    let mut model = saved_model(store, fallback);
    if let ConfigAction::Set { key, value } = &action {
        let spec = CONFIG_KEYS.iter().find(|k| k.name == key).ok_or_else(|| format!("unknown key {key}"))?;
        if *value > spec.max {
            return Err(format!("{key} is at most {}", spec.max));
        }
        match key.as_str() {
            "context_warn_share" => model.context_warn_share = *value,
            "context_stop_share" => model.context_stop_share = *value,
            _ => model.degenerate_completions = *value,
        }
        let text = serde_json::to_string(&model).map_err(|e| e.to_string())?;
        store.set_setting("model", &text).map_err(|e| e.0.to_string())?;
    }
    let wanted = match &action {
        ConfigAction::Get { key } => key.clone(),
        ConfigAction::Set { key, .. } => Some(key.clone()),
    };
    let mut lines = Vec::new();
    for spec in CONFIG_KEYS.iter().filter(|k| wanted.as_deref().is_none_or(|w| w == k.name)) {
        let value = config_value(&model, spec.name).unwrap_or(spec.default);
        lines.push(format!("{} = {} (default {}: {})", spec.name, value, spec.default, spec.reason));
    }
    if lines.is_empty() {
        return Err(format!("unknown key {}", wanted.unwrap_or_default()));
    }
    Ok(lines.join("\n"))
}

pub fn approvals_text(rows: &[(agentbench_core::SessionId, agentbench_core::Entry)], now: i64) -> String {
    let lines: Vec<String> = rows
        .iter()
        .filter_map(|(session, entry)| match entry {
            agentbench_core::Entry::Approval { id, approval, decision: None, at } => {
                Some(format!("{id}  {:?}  session {session}  {} ago", approval.kind, agentbench_core::span(now - at)))
            }
            _ => None,
        })
        .collect();
    if lines.is_empty() { "no open approvals".to_string() } else { lines.join("\n") }
}

pub fn approvals_command(home: &std::path::Path) -> Result<String, String> {
    let db = std::env::var("AGENTBENCH_DB").map(PathBuf::from).unwrap_or_else(|_| home.join("agentbench.db"));
    let store = Store::open_with_memory(&db, crate::memory::default_root()).map_err(|e| e.0)?;
    let mut rows = Vec::new();
    for s in store.sessions().map_err(|e| e.0)? {
        for m in store.messages(s.id, 0).map_err(|e| e.0)? {
            rows.push((s.id, m.entry));
        }
    }
    Ok(approvals_text(&rows, agentbench_core::now_ms()))
}

pub fn ctx_command(home: &std::path::Path, action: CtxAction) -> Result<String, String> {
    let db = std::env::var("AGENTBENCH_DB").map(PathBuf::from).unwrap_or_else(|_| home.join("agentbench.db"));
    let store = Store::open_with_memory(&db, crate::memory::default_root()).map_err(|e| e.0)?;
    let session_of = |s: &str| -> Result<agentbench_core::SessionId, String> {
        let all = store.sessions().map_err(|e| e.0)?;
        all.iter()
            .find(|x| x.id.to_string() == s || x.id.to_string().starts_with(s))
            .map(|x| x.id)
            .ok_or_else(|| format!("no session {s}"))
    };
    match action {
        CtxAction::Stats { session } => {
            let id = session_of(&session)?;
            let u = store.session(id).map_err(|e| e.0)?.usage;
            let mut out = format!(
                "session {id}\ncontext {} of {} tokens\nkept out of context: {} bytes stored, {} bytes saved from the conversation, {} bytes searched or read back, {} bytes of snapshot resumed\n",
                u.context, u.window, u.ctx_kept_bytes, u.ctx_saved_bytes, u.ctx_searched_bytes, u.ctx_resumed_bytes
            );
            for r in store.ctx_list(id).map_err(|e| e.0)? {
                out.push_str(&format!("{} {} {} bytes {} lines\n", r.handle, r.tool, r.bytes, r.lines));
            }
            Ok(out)
        }
        CtxAction::Search { session, query, handle, budget } => {
            let id = session_of(&session)?;
            let found = store.ctx_search(id, handle.as_deref(), &query, budget.unwrap_or(usize::MAX)).map_err(|e| e.0)?;
            let mut out = String::new();
            for p in &found {
                out.push_str(&format!("[{} lines {}-{}]\n{}\n", p.handle, p.first, p.last, p.text));
            }
            if found.is_empty() {
                out.push_str("no passage matched\n");
            }
            Ok(out)
        }
        CtxAction::Show { handle, range } => {
            let (session, handle) = handle.split_once(':').ok_or("give the handle as SESSION:rN")?;
            let id = session_of(session)?;
            let range = range
                .map(|r| {
                    let (a, b) = r.split_once('-').unwrap_or((r.as_str(), r.as_str()));
                    Ok::<_, String>((a.trim().parse().map_err(|_| "bad range")?, b.trim().parse().map_err(|_| "bad range")?))
                })
                .transpose()?;
            let (text, a, b, total) = store.ctx_get(id, handle, range, usize::MAX).map_err(|e| e.0)?;
            Ok(format!("[{handle} lines {a}-{b} of {total}]\n{text}"))
        }
        CtxAction::Measure { min_messages } => {
            let m = crate::ctx::measure(&store, min_messages).map_err(|e| e.0)?;
            Ok(crate::ctx::measure_text(&m))
        }
        CtxAction::Snapshot { session, window, compact_at } => {
            let id = session_of(&session)?;
            let u = store.session(id).map_err(|e| e.0)?.usage;
            let window = window.or(Some(u.window).filter(|w| *w > 0)).ok_or("the session has no recorded window; pass --window")?;
            let at = compact_at.unwrap_or(agentbench_core::DEFAULT_COMPACT_AT);
            crate::ctx::snapshot_text(&store, id, window, at).map_err(|e| e.0)
        }
        CtxAction::Replay { session, probes, window, compact_at } => {
            let id = session_of(&session)?;
            let u = store.session(id).map_err(|e| e.0)?.usage;
            let window = window.or(Some(u.window).filter(|w| *w > 0)).ok_or("the session has no recorded window; pass --window")?;
            let at = compact_at.unwrap_or(agentbench_core::DEFAULT_COMPACT_AT);
            let r = crate::ctx::replay(&store, id, window, at, probes).map_err(|e| e.0)?;
            Ok(crate::ctx::replay_text(&r))
        }
    }
}

#[derive(Subcommand)]
pub enum BranchAction {
    #[command(about = "Scan now on a store no server is using. Without --yes no merged branch is deleted.")]
    Scan {
        #[arg(long, help = "Delete the branches whose work is merged.")]
        yes: bool,
    },
    #[command(about = "End a branch whose work is not wanted. Its last commit stays under refs/agentbench/dropped/.")]
    Drop {
        #[arg(help = "The project, by name or id.")]
        project: String,
        branch: String,
        #[arg(long, help = "Why its commits are not wanted.")]
        reason: String,
    },
}

#[derive(Subcommand)]
pub enum DiskAction {
    #[command(about = "Delete what the policy lists. Without --yes it only prints what it would delete and why.")]
    Sweep {
        #[arg(long, help = "Print what would be deleted and delete nothing (the default).")]
        dry_run: bool,
        #[arg(long, help = "Really delete.")]
        yes: bool,
        #[arg(long, help = "Use the disk pressure order, largest idle first, until the line and one rebuild fit.")]
        pressure: bool,
    },
}

pub fn disk_text(r: &agentbench_core::disk::DiskReport, now: i64) -> String {
    use agentbench_core::disk::{gb_text, idle_text};
    let mut out = format!(
        "{}: {} free of {}{}, line {}, auto sweep {}\nidle days {}, hand named hours {}, issue hours {}, cap per project {}\n",
        r.root,
        gb_text(r.free),
        gb_text(r.total),
        if r.unit.is_empty() { String::new() } else { format!(" on {}", r.unit) },
        gb_text(r.line),
        r.auto,
        r.idle_days,
        r.hand_hours,
        r.issue_hours,
        if r.max_gb_per_project == 0 { "none".to_string() } else { format!("{} GB", r.max_gb_per_project) },
    );
    if r.pressure {
        out.push_str(&format!("under pressure: a sweep would aim for {} free\n", gb_text(r.line + r.reserve)));
    }
    out.push_str(&format!("{:<34} {:>8} {:>10} {:<11} {:<6} {}\n", "directory", "size", "last use", "owner", "state", "policy"));
    let mut dirs = r.dirs.clone();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.bytes));
    for d in &dirs {
        let size = if d.sized { gb_text(d.bytes) } else if d.bytes > 0 { format!("~{}", gb_text(d.bytes)) } else { "measuring".into() };
        let live = if d.live { "live" } else { "idle" };
        let when = match d.delete_at {
            Some(at) if d.action == "keep" => format!(", deletes in {}", idle_text(at - now)),
            _ => String::new(),
        };
        let used = if d.last_used == 0 { "-".to_string() } else { idle_text(now - d.last_used) };
        out.push_str(&format!("{:<34} {:>8} {:>10} {:<11} {:<6} {} {}{}\n", d.name, size, used, d.owner, live, d.action, d.reason, when));
    }
    for c in &r.needs_user {
        out.push_str(&format!("needs you: {c}\n"));
    }
    out
}

pub fn disk_sweep_text(s: &agentbench_core::disk::DiskSweep) -> String {
    use agentbench_core::disk::gb_text;
    let mut out = String::new();
    let verb = if s.dry_run { "would delete" } else { "deleted" };
    for r in &s.removed {
        out.push_str(&format!("{verb} {}, {}, {}\n", r.path, gb_text(r.bytes), r.reason));
    }
    for f in &s.failed {
        out.push_str(&format!("skipped {f}\n"));
    }
    out.push_str(&format!("{} {} in {} dirs", if s.dry_run { "would free" } else { "freed" }, gb_text(s.freed), s.removed.len()));
    if s.dry_run {
        out.push_str("\nnothing was deleted, add --yes to delete");
    }
    out
}

pub async fn branches_command(home: &std::path::Path, url: Option<String>, token: Option<String>, json: bool, action: Option<BranchAction>) -> Result<String, String> {
    let now = crate::store::now();
    let show = |r: &agentbench_core::branches::BranchReport| match json {
        true => serde_json::to_string_pretty(r).map_err(|e| e.to_string()),
        false => Ok(crate::branches::report_text(r, now).trim_end().to_string()),
    };
    let dropped = |r: &agentbench_core::branches::BranchRow| format!("dropped {} in {}: {}", r.name, r.project, r.reason);
    match (resolve_target(home, url, token)?, action) {
        (Target::Remote(_), Some(BranchAction::Scan { .. })) => Err("the running server scans by itself every 10 minutes; `branches` shows the last scan".into()),
        (Target::Remote(server), None) => {
            let v = remote_call(&server, reqwest::Method::GET, "/api/branches", None).await?;
            show(&serde_json::from_value(v).map_err(|e| e.to_string())?)
        }
        (Target::Remote(server), Some(BranchAction::Drop { project, branch, reason })) => {
            let body = agentbench_core::branches::DropBranch { project, name: branch, reason, ..Default::default() };
            let v = remote_call(&server, reqwest::Method::POST, "/api/branches/drop", serde_json::to_value(body).ok()).await?;
            Ok(dropped(&serde_json::from_value(v).map_err(|e| e.to_string())?))
        }
        (Target::Local(home), action) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            match action {
                None => show(&crate::branches::report(&store)),
                Some(BranchAction::Drop { project, branch, reason }) => {
                    let id = crate::branches::project_named(&store, &project)?;
                    crate::branches::drop_branch(&store, id, &branch, &reason, "the user").map(|r| dropped(&r))
                }
                Some(BranchAction::Scan { yes }) => {
                    let busy = |s: &agentbench_core::Session| matches!(s.status, agentbench_core::SessionStatus::Running | agentbench_core::SessionStatus::Waiting);
                    let began = std::time::Instant::now();
                    let gone = crate::branches::scan(&store, &crate::branches::Scan { now, grace_ms: crate::worktree_sweep::GRACE_MS, busy: &busy, remove: yes, hosts: Vec::new() });
                    let took = began.elapsed();
                    let mut out = show(&crate::branches::report(&store))?;
                    if !json {
                        out.push_str(&format!("\nscan took {took:.1?}, deleted {} merged branches{}", gone.len(), if yes { "" } else { "; add --yes to delete merged ones" }));
                    }
                    Ok(out)
                }
            }
        }
    }
}

pub async fn disk_command(home: &std::path::Path, url: Option<String>, token: Option<String>, action: Option<DiskAction>) -> Result<String, String> {
    let now = crate::store::now();
    match resolve_target(home, url, token)? {
        Target::Remote(server) => match action {
            None => {
                let v = remote_call(&server, reqwest::Method::GET, "/api/disk", None).await?;
                let r: agentbench_core::disk::DiskReport = serde_json::from_value(v).map_err(|e| e.to_string())?;
                Ok(disk_text(&r, now))
            }
            Some(DiskAction::Sweep { yes, pressure, .. }) => {
                let body = serde_json::json!({"dry_run": !yes, "pressure": pressure});
                let v = remote_call(&server, reqwest::Method::POST, "/api/disk/sweep", Some(body)).await?;
                let s: agentbench_core::disk::DiskSweep = serde_json::from_value(v).map_err(|e| e.to_string())?;
                Ok(disk_sweep_text(&s))
            }
        },
        Target::Local(home) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            let ctx = crate::target_dirs::Ctx::system(&store);
            match action {
                None => {
                    let sizer = crate::disk::Sizer::system();
                    let r = crate::disk::report(&store, &ctx, &sizer);
                    for _ in 0..600 {
                        if sizer.idle() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let r = if r.dirs.iter().all(|d| d.sized) { r } else { crate::disk::report(&store, &ctx, &sizer) };
                    Ok(disk_text(&r, now))
                }
                Some(DiskAction::Sweep { yes, pressure, .. }) => {
                    let cfg = crate::disk::config(&store);
                    let root = ctx.root.clone();
                    let mode = if pressure { crate::disk::Mode::Pressure } else { crate::disk::Mode::Policy };
                    let s = crate::disk::sweep(&store, &ctx, &cfg, &|| crate::target_dirs::free_space(&root), mode, !yes, false);
                    Ok(disk_sweep_text(&s))
                }
            }
        }
    }
}

#[derive(Subcommand)]
pub enum IssueAction {
    New {
        title: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    Set {
        id: i64,
        #[arg(long)]
        model: String,
    },
    /// What an issue took: sessions, tokens, cost, active and elapsed time.
    Work {
        id: Option<i64>,
        #[arg(long, help = "Recompute the phase times from the stored messages of sessions that still exist.")]
        recompute: bool,
        #[arg(long, requires = "recompute", help = "Recompute rows that already have phase times too.")]
        all: bool,
        #[arg(long, help = "Show the time table over all finished issues.")]
        summary: bool,
        #[arg(long, requires = "summary", help = "Only this project, by name or id.")]
        project: Option<String>,
        #[arg(long, requires = "summary", help = "Only issues completed since a span (30m, 2h, 1d, 1w) or a time in ms.")]
        since: Option<String>,
    },
    List {
        #[arg(long)]
        label: Option<String>,
        #[arg(long, help = "Include done issues.")]
        all: bool,
    },
    Levels {
        project: String,
        #[arg(long)]
        low: Option<String>,
        #[arg(long)]
        med: Option<String>,
        #[arg(long)]
        high: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum SupervisorAction {
    #[command(about = "List what reached the supervisor and what came of it, newest first; with an id, the full pair.")]
    Log {
        id: Option<i64>,
        #[arg(long, help = "Only items still waiting for an answer.")]
        open: bool,
        #[arg(long, help = "Only these kinds: user, question, judge, check_in, watch, process, groom, judge_issues.")]
        kind: Option<String>,
        #[arg(long, help = "Only this project, by name or id.")]
        project: Option<String>,
        #[arg(long, help = "Only items since a span (30m, 2h, 1d, 1w) or a time in ms.")]
        since: Option<String>,
        #[arg(short = 'q', long = "query", help = "Only items whose text has these words.")]
        q: Option<String>,
        #[arg(long, default_value_t = 50, help = "How many items.")]
        limit: usize,
        #[arg(long, help = "Print the range as markdown.")]
        markdown: bool,
    },
}

fn log_params(open: bool, kind: Option<String>, project: Option<String>, since: Option<String>, q: Option<String>, limit: usize) -> crate::supervisor_log::LogParams {
    crate::supervisor_log::LogParams {
        kind: kind.map(|k| if k == "worker" { "question".into() } else { k }),
        project,
        state: open.then(|| "open".to_string()),
        since,
        q,
        limit: Some(limit),
        ..Default::default()
    }
}

pub fn supervisor_local(store: &Store, action: SupervisorAction, now: i64) -> Result<String, String> {
    let SupervisorAction::Log { id, open, kind, project, since, q, limit, markdown } = action;
    if let Some(id) = id {
        let item = store.log_item(id).map_err(|e| e.0)?.ok_or_else(|| format!("no log item {id}"))?;
        return Ok(crate::supervisor_log::full(&item, now));
    }
    let query = log_params(open, kind, project, since, q, limit).query(now)?;
    if markdown {
        return crate::supervisor_log::markdown(store, &query, now).map_err(|e| e.0);
    }
    let log = crate::supervisor_log::list(store, &query).map_err(|e| e.0)?;
    Ok(log_text(&log, now))
}

fn log_text(log: &agentbench_core::SupervisorLog, now: i64) -> String {
    if log.items.is_empty() {
        return format!("nothing in the log matches ({} open in all)", log.open);
    }
    let mut lines: Vec<String> = log.items.iter().map(|i| crate::supervisor_log::line(i, now)).collect();
    lines.push(format!("{} shown, {} open in all", log.items.len(), log.open));
    if let Some(b) = log.next_before {
        lines.push(format!("more before id {b}"));
    }
    lines.join("\n")
}

pub async fn supervisor_remote(server: &crate::tui::Server, action: SupervisorAction, now: i64) -> Result<String, String> {
    let SupervisorAction::Log { id, open, kind, project, since, q, limit, markdown } = action;
    if let Some(id) = id {
        let v = remote_call(server, reqwest::Method::GET, &format!("/api/supervisor/log/{id}"), None).await?;
        let item: agentbench_core::LogItem = serde_json::from_value(v).map_err(|e| e.to_string())?;
        return Ok(crate::supervisor_log::full(&item, now));
    }
    let p = log_params(open, kind, project, since, q, limit).query(now)?;
    let query = p.to_query();
    if markdown {
        let r = server.http()
            .get(format!("{}/api/supervisor/log/export?{query}", server.base()))
            .bearer_auth(&server.token)
            .send()
            .await
            .map_err(|e| format!("{}: {e}", server.base()))?;
        if !r.status().is_success() {
            return Err(format!("{}: {}", server.base(), r.status()));
        }
        return r.text().await.map_err(|e| e.to_string());
    }
    let v = remote_call(server, reqwest::Method::GET, &format!("/api/supervisor/log?{query}"), None).await?;
    let log: agentbench_core::SupervisorLog = serde_json::from_value(v).map_err(|e| e.to_string())?;
    Ok(log_text(&log, now))
}

pub async fn work_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: WorkAction,
) -> Result<String, String> {
    let WorkAction::Summary { project, label, model, since, goal, by, csv } = action;
    match resolve_target(home, url, token)? {
        Target::Remote(server) => {
            let mut q: Vec<String> = Vec::new();
            let mut add = |k: &str, v: Option<String>| {
                if let Some(v) = v {
                    q.push(format!("{k}={}", v.replace(' ', "%20")));
                }
            };
            let project_id = match project {
                Some(p) => Some(project_id_remote(&server, &p).await?),
                None => None,
            };
            add("project", project_id.map(|p| p.to_string()));
            add("label", label);
            add("model", model);
            add("since", since);
            add("goal", goal);
            add("by", Some(by));
            if csv {
                add("format", Some("csv".into()));
                let r = server
                    .http()
                    .get(format!("{}/api/work/summary?{}", server.base(), q.join("&")))
                    .bearer_auth(&server.token)
                    .send()
                    .await
                    .map_err(|e| format!("{}: {e}", server.base()))?;
                if !r.status().is_success() {
                    return Err(format!("{}: {}", server.base(), r.text().await.unwrap_or_default()));
                }
                return r.text().await.map(|t| t.trim_end().to_string()).map_err(|e| e.to_string());
            }
            let v = remote_call(&server, reqwest::Method::GET, &format!("/api/work/summary?{}", q.join("&")), None).await?;
            let s: agentbench_core::work::WorkSummary = serde_json::from_value(v).map_err(|e| e.to_string())?;
            Ok(crate::work::summary_text(&s))
        }
        Target::Local(home) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            let now = crate::store::now();
            let project_id = match project {
                Some(p) => Some(project_id_local(&store, &p)?),
                None => None,
            };
            let since = match since {
                Some(s) => Some(crate::work::parse_since(&s, now).ok_or("--since is 30m, 2h, 1d, 1w or a time in ms")?),
                None => None,
            };
            let filter = crate::work::SummaryFilter { project: project_id, label, model, since, goal };
            let s = store.work_summary(&filter, &by).map_err(|e| e.0)?;
            Ok(if csv { agentbench_core::work::summary_csv(&s).trim_end().to_string() } else { crate::work::summary_text(&s) })
        }
    }
}

fn project_id_local(store: &Store, name: &str) -> Result<i64, String> {
    let projects = store.projects().map_err(|e| e.0)?;
    projects
        .iter()
        .find(|p| p.name == name || p.id.to_string() == name)
        .map(|p| p.id)
        .ok_or_else(|| format!("no project named {name}"))
}

async fn project_id_remote(server: &crate::tui::Server, name: &str) -> Result<i64, String> {
    let v = remote_call(server, reqwest::Method::GET, "/api/projects", None).await?;
    let projects: Vec<agentbench_core::Project> = serde_json::from_value(v).map_err(|e| e.to_string())?;
    projects
        .iter()
        .find(|p| p.name == name || p.id.to_string() == name)
        .map(|p| p.id)
        .ok_or_else(|| format!("no project named {name}"))
}

pub fn issue_list_text(issues: &[agentbench_core::Issue], label: Option<&str>, all: bool) -> String {
    let mut rows: Vec<&agentbench_core::Issue> = issues
        .iter()
        .filter(|i| all || i.state != agentbench_core::IssueState::Done)
        .filter(|i| label.is_none_or(|l| crate::api::has_label(i, l)))
        .collect();
    rows.sort_by_key(|i| i.id);
    if rows.is_empty() {
        return "no issues".to_string();
    }
    rows.iter()
        .map(|i| format!("#{} {} {}{}", i.id, i.state.as_str(), i.title, if i.labels.is_empty() { String::new() } else { format!(" [{}]", i.labels.join(", ")) }))
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn issue_list_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    label: Option<String>,
    all: bool,
) -> Result<String, String> {
    let issues: Vec<agentbench_core::Issue> = match resolve_target(home, url, token)? {
        Target::Remote(server) => {
            let v = remote_call(&server, reqwest::Method::GET, "/api/issues", None).await?;
            serde_json::from_value(v).map_err(|e| e.to_string())?
        }
        Target::Local(home) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            store.issues().map_err(|e| e.0)?
        }
    };
    Ok(issue_list_text(&issues, label.as_deref(), all))
}

pub async fn issue_work_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    id: i64,
) -> Result<String, String> {
    match resolve_target(home, url, token)? {
        Target::Remote(server) => {
            let v = remote_call(&server, reqwest::Method::GET, &format!("/api/issues/{id}/work"), None).await?;
            let w: agentbench_core::work::IssueWork = serde_json::from_value(v).map_err(|e| e.to_string())?;
            Ok(crate::work::issue_text(&w))
        }
        Target::Local(home) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            Ok(crate::work::issue_text(&store.issue_work(id).map_err(|e| e.0)?))
        }
    }
}

pub async fn supervisor_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: SupervisorAction,
) -> Result<String, String> {
    let now = crate::store::now();
    match resolve_target(home, url, token)? {
        Target::Remote(server) => supervisor_remote(&server, action, now).await,
        Target::Local(home) => {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            supervisor_local(&store, action, now)
        }
    }
}

fn level_flag(text: &str) -> Result<Option<agentbench_core::ModelLevel>, String> {
    if text.trim().eq_ignore_ascii_case("default") || text.trim().is_empty() {
        return Ok(None);
    }
    agentbench_core::ModelLevel::parse(text).map(Some).ok_or_else(|| "--model is low, med, high or default".to_string())
}

#[derive(Subcommand)]
pub enum TlsAction {
    /// Print the SHA-256 fingerprint of the certificate.
    Fingerprint,
    /// Make a new certificate and print its fingerprint. Windows must pair again.
    Rotate,
}

pub fn resolve_primary_link(arg: Option<&str>, file: Option<&std::path::Path>) -> Result<String, String> {
    if let Some(link) = arg.map(str::trim).filter(|l| !l.is_empty()) {
        return Ok(link.to_string());
    }
    if let Some(path) = file {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let link = text.trim();
        if !link.is_empty() {
            return Ok(link.to_string());
        }
    }
    Ok(String::new())
}

#[derive(Subcommand)]
pub enum NodesAction {
    /// Print a one time pairing link for a new node.
    Link {
        #[arg(long)]
        name: Option<String>,
        /// The address the node reaches the primary at, like https://10.0.0.2:7420.
        #[arg(long)]
        url: Option<String>,
    },
    /// Stop placing new sessions on a node; its running ones finish.
    Drain { node: String },
    /// Cut a node off for good.
    Revoke { node: String },
    /// Send the primary's binary to a node, which verifies it, replaces itself and restarts.
    Update { node: String },
    /// Remove a revoked or offline node and its leftover worktree rows.
    Forget { node: String },
}

#[derive(Subcommand)]
pub enum ProjectsAction {
    /// Rename a project, by its current name.
    Rename { project: String, name: String },
    #[command(about = "Pin a project to hosts with these capabilities, like gpu,fonts; an empty list clears the default pin")]
    SetNeeds { project: String, needs: String },
    #[command(about = "List the git dependencies a worker node gets from this machine, and fetch each to check this machine can")]
    NodeDeps { project: String },
    #[command(about = "Name the branch work merges into and starts from, for a repo whose default is not main or master; an empty name clears it")]
    SetDefaultBranch { project: String, branch: String },
    #[command(about = "Name the shared devices of a project as name=pattern, the pattern a regular expression for the commands that touch it; none clears the list")]
    SetDevices { project: String, devices: Vec<String> },
    #[command(about = "Point a project at its new folder after the directory was renamed or moved; the main worktree record moves with it")]
    SetPath { project: String, path: String },
    #[command(about = "Name the git remote ship pushes to for pushes, branch pushes and pull requests; an empty name goes back to the default rule of origin or the first remote")]
    SetShipRemote { project: String, remote: String },
    #[command(about = "When the main branch is protected on ship: never, protected_only or always")]
    SetOpenPullRequests { project: String, mode: String },
    #[command(about = "Name the setup command the merge gate runs in its own shell before the tests; it prints export lines that are passed to the tests. An empty command clears it")]
    SetGateSetup { project: String, command: String },
    #[command(about = "Name the environment variables the merge gate tests need, comma separated; the gate refuses to merge when one is not set after the setup command. An empty list clears it")]
    SetGateRequiredVars { project: String, vars: String },
}

#[derive(Subcommand)]
pub enum DeviceAction {
    Acquire { name: String, reason: Vec<String> },
    Release { name: String },
    Status { name: Option<String> },
    Steal { name: String, reason: Vec<String> },
}

#[derive(Subcommand)]
pub enum SessionAction {
    List,
    /// Change the model a session runs on, from its next turn.
    Model { id: String, model: String },
}

#[derive(Subcommand)]
pub enum MessageAction {
    /// List the ids of messages accepted for a session that the agent has not read yet.
    Queued { session: String },
    /// Remove a message the agent has not read yet (still queued or held). Refused once the turn consumed it.
    Discard { session: String, id: String },
}

#[derive(Subcommand)]
pub enum Command {
    Serve,
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    /// Work with the messages of a session.
    Message {
        #[command(subcommand)]
        action: MessageAction,
    },
    #[command(about = "Show the model each level resolves to, per project.")]
    Models {
        #[arg(long, help = "Only this project, by name.")]
        project: Option<String>,
    },
    /// Take, release or show a shared device (a TV, a Pi) for this session.
    Device {
        #[command(subcommand)]
        action: DeviceAction,
    },
    /// Run as a worker node of a primary: dials out, hosts no supervisor, autopilot or listener.
    Worker {
        /// The pairing link made by `worker-link` on the primary.
        #[arg(long, env = "AGENTBENCH_PRIMARY_LINK", hide_env_values = true)]
        primary: Option<String>,
        /// A file holding the pairing link, for secrets mounts.
        #[arg(long, env = "AGENTBENCH_PRIMARY_LINK_FILE")]
        primary_file: Option<PathBuf>,
        #[arg(long, env = "AGENTBENCH_NAME")]
        name: Option<String>,
    },
    /// Print a one time pairing link for a worker node.
    WorkerLink {
        #[arg(long)]
        name: Option<String>,
        /// The address the node reaches this primary at, like https://10.0.0.2:7420.
        #[arg(long)]
        url: Option<String>,
    },
    #[command(about = "Show the autopilot loop state, with host pressure and the scaled worker cap.")]
    Autopilot {
        #[command(subcommand)]
        action: Option<AutopilotAction>,
    },
    #[command(about = "Print the crates a branch must test before it finishes, and why, from cargo metadata and the diff.")]
    GateScope {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, help = "Branch to diff against; default the repo default branch.")]
        base: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print the workers slice memory read straight from the cgroup files: in use, limit, oom kills, biggest scopes.")]
    WorkersSlice,
    #[command(about = "Print the open descriptors of the running server by type, read from /proc without calling the server.")]
    Fds {
        #[arg(long, help = "The server's process id; default the process listening on the port.")]
        pid: Option<u32>,
        #[arg(long, default_value_t = 7420, help = "The port the server listens on.")]
        port: u16,
        #[arg(long, help = "Print JSON.")]
        json: bool,
    },
    #[command(name = "play-check", about = "Play a video or sound file headless in the preview's player and print what was read, what decodes it and how far it got. Set LUMINA_NULL_AUDIO=1 on a machine with no sound output. Exit 0 played, 1 did not, 2 could not run.")]
    PlayCheck {
        #[arg(help = "The file to play.")]
        file: PathBuf,
        #[arg(long, default_value_t = 3, help = "How long it plays before the pause, seek and volume steps.")]
        seconds: u64,
        #[arg(long, default_value_t = 1280, help = "Window width.")]
        width: u32,
        #[arg(long, default_value_t = 800, help = "Window height.")]
        height: u32,
        #[arg(long, help = "Write a PNG of the player here.")]
        still: Option<PathBuf>,
        #[arg(long, help = "Print JSON.")]
        json: bool,
    },
    #[command(name = "stall-check", about = "Run the window headless on lavapipe against a throwaway server and print the frame summary and every UI stall. Exit 0 no stall, 1 stalls.")]
    StallCheck {
        #[arg(long, default_value_t = 20, help = "How long the scripted walk runs.")]
        seconds: u64,
        #[arg(long, default_value_t = 0, help = "Delay every server reply by this many milliseconds.")]
        delay_ms: u64,
        #[arg(long, default_value_t = 400, help = "Rows in the supervisor transcript.")]
        rows: usize,
        #[arg(long, help = "Print one JSON object.")]
        json: bool,
    },
    #[command(about = "List every branch whose work is not merged yet and every kept worktree: age, issue, verdict, failed merges, uncommitted files.")]
    Branches {
        #[arg(long, global = true, help = "Print one JSON object.")]
        json: bool,
        #[command(subcommand)]
        action: Option<BranchAction>,
    },
    #[command(about = "Show the build directory inventory and what the policy will do.")]
    Disk {
        #[command(subcommand)]
        action: Option<DiskAction>,
    },
    #[command(about = "List approvals the store still holds as waiting: id, kind, session and age. Reads the store, no window.")]
    Approvals,
    #[command(about = "List every route of the API with the module that serves it, read from the router. Needs no server and no store.")]
    Routes {
        #[arg(long, help = "Print JSON.")]
        json: bool,
    },
    #[command(about = "Time every GET route against a copy of the store, in process, and print median milliseconds and bytes. Refuses the live store.")]
    ApiTiming {
        #[arg(long, help = "The copy of the store, made with sqlite3 .backup.")]
        store: std::path::PathBuf,
        #[arg(long, default_value_t = crate::api::timing_runs(), help = "Runs per route; the median is printed.")]
        runs: usize,
        #[arg(long, default_value_t = 1, help = "Fire this many identical calls of each route at once; prints the median wall time of the batch and the slowest single call.")]
        parallel: usize,
        #[arg(long = "path", help = "Time only this route (repeat for several); default every GET route.")]
        only: Vec<String>,
        #[arg(long, help = "Print JSON.")]
        json: bool,
    },
    #[command(about = "Stored tool results of a session: what was kept out of the context, search it, read a slice, replay a session through the limit.")]
    Ctx {
        #[command(subcommand)]
        action: CtxAction,
    },
    /// List worker nodes, make a pairing link, drain a node or revoke one.
    Nodes {
        #[command(subcommand)]
        action: Option<NodesAction>,
    },
    /// Rename a project.
    Projects {
        #[command(subcommand)]
        action: ProjectsAction,
    },
    /// Create issues, set their model level, or show and set a project's level table.
    Issue {
        #[command(subcommand)]
        action: IssueAction,
    },
    /// What completed issues took: time, tokens and cost.
    Work {
        #[command(subcommand)]
        action: WorkAction,
    },
    Token {
        #[arg(long)]
        rotate: bool,
    },
    /// Show or replace the server's TLS certificate.
    Tls {
        #[command(subcommand)]
        action: TlsAction,
    },
    /// Print the name, address and token a window needs to add this server as a workspace.
    Connect {
        /// The address the window reaches this server at, like http://10.0.0.2:7420.
        #[arg(long)]
        url: Option<String>,
        /// The workspace name shown in the window; default this machine's host name.
        #[arg(long, env = "AGENTBENCH_NAME")]
        name: Option<String>,
    },
    Agents,
    /// Show or change the context settings of the native agent.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    #[command(about = "The supervisor's questions log.")]
    Supervisor {
        #[command(subcommand)]
        action: SupervisorAction,
    },
    /// Speak a line through the running server and print the device, the model, the time to first audio and the total time.
    Speak {
        /// The line to say.
        text: String,
        /// A voice name; the server picks one when left out.
        #[arg(long)]
        voice: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Restart the server once no turn is running, or once the drain limit passes.
    Restart {
        /// Seconds a tool call may still run before it is interrupted; default the `restart_drain_secs` setting (600).
        #[arg(long)]
        drain_secs: Option<u64>,
    },
    /// Sync the open issues and pull requests of a GitHub project now.
    GithubSync {
        /// The project, by name.
        project: String,
    },
    /// Review and post what agents queued for GitHub.
    Github {
        #[command(subcommand)]
        action: GithubAction,
    },
    /// Compact the notes of one project (or the global notes) with the saved model.
    CompactMemory {
        /// The project, by name; leave out for the global notes.
        #[arg(long)]
        project: Option<String>,
        /// A model name or level to use instead of the saved one.
        #[arg(long)]
        model: Option<String>,
    },
    /// Show which languages are found in a folder, and whether a language server is installed.
    Code {
        /// The project folder, default the current one.
        path: Option<PathBuf>,
    },
    Add {
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        folder: bool,
    },
    /// Chat with an agent in the terminal. By default the chat runs in this process, in the
    /// current folder, and is kept nowhere; --server uses the tracked chats of the server.
    Chat {
        /// The first message; starts a chat at once.
        prompt: Vec<String>,
        /// Carry on with the most recent chat.
        #[arg(short = 'c', long = "continue")]
        resume: bool,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// The project to chat in, by name or path; default the home folder.
        #[arg(long)]
        project: Option<String>,
        /// With --server, use a server on another machine.
        #[arg(long, env = "AGENTBENCH_URL")]
        url: Option<String>,
        #[arg(long, env = "AGENTBENCH_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Chat through the agentbench server as a tracked session, starting it if needed.
        #[arg(long, alias = "tracked")]
        server: bool,
        /// Leave out the memory notes and the user's instruction files (standalone chats).
        #[arg(long)]
        no_memory: bool,
        /// Leave out the skills list and the skill tools (standalone chats).
        #[arg(long)]
        no_skills: bool,
        /// Leave out MCP servers (standalone chats).
        #[arg(long)]
        no_mcp: bool,
        /// Same as --no-memory --no-skills --no-mcp.
        #[arg(long)]
        bare: bool,
        /// Write a plain transcript under the data folder when the chat ends (standalone chats).
        #[arg(long)]
        save: bool,
    },
}

impl Cli {
    pub fn long_running(&self) -> bool {
        matches!(self.command, None | Some(Command::Serve) | Some(Command::Worker { .. }))
    }

    pub fn interactive(&self) -> bool {
        matches!(self.command, Some(Command::Chat { .. }))
    }
}

fn project_named(store: &Store, name: &str) -> Result<agentbench_core::Project, String> {
    let all = store.projects().map_err(|e| e.0)?;
    all.iter()
        .find(|p| p.name == name)
        .or_else(|| name.parse::<i64>().ok().and_then(|id| all.iter().find(|p| p.id == id)))
        .cloned()
        .ok_or_else(|| format!("no project named {name}"))
}

pub fn github(store: &Store, gh: &str, action: GithubAction) -> Result<serde_json::Value, String> {
    use crate::github::{outbox, webhook};
    use serde_json::json;
    let status = |p: &agentbench_core::Project| {
        let last = store.setting(&format!("github_last_sync_{}", p.id)).ok().flatten().and_then(|v| v.parse().ok());
        crate::github::status(store, gh, p, last)
    };
    Ok(match action {
        GithubAction::Status { project } => json!(status(&project_named(store, &project)?)),
        GithubAction::Sync { project } => {
            let p = project_named(store, &project)?;
            if !p.tracker.is_github() {
                return Err(format!("{} does not use GitHub", p.name));
            }
            let out = crate::github::sync_project(store, gh, p.id, crate::store::now(), true);
            if let crate::github::Outcome::Failed(e) = &out {
                return Err(e.clone());
            }
            json!({"synced": p.name, "outcome": format!("{out:?}").to_lowercase(), "status": status(&p)})
        }
        GithubAction::Model { name } => {
            if let Some(n) = name {
                store.set_setting(crate::github::MODEL_SETTING, n.trim()).map_err(|e| e.0)?;
            }
            json!({"model": crate::github::model_name(store)})
        }
        GithubAction::Pause => {
            outbox::set_paused(store, true)?;
            json!({"paused": true})
        }
        GithubAction::Resume => {
            outbox::set_paused(store, false)?;
            json!({"paused": false})
        }
        GithubAction::Outbox { project, status } => {
            let id = project.map(|n| project_named(store, &n).map(|p| p.id)).transpose()?;
            let items: Vec<_> = outbox::linked(store, id)
                .map_err(|e| e.0)?
                .into_iter()
                .filter(|o| status.as_deref().is_none_or(|s| o.status == s))
                .map(|o| {
                    let mut v = json!(o);
                    v["what"] = json!(o.describe());
                    v
                })
                .collect();
            json!({"paused": outbox::is_paused(store), "items": items})
        }
        GithubAction::Approve { id, text, all } => match (id, all) {
            (Some(id), _) => {
                outbox::approve(store, id, text.as_deref(), "user")?;
                json!({"approved": [id]})
            }
            (None, Some(name)) => json!({"approved": outbox::approve_all(store, project_named(store, &name)?.id, "user")?}),
            _ => return Err("give a row id or --all <project>".into()),
        },
        GithubAction::Reject { id } => {
            outbox::reject(store, id)?;
            json!({"rejected": id})
        }
        GithubAction::Issues { project } => {
            let id = project.map(|n| project_named(store, &n).map(|p| p.id)).transpose()?;
            json!({"items": crate::github::outside::rows(store, id).map_err(|e| e.0)?})
        }
        GithubAction::Work { issue } => {
            crate::github::outside::decide(store, issue, true)?;
            json!({"work_on": issue})
        }
        GithubAction::Ignore { issue } => {
            crate::github::outside::decide(store, issue, false)?;
            json!({"ignored": issue})
        }
        GithubAction::Pulls { project } => json!(crate::github::ship::listed(store, project_named(store, &project)?.id).map_err(|e| e.0)?),
        GithubAction::Review { pr, project } => {
            let p = project_named(store, &project)?;
            store.pull_request(p.id, pr).map_err(|e| e.0)?.ok_or_else(|| format!("no mirrored pull request #{pr}"))?;
            store.ask_pr_review(p.id, pr).map_err(|e| e.0)?;
            json!({"review_asked": pr})
        }
        GithubAction::Merge { pr, project } => {
            let p = project_named(store, &project)?;
            let done = crate::github::merge::merge(store, gh, p.id, pr, crate::github::merge::OWNER)?;
            json!({"merged": pr, "result": done})
        }
        GithubAction::Webhook { project, base, secret, create } => {
            let p = project_named(store, &project)?;
            if let Some(b) = base {
                store.set_setting(webhook::BASE_SETTING, b.trim()).map_err(|e| e.0)?;
            }
            let mut out = json!({"url": webhook::url(store, p.id), "secret_set": webhook::secret(store, p.id).is_some(), "last_delivery": webhook::last_delivery(store, p.id)});
            if secret {
                let made = webhook::rotate(store, p.id)?;
                out["secret"] = json!(made.secret);
                out["secret_set"] = json!(true);
                out["note"] = json!("the secret is shown once; paste it into the webhook on GitHub or run with --create");
            }
            if create {
                out["created"] = webhook::create(store, gh, p.id)?;
            }
            out
        }
    })
}

pub enum Target {
    Remote(crate::tui::Server),
    Local(PathBuf),
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Remote(s) => write!(f, "Remote({})", s.base()),
            Target::Local(p) => write!(f, "Local({})", p.display()),
        }
    }
}

fn inside_session() -> bool {
    if std::env::var("AGENTBENCH_SESSION").ok().is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    agent_core::leftovers::in_worker_slice(&agent_core::leftovers::current_cgroup(), agent_core::cap::root_slice())
}

const SESSION_WRITE_REFUSAL: &str =
    "this runs inside an agent session, so it never acts as the user: set AGENTBENCH_URL and your session token, or use the agentbench tools";

fn writes_the_store(command: &Option<Command>) -> bool {
    matches!(
        command,
        Some(
            Command::Add { .. }
                | Command::CompactMemory { .. }
                | Command::GithubSync { .. }
                | Command::Token { .. }
                | Command::Connect { .. }
                | Command::WorkerLink { .. }
                | Command::Config { .. }
                | Command::Autopilot { .. }
                | Command::Projects { .. }
                | Command::Issue { action: IssueAction::Set { .. } | IssueAction::Levels { .. } | IssueAction::New { model: Some(_), .. } }
        )
    )
}

fn refuse_user_write(in_session: bool) -> Result<(), String> {
    if in_session {
        return Err(SESSION_WRITE_REFUSAL.into());
    }
    Ok(())
}

pub fn resolve_target(home: &std::path::Path, url: Option<String>, token: Option<String>) -> Result<Target, String> {
    resolve_target_for(home, url, token, inside_session())
}

pub fn resolve_target_for(home: &std::path::Path, url: Option<String>, token: Option<String>, in_session: bool) -> Result<Target, String> {
    match (url.filter(|u| !u.trim().is_empty()), token.filter(|t| !t.trim().is_empty())) {
        (Some(url), token) if agentbench_core::pairing::Pairing::parse(&url).is_some() => Ok(Target::Remote(crate::tui::Server::from_target(url, token)?)),
        (Some(url), Some(token)) => Ok(Target::Remote(crate::tui::Server::new(url, token))),
        (Some(url), None) => Err(format!("AGENTBENCH_URL is {url} but AGENTBENCH_TOKEN is not set")),
        (None, given) if in_session => {
            if given.is_some() {
                return Err("AGENTBENCH_TOKEN is set without AGENTBENCH_URL; inside a session pass both, or neither".into());
            }
            Err("this runs inside an agent session, so it never acts as the user: set AGENTBENCH_URL and your session token, or use the agentbench tools".into())
        }
        (None, _) => {
            let local = crate::local::Local::open(Some(home.to_path_buf()))?;
            if local.running() {
                Ok(Target::Remote(crate::tui::Server::new(local.url(), local.token)))
            } else {
                Ok(Target::Local(home.to_path_buf()))
            }
        }
    }
}

async fn remote_call(
    server: &crate::tui::Server,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let mut req = server.http()
        .request(method, format!("{}{path}", server.base()))
        .bearer_auth(&server.token)
        .timeout(std::time::Duration::from_secs(120));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let r = req.send().await.map_err(|e| format!("{}: {e}", server.base()))?;
    let status = r.status();
    let text = r.text().await.map_err(|e| e.to_string())?;
    if status.is_success() {
        return Ok(serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    }
    Err(serde_json::from_str::<agentbench_core::ApiError>(&text).map(|e| e.error).unwrap_or_else(|_| status.to_string()))
}

pub async fn github_remote(server: &crate::tui::Server, action: GithubAction) -> Result<serde_json::Value, String> {
    use reqwest::Method;
    const GET: Method = Method::GET;
    const POST: Method = Method::POST;
    const PUT: Method = Method::PUT;
    use serde_json::json;
    let project_id = |name: String| async move {
        let all = remote_call(server, GET, "/api/projects", None).await?;
        let all = all.as_array().cloned().unwrap_or_default();
        all.iter()
            .find(|p| p["name"].as_str() == Some(name.as_str()))
            .or_else(|| name.parse::<i64>().ok().and_then(|id| all.iter().find(|p| p["id"].as_i64() == Some(id))))
            .and_then(|p| p["id"].as_i64())
            .ok_or_else(|| format!("no project named {name}"))
    };
    let on = || eprintln!("on {}", server.base());
    Ok(match action {
        GithubAction::Status { project } => {
            let id = project_id(project).await?;
            remote_call(server, GET, &format!("/api/projects/{id}/github"), None).await?
        }
        GithubAction::Sync { project } => {
            let id = project_id(project.clone()).await?;
            let status = remote_call(server, POST, &format!("/api/projects/{id}/github/sync"), None).await?;
            json!({"synced": project, "outcome": "synced", "status": status})
        }
        GithubAction::Issues { project } => {
            let path = match project {
                Some(n) => format!("/api/github/issues?project={}", project_id(n).await?),
                None => "/api/github/issues".to_string(),
            };
            remote_call(server, GET, &path, None).await?
        }
        GithubAction::Work { issue } => {
            on();
            remote_call(server, POST, &format!("/api/github/issues/{issue}"), Some(json!({"work": true}))).await?;
            json!({"work_on": issue})
        }
        GithubAction::Ignore { issue } => {
            on();
            remote_call(server, POST, &format!("/api/github/issues/{issue}"), Some(json!({"work": false}))).await?;
            json!({"ignored": issue})
        }
        GithubAction::Model { name } => {
            let settings = match name {
                Some(n) => remote_call(server, PUT, "/api/settings/github", Some(json!({"model": n}))).await?,
                None => remote_call(server, GET, "/api/settings/github", None).await?,
            };
            let model = settings["model"].as_str().ok_or("this server is too old to have a GitHub model setting")?;
            json!({"model": model})
        }
        GithubAction::Pause => {
            remote_call(server, POST, "/api/github/pause", Some(json!({"paused": true}))).await?;
            json!({"paused": true})
        }
        GithubAction::Resume => {
            remote_call(server, POST, "/api/github/pause", Some(json!({"paused": false}))).await?;
            json!({"paused": false})
        }
        GithubAction::Outbox { project, status } => {
            let path = match project {
                Some(n) => format!("/api/outbox?project={}", project_id(n).await?),
                None => "/api/outbox".to_string(),
            };
            let list = remote_call(server, GET, &path, None).await?;
            let items: Vec<_> = list["items"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|o| status.as_deref().is_none_or(|s| o["status"].as_str() == Some(s)))
                .map(|mut o| {
                    if let Ok(item) = serde_json::from_value::<agentbench_core::OutboxItem>(o.clone()) {
                        o["what"] = json!(item.describe());
                    }
                    o
                })
                .collect();
            json!({"paused": list["paused"].as_bool().unwrap_or(false), "items": items})
        }
        GithubAction::Approve { id, text, all } => match (id, all) {
            (Some(id), _) => {
                on();
                remote_call(server, POST, &format!("/api/outbox/{id}/approve"), Some(json!({"text": text}))).await?;
                json!({"approved": [id]})
            }
            (None, Some(name)) => {
                let id = project_id(name).await?;
                on();
                remote_call(server, POST, &format!("/api/projects/{id}/outbox/approve-all"), None).await?
            }
            _ => return Err("give a row id or --all <project>".into()),
        },
        GithubAction::Reject { id } => {
            on();
            remote_call(server, POST, &format!("/api/outbox/{id}/reject"), None).await?;
            json!({"rejected": id})
        }
        GithubAction::Pulls { project } => {
            let id = project_id(project).await?;
            remote_call(server, GET, &format!("/api/projects/{id}/pulls"), None).await?
        }
        GithubAction::Review { pr, project } => {
            let id = project_id(project).await?;
            remote_call(server, POST, &format!("/api/projects/{id}/pulls/{pr}/review"), None).await?
        }
        GithubAction::Merge { pr, project } => {
            let id = project_id(project).await?;
            on();
            remote_call(server, POST, &format!("/api/projects/{id}/pulls/{pr}/merge"), None).await?
        }
        GithubAction::Webhook { project, base, secret, create } => {
            let id = project_id(project).await?;
            if let Some(b) = base {
                remote_call(server, PUT, "/api/settings/github", Some(json!({"webhook_base": b.trim()}))).await?;
            }
            let status = remote_call(server, GET, &format!("/api/projects/{id}/github"), None).await?;
            let mut out = json!({"url": status["webhook_url"], "secret_set": status["webhook_secret_set"], "last_delivery": status["webhook_last"]});
            if secret {
                let made = remote_call(server, POST, &format!("/api/projects/{id}/github/webhook"), None).await?;
                out["url"] = made["url"].clone();
                out["secret"] = made["secret"].clone();
                out["secret_set"] = json!(true);
                out["note"] = json!("the secret is shown once; paste it into the webhook on GitHub or run with --create");
            }
            if create {
                out["created"] = remote_call(server, POST, &format!("/api/projects/{id}/github/webhook/create"), None).await?;
            }
            out
        }
    })
}

pub async fn github_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: GithubAction,
) -> Result<serde_json::Value, String> {
    github_on(resolve_target(home, url, token)?, action).await
}

async fn github_on(target: Target, action: GithubAction) -> Result<serde_json::Value, String> {
    match target {
        Target::Remote(server) => github_remote(&server, action).await,
        Target::Local(home) => {
            eprintln!("using the local store at {}", home.join("agentbench.db").display());
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            github(&store, &crate::github::gh_program(), action)
        }
    }
}

pub async fn ask_restart(server: &crate::tui::Server, drain_secs: Option<u64>, session: Option<agentbench_core::SessionId>) -> Result<agentbench_core::Restarted, String> {
    let ask = agentbench_core::RestartRequest { drain_secs, session };
    let patience = drain_secs.unwrap_or(crate::restart::DRAIN_MAX) + 60;
    let r = server.http()
        .post(format!("{}/api/server/restart", server.base()))
        .bearer_auth(&server.token)
        .json(&ask)
        .timeout(std::time::Duration::from_secs(patience))
        .send()
        .await
        .map_err(|e| format!("{}: {e}", server.base()))?;
    let status = r.status();
    let text = r.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(serde_json::from_str::<agentbench_core::ApiError>(&text).map(|e| e.error).unwrap_or_else(|_| status.to_string()));
    }
    serde_json::from_str(&text).map_err(|e| format!("{e}: {text}"))
}

pub fn nodes_text(nodes: &[agentbench_core::nodes::Node]) -> String {
    if nodes.is_empty() {
        return "no nodes linked; `agentbench nodes link` makes a pairing link".into();
    }
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1073741824.0);
    let rows: Vec<[String; 7]> = nodes
        .iter()
        .map(|n| {
            let state = if n.revoked {
                "revoked".to_string()
            } else if n.lost {
                "lost".to_string()
            } else if !n.online {
                "offline".to_string()
            } else if n.drained {
                format!("{}, drained", n.state.as_str())
            } else {
                n.state.as_str().to_string()
            };
            let load = n.readings.as_ref().and_then(|r| r.load_per_core).map_or("-".to_string(), |v| format!("{v:.2}"));
            let mut disk = if n.online { gb(n.disk_free) } else { "-".into() };
            if n.online {
                for d in &n.disks {
                    disk.push_str(&format!(", {} {} of {}", d.label, gb(d.free), gb(d.total)));
                }
            }            [n.name.clone(), state, load, n.sessions.to_string(), disk, n.version.clone(), n.reason.clone()]
        })
        .collect();
    let head = ["NODE", "STATE", "LOAD", "SESSIONS", "DISK FREE", "VERSION", "REASON"].map(String::from);
    let mut widths = [0usize; 7];
    for row in std::iter::once(&head).chain(rows.iter()) {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |row: &[String; 7]| {
        let cells: Vec<String> = row.iter().zip(widths).map(|(c, w)| format!("{c:<w$}")).collect();
        cells.join("  ").trim_end().to_string()
    };
    let table = std::iter::once(&head).chain(rows.iter()).map(line).collect::<Vec<_>>().join("\n");
    let extra: Vec<String> = nodes.iter().filter(|n| n.online && !n.revoked).map(caps_line).collect();
    if extra.is_empty() { table } else { format!("{table}\n\n{}", extra.join("\n")) }
}

pub fn caps_line(n: &agentbench_core::nodes::Node) -> String {
    let host: Vec<&str> = n.caps.iter().map(String::as_str).filter(|c| agentbench_core::nodes::host_cap(c)).collect();
    let mut out = format!("{} caps: {}", n.name, if host.is_empty() { "none reported, an older build".to_string() } else { host.join(", ") });
    for m in &n.caps_missing {
        out.push_str(&format!("; lacks {m}"));
    }
    for (cap, how) in agentbench_core::nodes::to_set_up(&n.caps) {
        out.push_str(&format!("\n  missing {cap}: {how}"));
    }
    out
}

pub fn forgotten_text(done: &agentbench_core::nodes::NodeForgotten) -> String {
    format!(
        "node {} forgotten: removed its node row and {} worktree placements ({} orphans with no worktree)",
        done.name, done.placements_removed, done.orphans_removed
    )
}

pub async fn nodes_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: Option<NodesAction>,
) -> Result<String, String> {
    use reqwest::Method;
    let Target::Remote(server) = resolve_target(home, url, token)? else {
        return Err("the agentbench server is not running, so there are no nodes to show".into());
    };
    let find = |nodes: &[agentbench_core::nodes::Node], name: &str| {
        nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(name.trim()) || n.id.to_string() == name.trim())
            .map(|n| n.id)
            .ok_or_else(|| format!("no node named {name}; `agentbench nodes` lists them"))
    };
    let all = || async {
        let v = remote_call(&server, Method::GET, "/api/nodes", None).await?;
        serde_json::from_value::<Vec<agentbench_core::nodes::Node>>(v).map_err(|e| e.to_string())
    };
    match action {
        None => Ok(nodes_text(&all().await?)),
        Some(NodesAction::Link { name, url }) => {
            let body = serde_json::json!({ "name": name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()), "url": url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()) });
            let v = remote_call(&server, Method::POST, "/api/nodes/link", Some(body)).await?;
            let made: agentbench_core::nodes::NodeLinkMade = serde_json::from_value(v).map_err(|e| e.to_string())?;
            if !made.source.is_empty() {
                eprintln!("link url {} from {}", made.url, made.source);
            }
            Ok(made.link)
        }
        Some(NodesAction::Drain { node }) => {
            let id = find(&all().await?, &node)?;
            remote_call(&server, Method::POST, &format!("/api/nodes/{id}/drain"), None).await?;
            Ok(format!("node {node} is drained: it takes no new sessions and finishes its running ones"))
        }
        Some(NodesAction::Update { node }) => {
            let id = find(&all().await?, &node)?;
            remote_call(&server, Method::POST, &format!("/api/nodes/{id}/update"), None).await?;
            Ok(format!("node {node} has the primary's binary and is restarting under its service"))
        }
        Some(NodesAction::Revoke { node }) => {
            let id = find(&all().await?, &node)?;
            remote_call(&server, Method::DELETE, &format!("/api/nodes/{id}"), None).await?;
            Ok(format!("node {node} is revoked and its link is closed"))
        }
        Some(NodesAction::Forget { node }) => {
            let id = find(&all().await?, &node)?;
            let v = remote_call(&server, Method::POST, &format!("/api/nodes/{id}/forget"), None).await?;
            let done: agentbench_core::nodes::NodeForgotten = serde_json::from_value(v).map_err(|e| e.to_string())?;
            Ok(forgotten_text(&done))
        }
    }
}

pub async fn message_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: MessageAction,
) -> Result<String, String> {
    use reqwest::Method;
    let Target::Remote(server) = resolve_target(home, url, token)? else {
        return Err("the agentbench server is not running, so there are no messages to discard".into());
    };
    let find = |wanted: String| {
        let server = &server;
        async move {
            let all: Vec<agentbench_core::Session> =
                serde_json::from_value(remote_call(server, Method::GET, "/api/sessions", None).await?).map_err(|e| e.to_string())?;
            all.into_iter()
                .find(|s| s.id.to_string().starts_with(&wanted))
                .map(|s| s.id)
                .ok_or_else(|| format!("no session {wanted}"))
        }
    };
    match action {
        MessageAction::Queued { session } => {
            let id = find(session).await?;
            let rows = remote_call(&server, Method::GET, &format!("/api/sessions/{id}/queued-messages"), None).await?;
            serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())
        }
        MessageAction::Discard { session, id } => {
            let found = find(session).await?;
            remote_call(&server, Method::DELETE, &format!("/api/sessions/{found}/messages/{}", id.trim()), None).await?;
            Ok(format!("message {} of session {found} is discarded", id.trim()))
        }
    }
}

pub async fn session_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: SessionAction,
) -> Result<String, String> {
    use reqwest::Method;
    let Target::Remote(server) = resolve_target(home, url, token)? else {
        return Err("the agentbench server is not running, so there are no sessions to show".into());
    };
    let sessions = || async {
        let v = remote_call(&server, Method::GET, "/api/sessions", None).await?;
        serde_json::from_value::<Vec<agentbench_core::Session>>(v).map_err(|e| e.to_string())
    };
    match action {
        SessionAction::List => {
            let rows: Vec<agent_core::cap::Usage> = serde_json::from_value(remote_call(&server, Method::GET, "/api/caps", None).await?).map_err(|e| e.to_string())?;
            Ok(crate::caps::table_for(&sessions().await?, &rows))
        }
        SessionAction::Model { id, model } => {
            let all = sessions().await?;
            let found = all.iter().find(|s| s.id.to_string() == id || s.id.to_string().starts_with(&id)).ok_or_else(|| format!("no session {id}"))?;
            let before = found.model.clone().unwrap_or_else(|| "(the agent default)".into());
            let body = serde_json::json!({ "model": Some(model.trim().to_string()) });
            let v = remote_call(&server, Method::PATCH, &format!("/api/sessions/{}", found.id), Some(body)).await?;
            let after = v["model"].as_str().unwrap_or_default().to_string();
            Ok(format!("session {} model {before} -> {after}", found.id))
        }
    }
}

pub async fn device_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    action: DeviceAction,
) -> Result<String, (i32, String)> {
    use reqwest::Method;
    let fail = |e: String| (1, e);
    let Target::Remote(server) = resolve_target(home, url, token).map_err(fail)? else {
        return Err((1, "the agentbench server is not running, so there are no devices to lease".into()));
    };
    let session = std::env::var("AGENTBENCH_SESSION").map_err(|_| (2, "no AGENTBENCH_SESSION in the environment: a lease belongs to a session".to_string()))?;
    let post = |name: String, action: &'static str, reason: Vec<String>| {
        let body = serde_json::json!({ "action": action, "session": session, "reason": reason.join(" ") });
        let server = &server;
        async move {
            let path = format!("/api/devices/{name}");
            let r = server.http().post(format!("{}{path}", server.base())).bearer_auth(&server.token).json(&body).send().await.map_err(|e| (1, e.to_string()))?;
            let status = r.status();
            let text = r.text().await.map_err(|e| (1, e.to_string()))?;
            let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            if status.is_success() {
                return Ok(v["message"].as_str().unwrap_or_default().to_string());
            }
            let why = v["error"].as_str().unwrap_or(&text).to_string();
            Err((if status == reqwest::StatusCode::CONFLICT { 3 } else { 1 }, why))
        }
    };
    match action {
        DeviceAction::Acquire { name, reason } | DeviceAction::Steal { name, reason } => post(name, "acquire", reason).await,
        DeviceAction::Release { name } => post(name, "release", Vec::new()).await,
        DeviceAction::Status { name } => {
            let held = remote_call(&server, Method::GET, "/api/devices", None).await.map_err(fail)?;
            let leases: Vec<agentbench_core::DeviceLease> = serde_json::from_value(held).map_err(|e| (1, e.to_string()))?;
            let now = crate::store::now();
            let lines: Vec<String> = leases
                .iter()
                .filter(|l| name.as_ref().is_none_or(|n| *n == l.device))
                .map(|l| format!("{} held by {} for {}: {}", l.device, crate::devices::holder_text(l), crate::devices::age_text(l.taken_at, now), l.reason))
                .collect();
            Ok(if lines.is_empty() { "free".to_string() } else { lines.join("\n") })
        }
    }
}

pub async fn speak_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    text: &str,
    voice: Option<&str>,
    json: bool,
) -> Result<String, String> {
    let Target::Remote(server) = resolve_target(home, url, token)? else {
        return Err("the agentbench server is not running, so nothing can speak".into());
    };
    let ask = serde_json::json!({"input": text, "voice": voice.unwrap_or_default(), "response_format": "pcm"});
    let started = std::time::Instant::now();
    let mut res = server
        .http()
        .post(format!("{}/v1/audio/speech", server.base()))
        .bearer_auth(&server.token)
        .json(&ask)
        .timeout(std::time::Duration::from_secs(3600))
        .send()
        .await
        .map_err(|e| format!("{}: {e}", server.base()))?;
    let status = res.status();
    if !status.is_success() {
        let said = res.text().await.unwrap_or_default();
        return Err(serde_json::from_str::<agentbench_core::ApiError>(&said).map(|e| e.error).unwrap_or_else(|_| status.to_string()));
    }
    let header = |name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let model = header(crate::audio::MODEL_HEADER).unwrap_or_else(|| "unknown".into());
    let rate: u32 = header("x-sample-rate").and_then(|r| r.parse().ok()).filter(|r| *r > 0).ok_or("the server did not say the sample rate")?;
    let (mut first, mut bytes) = (None, 0usize);
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if !chunk.is_empty() {
            first.get_or_insert_with(|| started.elapsed().as_secs_f64());
            bytes += chunk.len();
        }
    }
    let total = started.elapsed().as_secs_f64();
    let first = first.ok_or("the server answered with no audio")?;
    let audio = (bytes / 2) as f64 / f64::from(rate);
    let status = remote_call(&server, reqwest::Method::GET, "/v1/audio/status", None).await?;
    let device = status["speaking_on"].as_str().or(status["device"].as_str()).unwrap_or("unknown");
    Ok(if json {
        serde_json::json!({"device": device, "model": model, "first_audio_secs": first, "total_secs": total, "audio_secs": audio}).to_string()
    } else {
        format!("device: {device}\nmodel: {model}\nfirst audio: {first:.2} s\ntotal: {total:.2} s for {audio:.2} s of audio")
    })
}

pub async fn restart_command(
    home: &std::path::Path,
    url: Option<String>,
    token: Option<String>,
    drain_secs: Option<u64>,
) -> Result<String, String> {
    let Target::Remote(server) = resolve_target(home, url, token)? else {
        return Err("the agentbench server is not running, so there is nothing to restart".into());
    };
    eprintln!("waiting for running turns to finish before restarting {}", server.base());
    let session = std::env::var("AGENTBENCH_SESSION").ok().and_then(|s| s.parse().ok());
    let done = ask_restart(&server, drain_secs, session).await?;
    println!("{}", done.summary());
    let health = format!("{}/health", server.base());
    let gone = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < gone && server.http().get(&health).send().await.is_ok() {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let back = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < back {
        if server.http().get(&health).send().await.is_ok_and(|r| r.status().is_success()) {
            return Ok(format!("the server is back at {}", server.base()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    Err(format!("the server did not come back at {} within a minute", server.base()))
}

pub fn autopilot_text(a: &agentbench_core::AutopilotState) -> String {
    let mut out = format!("autopilot: {}", a.status_line());
    if a.pressure_disk_pct > 0.0 {
        out.push_str(&format!(
            "\npressure lines: disk {}, cpu {}, ram {}, hold {} s",
            a.pressure_disk_pct, a.pressure_cpu_pct, a.pressure_ram_pct, a.pressure_hold_secs
        ));
    }
    if let Some(s) = a.slots_line() {
        out.push_str(&format!("\n{s}"));
    }
    if !a.workers_slice.is_empty() {
        out.push_str(&format!("\n{}", a.workers_slice));
    }
    if !a.pressure_intentional.is_empty() {
        out.push_str(&format!("\nintentional load: {}", a.pressure_intentional.join(", ")));
    }
    if let Some(p) = &a.pressure
        && p.enabled
    {
        out.push_str(&format!("\nhost pressure: {}", p.state.as_str()));
        if !p.reason.is_empty() {
            out.push_str(&format!(" ({})", p.reason));
        }
        out.push_str(&format!(", workers {} of {}", p.effective_cap, p.configured_cap));
        out.push_str(&lsp_text(p));
        let r = &p.readings;
        if r.known {
            let pct = |v: Option<f32>| v.map_or("?".to_string(), |v| format!("{v:.0}%"));
            let gb = |v: Option<u64>| v.map_or("?".to_string(), |v| format!("{:.1} GB", v as f64 / 1073741824.0));
            out.push_str(&format!(
                "\nio full {}, memory some {}, cpu some {}, available {}, swap {}{}{}, load {} per core",
                pct(r.io_full10),
                pct(r.memory_some10),
                pct(r.cpu_some60),
                gb(r.mem_available),
                gb(r.swap_used),
                r.swap_total.filter(|t| *t > 0).map(|t| format!(" of {}", gb(Some(t)))).unwrap_or_default(),
                r.swap_device.as_ref().map(|d| format!(" on {d}")).unwrap_or_default(),
                r.load_per_core.map_or("?".to_string(), |v| format!("{v:.2}")),
            ));
            for d in &r.disks {
                out.push_str(&format!("\n{} ({}): writes {:.1} ms, queue {:.1} ms", d.device, d.path, d.write_ms, d.queue_ms));
            }
            for d in &r.io_devices {
                out.push_str(&format!("\nio {} ({}): busy {:.0}%{}", d.device, d.paths.join(", "), d.busy10, if d.ignored { ", ignored" } else { "" }));
            }
            if !p.ignored.is_empty() {
                out.push_str(&format!("\n{}", p.ignored));
            }
        } else {
            out.push_str("\nreadings unknown on this host");
        }
    } else if let Some(p) = &a.pressure {
        out.push_str(&format!("\nhost pressure: off{}", lsp_text(p)));
    }
    if !a.nodes.is_empty() {
        out.push_str("\nnodes:");
        for n in &a.nodes {
            out.push_str(&format!("\n{}: {}", n.name, if n.online { n.state.as_str() } else { "offline" }));
            if !n.reason.is_empty() {
                out.push_str(&format!(" ({})", n.reason));
            }
            out.push_str(&format!(", workers {} of {}", n.workers, n.cap));
            if n.last_placed {
                out.push_str(", last placed");
            }
            if let Some(m) = n.mem_available {
                out.push_str(&format!(", available {:.1} GB", m as f64 / 1073741824.0));
            }
        }
    }
    if !a.waiting_for_host.is_empty() {
        for w in &a.waiting_for_host {
            out.push_str(&format!("\nissue {} needs {}: no host has it", w.issue_id, w.caps.join(", ")));
        }
    }
    if !a.kept_worktrees.is_empty() {
        out.push('\n');
        out.push_str(crate::worktree_sweep::kept_text(&a.kept_worktrees, 50).trim_end());
    }
    out
}

fn lsp_text(p: &agentbench_core::HostPressure) -> String {
    format!(
        "; language servers {} running, {:.1} GB resident",
        p.lsp_servers,
        p.lsp_resident as f64 / 1073741824.0
    )
}

pub async fn autopilot_command(home: &std::path::Path, url: Option<String>, token: Option<String>, action: Option<&AutopilotAction>) -> Result<Option<String>, String> {
    match resolve_target(home, url, token)? {
        Target::Remote(server) => {
            let v = match action {
                Some(a) => remote_call(&server, reqwest::Method::PATCH, "/api/autopilot", Some(serde_json::to_value(a.patch()).map_err(|e| e.to_string())?)).await?,
                None => remote_call(&server, reqwest::Method::GET, "/api/autopilot", None).await?,
            };
            let a: agentbench_core::AutopilotState = serde_json::from_value(v).map_err(|e| e.to_string())?;
            Ok(Some(autopilot_text(&a)))
        }
        Target::Local(_) => Ok(None),
    }
}

pub fn logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();
}

pub fn exit(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("agentbench: {e}");
            ExitCode::FAILURE
        }
    }
}

pub async fn run(cli: Cli) -> Result<(), String> {
    let home = cli.home.unwrap_or_else(home);
    crate::tui::set_pin(cli.fingerprint.clone());
    if let Some(Command::Chat {
        prompt,
        resume,
        agent,
        model,
        project,
        url,
        token,
        server,
        no_memory,
        no_skills,
        no_mcp,
        bare,
        save,
    }) = cli.command
    {
        let prompt = Some(prompt.join(" ")).filter(|p| !p.trim().is_empty());
        let tracked = server || resume || project.is_some() || agent.is_some();
        let opts = crate::tui::Options { agent, model, project, resume, prompt };
        if !tracked {
            let flags = crate::tui::Flags {
                memory: !(no_memory || bare),
                skills: !(no_skills || bare),
                mcp: !(no_mcp || bare),
                save,
            };
            return crate::tui::run_standalone(home, flags, opts).await;
        }
        let server = match (url, token) {
            (Some(url), token) if agentbench_core::pairing::Pairing::parse(&url).is_some() => crate::tui::Server::from_target(url, token)?,
            (Some(url), Some(token)) => crate::tui::Server::new(url, token),
            (Some(_), None) => return Err("--url needs --token".into()),
            _ => crate::tui::local(Some(home))?,
        };
        return crate::tui::run(server, opts).await;
    }
    if let Some(Command::Github { .. }) = &cli.command {
        let Some(Command::Github { action }) = cli.command else { unreachable!() };
        let out = github_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
        return Ok(());
    }
    if let Some(Command::Supervisor { .. }) = &cli.command {
        let Some(Command::Supervisor { action }) = cli.command else { unreachable!() };
        let out = supervisor_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Work { .. }) = &cli.command {
        let Some(Command::Work { action }) = cli.command else { unreachable!() };
        let out = work_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Issue { action: IssueAction::List { label, all } }) = &cli.command {
        let out = issue_list_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), label.clone(), *all).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Issue { action: IssueAction::Work { id, recompute, all, summary, project, since } }) = &cli.command {
        if *summary {
            let action = WorkAction::Summary { project: project.clone(), label: None, model: None, since: since.clone(), goal: None, by: "all".into(), csv: false };
            let out = work_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
            println!("{out}");
            return Ok(());
        }
        if *recompute {
            let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
            let (done, gone) = store.work_recompute(*all).map_err(|e| e.0)?;
            let (known, unknown) = store.work_recompute_waits().map_err(|e| e.0)?;
            println!("recomputed {done} sessions; {gone} have no stored messages left, so their totals stay as recorded");
            println!("waits named for {known} issues; {unknown} cannot be backfilled and stay unknown");
            return Ok(());
        }
        let id = id.ok_or("give an issue id")?;
        let out = issue_work_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), id).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Routes { json }) = &cli.command {
        let out = if *json { serde_json::to_string_pretty(&crate::api::routes_json()).map_err(|e| e.to_string())? } else { crate::api::routes_text() };
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::ApiTiming { store, runs, parallel, only, json }) = &cli.command {
        crate::api::refuse_live_store(store, &home)?;
        let rows = crate::api::measure(store, *runs, *parallel, only).await?;
        let out = if *json { serde_json::to_string_pretty(&crate::api::timing_json(&rows)).map_err(|e| e.to_string())? } else { crate::api::timing_text(&rows) };
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Approvals) = &cli.command {
        println!("{}", approvals_command(&home)?);
        return Ok(());
    }
    if let Some(Command::Ctx { .. }) = &cli.command {
        let Some(Command::Ctx { action }) = cli.command else { unreachable!() };
        println!("{}", ctx_command(&home, action)?);
        return Ok(());
    }
    if let Some(Command::GateScope { dir, base, json }) = &cli.command {
        println!("{}", crate::gatescope::report(dir, "cargo test", base.as_deref(), *json)?);
        return Ok(());
    }
    if let Some(Command::WorkersSlice) = &cli.command {
        println!("{}", agent_core::slicemem::report());
        return Ok(());
    }
    if let Some(Command::Fds { pid, port, json }) = &cli.command {
        let pid = match pid {
            Some(p) => *p,
            None => agent_core::fds::listener_pid(*port)?,
        };
        let b = agent_core::fds::read_pid(pid)?;
        if *json {
            println!(
                "{}",
                serde_json::json!({ "pid": pid, "open": b.total, "soft": b.soft, "hard": b.hard, "by_type": b.by_type })
            );
        } else {
            println!("pid {pid}: {}", b.line());
        }
        return Ok(());
    }
    if let Some(Command::Branches { .. }) = &cli.command {
        let Some(Command::Branches { json, action }) = cli.command else { unreachable!() };
        let out = branches_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), json, action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Disk { .. }) = &cli.command {
        let Some(Command::Disk { action }) = cli.command else { unreachable!() };
        let out = disk_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Autopilot { action }) = &cli.command
        && let Some(out) = autopilot_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action.as_ref()).await?
    {
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Nodes { .. }) = &cli.command {
        let Some(Command::Nodes { action }) = cli.command else { unreachable!() };
        let out = nodes_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Device { .. }) = &cli.command {
        let Some(Command::Device { action }) = cli.command else { unreachable!() };
        return match device_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await {
            Ok(out) => {
                println!("{out}");
                Ok(())
            }
            Err((code, text)) => {
                eprintln!("{text}");
                std::process::exit(code)
            }
        };
    }
    if let Some(Command::Session { .. }) = &cli.command {
        let Some(Command::Session { action }) = cli.command else { unreachable!() };
        let out = session_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Message { .. }) = &cli.command {
        let Some(Command::Message { action }) = cli.command else { unreachable!() };
        let out = message_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), action).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Speak { text, voice, json }) = &cli.command {
        let out = speak_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), text, voice.as_deref(), *json).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Restart { drain_secs }) = &cli.command {
        let out = restart_command(&home, std::env::var("AGENTBENCH_URL").ok(), std::env::var("AGENTBENCH_TOKEN").ok(), *drain_secs).await?;
        println!("{out}");
        return Ok(());
    }
    if let Some(Command::Worker { primary, primary_file, name }) = &cli.command {
        let link = resolve_primary_link(primary.as_deref(), primary_file.as_deref())?;
        let worker = crate::worker::Worker::from_link(&home, &link, name.clone())?;
        tracing::info!("agentbench worker {} in {}", env!("CARGO_PKG_VERSION"), home.display());
        crate::sccache::start(|| crate::autopilot::DEFAULT_STUCK_MINUTES).await;
        worker.run(crate::restart::terminated()).await;
        return Ok(());
    }
    let config = Config::load(&home.join("agentbench.toml"))?;
    if let Some(Command::Tls { action }) = &cli.command {
        let listen = cli.listen.or(config.listen).unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("default listen address"));
        let id = match action {
            TlsAction::Fingerprint => crate::tls::ensure(&home, listen)?,
            TlsAction::Rotate => crate::tls::write_new(&home, listen)?,
        };
        println!("{}", id.fingerprint());
        return Ok(());
    }
    if writes_the_store(&cli.command) {
        refuse_user_write(inside_session())?;
    }
    let store = Store::open_with_memory(&home.join("agentbench.db"), crate::memory::default_root()).map_err(|e| e.0)?;
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => {
            tracing::info!("agentbench {} in {}", env!("CARGO_PKG_VERSION"), home.display());
            let listen = cli
                .listen
                .or(config.listen)
                .unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("default listen address"));
            let web = cli.web.or(config.web.clone());
            let db = home.join("agentbench.db");
            let ownership = crate::ownership::claim(&store, &db, &crate::home().join("agentbench.db"), cli.adopt_store, cli.no_agents)?;
            let again = serve_config(store, &config, listen, web, ownership, crate::restart::terminated()).await?;
            if again {
                return Err(crate::restart::relaunch());
            }
            Ok(())
        }
        Command::Token { rotate } => {
            if rotate {
                store.delete_setting("token").map_err(|e| e.0)?;
            }
            println!("{}", token(&store).map_err(|e| e.0)?);
            Ok(())
        }
        Command::Connect { url, name } => {
            let listen = cli
                .listen
                .or(config.listen)
                .unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("default listen address"));
            let found = crate::connect::url_for(url.as_deref(), listen, crate::connect::route_address, config.tls.enabled)?;
            let fp = if found.url.starts_with("https://") { crate::tls::ensure(&home, listen)?.fingerprint() } else { String::new() };
            let name = name
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .or_else(|| sysinfo::System::host_name().ok())
                .unwrap_or_else(|| "workspace".to_string());
            print!("{}", crate::connect::text(&name, &found, &token(&store).map_err(|e| e.0)?, &fp));
            Ok(())
        }
        Command::Add { path, name, folder } => {
            let p = if folder {
                crate::projects::add_folder(&store, &path, name.as_deref())
            } else {
                crate::projects::add(&store, &path, name.as_deref(), false)
            }
            .map_err(|e| e.0)?;
            println!("{} {}", p.name, p.path);
            Ok(())
        }
        Command::Code { path } => {
            let dir = path.unwrap_or_else(|| PathBuf::from("."));
            let dir = std::fs::canonicalize(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let code =
                crate::agent::code::Code::new(crate::agent::code::unconfined(config.code.clone()));
            let found = code.report(&dir);
            if found.is_empty() {
                println!("no language recognised in {}", dir.display());
            }
            for (spec, at, ok) in found {
                let at = at.strip_prefix(&dir).unwrap_or(&at);
                let at =
                    if at.as_os_str().is_empty() { ".".into() } else { at.display().to_string() };
                println!(
                    "{:<14} {:<28} {}",
                    spec.name,
                    at,
                    if ok {
                        format!("ready ({})", spec.command)
                    } else {
                        format!("missing: {}", spec.install)
                    }
                );
            }
            Ok(())
        }
        Command::CompactMemory { project, model: choice } => {
            let model = saved_model(&store, &config.model)
                .choose(match (&choice, crate::compact::settings(&store).model) {
                    (Some(c), _) => c.clone(),
                    (None, m) if !m.trim().is_empty() => m,
                    _ => "high".to_string(),
                }.as_str());
            let target = crate::titles::Target { url: model.url, model: model.model, key: model.key };
            let scopes = match project {
                Some(name) => {
                    let found = store
                        .projects()
                        .map_err(|e| e.0)?
                        .into_iter()
                        .find(|p| p.name == name)
                        .ok_or_else(|| format!("no project named {name}"))?;
                    crate::compact::scopes(&store, Some(found.id), false)
                }
                None => vec![(crate::memory::Scope::Global, crate::memory::GLOBAL.to_string())],
            };
            let done = crate::compact::run(&store, &target, scopes, true).await;
            println!("{}", serde_json::to_string_pretty(&done).map_err(|e| e.to_string())?);
            Ok(())
        }
        Command::GithubSync { project } => {
            let found = store
                .projects()
                .map_err(|e| e.0)?
                .into_iter()
                .find(|p| p.name == project)
                .ok_or_else(|| format!("no project named {project}"))?;
            let out = crate::github::sync_project(&store, &crate::github::gh_program(), found.id, crate::store::now(), true);
            println!("{out:?}");
            match out {
                crate::github::Outcome::Failed(e) => Err(e),
                _ => Ok(()),
            }
        }
        Command::Github { .. } => unreachable!("handled before the store opens"),
        Command::Worker { .. } => unreachable!("handled before the store opens"),
        Command::WorkerLink { name, url } => {
            let listen = cli.listen.or(config.listen).unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("default listen address"));
            let found = crate::connect::url_for(url.as_deref(), listen, crate::connect::route_address, config.tls.enabled)?;
            if !found.url.starts_with("https://") {
                return Err("a node link needs the primary's TLS on, so the node can pin its certificate".into());
            }
            let id = crate::tls::ensure(&home, listen)?;
            store.set_setting("tls_fingerprint", &id.fingerprint()).map_err(|e| e.0)?;
            let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_default();
            println!("{}", crate::nodes::make_link(&store, &found.url, &name).map_err(|e| e.0)?.link);
            Ok(())
        }
        Command::Tls { .. } => unreachable!("handled before the store opens"),
        Command::Supervisor { .. } => unreachable!("handled before the store opens"),
        Command::Chat { .. } => unreachable!("handled before the store opens"),
        Command::Restart { .. } => unreachable!("handled before the store opens"),
        Command::Speak { .. } => unreachable!("handled before the store opens"),
        Command::Device { .. } => unreachable!("handled before the store opens"),
        Command::Session { .. } => unreachable!("handled before the store opens"),
        Command::Message { .. } => unreachable!("handled before the store opens"),
        Command::Nodes { .. } => unreachable!("handled before the store opens"),
        Command::Work { .. } => unreachable!("handled before the store opens"),
        Command::WorkersSlice | Command::GateScope { .. } => unreachable!("handled before the store opens"),
        Command::Fds { .. } => unreachable!("handled before the store opens"),
        Command::PlayCheck { .. } => Err("play-check is part of the agentbench window binary, not agentbench-server".into()),
        Command::StallCheck { .. } => Err("stall-check is part of the agentbench window binary, not agentbench-server".into()),
        Command::Branches { .. } => unreachable!("handled before the store opens"),
        Command::Disk { .. } => unreachable!("handled before the store opens"),
        Command::Ctx { .. } => unreachable!("handled before the store opens"),
        Command::Approvals => unreachable!("handled before the store opens"),
        Command::Routes { .. } | Command::ApiTiming { .. } => unreachable!("handled before the store opens"),
        Command::Config { action } => {
            println!("{}", config_command(&store, &config.model, action)?);
            Ok(())
        }
        Command::Autopilot { action } => {
            if let Some(a) = &action {
                crate::autopilot::apply(&store, &a.patch()).map_err(|e| e.0)?;
            }
            println!("{}", autopilot_text(&crate::autopilot::state(&store)));
            Ok(())
        }
        Command::Models { project } => {
            let base = saved_model(&store, &config.model);
            let shown = |p: &agentbench_core::Project, level: &str, word: &str| -> String {
                let named = match level {
                    "low" => &p.model_levels.low,
                    "medium" => &p.model_levels.med,
                    _ => &p.model_levels.high,
                };
                if !named.trim().is_empty() {
                    return format!("{} (this project)", named.trim());
                }
                if let Some(m) = base.level(word).map(|m| m.model).filter(|m| !m.is_empty()) {
                    return format!("{m} (the server default)");
                }
                "(none set)".to_string()
            };
            let all = store.projects().map_err(|e| e.0)?;
            let chosen: Vec<agentbench_core::Project> = all
                .iter()
                .filter(|p| project.as_ref().is_none_or(|n| p.name == *n))
                .cloned()
                .collect();
            if project.is_some() && chosen.is_empty() {
                return Err(format!("no project named {}", project.unwrap_or_default()));
            }
            for p in chosen {
                println!("{}", p.name);
                for (level, word) in [("low", "low"), ("medium", "medium"), ("high", "high")] {
                    println!("  {level:<6} {}", shown(&p, level, word));
                }
                if !p.top_model.is_empty() {
                    println!("  most expensive the autopilot may not use without a yes: {}", p.top_model);
                }
            }
            let top = store.setting(agentbench_core::TOP_MODEL_SETTING).ok().flatten().unwrap_or_default();
            if !top.trim().is_empty() {
                println!("global most expensive: {}", top.trim());
            }
            Ok(())
        }
        Command::Projects { action } => {
            match action {
                ProjectsAction::Rename { project, name } => {
                    let p = rename_project(&store, &project, &name)?;
                    println!("{} is now {}", project, p.name);
                }
                ProjectsAction::SetDevices { project, devices } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let list = crate::devices::parse_devices(&devices.join("\n")).map_err(|e| e.0)?;
                    let set = crate::autopilot::set_project(&store, p.id, &agentbench_core::ProjectPatch { devices: Some(list), ..Default::default() }).map_err(|e| e.0)?;
                    let names: Vec<&str> = set.devices.iter().map(|d| d.name.as_str()).collect();
                    println!("{} shared devices: {}", project, if names.is_empty() { "none".to_string() } else { names.join(", ") });
                }
                ProjectsAction::SetPath { project, path } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let set = crate::autopilot::set_project(&store, p.id, &agentbench_core::ProjectPatch { path: Some(path), ..Default::default() }).map_err(|e| e.0)?;
                    println!("{} is now at {}", project, set.path);
                }
                ProjectsAction::SetDefaultBranch { project, branch } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let set = crate::autopilot::set_project(&store, p.id, &agentbench_core::ProjectPatch { default_branch: Some(branch), ..Default::default() }).map_err(|e| e.0)?;
                    println!("{} default branch: {}", project, set.default_branch.as_deref().unwrap_or("automatic"));
                }
                ProjectsAction::SetShipRemote { project, remote } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let set = crate::autopilot::set_project(&store, p.id, &agentbench_core::ProjectPatch { ship_remote: Some(Some(remote)), ..Default::default() }).map_err(|e| e.0)?;
                    println!("{} ship remote: {}", project, set.ship_remote.as_deref().unwrap_or("the default rule (origin, else the first remote)"));
                }
                ProjectsAction::SetOpenPullRequests { project, mode } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let parsed = agentbench_core::OpenPullRequests::parse(&mode).ok_or_else(|| format!("{mode} is not a mode: never, protected_only or always"))?;
                    let set = crate::autopilot::set_project(&store, p.id, &agentbench_core::ProjectPatch { open_pull_requests: Some(parsed), ..Default::default() }).map_err(|e| e.0)?;
                    println!("{} opens pull requests: {}", project, set.open_pull_requests.as_str());
                }
                ProjectsAction::NodeDeps { project } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let main = std::path::Path::new(&p.path);
                    let default = crate::git::default_branch(main, p.default_branch.as_deref()).ok_or("the project has no default branch")?;
                    let mut failed = 0;
                    for dep in crate::node_deps::locked(main, &format!("refs/heads/{default}"))? {
                        let state = match crate::node_deps::obtain(main, &dep) {
                            Ok(_) => "ok".to_string(),
                            Err(e) => {
                                failed += 1;
                                e
                            }
                        };
                        println!("{} {} {} {state}", dep.url, dep.reference, dep.rev);
                    }
                    if failed > 0 {
                        return Err(format!("{failed} dependencies cannot be fetched"));
                    }
                }
                ProjectsAction::SetNeeds { project, needs } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let list = crate::needs::set_project_needs(&store, p.id, &needs)?;
                    println!("{} needs {}", project, if list.is_empty() { "nothing".to_string() } else { list.join(", ") });
                }
                ProjectsAction::SetGateRequiredVars { project, vars } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    let names = crate::mergegate::set_required_test_vars(&store, p.id, &vars).map_err(|e| e.0)?;
                    println!("{} merge gate required test variables: {}", project, if names.is_empty() { "none".to_string() } else { names.join(", ") });
                }
                ProjectsAction::SetGateSetup { project, command } => {
                    let p = store.projects().map_err(|e| e.0)?.into_iter().find(|p| p.name == project).ok_or_else(|| format!("no project named {project}"))?;
                    crate::mergegate::set_setup_command(&store, p.id, &command).map_err(|e| e.0)?;
                    match crate::mergegate::setup_command(&store, p.id) {
                        Some(c) => println!("{} merge gate setup: {c}", project),
                        None => println!("{} merge gate setup: none", project),
                    }
                }
            }
            Ok(())
        }
        Command::Issue { action } => {
            let find = |name: &str| -> Result<agentbench_core::Project, String> {
                store
                    .projects()
                    .map_err(|e| e.0)?
                    .into_iter()
                    .find(|p| p.name == name)
                    .ok_or_else(|| format!("no project named {name}"))
            };
            match action {
                IssueAction::New { title, project, body, model } => {
                    let level = model.as_deref().map(level_flag).transpose()?.flatten();
                    let i = store
                        .add_issue(&agentbench_core::NewIssue {
                            project_id: find(&project)?.id,
                            title,
                            body: body.unwrap_or_default(),
                            model_level: level,
                            ..Default::default()
                        })
                        .map_err(|e| e.0)?;
                    println!("#{} {} model {}", i.id, i.title, i.model_level.map_or("default", |l| l.as_str()));
                    Ok(())
                }
                IssueAction::Work { .. } | IssueAction::List { .. } => unreachable!("handled before the store opens"),
                IssueAction::Set { id, model } => {
                    let patch = agentbench_core::IssuePatch { model_level: Some(level_flag(&model)?), ..Default::default() };
                    let i = store.update_issue(id, &patch).map_err(|e| e.0)?;
                    println!("#{} model {}", i.id, i.model_level.map_or("default", |l| l.as_str()));
                    Ok(())
                }
                IssueAction::Levels { project, low, med, high } => {
                    let p = find(&project)?;
                    let mut table = p.model_levels.clone();
                    if let Some(v) = low {
                        table.low = v;
                    }
                    if let Some(v) = med {
                        table.med = v;
                    }
                    if let Some(v) = high {
                        table.high = v;
                    }
                    let p = store
                        .update_project(p.id, &agentbench_core::ProjectPatch { model_levels: Some(table), ..Default::default() })
                        .map_err(|e| e.0)?;
                    let agent = store
                        .setting(crate::autopilot::AGENT)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "native".into());
                    let base = saved_model(&store, &config.model);
                    let shown_for = |level: &str, named: &str| -> String {
                        let word = match level {
                            "low" => "low",
                            "medium" => "medium",
                            _ => "high",
                        };
                        if let Some(m) = crate::providers::level_model(&store, &agent, word).filter(|m| !m.is_empty()) {
                            return format!("{m} (the agent's {level})");
                        }
                        if !named.trim().is_empty() {
                            return format!("{named} (this project)");
                        }
                        if let Some(m) = base.level(word).map(|m| m.model).filter(|m| !m.is_empty()) {
                            return format!("{m} (the server default)");
                        }
                        "(none set)".to_string()
                    };
                    println!("low    {}", shown_for("low", &p.model_levels.low));
                    println!("medium {}", shown_for("medium", &p.model_levels.med));
                    println!("high   {}", shown_for("high", &p.model_levels.high));
                    Ok(())
                }
            }
        }
        Command::Agents => {
            let model = crate::agent::native::Shared::new(saved_model(&store, &config.model));
            for a in config.agents_with(model) {
                let info = a.info();
                println!(
                    "{:<10} {:<14} {}",
                    info.name,
                    if info.available { "ready" } else { "not ready" },
                    a.about()
                );
            }
            Ok(())
        }
    }
}

pub fn rename_project(store: &Store, project: &str, name: &str) -> Result<agentbench_core::Project, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the new name is empty".into());
    }
    let found = store
        .projects()
        .map_err(|e| e.0)?
        .into_iter()
        .find(|p| p.name == project)
        .ok_or_else(|| format!("no project named {project}"))?;
    store
        .update_project(found.id, &agentbench_core::ProjectPatch { name: Some(name.to_string()), ..Default::default() })
        .map_err(|e| e.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn issue_list_filters_by_label_and_hides_done() {
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/lister");
        let mk = |title: &str, labels: &[&str]| {
            store
                .add_issue(&agentbench_core::NewIssue { project_id: p.id, title: title.into(), labels: labels.iter().map(|l| l.to_string()).collect(), ..Default::default() })
                .unwrap()
        };
        mk("one", &["waiting-gpu"]);
        mk("two", &["bug"]);
        let gone = mk("three", &["waiting-gpu"]);
        store.update_issue(gone.id, &agentbench_core::IssuePatch { state: Some(agentbench_core::IssueState::Done), ..Default::default() }).unwrap();
        let issues = store.issues().unwrap();
        let text = super::issue_list_text(&issues, Some("waiting-gpu"), false);
        assert!(text.contains("one") && !text.contains("two") && !text.contains("three"), "{text}");
        assert!(super::issue_list_text(&issues, Some("waiting-gpu"), true).contains("three"));
        assert_eq!(super::issue_list_text(&issues, Some("nope"), false), "no issues");
    }

    #[test]
    fn projects_rename_changes_the_name_and_refuses_unknown_or_empty() {
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/renamer");
        let renamed = super::rename_project(&store, &p.name, " Billing ").unwrap();
        assert_eq!(renamed.name, "Billing");
        assert_eq!(store.project(p.id).unwrap().name, "Billing");
        assert!(super::rename_project(&store, "nope", "x").is_err());
        assert!(super::rename_project(&store, "Billing", "  ").is_err());
    }

    #[test]
    fn projects_set_default_branch_parses_and_the_patch_stores_and_clears_it() {
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-default-branch", "demo", "trunk"]).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetDefaultBranch { .. } })));
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/defaulter");
        let patch = |b: &str| agentbench_core::ProjectPatch { default_branch: Some(b.into()), ..Default::default() };
        let set = crate::autopilot::set_project(&store, p.id, &patch(" trunk ")).unwrap();
        assert_eq!(set.default_branch.as_deref(), Some("trunk"));
        assert_eq!(store.project(p.id).unwrap().default_branch.as_deref(), Some("trunk"));
        let cleared = crate::autopilot::set_project(&store, p.id, &patch("")).unwrap();
        assert_eq!(cleared.default_branch, None);
    }

    #[test]
    fn projects_set_ship_remote_and_open_pull_requests_parse_and_store() {
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-ship-remote", "demo", "v0l"]).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetShipRemote { .. } })));
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-open-pull-requests", "demo", "never"]).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetOpenPullRequests { .. } })));
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/shipper");
        let set = crate::autopilot::set_project(
            &store,
            p.id,
            &agentbench_core::ProjectPatch {
                ship_remote: Some(Some("v0l".into())),
                open_pull_requests: Some(agentbench_core::OpenPullRequests::Never),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(set.ship_remote.as_deref(), Some("v0l"));
        assert_eq!(set.open_pull_requests, agentbench_core::OpenPullRequests::Never);
        let again = store.project(p.id).unwrap();
        assert_eq!(again.ship_remote.as_deref(), Some("v0l"));
        assert_eq!(again.open_pull_requests, agentbench_core::OpenPullRequests::Never);
        let cleared = crate::autopilot::set_project(
            &store,
            p.id,
            &agentbench_core::ProjectPatch { ship_remote: Some(Some("".into())), open_pull_requests: Some(agentbench_core::OpenPullRequests::Protected), ..Default::default() },
        )
        .unwrap();
        assert_eq!(cleared.ship_remote, None);
        assert_eq!(cleared.open_pull_requests, agentbench_core::OpenPullRequests::Protected);
    }

    #[test]
    fn projects_set_devices_parses_and_the_list_stores_and_clears() {
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-devices", "demo", "tv=webos-install\\.sh", "pi=ssh pi@host"]).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetDevices { .. } })));
        assert!(Cli::try_parse_from(["agentbench", "device", "acquire", "tv", "why", "now"]).is_ok());
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/devicer");
        let list = crate::devices::parse_devices("tv=webos-install\\.sh\npi=ssh pi@host").unwrap();
        let patch = agentbench_core::ProjectPatch { devices: Some(list.clone()), ..Default::default() };
        assert_eq!(crate::autopilot::set_project(&store, p.id, &patch).unwrap().devices, list);
        assert_eq!(store.project(p.id).unwrap().devices, list);
        let none = agentbench_core::ProjectPatch { devices: Some(crate::devices::parse_devices("none").unwrap()), ..Default::default() };
        assert!(crate::autopilot::set_project(&store, p.id, &none).unwrap().devices.is_empty());
    }

    #[test]
    fn projects_set_gate_setup_parses_and_stores_and_clears_it() {
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-gate-setup", "demo", "scripts/test-db.sh"]).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetGateSetup { .. } })));
        let store = Store::memory().unwrap();
        crate::mergegate::set_setup_command(&store, 1, " scripts/test-db.sh ").unwrap();
        assert_eq!(crate::mergegate::setup_command(&store, 1).as_deref(), Some("scripts/test-db.sh"));
        crate::mergegate::set_setup_command(&store, 1, "").unwrap();
        assert_eq!(crate::mergegate::setup_command(&store, 1), None);
        let parsed = Cli::try_parse_from(["agentbench", "projects", "set-gate-required-vars", "demo", "TEST_DATABASE_URL, BAD-NAME, "] ).unwrap();
        assert!(matches!(parsed.command, Some(Command::Projects { action: ProjectsAction::SetGateRequiredVars { .. } })));
        let bad = crate::mergegate::set_required_test_vars(&store, 1, " TEST_DATABASE_URL, BAD-NAME, ");
        assert!(bad.is_err() && bad.unwrap_err().0.contains("BAD-NAME"), "an invalid name must be named, not dropped");
        assert!(crate::mergegate::required_test_vars(&store, 1).is_empty(), "nothing is stored when a name is invalid");
        assert_eq!(crate::mergegate::set_required_test_vars(&store, 1, "TEST_DATABASE_URL").unwrap(), vec!["TEST_DATABASE_URL".to_string()]);
        assert_eq!(crate::mergegate::required_test_vars(&store, 1), vec!["TEST_DATABASE_URL".to_string()]);
        crate::mergegate::set_required_test_vars(&store, 1, "").unwrap();
        assert!(crate::mergegate::required_test_vars(&store, 1).is_empty());
    }

    #[test]
    fn the_primary_link_comes_from_the_value_or_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("link");
        std::fs::write(&file, "agentbench://pair?url=x\n").unwrap();
        assert_eq!(super::resolve_primary_link(Some("a"), Some(&file)).unwrap(), "a");
        assert_eq!(super::resolve_primary_link(None, Some(&file)).unwrap(), "agentbench://pair?url=x");
        assert_eq!(super::resolve_primary_link(Some(" "), None).unwrap(), "");
        assert_eq!(super::resolve_primary_link(None, Some(&dir.path().join("none"))).unwrap(), "");
    }
    use super::*;
    use crate::github::outbox::{Ask, propose};
    #[cfg(unix)]
    use crate::github::testing::Rig;
    use agentbench_core::PostMode;
    #[cfg(unix)]
    use agentbench_core::Trust;
    use serde_json::json;

    #[test]
    fn fds_parses_a_pid_and_a_port() {
        let Some(Command::Fds { pid, port, json }) = Cli::try_parse_from(["agentbench", "fds", "--pid", "7", "--json"]).unwrap().command else { panic!("fds parses") };
        assert_eq!((pid, port, json), (Some(7), 7420, true));
    }

    #[test]
    fn config_get_prints_the_defaults_and_set_changes_one_and_rejects_over_range() {
        let store = crate::store::Store::memory().unwrap();
        let fallback = crate::agent::native::Model::default();
        let out = config_command(&store, &fallback, ConfigAction::Get { key: None }).unwrap();
        assert!(out.contains("context_warn_share = 60 (default 60: "), "{out}");
        assert!(out.contains("context_stop_share = 85 (default 85: "), "{out}");
        assert!(out.contains("degenerate_completions = 3 (default 3: "), "{out}");
        let out = config_command(&store, &fallback, ConfigAction::Set { key: "context_warn_share".into(), value: 50 }).unwrap();
        assert!(out.contains("context_warn_share = 50"), "{out}");
        assert_eq!(saved_model(&store, &fallback).context_warn_share, 50);
        assert!(config_command(&store, &fallback, ConfigAction::Set { key: "context_stop_share".into(), value: 101 }).is_err());
        assert!(config_command(&store, &fallback, ConfigAction::Set { key: "nope".into(), value: 1 }).is_err());
        assert_eq!(saved_model(&store, &fallback).context_stop_share, 85);
    }

    #[test]
    fn the_autopilot_command_prints_the_scaled_cap_and_the_reason() {
        assert!(matches!(Cli::try_parse_from(["agentbench", "autopilot"]).unwrap().command, Some(Command::Autopilot { action: None })));
        let set = Cli::try_parse_from(["agentbench", "autopilot", "set", "--pressure-disk", "90", "--pressure-hold", "30"]).unwrap();
        let Some(Command::Autopilot { action: Some(a) }) = set.command else { panic!("set parses") };
        let p = a.patch();
        assert_eq!((p.pressure_disk_pct, p.pressure_cpu_pct, p.pressure_hold_secs), (Some(90.0), None, Some(30)));
        assert_eq!(p.pressure_intentional, None);
        let set = Cli::try_parse_from(["agentbench", "autopilot", "set", "--intentional", "scruple,xmrig"]).unwrap();
        let Some(Command::Autopilot { action: Some(a) }) = set.command else { panic!("set parses") };
        let p = a.patch();
        assert_eq!(p.pressure_intentional, Some(vec!["scruple".to_string(), "xmrig".to_string()]));
        let store = crate::store::Store::memory().unwrap();
        let st = crate::autopilot::apply(&store, &p).unwrap();
        assert_eq!(st.pressure_intentional, vec!["scruple".to_string(), "xmrig".to_string()]);
        assert!(autopilot_text(&st).contains("intentional load: scruple, xmrig"), "{}", autopilot_text(&st));
        let clear = Cli::try_parse_from(["agentbench", "autopilot", "set", "--intentional"]).unwrap();
        let Some(Command::Autopilot { action: Some(a) }) = clear.command else { panic!("set parses") };
        assert!(crate::autopilot::apply(&store, &a.patch()).unwrap().pressure_intentional.is_empty());
        let a = agentbench_core::AutopilotState {
            enabled: true,
            cap: 8,
            workers: 2,
            pressure: Some(agentbench_core::HostPressure {
                enabled: true,
                state: agentbench_core::PressureState::Pressure,
                reason: "io full 22%, swap 19 GB (swap on nvme1n1p1)".into(),
                effective_cap: 2,
                configured_cap: 8,
                readings: agentbench_core::PressureReadings { known: true, io_full10: Some(22.0), ..Default::default() },
                lsp_servers: 2,
                lsp_resident: 9 << 30,
                ..Default::default()
            }),
            ..Default::default()
        };
        let text = autopilot_text(&a);
        assert!(text.starts_with("autopilot: running, 2 of 8 workers; scaled to 2 of 8: io full 22%, swap 19 GB"), "{text}");
        assert!(text.contains("host pressure: pressure"), "{text}");
        assert!(text.contains("workers 2 of 8; language servers 2 running, 9.0 GB resident"), "{text}");
    }

    #[test]
    fn the_autopilot_command_says_why_a_host_with_stale_swap_is_not_throttled() {
        let a = agentbench_core::AutopilotState {
            enabled: true,
            cap: 5,
            pressure: Some(agentbench_core::HostPressure {
                enabled: true,
                reason: "swap 23 GB used, idle".into(),
                effective_cap: 5,
                configured_cap: 5,
                readings: agentbench_core::PressureReadings {
                    known: true,
                    swap_used: Some(24_800_000_000),
                    swap_total: Some(49_000_000_000),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        let text = autopilot_text(&a);
        assert!(text.contains("host pressure: ok (swap 23 GB used, idle), workers 5 of 5"), "{text}");
        assert!(text.contains("swap 23.1 GB of 45.6 GB,"), "{text}");
    }

    fn parse(args: &[&str]) -> GithubAction {
        let mut all = vec!["agentbench", "github"];
        all.extend_from_slice(args);
        match Cli::try_parse_from(all).unwrap().command {
            Some(Command::Github { action }) => action,
            _ => panic!("not a github command"),
        }
    }

    #[cfg(unix)]
    fn run(r: &Rig, args: &[&str]) -> Result<serde_json::Value, String> {
        github(&r.store, &r.gh, parse(args))
    }

    #[cfg(unix)]
    #[test]
    fn github_issues_lists_each_state_and_work_queues_an_outside_one() {
        let r = Rig::new(PostMode::Draft, "");
        let theirs = r.issue(4, agentbench_core::Trust::Untrusted, false);
        r.store.set_mirror_state(theirs, agentbench_core::IssueState::Backlog).unwrap();
        let listed = run(&r, &["issues"]).unwrap();
        let row = &listed["items"][0];
        assert_eq!((row["number"].as_i64(), row["outside"].as_bool()), (Some(4), Some(true)), "{listed}");
        assert!(row["here"].as_str().is_some_and(|h| !h.is_empty()), "{listed}");
        run(&r, &["work", &theirs.to_string()]).unwrap();
        assert_eq!(run(&r, &["issues"]).unwrap()["items"][0]["here"], "queued to start");
        run(&r, &["ignore", &theirs.to_string()]).unwrap();
        assert_eq!(run(&r, &["issues"]).unwrap()["items"][0]["here"], "ignored by you");
    }

    #[cfg(unix)]
    fn comment(r: &Rig, text: &str) -> i64 {
        let ask = Ask { project: r.project, kind: "comment".into(), number: 4, text: text.into(), params: json!({}), asked_by: "supervisor".into(), trusted: true };
        propose(&r.store, ask).unwrap().0
    }

    #[tokio::test]
    async fn reject_goes_to_the_server_named_by_the_url_not_the_local_store() {
        use axum::{Router, extract::Path, routing::post};
        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
        let seen = hits.clone();
        let app = Router::new().route(
            "/api/outbox/{id}/reject",
            post(move |Path(id): Path<i64>| async move {
                seen.lock().unwrap().push(id);
                axum::Json(json!({"rejected": id}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let home = tempfile::tempdir().unwrap();
        let local = Store::open_with_memory(&home.path().join("agentbench.db"), crate::memory::default_root()).unwrap();
        assert!(local.outbox_item(2).is_err());
        let out = github_command(home.path(), Some(url), Some("t".into()), GithubAction::Reject { id: 2 }).await.unwrap();
        assert_eq!(out, json!({"rejected": 2}));
        assert_eq!(*hits.lock().unwrap(), vec![2]);
    }

    fn sup(args: &[&str]) -> SupervisorAction {
        let mut all = vec!["agentbench", "supervisor", "log"];
        all.extend_from_slice(args);
        match Cli::try_parse_from(all).unwrap().command {
            Some(Command::Supervisor { action }) => action,
            _ => panic!("not a supervisor command"),
        }
    }

    fn logged() -> (Store, i64) {
        let store = Store::memory().unwrap();
        let a = store
            .add_log(&crate::store::NewLogItem { kind: "user", asker: "user", question: "is the release out", needs_answer: true, ..Default::default() })
            .unwrap();
        store.close_log(a, &crate::store::Closing::new("replied").outcome("Yes, at noon.")).unwrap();
        store
            .add_log(&crate::store::NewLogItem { kind: "judge", asker: "autopilot", question: "judge the login worker", needs_answer: true, ..Default::default() })
            .unwrap();
        (store, a)
    }

    #[test]
    fn supervisor_log_prints_one_line_per_item_and_filters() {
        let (store, first) = logged();
        let now = crate::store::now();
        let all = supervisor_local(&store, sup(&[]), now).unwrap();
        let lines: Vec<&str> = all.lines().collect();
        assert_eq!(lines.len(), 3, "{all}");
        assert!(lines[0].contains("judge request") && lines[0].contains("judge the login worker") && lines[0].contains("OPEN for"), "{all}");
        assert!(lines[1].contains("user message") && lines[1].contains("you: is the release out") && lines[1].contains("replied. Yes, at noon."), "{all}");
        assert_eq!(lines[2], "2 shown, 1 open in all");
        let open = supervisor_local(&store, sup(&["--open"]), now).unwrap();
        assert!(open.contains("judge the login") && !open.contains("release"), "{open}");
        let kind = supervisor_local(&store, sup(&["--kind", "user", "--since", "1d"]), now).unwrap();
        assert!(kind.contains("release") && !kind.contains("judge the login"), "{kind}");
        let found = supervisor_local(&store, sup(&["-q", "login"]), now).unwrap();
        assert!(found.starts_with(&format!("{:>5}", first + 1)), "{found}");
        let none = supervisor_local(&store, sup(&["--project", "nowhere"]), now).unwrap();
        assert_eq!(none, "nothing in the log matches (1 open in all)");
        let one = supervisor_local(&store, sup(&[&first.to_string()]), now).unwrap();
        assert!(one.contains("question:\nis the release out") && one.contains("outcome:\nYes, at noon."), "{one}");
        assert!(supervisor_local(&store, sup(&["999"]), now).is_err());
        let md = supervisor_local(&store, sup(&["--markdown"]), now).unwrap();
        assert!(md.starts_with("# Supervisor questions log"), "{md}");
        assert!(supervisor_local(&store, sup(&["--since", "soon"]), now).is_err());
    }

    #[tokio::test]
    async fn supervisor_log_asks_the_server_named_by_the_url() {
        use axum::{Router, extract::RawQuery, routing::get};
        let (store, _) = logged();
        let log = store.log_items(&Default::default()).unwrap();
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        let app = Router::new().route(
            "/api/supervisor/log",
            get(move |RawQuery(q): RawQuery| async move {
                seen.lock().unwrap().push(q.unwrap_or_default());
                axum::Json(log)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let home = tempfile::tempdir().unwrap();
        let out = supervisor_command(home.path(), Some(url), Some("t".into()), sup(&["--open", "--kind", "worker", "-q", "login bug"]))
            .await
            .unwrap();
        assert!(out.contains("judge the login worker"), "{out}");
        assert_eq!(*asked.lock().unwrap(), vec!["kind=question&state=open&q=login%20bug&limit=50".to_string()]);
    }

    #[test]
    fn a_session_shell_cannot_write_the_store_as_the_user() {
        let set = IssueAction::Set { id: 7, model: "high".into() };
        let levels = IssueAction::Levels { project: "demo".into(), low: None, med: None, high: None };
        let new = |model: Option<&str>| IssueAction::New { title: "t".into(), project: "demo".into(), body: None, model: model.map(str::to_string) };
        let writers: Vec<Option<Command>> = vec![
            Some(Command::Issue { action: set }),
            Some(Command::Issue { action: levels }),
            Some(Command::Issue { action: new(Some("high")) }),
            Some(Command::Config { action: ConfigAction::Set { key: "context_warn_share".into(), value: 1 } }),
            Some(Command::Autopilot { action: Some(AutopilotAction::Set {
                pressure_disk: None,
                pressure_cpu: None,
                pressure_ram: None,
                pressure_hold: None,
                reset_pressure: false,
                intentional: None,
            }) }),
            Some(Command::Projects { action: ProjectsAction::Rename { project: "demo".into(), name: "x".into() } }),
            Some(Command::Token { rotate: true }),
            Some(Command::Add { path: "/tmp/x".into(), name: None, folder: false }),
        ];
        for command in &writers {
            assert!(writes_the_store(command), "a new store writer needs a row");
            let e = refuse_user_write(true).unwrap_err();
            assert!(e.contains("never acts as the user"), "{e}");
            assert!(refuse_user_write(false).is_ok(), "the user still may");
        }
        assert!(!writes_the_store(&Some(Command::Issue { action: new(None) })), "a plain issue leaves the table alone");
        assert!(!writes_the_store(&Some(Command::Issue { action: IssueAction::List { label: None, all: false } })));
        assert!(!writes_the_store(&Some(Command::Models { project: None })), "models only reads");
    }

    #[tokio::test]
    async fn a_url_without_a_token_never_falls_back_to_the_local_store() {
        let home = tempfile::tempdir().unwrap();
        let e = github_command(home.path(), Some("http://127.0.0.1:1".into()), None, GithubAction::Reject { id: 2 }).await.unwrap_err();
        assert!(e.contains("AGENTBENCH_TOKEN"), "{e}");
        assert!(!home.path().join("agentbench.db").exists());
    }

    #[test]
    fn a_shell_inside_a_session_never_acts_as_the_user() {
        let home = tempfile::tempdir().unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(home.path().join("agentbench.toml"), format!("listen = \"127.0.0.1:{port}\"\n")).unwrap();
        for (url, token) in [(None, None), (None, Some("t".to_string())), (Some(String::new()), Some("t".to_string()))] {
            let e = resolve_target_for(home.path(), url.clone(), token.clone(), true).unwrap_err();
            assert!(!e.is_empty(), "{url:?} {token:?}");
        }
        let e = resolve_target_for(home.path(), None, Some("t".into()), true).unwrap_err();
        assert!(e.contains("AGENTBENCH_URL"), "{e}");
        let e = resolve_target_for(home.path(), None, None, true).unwrap_err();
        assert!(e.contains("never acts as the user"), "{e}");
        assert!(!home.path().join("agentbench.db").exists(), "nothing was opened as the user");
        assert!(matches!(
            resolve_target_for(home.path(), Some("http://10.0.0.5:7420".into()), Some("abs.1.x".into()), true).unwrap(),
            Target::Remote(_)
        ));
        assert!(matches!(resolve_target_for(home.path(), None, None, false).unwrap(), Target::Local(_)), "the user still uses the local store");
    }

    #[tokio::test]
    async fn approve_without_a_url_or_a_running_server_uses_the_local_store() {
        let home = tempfile::tempdir().unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(home.path().join("agentbench.toml"), format!("listen = \"127.0.0.1:{port}\"\n")).unwrap();
        let store = Store::open_with_memory(&home.path().join("agentbench.db"), crate::memory::default_root()).unwrap();
        let p = store
            .add_project("demo", home.path().to_str().unwrap(), None, None)
            .unwrap();
        store
            .update_project(p.id, &agentbench_core::ProjectPatch { tracker: Some(agentbench_core::Tracker::Github { repo: "o/r".into() }), post_mode: Some(PostMode::Draft), ..Default::default() })
            .unwrap();
        let ask = Ask { project: p.id, kind: "comment".into(), number: 4, text: "hi".into(), params: json!({}), asked_by: "supervisor".into(), trusted: true };
        let id = propose(&store, ask).unwrap().0;
        drop(store);
        let target = resolve_target_for(home.path(), None, None, false).unwrap();
        assert!(matches!(target, Target::Local(_)));
        let out = github_on(target, GithubAction::Approve { id: Some(id), text: None, all: None }).await.unwrap();
        assert_eq!(out, json!({"approved": [id]}));
    }

    #[test]
    fn every_github_subcommand_parses() {
        for args in [
            &["status", "demo"][..],
            &["model"],
            &["model", "code"],
            &["sync", "demo"],
            &["pause"],
            &["resume"],
            &["outbox", "--project", "demo", "--status", "proposed"],
            &["approve", "3", "--text", "edited"],
            &["approve", "--all", "demo"],
            &["reject", "3"],
            &["pulls", "--project", "demo"],
            &["review", "9", "--project", "demo"],
            &["merge", "9", "--project", "demo"],
            &["webhook", "demo", "--base", "https://b.example", "--secret", "--create"],
        ] {
            parse(args);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_outbox_commands_answer_in_json_and_change_the_rows() {
        let r = Rig::new(PostMode::Draft, "");
        let a = comment(&r, "first");
        let b = comment(&r, "second");
        let c = comment(&r, "third");
        let listed = run(&r, &["outbox", "--project", "demo"]).unwrap();
        assert_eq!(listed["paused"], false);
        assert_eq!(listed["items"].as_array().unwrap().len(), 3);
        assert_eq!(listed["items"][0]["what"], "comment on #4");
        assert_eq!(run(&r, &["approve", &a.to_string(), "--text", "edited first"]).unwrap(), json!({"approved": [a]}));
        assert_eq!(r.store.outbox_item(a).unwrap().text, "edited first");
        assert_eq!(run(&r, &["reject", &b.to_string()]).unwrap(), json!({"rejected": b}));
        assert_eq!(run(&r, &["approve", "--all", "demo"]).unwrap(), json!({"approved": [c]}));
        let proposed = run(&r, &["outbox", "--status", "proposed"]).unwrap();
        assert!(proposed["items"].as_array().unwrap().is_empty());
        assert_eq!(run(&r, &["pause"]).unwrap(), json!({"paused": true}));
        assert!(crate::github::outbox::is_paused(&r.store));
        assert_eq!(crate::github::outbox::drain(&r.store, &r.gh, crate::store::now()), 0, "paused posts nothing");
        assert_eq!(run(&r, &["resume"]).unwrap(), json!({"paused": false}));
        assert_eq!(crate::github::outbox::drain(&r.store, &r.gh, crate::store::now()), 2);
        let sent = run(&r, &["outbox", "--status", "done"]).unwrap();
        let urls: Vec<&str> = sent["items"].as_array().unwrap().iter().filter_map(|i| i["url"].as_str()).collect();
        assert_eq!(urls, vec!["https://github.com/o/r/issues/4#issuecomment-1"; 2]);
        assert!(run(&r, &["approve"]).unwrap_err().contains("row id"));
        assert!(run(&r, &["outbox", "--project", "nope"]).unwrap_err().contains("no project named nope"));
    }

    #[cfg(unix)]
    #[test]
    fn status_reports_gh_missing_and_sync_refuses_an_internal_project() {
        let r = Rig::new(PostMode::Draft, "");
        let missing = github(&r.store, "/nonexistent/gh", parse(&["status", "demo"])).unwrap();
        assert_eq!(missing["problem"], "gh missing");
        assert_eq!(missing["repo"], "o/r");
        assert_eq!(missing["poll_secs"], 60);
        r.store.update_project(r.project, &agentbench_core::ProjectPatch { tracker: Some(agentbench_core::Tracker::Internal), ..Default::default() }).unwrap();
        assert!(run(&r, &["sync", "demo"]).unwrap_err().contains("does not use GitHub"));
    }

    #[test]
    fn the_cli_and_tui_take_the_fingerprint_from_a_pairing_link() {
        let link = agentbench_core::pairing::Pairing { url: "https://10.0.0.2:7420".into(), token: "tok".into(), name: "n".into(), fp: "AB:CD".into() }.link();
        let s = crate::tui::Server::from_target(link, None).unwrap();
        assert_eq!((s.url.as_str(), s.token.as_str(), s.pin.as_str()), ("https://10.0.0.2:7420", "tok", "AB:CD"));
        let old = agentbench_core::pairing::Pairing { url: "http://10.0.0.2:7420".into(), token: "tok".into(), name: String::new(), fp: String::new() }.link();
        let s = crate::tui::Server::from_target(old, None).unwrap();
        assert_eq!((s.url.as_str(), s.pin.as_str()), ("http://10.0.0.2:7420", ""));
        assert!(matches!(resolve_target(std::path::Path::new("/nonexistent"), Some("agentbench://pair?url=https%3A%2F%2Fx&token=t&fp=AA".into()), None).unwrap(), Target::Remote(s) if s.pin == "AA"));
        assert!(crate::tui::Server::from_target("https://x".into(), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn pulls_review_and_merge_go_through_the_owner_rules() {
        let r = Rig::new(PostMode::Draft, "");
        r.pr(9, "kieran", Trust::Trusted, &r.head);
        let pulls = run(&r, &["pulls", "--project", "demo"]).unwrap();
        assert_eq!(pulls[0]["number"], 9);
        assert_eq!(run(&r, &["review", "9", "--project", "demo"]).unwrap(), json!({"review_asked": 9}));
        assert!(r.store.pull_request(r.project, 9).unwrap().unwrap().review_asked > 0);
        assert!(run(&r, &["review", "10", "--project", "demo"]).unwrap_err().contains("#10"));
        r.checks(9, &r.head, &["success"]);
        let e = run(&r, &["merge", "9", "--project", "demo"]).unwrap_err();
        assert!(e.contains("no review"), "{e}");
        assert!(!r.calls().iter().any(|c| c.starts_with("pr merge")));
    }

    #[cfg(unix)]
    #[test]
    fn webhook_shows_the_secret_once() {
        let r = Rig::new(PostMode::Draft, "");
        let made = run(&r, &["webhook", "demo", "--base", "https://bench.example.com", "--secret"]).unwrap();
        let secret = made["secret"].as_str().unwrap().to_string();
        assert_eq!(secret.len(), 64);
        assert_eq!(made["url"], format!("https://bench.example.com/api/github/webhook/{}", r.project));
        let later = run(&r, &["webhook", "demo"]).unwrap();
        assert_eq!(later["secret_set"], true);
        assert!(later.get("secret").is_none(), "the secret is not shown again");
        assert!(!later.to_string().contains(&secret));
    }
}
