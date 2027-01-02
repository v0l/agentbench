use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub struct Tree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
    pub locked: bool,
}

static PROGRAM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn resolve_program() -> PathBuf {
    if let Some(p) = std::env::var_os("AGENTBENCH_GIT").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let exe = if cfg!(windows) { "git.exe" } else { "git" };
    let found = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|d| d.join(exe))
        .find(|p| p.is_file());
    found.unwrap_or_else(|| PathBuf::from("git"))
}

pub fn program() -> &'static Path {
    PROGRAM.get_or_init(resolve_program)
}

static SPAWNS: std::sync::Mutex<Option<std::collections::BTreeMap<String, u64>>> =
    std::sync::Mutex::new(None);
static SPAWN_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn count_spawn(dir: &Path, args: &[&str]) {
    SPAWN_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sub = args.iter().find(|a| !a.starts_with('-') && !a.contains('=')).copied().unwrap_or("");
    let key = format!("{sub} {}", dir.display());
    let mut map = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
    *map.get_or_insert_with(Default::default).entry(key).or_default() += 1;
}

pub fn spawn_total() -> u64 {
    SPAWN_TOTAL.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn spawns_under(root: &Path) -> u64 {
    let map = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
    let root = root.to_string_lossy();
    map.iter()
        .flatten()
        .filter(|(k, _)| k.split_once(' ').is_some_and(|(_, d)| d.starts_with(root.as_ref())))
        .map(|(_, n)| *n)
        .sum()
}

pub fn spawn_counts() -> Vec<(String, u64)> {
    let map = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows: Vec<(String, u64)> = map.iter().flatten().map(|(k, v)| (k.clone(), *v)).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    rows
}

pub fn std_command() -> Command {
    Command::new(program())
}

fn command(dir: &Path, sign: bool) -> Command {
    let mut c = std_command();
    c.arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .arg("-c")
        .arg(format!("commit.gpgsign={sign}"))
        .args(["-c", "tag.gpgsign=false"])
        .env("GPG_TTY", "")
        .env("GIT_TERMINAL_PROMPT", "0");
    c
}

pub fn gpg_key_cached() -> bool {
    let program = std::env::var("AGENTBENCH_GPG_CONNECT_AGENT")
        .unwrap_or_else(|_| "gpg-connect-agent".into());
    let Ok(out) = Command::new(program).args(["--no-autostart", "keyinfo --list", "/bye"]).output()
    else {
        return false;
    };
    cached_in_keyinfo(&String::from_utf8_lossy(&out.stdout))
}

fn cached_in_keyinfo(text: &str) -> bool {
    text.lines().any(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        f.len() > 6 && f[0] == "S" && f[1] == "KEYINFO" && f[6] == "1"
    })
}

pub fn signing_for(sign_commits: bool) -> bool {
    if !sign_commits {
        return false;
    }
    if gpg_key_cached() {
        return true;
    }
    tracing::warn!("sign_commits is on but no gpg key is cached in the agent; committing unsigned");
    false
}

pub fn run_pub(dir: &Path, args: &[&str]) -> Result<String, String> {
    git(dir, args)
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    if let Some(host) = crate::node_git::remote(dir) {
        return crate::node_git::run_text(&host, dir, args);
    }
    count_spawn(dir, args);
    let out =
        command(dir, false).args(args).output().map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("git {} failed", args.join(" ")) } else { err })
    }
}

pub fn native_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) { text.replace('/', "\\") } else { text.into_owned() }
}

pub fn parse_worktrees(porcelain: &str) -> Vec<Tree> {
    let mut trees = Vec::new();
    let mut current: Option<Tree> = None;
    for line in porcelain.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            trees.extend(current.take());
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "worktree" => {
                trees.extend(current.take());
                current = Some(Tree {
                    path: PathBuf::from(native_path(Path::new(value))),
                    head: None,
                    branch: None,
                    bare: false,
                    locked: false,
                });
            }
            "HEAD" => {
                if let Some(t) = &mut current {
                    t.head = Some(value.to_string());
                }
            }
            "branch" => {
                if let Some(t) = &mut current {
                    t.branch = Some(value.strip_prefix("refs/heads/").unwrap_or(value).to_string());
                }
            }
            "bare" => {
                if let Some(t) = &mut current {
                    t.bare = true;
                }
            }
            "locked" => {
                if let Some(t) = &mut current {
                    t.locked = true;
                }
            }
            _ => {}
        }
    }
    trees
}

type TreeCache = std::collections::HashMap<PathBuf, (crate::gitfs::Stamp, Vec<Tree>)>;

static TREES: std::sync::Mutex<Option<TreeCache>> = std::sync::Mutex::new(None);

pub fn worktrees(dir: &Path) -> Result<Vec<Tree>, String> {
    let stamp = if crate::node_git::remote(dir).is_some() {
        None
    } else {
        crate::gitfs::worktree_stamp(dir)
    };
    if let Some(stamp) = &stamp {
        let cache = TREES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, trees)) = cache.as_ref().and_then(|c| c.get(dir))
            && seen == stamp
        {
            return Ok(trees.clone());
        }
    }
    let trees = parse_worktrees(&git(dir, &["worktree", "list", "--porcelain"])?);
    if let Some(stamp) = stamp {
        TREES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(dir.to_path_buf(), (stamp, trees.clone()));
    }
    Ok(trees)
}

pub fn main_worktree(dir: &Path) -> Result<Tree, String> {
    let trees = worktrees(dir)?;
    trees
        .into_iter()
        .find(|t| !t.bare)
        .ok_or_else(|| format!("{} has no checked out worktree", dir.display()))
}

/// Make `dir` a repository with one empty commit, so worktrees can branch off it.
pub fn init(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    git(dir, &["init", "-q", "-b", "main"])?;
    let commit = ["commit", "-q", "--allow-empty", "-m", "Initial commit"];
    if git(dir, &commit).is_err() {
        // No git identity configured on this machine.
        let mut args = vec![
            "-c",
            "user.name=agentbench",
            "-c",
            "user.email=agentbench@localhost",
            "-c",
            "commit.gpgsign=false",
        ];
        args.extend(commit);
        git(dir, &args)?;
    }
    Ok(())
}

