use crate::store::Store;
use agent_native::remote::RemoteHost;
use agentbench_core::{Id, Project, Worktree};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

pub type Resolver = Arc<dyn Fn(&Path) -> Option<Arc<RemoteHost>> + Send + Sync>;

#[derive(Default)]
struct Routing {
    fixed: Vec<(PathBuf, Arc<RemoteHost>)>,
    resolvers: Vec<Resolver>,
    handle: Option<tokio::runtime::Handle>,
}

fn routing() -> &'static Mutex<Routing> {
    static ROUTING: OnceLock<Mutex<Routing>> = OnceLock::new();
    ROUTING.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, Routing> {
    routing().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn route(prefix: &Path, host: Arc<RemoteHost>) {
    let mut r = lock();
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        r.handle = Some(h);
    }
    r.fixed.retain(|(p, _)| p != prefix);
    r.fixed.push((prefix.to_path_buf(), host));
}

pub fn unroute(prefix: &Path) {
    lock().fixed.retain(|(p, _)| p != prefix);
}

pub fn install(resolver: Resolver) {
    let mut r = lock();
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        r.handle = Some(h);
    }
    r.resolvers.push(resolver);
}

pub fn remote(dir: &Path) -> Option<Arc<RemoteHost>> {
    let resolvers = {
        let r = lock();
        if r.fixed.is_empty() && r.resolvers.is_empty() {
            return None;
        }
        if let Some((_, host)) = r.fixed.iter().filter(|(p, _)| dir.starts_with(p)).max_by_key(|(p, _)| p.as_os_str().len()) {
            return Some(host.clone());
        }
        r.resolvers.clone()
    };
    resolvers.iter().find_map(|f| f(dir))
}

fn bridge<T>(work: impl std::future::Future<Output = T>) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => tokio::task::block_in_place(|| h.block_on(work)),
        Err(_) => {
            let handle = lock().handle.clone().expect("a node call needs a tokio runtime");
            handle.block_on(work)
        }
    }
}

pub fn run(host: &RemoteHost, dir: &Path, args: Vec<String>, tail: Vec<u8>, raw: bool) -> Result<(String, Vec<u8>), String> {
    bridge(host.git_raw(dir, &args, tail, raw))
}

pub fn run_text(host: &RemoteHost, dir: &Path, args: &[&str]) -> Result<String, String> {
    run(host, dir, args.iter().map(|s| s.to_string()).collect(), Vec::new(), false).map(|(t, _)| t)
}

