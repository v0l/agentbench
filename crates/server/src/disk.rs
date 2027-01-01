use crate::store::Store;
use crate::target_dirs::{Ctx, LOW_FREE_PERCENT, is_low, owned_issue, resolve};
use agent_core::builds::{last_touched, size, used_by};
use agentbench_core::disk::{
    DELETE, DiskDir, DiskRemoval, DiskReport, DiskSweep, KEEP, OWNER_HAND, OWNER_ISSUE, OWNER_KEPT,
    OWNER_LINK, OWNER_MERGE, OWNER_SHARED, OWNER_TRASH, TRIM, gb_text, idle_text,
};
use agentbench_core::{Id, IssueState, Project, Session, SessionStatus, Worktree};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const MARKER: &str = ".agentbench-last-used";
pub const TRASH: &str = ".trash-";
pub const IDLE_DAYS: &str = "cargo_target_idle_days";
pub const HAND_HOURS: &str = "cargo_target_hand_hours";
pub const ISSUE_HOURS: &str = "cargo_target_issue_hours";
pub const MAX_GB: &str = "cargo_target_max_gb_per_project";
pub const AUTO: &str = "cargo_target_auto";
pub const MERGE_MAX_GB: &str = "cargo_target_merge_max_gb";
pub const DEFAULT_MERGE_MAX_GB: u64 = 100;
pub const DEFAULT_IDLE_DAYS: u64 = 2;
const GB: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_HAND_HOURS: u64 = 24;
pub const DEFAULT_ISSUE_HOURS: u64 = 6;
const HOUR_MS: i64 = 3_600_000;
const SIZE_FRESH_MS: i64 = 6 * HOUR_MS;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub idle_days: u64,
    pub hand_hours: u64,
    pub issue_hours: u64,
    pub max_gb: u64,
    pub merge_max_gb: u64,
    pub auto: String,
}