pub fn toplevel(dir: &Path) -> Result<PathBuf, String> {
    git(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

pub fn remote_url(dir: &Path) -> Option<String> {
    url_of(dir, "origin")
}

pub fn url_of(dir: &Path, remote: &str) -> Option<String> {
    git(dir, &["remote", "get-url", remote]).ok().filter(|u| !u.is_empty())
}

pub fn repo_name(main: &Path, remote: Option<&str>) -> String {
    let from_remote = remote.and_then(|r| {
        let tail = r.trim_end_matches('/').trim_end_matches(".git");
        tail.rsplit(['/', ':']).next().filter(|s| !s.is_empty()).map(str::to_string)
    });
    from_remote.unwrap_or_else(|| {
        main.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into())
    })
}

pub fn sibling_path(main: &Path, branch: &str) -> PathBuf {
    let base = main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("repo".into());
    let leaf = format!("{base}-{}", branch.replace('/', "-"));
    main.parent().unwrap_or(main).join(".worktrees").join(base).join(leaf)
}

pub fn branch_exists(dir: &Path, branch: &str) -> bool {
    if crate::node_git::remote(dir).is_none()
        && crate::gitfs::git_dir(dir).is_some()
    {
        return crate::gitfs::branch_sha(dir, branch).is_some();
    }
    git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok()
}

pub fn start_base(main: &Path, configured: Option<&str>, asked: Option<&str>) -> Option<String> {
    if let Some(asked) = asked.map(str::trim).filter(|a| !a.is_empty()) {
        return Some(asked.to_string());
    }
    default_branch(main, configured).filter(|b| branch_exists(main, b))
}

pub fn base_label(main: &Path, base: &str) -> String {
    let sha = git(main, &["rev-parse", "--short=8", "--verify", &format!("{base}^{{commit}}")]).unwrap_or_default();
    if sha.is_empty() { base.to_string() } else { format!("{base} @ {sha}") }
}

pub fn add_worktree(main: &Path, branch: &str, base: Option<&str>) -> Result<PathBuf, String> {
    add_worktree_on(main, branch, None, base)
}

pub fn add_worktree_on(main: &Path, branch: &str, configured: Option<&str>, base: Option<&str>) -> Result<PathBuf, String> {
    let default = start_base(main, configured, base);
    let base = default.as_deref();
    let path = sibling_path(main, branch);
    if path.exists() {
        reuse_or_clear(main, branch, &path)?;
        if path.exists() {
            return Ok(path);
        }
    }
    create_worktree(main, branch, base, &path)?;
    Ok(path)
}

pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

fn reuse_or_clear(main: &Path, branch: &str, path: &Path) -> Result<(), String> {
    let registered = worktrees(main)?
        .iter()
        .any(|t| same_dir(&t.path, path) && t.branch.as_deref() == Some(branch));
    if !registered {
        return Err(format!("{} already exists", path.display()));
    }
    if is_dirty(path)? {
        return Err(format!("{} has uncommitted changes", path.display()));
    }
    if landed(main, branch, None) {
        let tip = branch_tip(main, branch).ok_or_else(|| format!("branch {branch} has no tip"))?;
        remove_worktree(main, path, false)?;
        drop_branch_at(main, branch, &tip)?;
    }
    Ok(())
}

fn create_worktree(
    main: &Path,
    branch: &str,
    base: Option<&str>,
    path: &Path,
) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let target = path.to_string_lossy().into_owned();
    if branch_exists(main, branch) {
        git(main, &["worktree", "add", &target, branch])?;
    } else {
        let mut args = vec!["worktree", "add", "-b", branch, &target];
        if let Some(base) = base {
            args.push(base);
        }
        git(main, &args)?;
    }
    Ok(())
}

pub const NOT_REMOVED_NOTE: &str = "AGENTBENCH-NOT-REMOVED.txt";

pub fn remove_worktree(main: &Path, path: &Path, force: bool) -> Result<(), String> {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let removed = delete_worktree(main, path, force);
    if removed.is_ok() || path.join(NOT_REMOVED_NOTE).exists() {
        agent_core::leftovers::stop_in_dir(&real);
    }
    removed
}

fn delete_worktree(main: &Path, path: &Path, force: bool) -> Result<(), String> {
    let target = path.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&target);
    let Err(e) = git(main, &args) else { return Ok(()) };
    let still_listed = worktrees(main).is_ok_and(|ts| ts.iter().any(|t| same_path(&t.path, path)));
    if !path.exists() || still_listed {
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(path);
    let _ = std::fs::remove_file(path.join(".git"));
    let _ = git(main, &["worktree", "prune"]);
    if !path.exists() {
        return Ok(());
    }
    let left = leftover_files(path, 20);
    let note = format!(
        "agentbench removed this git worktree, but these files could not be deleted by {}, so the folder is not a checkout any more. Delete it by hand, for example with sudo rm -rf {}\n\n{}\n",
        std::env::var("USER").unwrap_or_else(|_| "this user".into()),
        path.display(),
        left.join("\n")
    );
    let _ = std::fs::write(path.join(NOT_REMOVED_NOTE), note);
    Err(format!(
        "{} was half removed: these files could not be deleted ({}); a note is left in {}",
        path.display(),
        left.join(", "),
        NOT_REMOVED_NOTE
    ))
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

fn leftover_files(dir: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            out.push(d.strip_prefix(dir).unwrap_or(&d).display().to_string());
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if p.file_name().is_none_or(|n| n != NOT_REMOVED_NOTE) {
                out.push(p.strip_prefix(dir).unwrap_or(&p).display().to_string());
            }
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

pub fn drop_branch(main: &Path, branch: &str) -> Result<(), String> {
    git(main, &["branch", "-D", branch]).map(|_| ())
}

pub fn drop_branch_at(main: &Path, branch: &str, sha: &str) -> Result<(), String> {
    let backup = format!("refs/agentbench/kept/{sha}");
    git(main, &["update-ref", &backup, sha])?;
    git(main, &["update-ref", "-d", &format!("refs/heads/{branch}"), sha])
        .inspect_err(|_| { let _ = git(main, &["update-ref", "-d", &backup]); })
        .map(|_| ())
}

type AncestorCache =
    std::collections::HashMap<(PathBuf, String, String), ((Option<String>, Option<String>), bool)>;

static ANCESTOR: std::sync::Mutex<Option<AncestorCache>> = std::sync::Mutex::new(None);

fn default_tips(main: &Path, default: &str) -> (Option<String>, Option<String>) {
    let Some(gd) = crate::gitfs::git_dir(main) else { return (None, None) };
    let common = crate::gitfs::common_dir(&gd);
    let local = crate::gitfs::ref_sha(&common, &format!("refs/heads/{default}"));
    let remote = crate::gitfs::remote_names(&common)
        .first()
        .and_then(|r| crate::gitfs::ref_sha(&common, &format!("refs/remotes/{r}/{default}")));
    (local, remote)
}

pub fn merged_into_default(main: &Path, rev: &str, default: &str) -> bool {
    let tips = if crate::node_git::remote(main).is_some()
        || rev.len() < 40
        || !rev.bytes().all(|b| b.is_ascii_hexdigit())
    {
        None
    } else {
        Some(default_tips(main, default)).filter(|t| t.0.is_some())
    };
    let key = (main.to_path_buf(), rev.to_string(), default.to_string());
    if let Some(tips) = &tips {
        let cache = ANCESTOR.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, merged)) = cache.as_ref().and_then(|c| c.get(&key))
            && seen == tips
        {
            return *merged;
        }
    }
    let merged = merged_into_default_uncached(main, rev, default);
    if let Some(tips) = tips {
        ANCESTOR
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(key, (tips, merged));
    }
    merged
}