pub fn newest_edit(host: &RemoteHost, dir: &Path, files: Vec<String>) -> i64 {
    let mut args = vec!["@mtime".to_string()];
    args.extend(files);
    run(host, dir, args, Vec::new(), false).ok().and_then(|(t, _)| t.trim().parse().ok()).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Onboarded {
    Cloned,
    Bundled,
    Present,
}

fn local(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn slug(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    if s.is_empty() { "project".into() } else { s }
}

pub fn clone_dir(host: &RemoteHost, project: &Project) -> Result<PathBuf, String> {
    let home = run_text(host, Path::new(""), &["@home"])?;
    Ok(Path::new(&home).join("git").join(slug(&project.name)))
}

fn default_of(project: &Project) -> Result<String, String> {
    crate::git::default_branch(Path::new(&project.path), project.default_branch.as_deref()).ok_or_else(|| "the project has no default branch".to_string())
}

fn remote_has_default(main: &Path, default: &str) -> bool {
    let Some(remote) = crate::git::push_remote(main) else { return false };
    let reachable = crate::git::remote_branch_tip(main, &remote, default).is_some();
    let ahead = local(main, &["rev-list", "--count", &format!("refs/remotes/{remote}/{default}..refs/heads/{default}")])
        .ok()
        .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u64>().ok())
        .unwrap_or(1);
    reachable && ahead == 0
}

pub fn onboard(host: &Arc<RemoteHost>, project: &Project) -> Result<(PathBuf, Onboarded), String> {
    let dest = clone_dir(host, project)?;
    route(&dest, host.clone());
    if run_text(host, &dest, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok() {
        return Ok((dest, Onboarded::Present));
    }
    let main = Path::new(&project.path);
    let default = default_of(project)?;
    let target = dest.to_string_lossy().into_owned();
    if let Some(url) = crate::git::remote_url(main).filter(|_| remote_has_default(main, &default)) {
        let args = ["clone", "-q", "--", url.as_str(), target.as_str()];
        if run_text(host, Path::new(""), &args).is_ok() {
            return Ok((dest, Onboarded::Cloned));
        }
    }
    let bundle = local(main, &["bundle", "create", "-", &format!("refs/heads/{default}")])?;
    let args = ["clone", "-q", "-b", default.as_str(), "@TAIL", target.as_str()].iter().map(|s| s.to_string()).collect();
    run(host, Path::new(""), args, bundle, false)?;
    run_text(host, &dest, &["remote", "remove", "origin"])?;
    Ok((dest, Onboarded::Bundled))
}

const PRIMARY_REF: &str = "refs/agentbench/primary";

#[derive(Debug, PartialEq, Eq)]
pub struct Refreshed {
    pub default: String,
    pub head: String,
}

impl Refreshed {
    pub fn notice(&self) -> String {
        format!(
            "main moved on the primary: this node's {} is now {}. `git merge {}` in this worktree takes it.",
            self.default,
            &self.head[..self.head.len().min(9)],
            self.default
        )
    }
}

pub fn refresh_default(host: &RemoteHost, dest: &Path, project: &Project) -> Result<Option<Refreshed>, String> {
    let main = Path::new(&project.path);
    let default = default_of(project)?;
    let branch_ref = format!("refs/heads/{default}");
    let primary = String::from_utf8_lossy(&local(main, &["rev-parse", "--verify", &branch_ref])?).trim().to_string();
    let node_head = run_text(host, dest, &["rev-parse", "--verify", "--quiet", &branch_ref]).ok().map(|s| s.trim().to_string());
    if node_head.as_deref() == Some(primary.as_str()) {
        return Ok(None);
    }
    let basis = node_head.as_deref().filter(|h| local(main, &["merge-base", "--is-ancestor", h, &primary]).is_ok());
    let mut create = vec!["bundle", "create", "-", branch_ref.as_str()];
    let exclude = basis.map(|h| format!("^{h}"));
    if let Some(x) = &exclude {
        create.push(x);
    }
    let bundle = local(main, &create)?;
    let spec = format!("+{branch_ref}:{PRIMARY_REF}");
    let args = ["fetch", "-q", "@TAIL", spec.as_str()].iter().map(|s| s.to_string()).collect();
    run(host, dest, args, bundle, false)?;
    let on_default = run_text(host, dest, &["symbolic-ref", "-q", "HEAD"]).is_ok_and(|h| h.trim() == branch_ref);
    let moved = if on_default {
        run_text(host, dest, &["merge", "-q", "--ff-only", PRIMARY_REF])
    } else {
        run_text(host, dest, &["branch", "-f", &default, PRIMARY_REF])
    };
    moved.map_err(|e| format!("the node's {default} could not follow the primary's (only the primary commits there): {e}"))?;
    Ok(Some(Refreshed { default, head: primary }))
}

pub fn send_branch(host: &Arc<RemoteHost>, project: &Project, branch: &str) -> Result<(), String> {
    let (dest, _) = onboard(host, project)?;
    refresh_default(host, &dest, project)?;
    supply_deps(host, project);
    let default = default_of(project)?;
    if branch == default {
        return Ok(());
    }
    let main = Path::new(&project.path);
    let source = tip_ref(main, branch);
    let range = format!("refs/heads/{default}..{source}");
    if String::from_utf8_lossy(&local(main, &["rev-list", "--count", &range])?).trim() == "0" {
        return Ok(());
    }
    let exclude = format!("^refs/heads/{default}");
    let bundle = local(main, &["bundle", "create", "-", &source, &exclude])?;
    let spec = format!("+{source}:{}", node_ref(branch));
    let args = ["fetch", "-q", "@TAIL", spec.as_str()].iter().map(|s| s.to_string()).collect();
    run(host, &dest, args, bundle, false).map(|_| ())
}

pub fn refresh_tree(store: &Store, tree: &Worktree) -> Result<Option<Refreshed>, String> {
    let Some(host) = remote(Path::new(&tree.path)) else { return Ok(None) };
    let project = store.project(tree.project_id).map_err(|e| e.0)?;
    let dest = main_of(Path::new(&tree.path)).ok_or_else(|| "bad worktree path".to_string())?;
    let refreshed = refresh_default(&host, &dest, &project);
    supply_deps(&host, &project);
    refreshed
}

fn supply_deps(host: &RemoteHost, project: &Project) {
    let Ok(default) = default_of(project) else { return };
    crate::node_deps::supply(host, Path::new(&project.path), &format!("refs/heads/{default}"));
}

pub fn behind_primary_main(store: &Store, tree: &Worktree) -> usize {
    let (Some(branch), Ok(project)) = (tree.branch.as_deref(), store.project(tree.project_id)) else { return 0 };
    let Some(default) = default_of(&project).ok() else { return 0 };
    let main = Path::new(&project.path);
    let range = format!("{}..refs/heads/{default}", tip_ref(main, branch));
    local(main, &["rev-list", "--count", &range]).ok().and_then(|o| String::from_utf8_lossy(&o).trim().parse().ok()).unwrap_or(0)
}

pub fn node_ref(branch: &str) -> String {
    format!("refs/agentbench/node/{branch}")
}

pub fn tip_ref(main: &Path, branch: &str) -> String {
    let node = node_ref(branch);
    if local(main, &["rev-parse", "--verify", "--quiet", &node]).is_ok() { node } else { format!("refs/heads/{branch}") }
}

fn checked_out_on_primary(main: &Path, branch: &str) -> bool {
    crate::git::worktrees(main).is_ok_and(|trees| trees.iter().any(|t| t.branch.as_deref() == Some(branch)))
}

pub fn add_worktree(store: &Store, host: &Arc<RemoteHost>, node: Id, project: &Project, branch: &str, base: Option<&str>) -> Result<Worktree, String> {
    let (dest, _) = onboard(host, project)?;
    refresh_default(host, &dest, project)?;
    supply_deps(host, project);
    let default_name = default_of(project)?;
    let path = crate::git::sibling_path(&dest, branch);
    let target = path.to_string_lossy().into_owned();
    let exists = run_text(host, &dest, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
    let mut args = vec!["worktree", "add"];
    if exists {
        args.extend([target.as_str(), branch]);
    } else {
        args.extend(["-b", branch, target.as_str()]);
        if let Some(b) = base.or(Some(default_name.as_str())) {
            args.push(b);
        }
    }
    run_text(host, &dest, &args)?;
    let base_name = base.unwrap_or(default_name.as_str()).to_string();
    let head = run_text(host, &path, &["rev-parse", "HEAD"]).ok();
    route(&path, host.clone());
    let made = store.add_node_worktree(project.id, &target, Some(branch), head.as_deref(), node).map_err(|e| e.0)?;
    if !exists {
        let label = head.as_deref().map(|h| format!("{base_name} @ {}", &h[..h.len().min(8)])).unwrap_or(base_name);
        store.set_worktree_base(made.id, &label).map_err(|e| e.0)?;
        return store.worktree(made.id).map_err(|e| e.0);
    }
    Ok(made)
}

pub fn main_of(path: &Path) -> Option<PathBuf> {
    let base = path.parent()?;
    let name = base.file_name()?;
    Some(base.parent()?.parent()?.join(name))
}

pub fn remove_worktree(host: &RemoteHost, path: &Path, force: bool) -> Result<(), String> {
    let main = main_of(path).ok_or_else(|| format!("{} is not a worktree path", path.display()))?;
    let target = path.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&target);
    run_text(host, &main, &args).map(|_| ())
}

pub type Heads = Vec<(String, String)>;

pub fn clone_heads(host: &Arc<RemoteHost>, project: &Project) -> Result<Option<(PathBuf, Heads)>, String> {
    let dest = clone_dir(host, project)?;
    if run_text(host, &dest, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        run_text(host, Path::new(""), &["@home"])?;
        return Ok(None);
    }
    route(&dest, host.clone());
    let heads = crate::git::refs_under(&dest, "refs/heads/")?;
    Ok(Some((dest, heads)))
}

pub fn bring(host: &RemoteHost, at: &Path, rev: &str, default: &str, main: &Path, target: &str) -> Result<bool, String> {
    let args = ["bundle", "create", "-", rev, &format!("^refs/heads/{default}")].iter().map(|s| s.to_string()).collect();
    let bundle = match run(host, at, args, Vec::new(), true) {
        Ok((_, b)) => b,
        Err(e) if e.contains("empty bundle") => return Ok(false),
        Err(e) => return Err(e),
    };
    let file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    std::fs::write(file.path(), &bundle).map_err(|e| e.to_string())?;
    local(main, &["fetch", "-q", &file.path().to_string_lossy(), &format!("+{rev}:{target}")])?;
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Fetched {
    pub branch: String,
    pub head: String,
}

pub fn fetch_back(store: &Store, tree: &Worktree) -> Result<Option<Fetched>, String> {
    if tree.main {
        return Ok(None);
    }
    let at = Path::new(&tree.path);
    let Some(host) = remote(at) else { return Ok(None) };
    let current = run_text(&host, at, &["symbolic-ref", "-q", "--short", "HEAD"]).ok().map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    let Some(branch) = current.or_else(|| tree.branch.clone()) else { return Ok(None) };
    let project = store.project(tree.project_id).map_err(|e| e.0)?;
    let default = default_of(&project)?;
    if branch == default {
        return Ok(None);
    }
    let head = run_text(&host, at, &["rev-parse", "--verify", "HEAD"])?.trim().to_string();
    let main = Path::new(&project.path);
    let held = checked_out_on_primary(main, &branch);
    let target = if held { node_ref(&branch) } else { format!("refs/heads/{branch}") };
    if !bring(&host, at, "HEAD", &default, main, &target)? {
        return Ok(None);
    }
    if !held {
        let _ = local(main, &["update-ref", "-d", &node_ref(&branch)]);
    }
    if tree.branch.as_deref() != Some(branch.as_str()) {
        store.set_worktree_branch(tree.id, &branch).map_err(|e| e.0)?;
    }
    Ok(Some(Fetched { branch, head }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::git::testing;
    use agent_native::Api;

    struct Rig {
        store: Store,
        host: Arc<RemoteHost>,
        project: Project,
        main: PathBuf,
        home: tempfile::TempDir,
        _src: tempfile::TempDir,
    }

    fn sh(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    async fn rig() -> Rig {
        let src = tempfile::tempdir().unwrap();
        let main = src.path().join("proj");
        testing::repo(&main);
        std::fs::write(main.join("a.txt"), "one\n").unwrap();
        sh(&main, &["add", "a.txt"]);
        sh(&main, &["commit", "-q", "-m", "a"]);
        let store = Store::memory().unwrap();
        let project = store.add_project("proj", &main.to_string_lossy(), Some("main"), None).unwrap();
        let home = tempfile::tempdir().unwrap();
        let (mine, theirs) = agent_native::remote::loopback();
        tokio::spawn(agent_native::remote::Node::at_home(home.path().to_path_buf()).serve(theirs));
        let host = Arc::new(RemoteHost::new("box", mine));
        Rig { store, host, project, main, home, _src: src }
    }

    const PRIVATE: &str = "https://private.invalid/v0l/radiobench";

    fn lock_to(r: &Rig, dep: &Path, body: &str) -> String {
        std::fs::write(dep.join("src/lib.rs"), body).unwrap();
        sh(dep, &["add", "-A"]);
        sh(dep, &["commit", "-qm", "dep"]);
        let rev = String::from_utf8_lossy(&local(dep, &["rev-parse", "HEAD"]).unwrap()).trim().to_string();
        std::fs::write(r.main.join("Cargo.toml"), format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nstationkit = {{ git = \"{PRIVATE}\" }}\n")).unwrap();
        std::fs::write(r.main.join("Cargo.lock"), format!("version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"stationkit\",\n]\n\n[[package]]\nname = \"stationkit\"\nversion = \"0.1.0\"\nsource = \"git+{PRIVATE}#{rev}\"\n")).unwrap();
        std::fs::create_dir_all(r.main.join("src")).unwrap();
        std::fs::write(r.main.join("src/lib.rs"), "").unwrap();
        sh(&r.main, &["add", "-A"]);
        sh(&r.main, &["commit", "-qm", "lock"]);
        rev
    }

    fn cargo_fetch(r: &Rig, at: &str, cargo_home: &Path) -> Result<(), String> {
        let env = agent_native::node_deps::env(r.home.path(), Vec::new());
        let out = Command::new(env!("CARGO")).args(["fetch", "--locked"]).current_dir(at).envs(env).env("CARGO_HOME", cargo_home).output().unwrap();
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).into_owned()) }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_builds_with_a_private_git_dependency_it_cannot_reach() {
        let r = rig().await;
        let secret = tempfile::tempdir().unwrap();
        let dep = secret.path().join("radiobench");
        std::fs::create_dir_all(dep.join("src")).unwrap();
        std::fs::write(dep.join("Cargo.toml"), "[package]\nname = \"stationkit\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
        sh(&dep, &["init", "-q", "-b", "main"]);
        sh(&dep, &["config", "user.email", "t@t"]);
        sh(&dep, &["config", "user.name", "t"]);
        let cache = r.main.join(".git/agentbench-deps");
        sh(&r.main, &["init", "-q", "--bare", cache.to_str().unwrap()]);
        sh(&cache, &["config", &format!("url.{}.insteadOf", dep.display()), PRIVATE]);
        let first = lock_to(&r, &dep, "pub fn one() {}\n");

        let tree = add_worktree(&r.store, &r.host, node_id(&r), &r.project, "w", None).unwrap();
        cargo_fetch(&r, &tree.path, &secret.path().join("cargo1")).unwrap();

        let second = lock_to(&r, &dep, "pub fn two() {}\n");
        refresh_tree(&r.store, &tree).unwrap().unwrap();
        run_text(&r.host, Path::new(&tree.path), &["merge", "-q", "main"]).unwrap();
        cargo_fetch(&r, &tree.path, &secret.path().join("cargo1")).unwrap();
        cargo_fetch(&r, &tree.path, &secret.path().join("cargo2")).unwrap();

        sh(&r.main, &["checkout", "-qb", "worker-written"]);
        let unmerged = lock_to(&r, &dep, "pub fn three() {}\n");
        sh(&r.main, &["checkout", "-q", "main"]);
        send_branch(&r.host, &r.project, "worker-written").unwrap();
        assert!(local(&agent_native::node_deps::mirror_of(r.home.path(), PRIVATE), &["cat-file", "-e", &unmerged]).is_err());

        let mirror = agent_native::node_deps::mirror_of(r.home.path(), PRIVATE);
        for rev in [first, second] {
            local(&mirror, &["cat-file", "-e", &rev]).unwrap();
        }
        assert!(!std::fs::read_to_string(mirror.join("config")).unwrap().contains(dep.to_str().unwrap()));
    }

    fn node_id(rig: &Rig) -> Id {
        let (token, _) = rig.store.new_node_link("box").unwrap();
        match rig.store.pair_node(&token, "box", &crate::nodes::Seen { version: "1".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into() }).unwrap() {
            crate::nodes::Pair::Paired { id, .. } => id,
            _ => panic!("not paired"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_child_starts_from_the_parents_commit_and_its_work_comes_back() {
        let r = rig().await;
        let node = node_id(&r);
        sh(&r.main, &["checkout", "-q", "-b", "parent"]);
        std::fs::write(r.main.join("p.txt"), "parent\n").unwrap();
        sh(&r.main, &["add", "p.txt"]);
        sh(&r.main, &["commit", "-q", "-m", "p"]);
        let head = crate::git::head(&r.main).unwrap();
        send_branch(&r.host, &r.project, "parent").unwrap();
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "child", Some(&head)).unwrap();
        let at = Path::new(&wt.path);
        assert!(at.join("p.txt").is_file());
        let new = node_commit(&r, at, "c.txt");
        fetch_back(&r.store, &wt).unwrap();
        assert_eq!(crate::git::branch_tip(&r.main, "child").unwrap(), new);
        crate::git::merge_branch(&r.main, &tip_ref(&r.main, "child")).unwrap();
        assert!(r.main.join("c.txt").is_file());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_project_with_no_remote_is_bundled_to_the_node_and_its_branch_merges_back() {
        let r = rig().await;
        let node = node_id(&r);
        let (dest, how) = onboard(&r.host, &r.project).unwrap();
        assert_eq!(how, Onboarded::Bundled);
        assert!(dest.starts_with(r.home.path().join("git")));
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        assert_eq!(wt.node, node);
        assert!(wt.path.starts_with(&r.home.path().to_string_lossy().into_owned()));
        let at = Path::new(&wt.path);
        std::fs::write(at.join("b.txt"), "two\n").unwrap();
        sh(at, &["add", "b.txt"]);
        sh(at, &["commit", "-q", "-m", "b"]);
        assert!(!crate::git::branch_exists(&r.main, "feat"));
        assert!(fetch_back(&r.store, &wt).unwrap().is_some());
        assert!(crate::git::branch_exists(&r.main, "feat"));
        crate::git::merge_branch(&r.main, "feat").unwrap();
        assert_eq!(std::fs::read_to_string(r.main.join("b.txt")).unwrap(), "two\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_project_with_a_reachable_remote_is_cloned_not_bundled() {
        let r = rig().await;
        let bare = r._src.path().join("origin.git");
        sh(&r.main, &["clone", "-q", "--bare", &r.main.to_string_lossy(), &bare.to_string_lossy()]);
        sh(&r.main, &["remote", "add", "origin", &bare.to_string_lossy()]);
        sh(&r.main, &["fetch", "-q", "origin"]);
        let (dest, how) = onboard(&r.host, &r.project).unwrap();
        assert_eq!(how, Onboarded::Cloned);
        let url = run_text(&r.host, &dest, &["remote", "get-url", "origin"]).unwrap();
        assert_eq!(url, bare.to_string_lossy());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_of_a_node_worktree_match_a_local_run() {
        let r = rig().await;
        let node = node_id(&r);
        let remote = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let local = crate::git::add_worktree(&r.main, "feat", None).unwrap();
        for at in [Path::new(&remote.path), local.as_path()] {
            std::fs::write(at.join("a.txt"), "one\nchanged\n").unwrap();
            std::fs::write(at.join("new.txt"), "x\n").unwrap();
        }
        let (rp, lp) = (Path::new(&remote.path), local.as_path());
        assert_eq!(crate::git::dirty_files(rp, 10), crate::git::dirty_files(lp, 10));
        assert_eq!(crate::git::status_entries(rp), crate::git::status_entries(lp));
        assert_eq!(crate::git::is_dirty(rp), crate::git::is_dirty(lp));
        assert_eq!(crate::git::diff_stat(rp, "main"), crate::git::diff_stat(lp, "main"));
        assert_eq!(crate::git::commits_ahead(rp, "HEAD", "main"), crate::git::commits_ahead(lp, "HEAD", "main"));
        assert!(crate::git::newest_dirty_edit(rp) > 0);
        assert!(!crate::git::dirty_files(rp, 10).is_empty());
    }

    fn primary_commit(r: &Rig, file: &str) -> String {
        std::fs::write(r.main.join(file), "x\n").unwrap();
        sh(&r.main, &["add", file]);
        sh(&r.main, &["commit", "-q", "-m", file]);
        crate::git::branch_tip(&r.main, "main").unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_node_clone_is_refreshed_before_the_worktree_is_made() {
        let r = rig().await;
        let node = node_id(&r);
        let (dest, _) = onboard(&r.host, &r.project).unwrap();
        let tip = primary_commit(&r, "b.txt");
        assert!(run_text(&r.host, &dest, &["cat-file", "-t", &tip]).is_err());
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        assert_eq!(run_text(&r.host, Path::new(&wt.path), &["rev-parse", "HEAD"]).unwrap().trim(), tip);
        assert_eq!(run_text(&r.host, &dest, &["rev-parse", "main"]).unwrap().trim(), tip);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_primary_commit_merges_into_the_node_worktree_after_a_refresh() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        let before = run_text(&r.host, at, &["rev-parse", "HEAD"]).unwrap();
        let tip = primary_commit(&r, "later.txt");
        assert!(run_text(&r.host, at, &["merge", "main"]).unwrap().contains("Already up to date"));
        let refreshed = refresh_tree(&r.store, &wt).unwrap().unwrap();
        assert_eq!(refreshed.head, tip);
        assert!(refreshed.notice().contains("git merge main"));
        run_text(&r.host, at, &["merge", "-q", "main"]).unwrap();
        assert_eq!(run_text(&r.host, at, &["rev-parse", "HEAD"]).unwrap().trim(), tip);
        assert_ne!(before.trim(), tip);
        assert_eq!(refresh_tree(&r.store, &wt).unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresh_leaves_another_sessions_branch_alone() {
        let r = rig().await;
        let node = node_id(&r);
        let one = add_worktree(&r.store, &r.host, node, &r.project, "one", None).unwrap();
        let two = add_worktree(&r.store, &r.host, node, &r.project, "two", None).unwrap();
        let at = Path::new(&one.path);
        std::fs::write(at.join("mine.txt"), "m\n").unwrap();
        sh(at, &["add", "mine.txt"]);
        sh(at, &["commit", "-q", "-m", "mine"]);
        let mine = run_text(&r.host, at, &["rev-parse", "HEAD"]).unwrap();
        let other = run_text(&r.host, Path::new(&two.path), &["rev-parse", "HEAD"]).unwrap();
        primary_commit(&r, "c.txt");
        refresh_tree(&r.store, &two).unwrap().unwrap();
        assert_eq!(run_text(&r.host, at, &["rev-parse", "HEAD"]).unwrap(), mine);
        assert_eq!(run_text(&r.host, Path::new(&two.path), &["rev-parse", "HEAD"]).unwrap(), other);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_offline_node_is_refused_cleanly() {
        let r = rig().await;
        let node = node_id(&r);
        let (mine, theirs) = agent_native::remote::loopback();
        drop(theirs);
        let host = Arc::new(RemoteHost::new("gone", mine));
        let err = add_worktree(&r.store, &host, node, &r.project, "feat", None).unwrap_err();
        assert!(err.contains("lost"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_branch_behind_main_is_counted() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        assert_eq!(behind_primary_main(&r.store, &wt), 0);
        fetch_back(&r.store, &wt).unwrap();
        primary_commit(&r, "d.txt");
        sh(&r.main, &["branch", "-f", "feat", &wt.head.clone().unwrap()]);
        assert_eq!(behind_primary_main(&r.store, &wt), 1);
    }

    fn node_commit(r: &Rig, at: &Path, file: &str) -> String {
        std::fs::write(at.join(file), "n\n").unwrap();
        sh(at, &["add", file]);
        sh(at, &["commit", "-q", "-m", file]);
        run_text(&r.host, at, &["rev-parse", "HEAD"]).unwrap().trim().to_string()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_head_that_moved_after_the_primary_ref_was_fetched_replaces_the_stale_ref() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        let old = node_commit(&r, at, "one.txt");
        fetch_back(&r.store, &wt).unwrap();
        assert_eq!(crate::git::branch_tip(&r.main, "feat").unwrap(), old);
        sh(at, &["checkout", "-q", "--detach"]);
        let new = node_commit(&r, at, "two.txt");
        let got = fetch_back(&r.store, &wt).unwrap().unwrap();
        assert_eq!(got, Fetched { branch: "feat".into(), head: new.clone() });
        assert_eq!(crate::git::branch_tip(&r.main, "feat").unwrap(), new);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_branch_renamed_by_the_worker_is_followed() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        node_commit(&r, at, "one.txt");
        fetch_back(&r.store, &wt).unwrap();
        sh(at, &["checkout", "-q", "-b", "feat-clean"]);
        let new = node_commit(&r, at, "two.txt");
        let got = fetch_back(&r.store, &wt).unwrap().unwrap();
        assert_eq!(got.branch, "feat-clean");
        assert_eq!(crate::git::branch_tip(&r.main, "feat-clean").unwrap(), new);
        assert_eq!(r.store.worktree(wt.id).unwrap().branch.as_deref(), Some("feat-clean"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_that_never_committed_leaves_the_primary_ref_alone() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        sh(&r.main, &["branch", "feat", "main"]);
        primary_commit(&r, "p.txt");
        let before = crate::git::branch_tip(&r.main, "feat").unwrap();
        assert_eq!(fetch_back(&r.store, &wt).unwrap(), None);
        assert_eq!(crate::git::branch_tip(&r.main, "feat").unwrap(), before);
        assert_eq!(r.store.worktree(wt.id).unwrap().branch.as_deref(), Some("feat"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_judged_node_head_ships_past_a_stale_primary_ref() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        node_commit(&r, at, "one.txt");
        fetch_back(&r.store, &wt).unwrap();
        sh(at, &["checkout", "-q", "-b", "feat-clean"]);
        let head = node_commit(&r, at, "two.txt");
        let session = r.store.add_session(wt.id, "echo", "w", None, None).unwrap();
        r.store.add_verdict(session.id, None, Some(&head), "concluded_pass", "r", None, "", session.id).unwrap();
        let shipped = match crate::autopilot::ship(&r.store, &session) {
            Ok(s) => s,
            Err(un) => panic!("{}", un.why()),
        };
        assert_eq!(shipped.branch, "feat-clean");
        assert_eq!(std::fs::read_to_string(r.main.join("two.txt")).unwrap(), "n\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_branch_checked_out_on_the_primary_is_fetched_beside_it_and_shipped_from_the_node_head() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        node_commit(&r, at, "one.txt");
        fetch_back(&r.store, &wt).unwrap();
        let left = r._src.path().join("left-behind");
        sh(&r.main, &["worktree", "add", "-q", &left.to_string_lossy(), "feat"]);
        let stale = crate::git::branch_tip(&r.main, "feat").unwrap();
        node_commit(&r, at, "two.txt");
        let head = node_commit(&r, at, "three.txt");
        let got = fetch_back(&r.store, &wt).unwrap().unwrap();
        assert_eq!(got.head, head);
        assert_eq!(crate::git::branch_tip(&r.main, "feat").unwrap(), stale);
        assert_eq!(tip_ref(&r.main, "feat"), node_ref("feat"));
        assert_eq!(String::from_utf8_lossy(&local(&r.main, &["rev-parse", &tip_ref(&r.main, "feat")]).unwrap()).trim(), head);
        let session = r.store.add_session(wt.id, "echo", "w", None, None).unwrap();
        r.store.add_verdict(session.id, None, Some(&head), "concluded_pass", "r", None, "", session.id).unwrap();
        if let Err(un) = crate::autopilot::ship(&r.store, &session) {
            panic!("{}", un.why());
        }
        assert_eq!(std::fs::read_to_string(r.main.join("three.txt")).unwrap(), "n\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_judge_request_names_the_fetched_node_head_or_the_fetch_error() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        let head = node_commit(&r, at, "one.txt");
        let session = r.store.add_session(wt.id, "echo", "w", None, None).unwrap();
        let text = crate::autopilot::judge_request(&r.store, &session);
        assert!(text.contains(&format!("Node head {} on feat.", &head[..9])), "{text}");
        sh(at, &["checkout", "-q", "--orphan", "empty"]);
        let text = crate::autopilot::judge_request(&r.store, &session);
        assert!(text.contains("node head not fetched: "), "{text}");
        let feed = r.store.autopilot_log(20).unwrap();
        assert!(feed.iter().any(|e| e.text.contains("node head not fetched: ")), "{feed:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_pass_with_an_unread_file_is_refused() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        let at = Path::new(&wt.path);
        node_commit(&r, at, "one.txt");
        let worker = r.store.add_session(wt.id, "echo", "w", None, None).unwrap();
        let sup = crate::projects::ensure_supervisor(&r.store, &r.home.path().join("sup")).unwrap();
        let parent = r.store.add_session(r.store.main_worktree(sup.id).unwrap().id, "echo", "boss", None, None).unwrap();
        r.store.set_parent(worker.id, Some(parent.id)).unwrap();
        let api = crate::tools::StoreApi::new(r.store.clone());
        let err = api.call("judge_session", &serde_json::json!({"id": worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check one.txt boundary check one.txt acceptance criteria one.txt"}), parent.id).unwrap_err();
        assert!(err.contains("one.txt"), "{err}");
        api.call("read_diff_part", &serde_json::json!({"id": worker.id.to_string(), "path": "one.txt", "part": 0}), parent.id).unwrap();
        api.call("judge_session", &serde_json::json!({"id": worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check one.txt boundary check one.txt acceptance criteria one.txt"}), parent.id).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn leak_a_node_branch_reaches_the_primary_before_its_worktree_goes() {
        let r = rig().await;
        let node = node_id(&r);
        let issue = r.store.add_issue(&agentbench_core::NewIssue { project_id: r.project.id, title: "far".into(), ..Default::default() }).unwrap();
        let wt = add_worktree(&r.store, &r.host, node, &r.project, &format!("issue-{}-far", issue.id), None).unwrap();
        r.store.add_session(wt.id, "echo", "w", None, Some(issue.id)).unwrap();
        let head = node_commit(&r, Path::new(&wt.path), "far.txt");
        let users = r.store.sessions().unwrap();
        users.iter().for_each(|s| r.store.delete_session(s.id).unwrap());
        let _ = crate::projects::remove_worktree(&r.store, wt.id, false).unwrap();
        assert!(local(&r.main, &["cat-file", "-e", &head]).is_ok(), "the commit made after the last fetch is on the primary");
        let done = agentbench_core::IssuePatch { state: Some(agentbench_core::IssueState::Done), ..Default::default() };
        let e = r.store.update_issue(issue.id, &done).expect_err("the node's commits are not merged");
        assert!(e.0.contains("unmerged work"), "{}", e.0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_scan_finds_a_branch_left_in_a_node_clone_and_a_drop_deletes_it_there_too() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "swarm-left-behind", None).unwrap();
        let head = node_commit(&r, Path::new(&wt.path), "left.txt");
        let clone = main_of(Path::new(&wt.path)).unwrap();
        sh(&clone, &["worktree", "remove", &wt.path]);
        r.store.forget_worktree(wt.id).unwrap();
        let busy = |_: &agentbench_core::Session| false;
        let scan = || {
            let hosts = vec![(node, r.host.clone())];
            crate::branches::scan(&r.store, &crate::branches::Scan { now: crate::store::now() + 7_200_000, grace_ms: 1, busy: &busy, remove: true, hosts })
        };
        scan();
        let row = crate::branches::rows(&r.store, false).into_iter().find(|b| b.name == "swarm-left-behind").expect("listed");
        assert_eq!((row.node, row.head.as_str(), row.ahead), (node, head.as_str(), 1));
        assert!(local(&r.main, &["cat-file", "-e", &head]).is_ok(), "its commits are copied to the primary");
        crate::branches::drop_branch(&r.store, r.project.id, "swarm-left-behind", "not wanted", "test").unwrap();
        scan();
        assert!(crate::branches::rows(&r.store, false).is_empty());
        assert!(!crate::git::refs_under(&clone, "refs/heads/").unwrap().iter().any(|(n, _)| n == "swarm-left-behind"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removing_a_node_worktree_cleans_the_node() {
        let r = rig().await;
        let node = node_id(&r);
        let wt = add_worktree(&r.store, &r.host, node, &r.project, "feat", None).unwrap();
        assert!(Path::new(&wt.path).exists());
        crate::projects::remove_worktree(&r.store, wt.id, false).unwrap();
        assert!(!Path::new(&wt.path).exists());
        assert_eq!(r.store.node_of_path(&wt.path).unwrap(), None);
        assert!(r.store.worktrees(Some(r.project.id)).unwrap().iter().all(|w| w.path != wt.path));
    }
}