pub fn config(store: &Store) -> Config {
    let n = |k: &str, d: u64| crate::autopilot::number(store, k, d);
    let auto = store
        .setting(AUTO)
        .ok()
        .flatten()
        .map(|v| v.trim().to_lowercase())
        .filter(|v| ["off", "pressure", "always"].contains(&v.as_str()));
    Config {
        idle_days: n(IDLE_DAYS, DEFAULT_IDLE_DAYS).max(1),
        hand_hours: n(HAND_HOURS, DEFAULT_HAND_HOURS).max(1),
        issue_hours: n(ISSUE_HOURS, DEFAULT_ISSUE_HOURS).max(1),
        max_gb: n(MAX_GB, 0),
        merge_max_gb: n(MERGE_MAX_GB, DEFAULT_MERGE_MAX_GB),
        auto: auto.unwrap_or_else(|| "always".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Policy,
    Pressure,
}

#[derive(Clone)]
pub struct Sizer {
    f: Arc<dyn Fn(&Path) -> u64 + Send + Sync>,
    busy: Arc<AtomicBool>,
}

impl Sizer {
    pub fn system() -> Sizer {
        Sizer::with(Arc::new(|p: &Path| size(p)))
    }

    pub fn with(f: Arc<dyn Fn(&Path) -> u64 + Send + Sync>) -> Sizer {
        Sizer { f, busy: Arc::new(AtomicBool::new(false)) }
    }

    pub fn idle(&self) -> bool {
        !self.busy.load(Ordering::SeqCst)
    }

    pub fn request(&self, store: &Store, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (f, busy, store) = (self.f.clone(), self.busy.clone(), store.clone());
        std::thread::spawn(move || {
            for p in paths {
                let bytes = f(&p);
                let _ = store.set_disk_size(&p.to_string_lossy(), bytes, crate::store::now());
            }
            busy.store(false, Ordering::SeqCst);
        });
    }
}

pub fn shared_sizer() -> Sizer {
    static SIZER: std::sync::LazyLock<Sizer> = std::sync::LazyLock::new(Sizer::system);
    SIZER.clone()
}

#[derive(Clone, Debug)]
pub struct Row {
    pub dir: DiskDir,
    pub path: PathBuf,
}

fn root_ok(root: &Path) -> bool {
    let normal = root.components().filter(|c| matches!(c, std::path::Component::Normal(_))).count();
    root.is_absolute()
        && normal >= 2
        && root.is_dir()
        && !root.is_symlink()
        && root != crate::home()
}

fn root_owned(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .map(|m| m.uid() != unsafe { libc::geteuid() })
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn tree_merged(project: &Project, tree: &Worktree) -> bool {
    tree.branch.as_deref().is_some_and(|b| crate::git::landed(Path::new(&project.path), b, project.default_branch.as_deref()))
}

fn session_open(s: &Session, trees: &[Worktree], projects: &[Project]) -> bool {
    if !matches!(
        s.status,
        SessionStatus::Stopped | SessionStatus::Failed | SessionStatus::Unavailable
    ) {
        return true;
    }
    let Some(tree) = trees.iter().find(|t| t.id == s.worktree_id) else { return false };
    let Some(project) = projects.iter().find(|p| p.id == tree.project_id) else { return false };
    !(tree.missing || tree_merged(project, tree))
}

fn running(s: &Session) -> bool {
    matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
}

struct World {
    projects: Vec<Project>,
    sessions: Vec<Session>,
    trees: Vec<Worktree>,
    recorded: Vec<crate::store::TargetDir>,
    holders: agent_core::builds::Holders,
}

fn world(store: &Store, ctx: &Ctx) -> World {
    World {
        holders: agent_core::builds::Holders::read(&ctx.proc),
        projects: store
            .projects()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.has_worktrees())
            .collect(),
        sessions: store.sessions().unwrap_or_default(),
        trees: store.worktrees(None).unwrap_or_default(),
        recorded: store.target_dirs().unwrap_or_default(),
    }
}

fn never_deleted(name: &str) -> bool {
    matches!(name, ".sccache" | "sccache" | "tools") || name.starts_with("ffmpeg-webos-")
}

fn holder(w: &World, path: &Path, issue: Option<(Id, &[i64])>) -> Option<String> {
    if let Some(pid) = w.holders.user_of(path) {
        return Some(format!("process {pid} uses it"));
    }
    let text = path.to_string_lossy();
    for t in w.recorded.iter().filter(|t| t.path == text) {
        if let Some(s) = t.session.and_then(|id| w.sessions.iter().find(|s| s.id == id))
            && running(s)
        {
            return Some(format!("session {} is running with it", s.id));
        }
    }
    if let Some((id, numbers)) = issue
        && let Some(s) = w.sessions.iter().find(|s| on_issue(s, id, numbers) && running(s))
    {
        return Some(format!("session {} is running on the issue", s.id));
    }
    None
}

fn on_issue(s: &Session, id: Id, numbers: &[i64]) -> bool {
    s.issue_id.is_some_and(|i| i == id || numbers.contains(&i))
}

fn recent_holder(
    w: &World,
    project: Option<&Project>,
    issue: Option<(Id, &[i64])>,
    done: bool,
) -> Option<String> {
    if let Some(p) = project
        && issue.is_none()
        && let Some(s) = w.sessions.iter().find(|s| s.project_id == p.id && running(s))
    {
        return Some(format!("session {} of the project is running", s.id));
    }
    if let Some((id, numbers)) = issue {
        if !done
            && let Some(s) = w
                .sessions
                .iter()
                .find(|s| on_issue(s, id, numbers) && session_open(s, &w.trees, &w.projects))
        {
            return Some(format!("session {} still on the issue", s.id));
        }
        if let Some(p) = project {
            for t in w.trees.iter().filter(|t| t.project_id == p.id && !t.main && !t.missing) {
                let n = t
                    .branch
                    .as_deref()
                    .and_then(|b| b.strip_prefix("issue-"))
                    .and_then(|r| r.split('-').next())
                    .and_then(|d| d.parse::<i64>().ok());
                if n.is_some_and(|n| numbers.contains(&n)) && !tree_merged(p, t) {
                    return Some(format!("worktree {} is not merged", t.label()));
                }
            }
        }
    }
    None
}

fn classify(
    w: &World,
    ctx: &Ctx,
    store: &Store,
    name: &str,
) -> (&'static str, Option<Project>, Option<Id>, Vec<i64>) {
    let path = ctx.root.join(name);
    if let Some(p) = w.projects.iter().find(|p| p.name == name) {
        return (OWNER_SHARED, Some(p.clone()), None, Vec::new());
    }
    if let Some(p) = w.projects.iter().find(|p| name.strip_suffix("-merge") == Some(&p.name)) {
        return (OWNER_MERGE, Some(p.clone()), None, Vec::new());
    }
    let owner = w
        .projects
        .iter()
        .filter_map(|p| owned_issue(&ctx.root, &p.name, &path).map(|n| (p, n)))
        .max_by_key(|(p, _)| p.name.len());
    if let Some((p, n)) = owner
        && let Some(issue) = resolve(store, p.id, n)
    {
        let mut numbers = vec![issue.id, n];
        numbers.dedup();
        return (OWNER_ISSUE, Some(p.clone()), Some(issue.id), numbers);
    }
    (OWNER_HAND, owner.map(|o| o.0.clone()), None, Vec::new())
}

fn describe(owner: &str, project: &str) -> String {
    match owner {
        OWNER_SHARED => "project shared".into(),
        OWNER_ISSUE => format!("{project} issue dir"),
        OWNER_TRASH => "interrupted delete".into(),
        OWNER_MERGE => format!("{project} merge gate dir"),
        _ => "hand named".into(),
    }
}

pub fn plan(store: &Store, ctx: &Ctx, cfg: &Config) -> Vec<Row> {
    if !root_ok(&ctx.root) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&ctx.root) else { return Vec::new() };
    let mut names: Vec<String> =
        entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    let w = world(store, ctx);
    let sizes = store.disk_sizes().unwrap_or_default();
    let mut rows = Vec::new();
    for name in names {
        let path = ctx.root.join(&name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        let mut dir = DiskDir {
            name: name.clone(),
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        if meta.file_type().is_symlink() {
            dir.owner = OWNER_LINK.into();
            dir.action = KEEP.into();
            dir.reason = "symlink, never followed or deleted".into();
            rows.push(Row { dir, path });
            continue;
        }
        let kept = never_deleted(&name);
        if !meta.is_dir() || (name.starts_with('.') && !name.starts_with(TRASH) && !kept) {
            continue;
        }
        dir.last_used = last_touched(&path);
        if let Some((bytes, at)) = sizes.get(&dir.path) {
            dir.bytes = *bytes;
            dir.sized = *at >= dir.last_used && ctx.now - at < SIZE_FRESH_MS;
        }
        let idle_ms = (ctx.now - dir.last_used).max(0);
        let (owner, project, issue, numbers) = if kept {
            (OWNER_KEPT, None, None, Vec::new())
        } else if name.starts_with(TRASH) {
            (OWNER_TRASH, None, None, Vec::new())
        } else {
            classify(&w, ctx, store, &name)
        };
        dir.owner = owner.into();
        dir.project = project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        dir.issue = issue;
        let idle_limit = cfg.idle_days as i64 * 24 * HOUR_MS;
        let threshold_ms = match owner {
            OWNER_SHARED | OWNER_MERGE => idle_limit,
            OWNER_ISSUE => (cfg.issue_hours as i64 * HOUR_MS).min(idle_limit),
            OWNER_TRASH => 0,
            _ => (cfg.hand_hours as i64 * HOUR_MS).min(idle_limit),
        };
        let on = issue.map(|i| (i, numbers.as_slice()));
        let done =
            issue.is_some_and(|i| store.issue(i).is_ok_and(|x| x.state == IssueState::Done));
        let recent = idle_ms < idle_limit && owner != OWNER_MERGE;
        let held = holder(&w, &path, on).or_else(|| {
            recent.then(|| recent_holder(&w, project.as_ref(), on, done)).flatten()
        });
        dir.live = held.is_some();
        dir.live_reason = held.clone().unwrap_or_default();
        if kept {
            dir.action = KEEP.into();
            dir.reason = "cache or toolchain, never deleted".into();
        } else if root_owned(&path) {
            dir.needs_user = true;
            dir.action = KEEP.into();
            dir.reason = "owned by another user, needs sudo".into();
        } else if let Some(h) = held {
            dir.action = KEEP.into();
            dir.reason = format!("in use: {h}");
        } else if idle_ms >= threshold_ms {
            dir.action = DELETE.into();
            dir.reason = format!("idle {}, {}", idle_text(idle_ms), describe(owner, &dir.project));
        } else {
            dir.action = KEEP.into();
            dir.delete_at = Some(dir.last_used + threshold_ms);
            dir.reason = format!(
                "idle {}, {} deletes after {}",
                idle_text(idle_ms),
                describe(owner, &dir.project),
                idle_text(threshold_ms)
            );
        }
        if owner == OWNER_SHARED
            && dir.action == KEEP
            && !dir.live
            && !dir.needs_user
            && cfg.max_gb > 0
            && dir.bytes > cfg.max_gb * GB
        {
            dir.action = TRIM.into();
            dir.reason = format!(
                "{} over the {} GB cap, incremental and deps older than {} days go first",
                gb_text(dir.bytes),
                cfg.max_gb,
                cfg.idle_days
            );
        }
        if owner == OWNER_MERGE
            && dir.action == KEEP
            && !dir.live
            && over_merge_cap(cfg, dir.bytes)
        {
            dir.reason = format!(
                "{} over the {} GB merge gate cap, deleted before the next gate run",
                gb_text(dir.bytes),
                cfg.merge_max_gb
            );
        }
        rows.push(Row { dir, path });
    }
    rows
}

fn over_merge_cap(cfg: &Config, bytes: u64) -> bool {
    cfg.merge_max_gb > 0 && bytes > cfg.merge_max_gb.saturating_mul(GB)
}

pub fn cap_merge_dir(
    store: &Store,
    ctx: &Ctx,
    path: &Path,
    size_of: &dyn Fn(&Path) -> u64,
) -> Option<DiskRemoval> {
    let cfg = config(store);
    if cfg.merge_max_gb == 0 || !still_safe(ctx, path) {
        return None;
    }
    let bytes = size_of(path);
    if !over_merge_cap(&cfg, bytes) {
        return None;
    }
    let row = Row {
        dir: DiskDir {
            name: path.file_name()?.to_str()?.to_string(),
            path: path.to_string_lossy().into_owned(),
            bytes,
            sized: true,
            reason: format!("over the {} GB merge gate cap, before a gate run", cfg.merge_max_gb),
            ..Default::default()
        },
        path: path.to_path_buf(),
    };
    let mut out = DiskSweep::default();
    remove_whole(store, ctx, &row, false, false, &mut out);
    out.removed.pop()
}

pub fn needs_user_commands(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .filter(|r| r.dir.needs_user)
        .map(|r| format!("sudo rm -rf {}", r.dir.path))
        .collect()
}

pub fn target_free(line: u64, rows: &[Row]) -> u64 {
    line + rows
        .iter()
        .filter(|r| r.dir.owner == OWNER_SHARED)
        .map(|r| r.dir.bytes)
        .max()
        .unwrap_or(0)
}

pub fn line_of(total: u64) -> u64 {
    total / 100 * LOW_FREE_PERCENT
}

pub fn report(store: &Store, ctx: &Ctx, sizer: &Sizer) -> DiskReport {
    let cfg = config(store);
    let rows = plan(store, ctx, &cfg);
    let (free, total) = crate::target_dirs::free_space(&ctx.root).unwrap_or_default();
    let stale: Vec<PathBuf> = rows
        .iter()
        .filter(|r| !r.dir.sized && r.dir.owner != OWNER_LINK)
        .map(|r| r.path.clone())
        .collect();
    sizer.request(store, stale);
    let line = line_of(total);
    let unit =
        crate::host::Reader::system().unit_name(&ctx.root.to_string_lossy()).unwrap_or_default();
    DiskReport {
        root: ctx.root.to_string_lossy().into_owned(),
        unit,
        free,
        total,
        line,
        reserve: target_free(line, &rows).saturating_sub(line),
        pressure: total > 0 && free < line,
        auto: cfg.auto.clone(),
        idle_days: cfg.idle_days,
        hand_hours: cfg.hand_hours,
        issue_hours: cfg.issue_hours,
        max_gb_per_project: cfg.max_gb,
        needs_user: needs_user_commands(&rows),
        removals: store.disk_removals(20).unwrap_or_default().into_iter().map(|r| r.0).collect(),
        dirs: rows.into_iter().map(|r| r.dir).collect(),
    }
}

fn trash_name(root: &Path, name: &str, now: i64) -> PathBuf {
    root.join(format!(
        "{TRASH}{now}-{}",
        name.trim_start_matches(TRASH).split_once('-').map(|x| x.1).unwrap_or(name)
    ))
}

fn spawn_remove(path: PathBuf, background: bool) {
    if background {
        std::thread::spawn(move || {
            let _ = std::fs::remove_dir_all(&path);
        });
    } else {
        let _ = std::fs::remove_dir_all(&path);
    }
}

fn still_safe(ctx: &Ctx, path: &Path) -> bool {
    root_ok(&ctx.root)
        && path.parent() == Some(ctx.root.as_path())
        && !path.file_name().and_then(|n| n.to_str()).is_some_and(never_deleted)
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
        && !root_owned(path)
        && used_by(&ctx.proc, path).is_none()
}

fn cached_or_measured(store: &Store, path: &Path) -> u64 {
    store
        .disk_sizes()
        .ok()
        .and_then(|s| s.get(&path.to_string_lossy().into_owned()).map(|x| x.0))
        .filter(|b| *b > 0)
        .unwrap_or_else(|| size(path))
}

fn remove_whole(
    store: &Store,
    ctx: &Ctx,
    row: &Row,
    dry: bool,
    background: bool,
    out: &mut DiskSweep,
) -> u64 {
    let text = row.dir.path.clone();
    if !still_safe(ctx, &row.path) {
        out.failed.push(format!("{text}: not safe to delete now"));
        return 0;
    }
    let bytes = if row.dir.sized && row.dir.bytes > 0 {
        row.dir.bytes
    } else {
        cached_or_measured(store, &row.path)
    };
    let reason = row.dir.reason.clone();
    let removal = DiskRemoval {
        at: ctx.now,
        path: text.clone(),
        bytes,
        reason: reason.clone(),
        dry_run: dry,
    };
    if dry {
        out.removed.push(removal);
        return bytes;
    }
    let target = if row.dir.name.starts_with(TRASH) {
        row.path.clone()
    } else {
        trash_name(&ctx.root, &row.dir.name, ctx.now)
    };
    if target != row.path && std::fs::rename(&row.path, &target).is_err() {
        out.failed.push(format!("{text}: could not move to trash"));
        let _ = store.add_disk_removal(ctx.now, &text, bytes, &reason, true);
        return 0;
    }
    let _ = store.add_disk_removal(ctx.now, &text, bytes, &reason, false);
    let _ = store.forget_target_dir(&text);
    let _ = store.forget_disk_size(&text);
    spawn_remove(target, background);
    out.removed.push(removal);
    bytes
}

fn old_children(dir: &Path, cutoff_ms: i64) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        let at = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(i64::MAX);
        if !m.file_type().is_symlink()
            && at < cutoff_ms
            && !e.file_name().to_string_lossy().starts_with(TRASH)
        {
            out.push(p);
        }
    }
    out.sort();
    out
}

fn trim(
    store: &Store,
    ctx: &Ctx,
    row: &Row,
    cfg: &Config,
    dry: bool,
    background: bool,
    out: &mut DiskSweep,
) -> u64 {
    if !still_safe(ctx, &row.path) {
        out.failed.push(format!("{}: not safe to trim now", row.dir.path));
        return 0;
    }
    let cutoff = ctx.now - cfg.idle_days as i64 * 24 * HOUR_MS;
    let mut freed = 0;
    for profile in std::fs::read_dir(&row.path).into_iter().flatten().flatten() {
        let profile = profile.path();
        if profile.is_symlink() || !profile.is_dir() {
            continue;
        }
        for sub in ["incremental", "deps"] {
            let base = profile.join(sub);
            if base.is_symlink() {
                continue;
            }
            for child in old_children(&base, cutoff) {
                let bytes = size(&child);
                let reason = format!(
                    "{} over the {} GB cap, older than {} days",
                    row.dir.path, cfg.max_gb, cfg.idle_days
                );
                let text = child.to_string_lossy().into_owned();
                if !dry {
                    let name = child
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let target = base.join(format!("{TRASH}{}-{name}", ctx.now));
                    if std::fs::rename(&child, &target).is_err() {
                        out.failed.push(format!("{text}: could not move to trash"));
                        continue;
                    }
                    let _ = store.add_disk_removal(ctx.now, &text, bytes, &reason, false);
                    if target.is_dir() {
                        spawn_remove(target, background);
                    } else if background {
                        std::thread::spawn(move || {
                            let _ = std::fs::remove_file(&target);
                        });
                    } else {
                        let _ = std::fs::remove_file(&target);
                    }
                }
                out.removed.push(DiskRemoval {
                    at: ctx.now,
                    path: text,
                    bytes,
                    reason,
                    dry_run: dry,
                });
                freed += bytes;
            }
        }
    }
    freed
}

pub fn sweep(
    store: &Store,
    ctx: &Ctx,
    cfg: &Config,
    free_now: &dyn Fn() -> Option<(u64, u64)>,
    mode: Mode,
    dry: bool,
    background: bool,
) -> DiskSweep {
    let mut out = DiskSweep { dry_run: dry, ..Default::default() };
    let rows = plan(store, ctx, cfg);
    for r in rows.iter().filter(|r| r.dir.name.starts_with(TRASH) && r.dir.action == DELETE) {
        remove_whole(store, ctx, r, dry, background, &mut out);
    }
    let rows: Vec<&Row> = rows.iter().filter(|r| !r.dir.name.starts_with(TRASH)).collect();
    match mode {
        Mode::Policy => {
            for r in rows.iter().filter(|r| r.dir.action == TRIM) {
                let freed = trim(store, ctx, r, cfg, dry, background, &mut out);
                out.freed += freed;
                let limit = cfg.max_gb * GB;
                let left =
                    r.dir.bytes.max(cached_or_measured(store, &r.path)).saturating_sub(freed);
                if left > limit {
                    out.freed += remove_whole(store, ctx, r, dry, background, &mut out);
                }
            }
            for r in rows.iter().filter(|r| r.dir.action == DELETE) {
                out.freed += remove_whole(store, ctx, r, dry, background, &mut out);
            }
        }
        Mode::Pressure => {
            let Some((free, total)) = free_now() else { return out };
            let line = line_of(total);
            if total == 0 || free >= line {
                return out;
            }
            let goal = target_free(line, &rows.iter().map(|r| (*r).clone()).collect::<Vec<_>>());
            let floor = cfg.issue_hours as i64 * HOUR_MS;
            let mut candidates: Vec<&&Row> = rows
                .iter()
                .filter(|r| {
                    !r.dir.live
                        && !r.dir.needs_user
                        && r.dir.owner != OWNER_LINK
                        && r.dir.owner != OWNER_KEPT
                        && ctx.now - r.dir.last_used >= floor
                })
                .collect();
            candidates.sort_by_key(|r| {
                std::cmp::Reverse(if r.dir.sized {
                    r.dir.bytes
                } else {
                    cached_or_measured(store, &r.path)
                })
            });
            let mut have = free;
            for r in candidates {
                if have >= goal {
                    break;
                }
                let mut row = (**r).clone();
                if row.dir.action != DELETE {
                    row.dir.reason = format!(
                        "disk pressure: {} free under {}, {}",
                        gb_text(free),
                        gb_text(line),
                        row.dir.reason
                    );
                } else {
                    row.dir.reason = format!("disk pressure: {}", row.dir.reason);
                }
                let freed = remove_whole(store, ctx, &row, dry, background, &mut out);
                out.freed += freed;
                have += freed;
            }
        }
    }
    out
}

pub fn auto_mode(cfg: &Config, free: Option<(u64, u64)>) -> Mode {
    let low = free.is_some_and(|(free, total)| is_low(free, total));
    if cfg.auto == "always" && !low { Mode::Policy } else { Mode::Pressure }
}

pub fn log_line(r: &DiskRemoval) -> String {
    format!("deleted build dir {}, {}, {}", r.path, gb_text(r.bytes), r.reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentbench_core::{IssuePatch, IssueState, NewIssue};

    const DAY: i64 = 24 * HOUR_MS;

    struct Rig {
        _dir: tempfile::TempDir,
        root: PathBuf,
        proc: PathBuf,
        store: Store,
        project: Project,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cargo-target");
        let proc = dir.path().join("proc");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&proc).unwrap();
        let repo = dir.path().join("demo");
        crate::git::testing::repo(&repo);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &repo, None, false).unwrap();
        store.set_setting(crate::target_dirs::ROOT_SETTING, &root.to_string_lossy()).unwrap();
        Rig { _dir: dir, root, proc, store, project }
    }

    fn build(root: &Path, name: &str, kb: usize) -> PathBuf {
        let p = root.join(name);
        std::fs::create_dir_all(p.join("debug/deps")).unwrap();
        std::fs::create_dir_all(p.join("debug/incremental")).unwrap();
        std::fs::write(p.join("debug/deps/lib.rlib"), vec![7u8; kb * 1024]).unwrap();
        p
    }

    fn ctx(r: &Rig, later: i64) -> Ctx {
        Ctx { root: r.root.clone(), proc: r.proc.clone(), now: crate::store::now() + later }
    }

    fn done_issue(r: &Rig) -> i64 {
        let i = r
            .store
            .add_issue(&NewIssue {
                project_id: r.project.id,
                title: "x".into(),
                ..Default::default()
            })
            .unwrap();
        r.store
            .update_issue(i.id, &IssuePatch { state: Some(IssueState::Done), ..Default::default() })
            .unwrap()
            .id
    }

    fn holding(r: &Rig, pid: u32, dir: &Path) {
        let d = r.proc.join(pid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("environ"),
            format!("CARGO_TARGET_DIR={}", dir.display()).replace(' ', "\0"),
        )
        .unwrap();
    }

    fn run(r: &Rig, later: i64, mode: Mode, dry: bool, free: Option<(u64, u64)>) -> DiskSweep {
        sweep(&r.store, &ctx(r, later), &config(&r.store), &move || free, mode, dry, false)
    }

    fn action<'a>(rows: &'a [Row], name: &str) -> &'a DiskDir {
        &rows.iter().find(|x| x.dir.name == name).unwrap().dir
    }

    fn session(r: &Rig, issue: Option<i64>, status: SessionStatus) {
        let main = r.store.main_worktree(r.project.id).unwrap();
        let s = r.store.add_session(main.id, "echo", "w", None, issue).unwrap();
        r.store.set_status(s.id, status).unwrap();
    }

    #[test]
    fn cleanup_runs_by_itself_without_disk_pressure_after_two_days() {
        let r = rig();
        let cfg = config(&r.store);
        assert_eq!((cfg.auto.as_str(), cfg.idle_days), ("always", 2));
    }

    #[test]
    fn a_merge_gate_dir_over_the_cap_is_deleted_before_a_run() {
        let r = rig();
        let dir = build(&r.root, "demo-merge", 4);
        let cap = DEFAULT_MERGE_MAX_GB * GB;
        assert_eq!(cap_merge_dir(&r.store, &ctx(&r, 0), &dir, &|_| cap), None);
        holding(&r, 7, &dir);
        assert_eq!(cap_merge_dir(&r.store, &ctx(&r, 0), &dir, &|_| cap + 1), None);
        std::fs::remove_dir_all(r.proc.join("7")).unwrap();
        r.store.set_setting(MERGE_MAX_GB, "0").unwrap();
        assert_eq!(cap_merge_dir(&r.store, &ctx(&r, 0), &dir, &|_| cap + 1), None);
        r.store.set_setting(MERGE_MAX_GB, "1").unwrap();
        let gone = cap_merge_dir(&r.store, &ctx(&r, 0), &dir, &|_| GB + 1).unwrap();
        assert!(gone.reason.contains("merge gate cap"), "{}", gone.reason);
        assert!(!dir.exists());
    }

    #[test]
    fn low_disk_still_takes_the_pressure_order() {
        let cfg = config(&rig().store);
        assert_eq!(auto_mode(&cfg, Some((50, 100))), Mode::Policy);
        assert_eq!(auto_mode(&cfg, None), Mode::Policy);
        assert_eq!(auto_mode(&cfg, Some((5, 100))), Mode::Pressure);
        let only = Config { auto: "pressure".into(), ..cfg };
        assert_eq!(auto_mode(&only, Some((50, 100))), Mode::Pressure);
    }

    #[test]
    fn a_merge_gate_dir_has_its_own_owner_and_goes_when_unused() {
        let r = rig();
        build(&r.root, "demo-merge", 4);
        let fresh = plan(&r.store, &ctx(&r, HOUR_MS), &config(&r.store));
        assert_eq!(action(&fresh, "demo-merge").owner, "merge gate");
        assert_eq!(action(&fresh, "demo-merge").action, KEEP);
        let old = plan(&r.store, &ctx(&r, 3 * DAY), &config(&r.store));
        assert_eq!(action(&old, "demo-merge").action, DELETE);
    }

    #[test]
    fn a_done_issue_with_only_idle_sessions_frees_its_dir() {
        let r = rig();
        let id = done_issue(&r);
        session(&r, Some(id), SessionStatus::Idle);
        build(&r.root, &format!("demo-{id}"), 4);
        let rows = plan(&r.store, &ctx(&r, 7 * HOUR_MS), &config(&r.store));
        let row = action(&rows, &format!("demo-{id}"));
        assert_eq!(row.action, DELETE, "{}", row.reason);
    }

    #[test]
    fn any_dir_untouched_for_two_days_that_nothing_uses_goes() {
        let r = rig();
        let open = r
            .store
            .add_issue(&NewIssue { project_id: r.project.id, title: "o".into(), ..Default::default() })
            .unwrap()
            .id;
        session(&r, Some(open), SessionStatus::Idle);
        session(&r, None, SessionStatus::Running);
        let names = ["demo".to_string(), format!("demo-{open}"), "sup-ab".into(), "demo-verify-3".into()];
        for n in &names {
            build(&r.root, n, 4);
        }
        let rows = plan(&r.store, &ctx(&r, 2 * DAY + HOUR_MS), &config(&r.store));
        for n in &names {
            let row = action(&rows, n);
            assert_eq!(row.action, DELETE, "{n}: {}", row.reason);
        }
    }

    #[test]
    fn caches_and_toolchains_are_never_deleted() {
        let r = rig();
        let names = [".sccache", "sccache", "tools", "ffmpeg-webos-7.1"];
        for n in names {
            build(&r.root, n, 4);
        }
        let rows = plan(&r.store, &ctx(&r, 30 * DAY), &config(&r.store));
        for n in names {
            let row = action(&rows, n);
            assert_eq!(row.action, KEEP, "{n}: {}", row.reason);
            assert!(row.reason.contains("never deleted"), "{}", row.reason);
        }
        for mode in [Mode::Policy, Mode::Pressure] {
            let out = run(&r, 30 * DAY, mode, false, Some((1, 1000)));
            assert!(out.removed.is_empty(), "{:?}", out.removed);
        }
    }

    #[test]
    fn the_policy_keeps_fresh_and_live_dirs_and_marks_the_idle_ones() {
        let r = rig();
        let id = done_issue(&r);
        build(&r.root, &format!("demo-{id}"), 4);
        build(&r.root, "demo", 4);
        build(&r.root, "zz-hand", 4);
        let held = build(&r.root, "zz-held", 4);
        holding(&r, 99, &held);
        let cfg = config(&r.store);
        let fresh = plan(&r.store, &ctx(&r, 0), &cfg);
        assert!(
            fresh.iter().all(|x| x.dir.action == KEEP),
            "{:?}",
            fresh.iter().map(|x| (&x.dir.name, &x.dir.reason)).collect::<Vec<_>>()
        );
        let later = plan(&r.store, &ctx(&r, 30 * HOUR_MS), &cfg);
        assert_eq!(action(&later, &format!("demo-{id}")).action, DELETE);
        assert_eq!(action(&later, "zz-hand").action, DELETE);
        assert_eq!(action(&later, "demo").action, KEEP, "shared dir waits for the idle days");
        assert!(action(&later, "zz-held").live && action(&later, "zz-held").action == KEEP);
        let week = plan(&r.store, &ctx(&r, 5 * DAY), &cfg);
        assert_eq!(action(&week, "demo").action, DELETE);
        assert!(
            action(&week, "demo").reason.contains("project shared"),
            "{}",
            action(&week, "demo").reason
        );
        assert!(action(&week, "zz-held").live);
    }

    #[test]
    fn an_issue_dir_is_kept_by_a_running_session_and_for_two_days_by_an_unmerged_worktree() {
        let r = rig();
        let i = r
            .store
            .add_issue(&NewIssue {
                project_id: r.project.id,
                title: "x".into(),
                ..Default::default()
            })
            .unwrap();
        r.store
            .update_issue(i.id, &IssuePatch { state: Some(IssueState::Done), ..Default::default() })
            .unwrap();
        let tree = crate::projects::add_worktree(
            &r.store,
            r.project.id,
            &format!("issue-{}-work", i.id),
            None,
        )
        .unwrap();
        let committed = std::process::Command::new("git")
            .args([
                "-C",
                &tree.path,
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "work",
            ])
            .status()
            .unwrap();
        assert!(committed.success());
        let s = r.store.add_session(tree.id, "echo", "w", None, Some(i.id)).unwrap();
        r.store.set_status(s.id, SessionStatus::Running).unwrap();
        build(&r.root, &format!("demo-{}", i.id), 4);
        let rows = plan(&r.store, &ctx(&r, 30 * DAY), &config(&r.store));
        let row = action(&rows, &format!("demo-{}", i.id));
        assert_eq!(row.action, KEEP, "{}", row.reason);
        assert!(row.live);
        r.store.set_status(s.id, SessionStatus::Stopped).unwrap();
        let rows = plan(&r.store, &ctx(&r, 30 * HOUR_MS), &config(&r.store));
        assert_eq!(
            action(&rows, &format!("demo-{}", i.id)).action,
            KEEP,
            "the branch is not merged"
        );
        let rows = plan(&r.store, &ctx(&r, 3 * DAY), &config(&r.store));
        assert_eq!(action(&rows, &format!("demo-{}", i.id)).action, DELETE);
    }

    #[test]
    fn a_closed_session_on_a_merged_branch_frees_its_issue_dir() {
        let r = rig();
        let id = done_issue(&r);
        let tree = crate::projects::add_worktree(
            &r.store,
            r.project.id,
            &format!("issue-{id}-merged"),
            None,
        )
        .unwrap();
        let s = r.store.add_session(tree.id, "echo", "w", None, Some(id)).unwrap();
        r.store.set_status(s.id, SessionStatus::Stopped).unwrap();
        build(&r.root, &format!("demo-{id}"), 4);
        let rows = plan(&r.store, &ctx(&r, 30 * HOUR_MS), &config(&r.store));
        let row = action(&rows, &format!("demo-{id}"));
        assert_eq!(row.action, DELETE, "{}", row.reason);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_and_a_non_child_path_are_never_touched() {
        let r = rig();
        let outside = r._dir.path().join("outside");
        std::fs::create_dir_all(outside.join("debug")).unwrap();
        std::os::unix::fs::symlink(&outside, r.root.join("zz-link")).unwrap();
        build(&r.root, "zz-old", 4);
        let rows = plan(&r.store, &ctx(&r, 90 * DAY), &config(&r.store));
        assert_eq!(action(&rows, "zz-link").action, KEEP);
        assert_eq!(action(&rows, "zz-link").owner, OWNER_LINK);
        let out = run(&r, 90 * DAY, Mode::Pressure, false, Some((1, 100)));
        assert!(outside.join("debug").exists() && r.root.join("zz-link").is_symlink());
        assert!(out.removed.iter().all(|x| !x.path.contains("zz-link")));
        let nested = r.root.join("zz-nest/debug");
        build(&r.root, "zz-nest", 4);
        let stray = Row {
            dir: DiskDir {
                name: "debug".into(),
                path: nested.to_string_lossy().into_owned(),
                action: DELETE.into(),
                ..Default::default()
            },
            path: nested.clone(),
        };
        let mut o = DiskSweep::default();
        assert_eq!(remove_whole(&r.store, &ctx(&r, 0), &stray, false, false, &mut o), 0);
        assert!(nested.exists() && o.failed.len() == 1);
        let outside_row = Row {
            dir: DiskDir {
                name: "outside".into(),
                path: outside.to_string_lossy().into_owned(),
                action: DELETE.into(),
                ..Default::default()
            },
            path: outside.clone(),
        };
        let mut o = DiskSweep::default();
        remove_whole(&r.store, &ctx(&r, 0), &outside_row, false, false, &mut o);
        assert!(outside.exists());
    }

    #[test]
    fn a_root_that_is_too_shallow_is_refused() {
        let r = rig();
        let shallow = Ctx { root: PathBuf::from("/"), proc: r.proc.clone(), now: 0 };
        assert!(plan(&r.store, &shallow, &config(&r.store)).is_empty());
        let home = Ctx { root: crate::home(), proc: r.proc.clone(), now: 0 };
        assert!(plan(&r.store, &home, &config(&r.store)).is_empty());
    }

    #[test]
    fn a_held_dir_is_skipped_even_when_old() {
        let r = rig();
        let held = build(&r.root, "zz-held", 4);
        holding(&r, 7, &held);
        let out = run(&r, 90 * DAY, Mode::Policy, false, None);
        assert!(out.removed.is_empty() && held.exists());
        let out = run(&r, 90 * DAY, Mode::Pressure, false, Some((1, 100)));
        assert!(out.removed.is_empty() && held.exists());
    }

    #[test]
    fn a_dry_run_deletes_nothing_and_says_why() {
        let r = rig();
        let old = build(&r.root, "zz-old", 4);
        let out = run(&r, 30 * HOUR_MS, Mode::Policy, true, None);
        assert!(old.exists());
        assert_eq!(out.removed.len(), 1);
        assert!(
            out.removed[0].dry_run && out.removed[0].reason.contains("idle"),
            "{:?}",
            out.removed
        );
        assert!(r.store.disk_removals(10).unwrap().is_empty());
        assert!(
            !r.root
                .read_dir()
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(TRASH))
        );
    }

    #[test]
    fn a_real_sweep_trashes_then_removes_and_logs_each_removal() {
        let r = rig();
        let old = build(&r.root, "zz-old", 64);
        let fresh = build(&r.root, "zz-fresh", 4);
        let out = run(&r, 30 * HOUR_MS, Mode::Policy, false, None);
        assert!(!old.exists() && fresh.exists() == (30 * HOUR_MS < 24 * HOUR_MS));
        let rows = r.store.disk_removals(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter().all(|x| !x.1 && x.0.bytes >= 4 * 1024 && x.0.reason.contains("idle")),
            "{rows:?}"
        );
        assert_eq!(out.removed.len(), 2);
        assert!(
            !r.root
                .read_dir()
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(TRASH))
        );
    }

    #[test]
    fn a_leftover_trash_dir_is_finished_off() {
        let r = rig();
        let t = build(&r.root, &format!("{TRASH}5-zz-old"), 4);
        run(&r, 0, Mode::Policy, false, None);
        assert!(!t.exists());
    }

    #[test]
    fn pressure_deletes_the_largest_idle_first_and_stops_once_the_line_and_one_rebuild_fit() {
        let r = rig();
        let small = build(&r.root, "zz-small", 8);
        let big = build(&r.root, "zz-big", 512);
        let mid = build(&r.root, "zz-mid", 64);
        let shared = build(&r.root, "demo", 128);
        let c = ctx(&r, 7 * HOUR_MS);
        for p in [&small, &big, &mid, &shared] {
            r.store.set_disk_size(&p.to_string_lossy(), size(p), c.now).unwrap();
        }
        let total = 100 * 1024 * 1024u64;
        let line = line_of(total);
        let free = line - 1;
        let out = run(&r, 7 * HOUR_MS, Mode::Pressure, false, Some((free, total)));
        let order: Vec<&str> =
            out.removed.iter().map(|x| std::path::Path::new(&x.path).file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(order.first(), Some(&"zz-big"), "{order:?}");
        assert!(!big.exists());
        assert!(order.len() < 4, "stopped once there was room: {order:?}");
        assert!(out.removed.iter().all(|x| x.reason.starts_with("disk pressure")));
    }

    #[test]
    fn the_sweep_stops_once_the_condition_clears() {
        let r = rig();
        build(&r.root, "zz-a", 8);
        let out = run(&r, 7 * HOUR_MS, Mode::Pressure, false, Some((60, 100)));
        assert!(out.removed.is_empty(), "plenty of room, nothing goes under pressure mode");
        assert!(r.root.join("zz-a").exists());
        let fresh = build(&r.root, "zz-fresh", 8);
        let out = run(&r, HOUR_MS, Mode::Pressure, false, Some((1, 100)));
        assert!(
            out.removed.is_empty() && fresh.exists(),
            "a directory touched an hour ago survives even under pressure"
        );
    }

    #[test]
    fn a_shared_dir_over_the_cap_but_recently_used_is_trimmed_not_deleted() {
        let r = rig();
        let shared = build(&r.root, "demo", 8);
        std::fs::create_dir_all(shared.join("debug/incremental/crate-abc")).unwrap();
        std::fs::write(shared.join("debug/incremental/crate-abc/data"), vec![1u8; 64 * 1024])
            .unwrap();
        r.store.set_setting(MAX_GB, "1").unwrap();
        let c = ctx(&r, 0);
        r.store
            .set_disk_size(&shared.to_string_lossy(), 2 * 1024 * 1024 * 1024, c.now + 1)
            .unwrap();
        let rows = plan(&r.store, &c, &config(&r.store));
        assert_eq!(action(&rows, "demo").action, TRIM);
        let out = sweep(
            &r.store,
            &ctx(&r, 4 * DAY),
            &config(&r.store),
            &|| None,
            Mode::Policy,
            true,
            false,
        );
        assert!(shared.join("debug/incremental/crate-abc/data").exists());
        let _ = out;
    }

    #[test]
    fn the_size_cache_never_blocks_the_caller() {
        let r = rig();
        let p = build(&r.root, "zz-slow", 4);
        let gate = Arc::new(std::sync::Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = gate.clone();
        let sizer = Sizer::with(Arc::new(move |_: &Path| {
            let _wait = g.lock().unwrap();
            1234
        }));
        let first = report(&r.store, &ctx(&r, 0), &sizer);
        let second = report(&r.store, &ctx(&r, 0), &sizer);
        assert!(first.dirs.iter().all(|d| !d.sized) && second.dirs.iter().all(|d| !d.sized));
        drop(held);
        for _ in agent_core::testing::polls() {
            if sizer.idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let cached = r.store.disk_sizes().unwrap();
        assert_eq!(cached.get(&p.to_string_lossy().into_owned()).map(|x| x.0), Some(1234));
    }

    #[test]
    fn a_slow_size_is_measured_once_for_the_sweep_not_per_row() {
        let r = rig();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = calls.clone();
        let sizer = Sizer::with(Arc::new(move |_: &Path| {
            c.fetch_add(1, Ordering::SeqCst);
            10
        }));
        build(&r.root, "zz-a", 1);
        build(&r.root, "zz-b", 1);
        report(&r.store, &ctx(&r, 0), &sizer);
        for _ in agent_core::testing::polls() {
            if sizer.idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn needs_the_user_lists_the_exact_sudo_command() {
        let rows = vec![Row {
            dir: DiskDir { path: "/r/x".into(), needs_user: true, ..Default::default() },
            path: PathBuf::from("/r/x"),
        }];
        assert_eq!(needs_user_commands(&rows), vec!["sudo rm -rf /r/x".to_string()]);
    }
}