fn merged_into_default_uncached(main: &Path, rev: &str, default: &str) -> bool {
    let mut tips = vec![format!("refs/heads/{default}")];
    if let Some(remote) = push_remote(main) {
        let tracked = format!("refs/remotes/{remote}/{default}");
        if git(main, &["rev-parse", "--verify", "--quiet", &tracked]).is_ok() {
            tips.push(tracked);
        }
    }
    tips.iter().any(|t| git(main, &["merge-base", "--is-ancestor", rev, t]).is_ok()) || tips.iter().any(|t| same_work(main, rev, t))
}

fn same_work(main: &Path, rev: &str, tip: &str) -> bool {
    let Ok(base) = merge_base(main, tip, rev) else { return false };
    if git(main, &["diff", "--quiet", &base, tip]).is_ok() && git(main, &["diff", "--quiet", &base, rev]).is_err() {
        return false;
    }
    let plain = ["--no-color", "--no-ext-diff", "--no-textconv", "--no-renames"];
    let Ok(files) = git(main, &["diff", "--name-only", "-z", "--no-renames", &base, rev]) else { return false };
    let Some(file) = files.split('\0').find(|f| !f.is_empty()) else { return false };
    let range = format!("{tip}..{rev}");
    let linear = git(main, &["rev-list", "--count", "--merges", &range]).is_ok_and(|n| n.trim() == "0");
    if linear && same_patch(main, rev, tip) {
        return true;
    }
    let tree = git(main, &["rev-parse", &format!("{tip}^{{tree}}")]).unwrap_or_default();
    if !tree.is_empty() && git(main, &["merge-tree", "--write-tree", "--no-messages", tip, rev]).is_ok_and(|t| t.trim() == tree.trim()) {
        return true;
    }
    let whole = patch_ids(main, &[&["diff"], &plain[..], &[&base, rev]].concat());
    let since = format!("{base}..{tip}");
    let only = format!(":(literal){file}");
    let landed = patch_ids(main, &[&["log", "-p", "--full-diff", "--no-merges"], &plain[..], &[&since, "--", &only]].concat());
    whole.first().is_some_and(|id| landed.contains(id))
}

fn same_patch(main: &Path, rev: &str, tip: &str) -> bool {
    let Ok(base) = merge_base(main, tip, rev) else { return false };
    let plain = ["--no-color", "--no-ext-diff", "--no-textconv", "--no-renames"];
    let whole = patch_ids(main, &[&["diff"], &plain[..], &[&base, rev]].concat());
    let since = format!("{base}..{tip}");
    let landed = patch_ids(main, &[&["log", "-p", "--full-diff", "--no-merges"], &plain[..], &[&since]].concat());
    if whole.is_empty() || whole.iter().any(|id| !landed.contains(id)) {
        return false;
    }
    let rev_tree = git(main, &["rev-parse", &format!("{rev}^{{tree}}")]).unwrap_or_default();
    let tip_tree = git(main, &["rev-parse", &format!("{tip}^{{tree}}")]).unwrap_or_default();
    !rev_tree.is_empty() && !tip_tree.is_empty() && rev_tree == tip_tree
}

fn patch_ids(main: &Path, args: &[&str]) -> Vec<String> {
    use std::process::Stdio;
    count_spawn(main, args);
    let Ok(mut source) = command(main, false).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return Vec::new();
    };
    let ids = source.stdout.take().and_then(|out| command(main, false).args(["patch-id", "--stable"]).stdin(out).output().ok());
    let whole = source.wait().is_ok_and(|s| s.success());
    ids.filter(|_| whole)
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_whitespace().next().map(str::to_string)).collect())
        .unwrap_or_default()
}

