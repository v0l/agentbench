use agent_native::node_deps::{HAVE, REACHABLE, WANT};
use agent_native::remote::RemoteHost;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitDep {
    pub url: String,
    pub reference: String,
    pub rev: String,
}

fn parse_source(source: &str) -> Option<GitDep> {
    let (spec, rev) = source.strip_prefix("git+")?.rsplit_once('#')?;
    let (url, query) = spec.split_once('?').unwrap_or((spec, ""));
    let reference = match query.split_once('=') {
        Some(("branch", b)) => format!("refs/heads/{}", b.replace("%2F", "/")),
        Some(("tag", t)) => format!("refs/tags/{}", t.replace("%2F", "/")),
        _ => "HEAD".to_string(),
    };
    Some(GitDep { url: url.to_string(), reference, rev: rev.to_string() })
}

fn git(main: &Path, args: &[&str], input: &str) -> Result<Vec<u8>, String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(main)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(input.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn text(main: &Path, args: &[&str]) -> Result<String, String> {
    git(main, args, "").map(|o| String::from_utf8_lossy(&o).into_owned())
}

pub fn locked(main: &Path, tree: &str) -> Result<BTreeSet<GitDep>, String> {
    let mut deps = BTreeSet::new();
    for path in text(main, &["ls-tree", "-r", "--full-tree", "--name-only", tree])?
        .lines()
        .filter(|p| p.rsplit('/').next() == Some("Cargo.lock"))
    {
        let lock: toml::Table = text(main, &["cat-file", "blob", &format!("{tree}:{path}")])?
            .parse()
            .map_err(|e| format!("{path}: {e}"))?;
        let packages = lock.get("package").and_then(|p| p.as_array());
        deps.extend(
            packages.into_iter().flatten().filter_map(|p| parse_source(p.get("source")?.as_str()?)),
        );
    }
    Ok(deps)
}

fn holds(main: &Path, rev: &str) -> bool {
    git(main, &["cat-file", "-e", &format!("{rev}^{{commit}}")], "").is_ok()
}

fn cache(main: &Path) -> Result<PathBuf, String> {
    let common = text(main, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let cache = Path::new(common.trim()).join("agentbench-deps");
    if !cache.join("HEAD").exists() {
        git(main, &["init", "-q", "--bare", &cache.to_string_lossy()], "")?;
    }
    Ok(cache)
}

pub fn obtain(main: &Path, dep: &GitDep) -> Result<PathBuf, String> {
    let cache = cache(main)?;
    if holds(&cache, &dep.rev) {
        return Ok(cache);
    }
    let fetch = |specs: &[&str]| {
        let mut args =
            vec!["fetch", "-q", "--no-tags", "--no-write-fetch-head", "--", dep.url.as_str()];
        args.extend(specs);
        git(&cache, &args, "").map(|_| ())
    };
    let keep = format!("+{}:refs/deps/{}", dep.rev, dep.rev);
    fetch(&[&keep]).or_else(|_| {
        fetch(&["+refs/heads/*:refs/deps/heads/*", "+refs/tags/*:refs/deps/tags/*"])
    })?;
    if holds(&cache, &dep.rev) {
        Ok(cache)
    } else {
        Err(format!("{} has no commit {}", dep.url, dep.rev))
    }
}

fn ask(host: &RemoteHost, verb: &str, dep: &GitDep, pack: Vec<u8>) -> Result<String, String> {
    let args = ["@dep", verb, &dep.url, &dep.reference, &dep.rev].map(str::to_string).to_vec();
    crate::node_git::run(host, Path::new(""), args, pack, false).map(|(t, _)| t)
}

fn send(host: &RemoteHost, main: &Path, dep: &GitDep) -> Result<bool, String> {
    let said = ask(host, "need", dep, Vec::new())?;
    let mut lines = said.lines();
    match lines.next() {
        Some(HAVE | REACHABLE) => return Ok(false),
        Some(WANT) => {}
        _ => return Err(format!("the node answered {said}")),
    }
    let cache = obtain(main, dep)?;
    let mut revs = format!("{}\n", dep.rev);
    for held in lines.filter(|h| holds(&cache, h)) {
        revs.push_str(&format!("^{held}\n"));
    }
    let pack = git(&cache, &["pack-objects", "-q", "--revs", "--stdout"], &revs)?;
    ask(host, "put", dep, pack)?;
    Ok(true)
}

pub fn supply(host: &RemoteHost, main: &Path, tree: &str) {
    let deps = match locked(main, tree) {
        Ok(deps) => deps,
        Err(e) => {
            return tracing::warn!(
                "could not read the lockfiles of {tree} in {}: {e}",
                main.display()
            )
        }
    };
    for dep in deps {
        match send(host, main, &dep) {
            Ok(true) => tracing::info!("gave the node {} at {}", dep.url, dep.rev),
            Ok(false) => {}
            Err(e) => tracing::warn!("could not give the node {} at {}: {e}", dep.url, dep.rev),
        }
    }
}
