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
    crate::git::default_branch(Path::new(&project.path), project.branch.as_deref()).ok_or_else(|| "the project has no default branch".to_string())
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

pub fn add_worktree(store: &Store, host: &Arc<RemoteHost>, node: Id, project: &Project, branch: &str, base: Option<&str>) -> Result<Worktree, String> {
    let (dest, _) = onboard(host, project)?;
    let path = crate::git::sibling_path(&dest, branch);
    let target = path.to_string_lossy().into_owned();
    let exists = run_text(host, &dest, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
    let mut args = vec!["worktree", "add"];
    if exists {
        args.extend([target.as_str(), branch]);
    } else {
        args.extend(["-b", branch, target.as_str()]);
        if let Some(b) = base {
            args.push(b);
        }
    }
    run_text(host, &dest, &args)?;
    let head = run_text(host, &path, &["rev-parse", "HEAD"]).ok();
    route(&path, host.clone());
    store.add_node_worktree(project.id, &target, Some(branch), head.as_deref(), node).map_err(|e| e.0)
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

pub fn fetch_back(store: &Store, tree: &Worktree) -> Result<bool, String> {
    let Some(branch) = tree.branch.as_deref().filter(|_| !tree.main) else { return Ok(false) };
    let Some(host) = remote(Path::new(&tree.path)) else { return Ok(false) };
    let project = store.project(tree.project_id).map_err(|e| e.0)?;
    let default = default_of(&project)?;
    let node_main = main_of(Path::new(&tree.path)).ok_or_else(|| "bad worktree path".to_string())?;
    let args = ["bundle", "create", "-", &format!("refs/heads/{branch}"), &format!("^refs/heads/{default}")].iter().map(|s| s.to_string()).collect();
    let bundle = match run(&host, &node_main, args, Vec::new(), true) {
        Ok((_, b)) => b,
        Err(e) if e.contains("empty bundle") => return Ok(false),
        Err(e) => return Err(e),
    };
    let file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    std::fs::write(file.path(), &bundle).map_err(|e| e.to_string())?;
    let spec = format!("+refs/heads/{branch}:refs/heads/{branch}");
    local(Path::new(&project.path), &["fetch", "-q", &file.path().to_string_lossy(), &spec])?;
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::git::testing;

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

    fn node_id(rig: &Rig) -> Id {
        let (token, _) = rig.store.new_node_link("box").unwrap();
        match rig.store.pair_node(&token, "box", &crate::nodes::Seen { version: "1".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into() }).unwrap() {
            crate::nodes::Pair::Paired { id, .. } => id,
            _ => panic!("not paired"),
        }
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
        assert!(fetch_back(&r.store, &wt).unwrap());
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