pub fn resolve(main: &Path, rev: &str) -> Option<String> {
    if rev.len() >= 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(rev.to_string());
    }
    crate::gitfs::branch_sha(main, rev)
        .or_else(|| git(main, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn landed(main: &Path, rev: &str, configured: Option<&str>) -> bool {
    let Some(default) = default_branch(main, configured) else { return is_merged(main, rev) };
    rev == default || resolve(main, rev).is_some_and(|sha| merged_into_default(main, &sha, &default))
}

pub fn pushed(main: &Path, sha: &str, default: &str) -> bool {
    push_remote(main).is_none_or(|remote| git(main, &["merge-base", "--is-ancestor", sha, &format!("refs/remotes/{remote}/{default}")]).is_ok())
}

pub fn refs_under(main: &Path, prefix: &str) -> Result<Vec<(String, String)>, String> {
    if crate::node_git::remote(main).is_none() {
        let found = crate::gitfs::refs_under(main, prefix);
        if !found.is_empty() {
            return Ok(found.into_iter().collect());
        }
        if prefix != "refs/heads/" {
            return Ok(Vec::new());
        }
    }
    let out = git(main, &["for-each-ref", "--format=%(objectname) %(refname)", prefix])?;
    Ok(out.lines().filter_map(|l| l.split_once(' ')).filter_map(|(sha, name)| Some((name.strip_prefix(prefix)?.to_string(), sha.to_string()))).collect())
}

pub fn branches_with(main: &Path, sha: &str) -> Vec<String> {
    git(main, &["for-each-ref", "--format=%(refname:lstrip=2)", "--contains", sha, "refs/heads/"])
        .map(|o| o.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn has_commit(main: &Path, sha: &str) -> bool {
    git(main, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

pub fn keep_ref(main: &Path, name: &str, sha: &str) -> Result<(), String> {
    git(main, &["update-ref", name, sha]).map(|_| ())
}

pub fn delete_ref(main: &Path, name: &str) -> Result<(), String> {
    git(main, &["update-ref", "-d", name]).map(|_| ())
}

pub fn in_origin(main: &Path, rev: &str, default: &str, remote: Option<&str>) -> Option<String> {
    let remote = remote.map(str::to_string).or_else(|| push_remote(main))?;
    let _ = git(
        main,
        &[
            "fetch",
            "-q",
            &remote,
            &format!("+refs/heads/{default}:refs/remotes/{remote}/{default}"),
        ],
    );
    git(main, &["merge-base", "--is-ancestor", rev, &format!("refs/remotes/{remote}/{default}")])
        .ok()
        .map(|_| format!("{remote}/{default}"))
}

pub fn fast_forward(dir: &Path, to: &str) -> Result<(), String> {
    git(dir, &["merge", "-q", "--ff-only", to]).map(|_| ())
}

pub fn prune_worktrees(main: &Path) -> Result<(), String> {
    git(main, &["worktree", "prune"]).map(|_| ())
}

pub fn commits_ahead(main: &Path, rev: &str, default: &str) -> usize {
    let tip = crate::gitfs::branch_sha(main, default);
    let key = (main.to_path_buf(), rev.to_string(), default.to_string());
    let pinned = rev.len() >= 40
        && rev.bytes().all(|b| b.is_ascii_hexdigit())
        && crate::node_git::remote(main).is_none();
    if pinned && let Some(tip) = &tip {
        let cache = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, n)) = cache.as_ref().and_then(|c| c.get(&key))
            && seen == tip
        {
            return *n;
        }
    }
    let n = commits_ahead_uncached(main, rev, default);
    if pinned && let Some(tip) = tip {
        AHEAD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(key, (tip, n));
    }
    n
}

type AheadCache = std::collections::HashMap<(PathBuf, String, String), (String, usize)>;

static AHEAD: std::sync::Mutex<Option<AheadCache>> = std::sync::Mutex::new(None);

fn commits_ahead_uncached(main: &Path, rev: &str, default: &str) -> usize {
    git(main, &["rev-list", "--count", &format!("refs/heads/{default}..{rev}")])
        .ok()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

type StatusCache =
    std::collections::HashMap<PathBuf, (crate::gitfs::Stamp, (Vec<String>, Vec<String>))>;

static STATUS: std::sync::Mutex<Option<StatusCache>> = std::sync::Mutex::new(None);

fn parse_status(out: &str) -> (Vec<String>, Vec<String>) {
    let mut tracked = Vec::new();
    let mut untracked = Vec::new();
    for l in out.lines().filter(|l| l.len() > 3) {
        let file = l[3..].rsplit(" -> ").next().unwrap_or(&l[3..]).trim_matches('"').to_string();
        if l.starts_with("??") {
            untracked.push(file);
        } else {
            tracked.push(file);
        }
    }
    (tracked, untracked)
}

pub fn tracked_and_untracked_fresh(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    Ok(parse_status(&git(path, &["status", "--porcelain"])?))
}

pub fn tracked_and_untracked(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let stamp = if crate::node_git::remote(path).is_some() {
        None
    } else {
        crate::gitfs::status_stamp(path)
    };
    if let Some(stamp) = &stamp {
        let cache = STATUS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, found)) = cache.as_ref().and_then(|c| c.get(path))
            && seen == stamp
        {
            return Ok(found.clone());
        }
    }
    let found = tracked_and_untracked_fresh(path)?;
    if let Some(stamp) = stamp {
        STATUS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(path.to_path_buf(), (stamp, found.clone()));
    }
    Ok(found)
}

pub fn ignored_files(path: &Path) -> Result<Vec<String>, String> {
    let out = git(path, &["ls-files", "--others", "--ignored", "--exclude-standard", "-z"])?;
    Ok(out.split('\0').filter(|f| !f.is_empty()).map(|f| f.to_string()).collect())
}

pub fn current_branch(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).ok().filter(|b| b != "HEAD")
}

pub fn merge_branch(main: &Path, branch: &str) -> Result<(), String> {
    merge_branch_signing(main, branch, false)
}

pub fn merge_branch_signing(main: &Path, branch: &str, sign_commits: bool) -> Result<(), String> {
    let out = command(main, signing_for(sign_commits))
        .args(["merge", "--no-edit", branch])
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let _ = git(main, &["merge", "--abort"]);
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = text.trim();
    Err(if text.is_empty() {
        format!("git merge --no-edit {branch} failed")
    } else {
        text.to_string()
    })
}

pub fn default_branch(main: &Path, configured: Option<&str>) -> Option<String> {
    if let Some(b) = configured.filter(|b| !b.is_empty() && branch_exists(main, b)) {
        return Some(b.to_string());
    }
    let remote_head = if crate::node_git::remote(main).is_none() {
        crate::gitfs::origin_head(main)
    } else {
        git(main, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).ok().and_then(|h| h.strip_prefix("origin/").map(str::to_string))
    };
    if let Some(b) = remote_head
        && branch_exists(main, &b)
    {
        return Some(b);
    }
    for b in ["main", "master"] {
        if branch_exists(main, b) {
            return Some(b.to_string());
        }
    }
    current_branch(main)
}

pub struct TempTree {
    main: PathBuf,
    pub path: PathBuf,
}

impl TempTree {
    pub fn add(main: &Path, branch: &str) -> Result<TempTree, String> {
        TempTree::make(main, &[branch])
    }

    pub fn detached(main: &Path, rev: &str) -> Result<TempTree, String> {
        TempTree::make(main, &["--detach", rev])
    }

    fn make(main: &Path, what: &[&str]) -> Result<TempTree, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("agentbench-merge-{}-{nanos}-{seq}", std::process::id()));
        let path_text = path.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "add", path_text.as_str()];
        args.extend_from_slice(what);
        git(main, &args)?;
        Ok(TempTree { main: main.to_path_buf(), path })
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        if remove_worktree(&self.main, &self.path, true).is_err() {
            let _ = std::fs::remove_dir_all(&self.path);
            let _ = git(&self.main, &["worktree", "prune"]);
        }
    }
}

pub fn reset_hard(dir: &Path, rev: &str) -> Result<(), String> {
    git(dir, &["reset", "--hard", "-q", rev]).map(|_| ())
}

pub fn is_behind_rejection(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("non-fast-forward") || t.contains("(fetch first)") || t.contains("cannot lock ref")
}

pub fn is_protected_rejection(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("repository rule violations")
        || t.contains("protected branch")
        || t.contains("gh006")
        || t.contains("gh013")
}

pub fn open_pull_request(
    dir: &Path,
    branch: &str,
    base: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    let out = Command::new(std::env::var("AGENTBENCH_GH").unwrap_or_else(|_| "gh".into()))
        .current_dir(dir)
        .args(["pr", "create", "--head", branch, "--base", base, "--title", title, "--body", body])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run gh: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let url = |text: &str| {
        text.split_whitespace()
            .find(|w| w.starts_with("http://") || w.starts_with("https://"))
            .map(str::to_string)
    };
    if out.status.success() {
        return url(&stdout).ok_or_else(|| "gh pr create printed no URL".to_string());
    }
    if stderr.contains("already exists")
        && let Some(u) = url(&stderr)
    {
        return Ok(u);
    }
    Err(stderr.trim().to_string())
}

pub fn branch_tip(main: &Path, branch: &str) -> Option<String> {
    git(main, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).ok()
}

pub fn remote_branch_tip(main: &Path, remote: &str, branch: &str) -> Option<String> {
    let out = git(main, &["ls-remote", remote, &format!("refs/heads/{branch}")]).ok()?;
    out.split_whitespace().next().map(str::to_string)
}

pub fn log_one(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args).ok().map(|s| s.trim().to_string())
}

pub fn dirty_files(path: &Path, limit: usize) -> Vec<String> {
    git(path, &["status", "--short"])
        .map(|o| o.lines().take(limit).map(|l| l.trim().to_string()).collect())
        .unwrap_or_default()
}

pub fn added_conflict_markers(dir: &Path, range: &str) -> Result<Vec<String>, String> {
    let args = [
        "diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/",
        "-G^(<<<<<<<|>>>>>>>) ", range, "--",
    ];
    git(dir, &args).map(|diff| markers_in_diff(&diff))
}

fn markers_in_diff(diff: &str) -> Vec<String> {
    let (mut file, mut line, mut header) = ("", 0usize, true);
    let mut found = Vec::new();
    for l in diff.lines() {
        if l.starts_with("diff --git ") {
            header = true;
        } else if let Some(hunk) = l.strip_prefix("@@ ") {
            header = false;
            let start = hunk.split_whitespace().find_map(|w| w.strip_prefix('+'));
            line = start.and_then(|s| s.split(',').next()?.parse().ok()).unwrap_or(0);
        } else if header {
            if let Some(path) = l.strip_prefix("+++ ") {
                let path = path.trim_end_matches('\t').trim_matches('"');
                file = path.strip_prefix("b/").unwrap_or(path);
            }
        } else if let Some(added) = l.strip_prefix('+') {
            if is_conflict_marker(added) {
                found.push(format!("{file}:{line}"));
            }
            line += 1;
        }
    }
    found
}

fn is_conflict_marker(line: &str) -> bool {
    line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> ")
}

pub fn conflicts_with(main: &Path, branch: &str) -> Option<String> {
    let out = std_command()
        .arg("-C")
        .arg(main)
        .args(["merge-tree", "--write-tree", "--name-only", "--no-messages", "HEAD", branch])
        .output()
        .ok()?;
    match out.status.code() {
        Some(1) => {
            let text = String::from_utf8_lossy(&out.stdout);
            let files: Vec<&str> = text.lines().skip(1).filter(|l| !l.trim().is_empty()).collect();
            Some(files.join(", "))
        }
        _ => None,
    }
}

type MergedCache = std::collections::HashMap<(PathBuf, String), ((String, String), bool)>;

static MERGED: std::sync::Mutex<Option<MergedCache>> = std::sync::Mutex::new(None);

pub fn is_merged(main: &Path, branch: &str) -> bool {
    let key = if crate::node_git::remote(main).is_some() {
        None
    } else {
        crate::gitfs::branch_sha(main, branch).zip(crate::gitfs::head_sha(main))
    };
    let cache_key = (main.to_path_buf(), branch.to_string());
    if let Some(key) = &key {
        let cache = MERGED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, merged)) = cache.as_ref().and_then(|c| c.get(&cache_key))
            && seen == key
        {
            return *merged;
        }
    }
    let merged = git(main, &["merge-base", "--is-ancestor", branch, "HEAD"]).is_ok();
    if let Some(key) = key {
        MERGED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(cache_key, (key, merged));
    }
    merged
}

pub fn head(dir: &Path) -> Option<String> {
    if crate::node_git::remote(dir).is_none()
        && let Some(sha) = crate::gitfs::head_sha(dir)
    {
        return Some(sha);
    }
    git(dir, &["rev-parse", "HEAD"]).ok()
}

pub fn clone(remote: &str, dest: &Path) -> Result<(), String> {
    let parent = dest.parent().ok_or_else(|| format!("{} has no parent folder", dest.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let out = std_command()
        .arg("clone")
        .arg("-q")
        .arg("--")
        .arg(remote)
        .arg(dest)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn free_bytes(dir: &Path) -> Option<u64> {
    crate::target_dirs::free_space(dir).map(|(free, _)| free)
}

pub fn diff_patch(dir: &Path, base: &str, tip: &str) -> Result<String, String> {
    let mb = merge_base(dir, base, tip)?;
    git(dir, &["diff", "--no-color", "--no-ext-diff", "-U0", &format!("{mb}..{tip}")])
}

pub fn merge_base(dir: &Path, base: &str, tip: &str) -> Result<String, String> {
    Ok(git(dir, &["merge-base", base, tip])?.trim().to_string())
}

pub fn new_file_lines(dir: &Path, base: &str) -> Result<u64, String> {
    let out = git(dir, &["diff", "--numstat", "--diff-filter=A", &format!("{base}...HEAD")])?;
    Ok(out.lines().filter_map(|l| l.split('\t').next()?.parse::<u64>().ok()).sum())
}

pub fn diff_stat(dir: &Path, base: &str) -> Result<String, String> {
    git(dir, &["diff", "--stat", &format!("{base}...HEAD")])
}

pub fn remote_names(main: &Path) -> Vec<String> {
    git(main, &["remote"])
        .ok()
        .map(|r| r.lines().map(str::trim).filter(|r| !r.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn push_remote(main: &Path) -> Option<String> {
    let names = remote_names(main);
    names.iter().find(|r| **r == "origin").or(names.first()).map(|r| r.to_string())
}

pub fn push(main: &Path, remote: &str, branch: &str) -> Result<(), String> {
    git(main, &["push", remote, branch]).map(|_| ())
}

pub fn in_remote(main: &Path) -> bool {
    let Some(remote) = push_remote(main) else { return false };
    let Some(branch) = current_branch(main) else { return false };
    let _ = git(main, &["fetch", "-q", &remote]);
    git(main, &["merge-base", "--is-ancestor", "HEAD", &format!("{remote}/{branch}")]).is_ok()
}

pub fn is_dirty(path: &Path) -> Result<bool, String> {
    Ok(!git(path, &["status", "--porcelain"])?.is_empty())
}

pub fn status_entries(path: &Path) -> Vec<(String, String)> {
    git(path, &["status", "--porcelain", "-uall"])
        .map(|o| {
            o.lines()
                .filter(|l| l.len() > 3)
                .map(|l| {
                    let rest = &l[3..];
                    let file = rest.rsplit(" -> ").next().unwrap_or(rest).trim_matches('"');
                    (l[..2].to_string(), file.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn oneline_log(dir: &Path, count: usize, from: Option<&str>) -> Result<String, String> {
    let mut args = vec!["log".to_string(), "--oneline".to_string(), format!("-{}", count.max(1))];
    if let Some(from) = from.filter(|b| !b.trim().is_empty()) {
        args.push(format!("{from}..HEAD"));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git(dir, &refs)
}

pub fn stash_count(main: &Path) -> usize {
    git(main, &["stash", "list"]).map(|o| o.lines().count()).unwrap_or(0)
}

pub fn operation_in_progress(main: &Path) -> Option<&'static str> {
    let has = |name: &str| {
        git(main, &["rev-parse", "--git-path", name])
            .map(|p| {
                let p = PathBuf::from(p);
                if p.is_absolute() { p } else { main.join(p) }
            })
            .is_ok_and(|p| p.exists())
    };
    if has("MERGE_HEAD") {
        Some("a merge")
    } else if has("rebase-merge") || has("rebase-apply") {
        Some("a rebase")
    } else {
        None
    }
}

pub fn touched_files(dir: &Path, base: &str) -> Vec<String> {
    [vec!["diff", "--name-only", base], vec!["ls-files", "--others", "--exclude-standard"]]
        .iter()
        .filter_map(|args| git(dir, args).ok())
        .flat_map(|o| o.lines().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

pub fn changed_files(main: &Path, branch: &str) -> Vec<String> {
    git(main, &["diff", "--name-only", &format!("HEAD...{branch}")])
        .map(|o| o.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn stash_all(main: &Path, message: &str, include_untracked: bool) -> Result<String, String> {
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    args.extend(["-m", message]);
    git(main, &args)
}

#[derive(Debug, Default, PartialEq)]
pub struct Blocking {
    pub tracked: Vec<String>,
    pub colliding: Vec<String>,
}

impl Blocking {
    pub fn is_empty(&self) -> bool {
        self.tracked.is_empty() && self.colliding.is_empty()
    }

    pub fn kind(&self) -> &'static str {
        if self.tracked.is_empty() {
            "untracked files that would be overwritten"
        } else {
            "tracked changes"
        }
    }

    pub fn paths(&self) -> Vec<String> {
        if self.tracked.is_empty() { self.colliding.clone() } else { self.tracked.clone() }
    }
}

pub fn blocking_dirt(main: &Path, branch: Option<&str>) -> Blocking {
    let tracked = git(main, &["status", "--porcelain", "-uno"])
        .map(|o| {
            o.lines()
                .filter(|l| l.len() > 3)
                .map(|l| l[3..].trim_matches('"').to_string())
                .collect()
        })
        .unwrap_or_default();
    let untracked: Vec<String> = git(main, &["ls-files", "--others", "--exclude-standard"])
        .map(|o| o.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let added: Vec<String> = match branch {
        Some(b) => git(main, &["diff", "--name-only", "--diff-filter=A", &format!("HEAD...{b}")])
            .map(|o| o.lines().map(str::to_string).collect())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let colliding =
        untracked.into_iter().filter(|f| branch.is_none() || added.contains(f)).collect();
    Blocking { tracked, colliding }
}

const BIG_UNTRACKED_BYTES: u64 = 50 * 1024 * 1024;

fn size_of(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::read_dir(path)
            .map(|d| d.flatten().map(|e| size_of(&e.path())).sum())
            .unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

pub fn big_untracked(main: &Path) -> Vec<String> {
    git(main, &["status", "--porcelain"])
        .map(|o| {
            o.lines()
                .filter(|l| l.starts_with("?? "))
                .map(|l| l[3..].trim_matches('"').to_string())
                .filter(|f| size_of(&main.join(f.trim_end_matches('/'))) > BIG_UNTRACKED_BYTES)
                .collect()
        })
        .unwrap_or_default()
}

pub fn commit_paths(
    main: &Path,
    message: &str,
    paths: &[String],
    sign_commits: bool,
) -> Result<String, String> {
    let mut add = vec!["add", "-A"];
    if !paths.is_empty() {
        add.push("--");
        add.extend(paths.iter().map(String::as_str));
    }
    git(main, &add)?;
    let markers = added_conflict_markers(main, "--cached")?;
    if !markers.is_empty() {
        git(main, &["reset", "-q"])?;
        return Err(format!("unresolved conflict markers in {}; nothing is committed until they are resolved", markers.join(", ")));
    }
    let out = command(main, signing_for(sign_commits))
        .args(["commit", "-q", "-m", message])
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "git commit failed".into() } else { err });
    }
    head(main).ok_or_else(|| "no head after the commit".to_string())
}

pub fn clean_dry_run(main: &Path, files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut args = vec!["clean", "-n", "--"];
    args.extend(files.iter().map(String::as_str));
    git(main, &args).unwrap_or_default()
}

pub fn restore_tracked(main: &Path, files: &[String]) -> Result<(), String> {
    let mut args = vec!["checkout", "HEAD", "--"];
    args.extend(files.iter().map(String::as_str));
    git(main, &args).map(|_| ())
}

pub fn remove_untracked(main: &Path, files: &[String]) -> Result<(), String> {
    let mut args = vec!["clean", "-f", "--"];
    args.extend(files.iter().map(String::as_str));
    git(main, &args).map(|_| ())
}

pub fn remove_added(main: &Path, files: &[String]) -> Result<(), String> {
    let mut args = vec!["rm", "-f", "-q", "--"];
    args.extend(files.iter().map(String::as_str));
    git(main, &args).map(|_| ())
}

pub fn dirty_count(path: &Path) -> Result<usize, String> {
    Ok(git(path, &["status", "--porcelain"])?.lines().count())
}

pub fn newest_dirty_edit(path: &Path) -> i64 {
    let Ok(out) = git(path, &["status", "--porcelain", "-uall"]) else { return 0 };
    if let Some(host) = crate::node_git::remote(path) {
        let files = out
            .lines()
            .take(5000)
            .filter_map(|l| l.get(3..))
            .map(|p| p.rsplit(" -> ").next().unwrap_or(p).trim_matches('"').to_string())
            .collect();
        return crate::node_git::newest_edit(&host, path, files);
    }
    out.lines()
        .take(5000)
        .filter_map(|l| l.get(3..))
        .map(|p| p.rsplit(" -> ").next().unwrap_or(p).trim_matches('"'))
        .filter_map(|p| std::fs::metadata(path.join(p)).and_then(|m| m.modified()).ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .max()
        .unwrap_or(0)
}

pub fn commit_times(path: &Path, limit: usize) -> Vec<i64> {
    let n = format!("-{limit}");
    git(path, &["log", &n, "--format=%ct"])
        .map(|out| {
            out.lines().filter_map(|l| l.trim().parse::<i64>().ok()).map(|t| t * 1000).collect()
        })
        .unwrap_or_default()
}

pub fn last_commit_at(path: &Path, branch: Option<&str>) -> Option<i64> {
    let rev = branch.filter(|b| !b.trim().is_empty()).unwrap_or("HEAD");
    git(path, &["log", "-1", "--format=%ct", rev, "--"])
        .ok()?
        .trim()
        .parse::<i64>()
        .ok()
        .map(|t| t * 1000)
}

pub fn valid_branch(main: &Path, branch: &str) -> bool {
    !branch.trim().is_empty() && git(main, &["check-ref-format", "--branch", branch]).is_ok()
}

#[cfg(test)]
pub mod testing {
    use std::path::Path;
    use std::process::Command;

    pub fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "commit.gpgsign", "false"],
            vec!["config", "user.name", "t"],
            vec!["config", "user.email", "t@t"],
            vec![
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
                "init",
            ],
        ] {
            let run =
                || Command::new("git").arg("-C").arg(dir).args(&args).output().expect("git runs");
            let mut out = run();
            for _ in 0..3 {
                if out.status.success() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                out = run();
            }
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    fn commit_file(dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn a_branch_with_only_an_indentation_difference_is_not_landed() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        commit_file(&main, "a.txt", "one\n");
        run(&main, &["branch", "feat"]);
        run(&main, &["checkout", "-q", "--detach"]);
        std::fs::write(main.join("a.txt"), "  one\n").unwrap();
        run(&main, &["add", "a.txt"]);
        run(&main, &["commit", "-qm", "indent only"]);
        let indent_tip = git(&main, &["rev-parse", "HEAD"]).unwrap();
        run(&main, &["checkout", "-q", "main"]);
        let feat_tip = git(&main, &["rev-parse", "feat"]).unwrap();
        assert_eq!(feat_tip, git(&main, &["rev-parse", "main"]).unwrap());
        assert!(!landed(&main, &indent_tip, None));
    }

    #[test]
    fn porcelain_parses_branches_detached_and_bare() {
        let text = "worktree /r\nHEAD aaa\nbranch refs/heads/main\n\nworktree /r-det\nHEAD bbb\ndetached\n\nworktree /r-feat\nHEAD ccc\nbranch refs/heads/feature/x\n";
        let trees = parse_worktrees(text);
        assert_eq!(trees.len(), 3);
        assert_eq!(trees[0].branch.as_deref(), Some("main"));
        assert_eq!(trees[1].branch, None);
        assert_eq!(trees[1].head.as_deref(), Some("bbb"));
        assert_eq!(trees[2].branch.as_deref(), Some("feature/x"));
        let bare = parse_worktrees("worktree /b.git\nbare\n");
        assert!(bare[0].bare);
    }

    #[test]
    fn names_come_from_the_remote_then_the_folder() {
        assert_eq!(
            repo_name(Path::new("/x/local"), Some("git@github.com:v0l/printfarm.git")),
            "printfarm"
        );
        assert_eq!(
            repo_name(Path::new("/x/local"), Some("https://github.com/v0l/snort/")),
            "snort"
        );
        assert_eq!(repo_name(Path::new("/x/local"), None), "local");
    }

    #[test]
    fn the_default_branch_resolves_explicit_then_origin_head_then_main_then_master_then_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        let run = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&main).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["branch", "trunk"]);
        run(&["checkout", "-q", "-b", "old"]);
        assert_eq!(default_branch(&main, None).as_deref(), Some("main"), "checkout is not the default");
        assert_eq!(default_branch(&main, Some("trunk")).as_deref(), Some("trunk"), "explicit wins");
        assert_eq!(default_branch(&main, Some("gone")).as_deref(), Some("main"), "an explicit name that does not exist is skipped");
        run(&["update-ref", "refs/remotes/origin/trunk", "refs/heads/trunk"]);
        run(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"]);
        assert_eq!(default_branch(&main, None).as_deref(), Some("trunk"), "origin/HEAD beats main");
        run(&["symbolic-ref", "-d", "refs/remotes/origin/HEAD"]);
        run(&["branch", "-m", "main", "master"]);
        assert_eq!(default_branch(&main, None).as_deref(), Some("master"));
        run(&["branch", "-D", "master", "trunk"]);
        assert_eq!(default_branch(&main, None).as_deref(), Some("old"), "last resort is the checkout");
    }

    #[test]
    #[ignore]
    fn print_the_default_branch_of_each_path_in_the_env() {
        for path in std::env::var("RESOLVE_PATHS").unwrap_or_default().split(':').filter(|p| !p.is_empty()) {
            let dir = Path::new(path);
            println!("{path}: checked out {:?}, default {:?}", current_branch(dir), default_branch(dir, None));
        }
    }

    #[test]
    fn a_new_worktree_reports_its_branch_right_after_it_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        let path = add_worktree(&main, "issue-7-the-idle-check", None).unwrap();
        let seen = worktrees(&main).unwrap();
        let mine = seen.iter().find(|t| same_dir(&t.path, &path)).expect("the new worktree is listed");
        assert_eq!(mine.branch.as_deref(), Some("issue-7-the-idle-check"), "{seen:?}");
    }

    #[test]
    fn worktrees_sit_beside_the_repo_not_inside_it() {
        assert_eq!(
            sibling_path(Path::new("/home/k/git/snort"), "fix/login"),
            PathBuf::from("/home/k/git/.worktrees/snort/snort-fix-login")
        );
    }

    #[test]
    fn a_leftover_worktree_is_recreated_when_clean_and_merged_reused_with_commits_and_refused_when_dirty()
     {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        let wt = add_worktree(&main, "issue-1", None).unwrap();
        let again = add_worktree(&main, "issue-1", None).unwrap();
        assert_eq!(again, wt, "clean and empty: recreated");
        assert!(again.is_dir());

        std::fs::write(wt.join("work.txt"), "x").unwrap();
        for args in [
            vec!["add", "."],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "work",
            ],
        ] {
            assert!(Command::new("git").arg("-C").arg(&wt).args(&args).status().unwrap().success());
        }
        let reused = add_worktree(&main, "issue-1", None).unwrap();
        assert_eq!(reused, wt);
        assert!(wt.join("work.txt").exists(), "real commits are kept");

        std::fs::write(wt.join("scratch"), "x").unwrap();
        let e = add_worktree(&main, "issue-1", None).unwrap_err();
        assert!(e.contains("uncommitted"), "{e}");
        assert!(wt.join("scratch").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_worktree_with_files_that_cannot_be_deleted_is_not_left_looking_like_a_checkout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        let wt = add_worktree(&main, "e2e", None).unwrap();
        let vol = wt.join("docker-data");
        std::fs::create_dir_all(&vol).unwrap();
        std::fs::write(vol.join("pg.db"), "x").unwrap();
        std::fs::set_permissions(&vol, std::fs::Permissions::from_mode(0o555)).unwrap();
        let e = remove_worktree(&main, &wt, true);
        std::fs::set_permissions(&vol, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = e.unwrap_err();
        assert!(e.contains("docker-data/pg.db"), "{e}");
        assert!(!wt.join(".git").exists(), "no half checkout");
        let note = std::fs::read_to_string(wt.join(NOT_REMOVED_NOTE)).unwrap();
        assert!(note.contains("docker-data/pg.db"), "{note}");
        assert_eq!(worktrees(&main).unwrap().len(), 1, "git forgot the worktree");
    }

    #[test]
    fn worktree_lifecycle_against_a_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        assert_eq!(main_worktree(&main).unwrap().branch.as_deref(), Some("main"));
        assert!(valid_branch(&main, "fix-login"));
        assert!(!valid_branch(&main, "bad..name"));

        let wt = add_worktree(&main, "fix-login", None).unwrap();
        assert!(wt.is_dir());
        std::fs::write(wt.join("wip"), "x").unwrap();
        assert!(add_worktree(&main, "fix-login", None).is_err(), "the folder is taken");
        let trees = worktrees(&main).unwrap();
        assert_eq!(trees.len(), 2);
        assert_eq!(trees[1].branch.as_deref(), Some("fix-login"));
        assert_eq!(main_worktree(&wt).unwrap().path, trees[0].path, "found from inside a worktree");

        std::fs::write(wt.join("scratch.txt"), "x").unwrap();
        assert!(is_dirty(&wt).unwrap());
        assert!(remove_worktree(&main, &wt, false).is_err(), "dirty trees need force");
        remove_worktree(&main, &wt, true).unwrap();
        assert!(!wt.exists());
        assert!(branch_exists(&main, "fix-login"), "the branch outlives its worktree");
        let again = add_worktree(&main, "fix-login", None).unwrap();
        assert!(again.is_dir(), "an existing branch can be checked out again");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn removing_a_worktree_stops_the_agent_processes_working_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        testing::repo(&main);
        let wt = add_worktree(&main, "served", None).unwrap();
        std::fs::create_dir(wt.join("app")).unwrap();
        let serve = |cwd: &Path| std::process::Command::new("sleep").arg("600").current_dir(cwd).env("AGENTBENCH_SESSION", "gone").spawn().unwrap();
        let (mut inside, mut outside) = (serve(&wt.join("app")), serve(&main));
        remove_worktree(&main, &wt, true).unwrap();
        let stopped = agent_core::testing::polls().into_iter().any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            inside.try_wait().unwrap().is_some()
        });
        let untouched = outside.try_wait().unwrap().is_none();
        let _ = (inside.kill(), inside.wait(), outside.kill(), outside.wait());
        assert!(stopped, "the server started in the removed worktree is stopped");
        assert!(untouched, "a process outside it keeps running");
    }

    #[cfg(unix)]
    fn signing_repo(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        testing::repo(dir);
        let fake = dir.join(".git/fake-gpg");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\ntouch '{}'\nsleep 20\n", dir.join(".git/gpg-started").display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        for args in [
            vec!["config", "commit.gpgsign", "true"],
            vec!["config", "gpg.program", fake.to_str().unwrap()],
            vec!["config", "user.name", "t"],
            vec!["config", "user.email", "t@t"],
            vec!["checkout", "-q", "-b", "feat"],
        ] {
            assert!(Command::new("git").arg("-C").arg(dir).args(&args).status().unwrap().success());
        }
        let diverge = |name: &str| {
            std::fs::write(dir.join(name), "x").unwrap();
            git_unsigned(dir, &["add", "."]);
            git_unsigned(dir, &["commit", "-qm", name]);
        };
        diverge("a");
        git_unsigned(dir, &["checkout", "-q", "main"]);
        diverge("b");
        dir.to_path_buf()
    }

    #[cfg(unix)]
    fn git_unsigned(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_git_merge_hangs_on_a_signing_program_that_waits() {
        let dir = tempfile::tempdir().unwrap();
        let repo = signing_repo(dir.path());
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .env("GIT_CONFIG_COUNT", "0")
            .args(["merge", "--no-edit", "feat"])
            .spawn()
            .unwrap();
        let marker = repo.join(".git/gpg-started");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "git exited before the signing program started"
            );
            assert!(std::time::Instant::now() < deadline, "the signing program never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(child.try_wait().unwrap().is_none(), "the old path was still waiting on gpg");
        let _ = child.kill();
        let _ = child.wait();
        let _ = git(&repo, &["merge", "--abort"]);
    }

    #[cfg(unix)]
    #[test]
    fn merge_branch_finishes_unsigned_when_the_signing_program_waits() {
        let dir = tempfile::tempdir().unwrap();
        let repo = signing_repo(dir.path());
        merge_branch(&repo, "feat").unwrap();
        assert!(!dir.path().join(".git/gpg-started").exists(), "the merge asked for a signature");
        assert!(is_merged(&repo, "feat"));
    }

    #[cfg(unix)]
    #[test]
    fn sign_commits_without_a_cached_key_commits_unsigned() {
        let dir = tempfile::tempdir().unwrap();
        let repo = signing_repo(dir.path());
        let absent = dir.path().join("no-such-gpg-connect-agent");
        unsafe { std::env::set_var("AGENTBENCH_GPG_CONNECT_AGENT", &absent) };
        let merged = merge_branch_signing(&repo, "feat", true);
        unsafe { std::env::remove_var("AGENTBENCH_GPG_CONNECT_AGENT") };
        merged.unwrap();
        assert!(!dir.path().join(".git/gpg-started").exists(), "signing was tried with no cached key");
    }

    #[cfg(unix)]
    #[test]
    fn commit_paths_finishes_unsigned_when_the_signing_program_waits() {
        let dir = tempfile::tempdir().unwrap();
        let repo = signing_repo(dir.path());
        std::fs::write(repo.join("c"), "x").unwrap();
        commit_paths(&repo, "add c", &[], false).unwrap();
        assert!(!dir.path().join(".git/gpg-started").exists(), "the commit asked for a signature");
    }

    fn marked(ours: &str, theirs: &str) -> String {
        format!("top\n{} HEAD\n{ours}\n{}\n{theirs}\n{} origin/main\nend\n", "<".repeat(7), "=".repeat(7), ">".repeat(7))
    }

    fn commit_all(repo: &Path, message: &str) {
        git(repo, &["add", "-A"]).unwrap();
        git(repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", message]).unwrap();
    }

    #[test]
    fn only_the_conflict_markers_a_branch_adds_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        testing::repo(&repo);
        std::fs::write(repo.join("old.md"), marked("a", "b")).unwrap();
        commit_all(&repo, "old markers");
        git(&repo, &["checkout", "-q", "-b", "feat"]).unwrap();
        let quoted = format!("Title\n{}\n  {} HEAD\n{}x\nHeading\n{}\n++ b/fake.md\n", "=".repeat(7), "<".repeat(7), ">".repeat(8), ">".repeat(7));
        std::fs::write(repo.join("fine.md"), quoted).unwrap();
        std::fs::write(repo.join("old.md"), format!("{}more\n", marked("a", "b"))).unwrap();
        commit_all(&repo, "no new markers");
        assert_eq!(added_conflict_markers(&repo, "main...feat").unwrap(), Vec::<String>::new());

        std::fs::write(repo.join("CHANGELOG with space.md"), marked("ours", "theirs").replace('\n', "\r\n")).unwrap();
        commit_all(&repo, "Merge origin/main");
        let found = added_conflict_markers(&repo, "main...feat").unwrap();
        assert_eq!(found, ["CHANGELOG with space.md:2", "CHANGELOG with space.md:6"]);

        std::fs::write(repo.join("CHANGELOG with space.md"), "ours\ntheirs\n").unwrap();
        commit_all(&repo, "resolve");
        assert!(added_conflict_markers(&repo, "main...feat").unwrap().is_empty());
        assert!(added_conflict_markers(&repo, "main...absent").is_err());
    }

    #[test]
    fn two_branches_that_add_a_changelog_entry_at_the_same_place_merge_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        testing::repo(&repo);
        let log = repo.join("CHANGELOG.md");
        std::fs::write(repo.join(".gitattributes"), include_str!("../../../.gitattributes")).unwrap();
        std::fs::write(&log, "## [Unreleased]\n\n- old\n").unwrap();
        commit_all(&repo, "base");
        git(&repo, &["checkout", "-q", "-b", "feat"]).unwrap();
        std::fs::write(&log, "## [Unreleased]\n\n- feat\n- old\n").unwrap();
        commit_all(&repo, "feat");
        git(&repo, &["checkout", "-q", "main"]).unwrap();
        std::fs::write(&log, "## [Unreleased]\n\n- main\n- old\n").unwrap();
        commit_all(&repo, "main");
        assert_eq!(conflicts_with(&repo, "feat"), None);
        merge_branch(&repo, "feat").unwrap();
        let text = std::fs::read_to_string(&log).unwrap().replace('\r', "");
        assert_eq!(text, "## [Unreleased]\n\n- main\n- feat\n- old\n");
    }

    #[test]
    fn only_a_cached_keyinfo_line_counts() {
        assert!(cached_in_keyinfo("S KEYINFO ABC D - - 1 P - - -\nOK\n"));
        assert!(!cached_in_keyinfo("S KEYINFO ABC D - - - P - - -\nOK\n"));
        assert!(!cached_in_keyinfo(""));
    }
}
