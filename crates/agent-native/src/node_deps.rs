use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const URL_FILE: &str = "agentbench-url";
const REACHABLE_FILE: &str = "agentbench-reachable";
const PROBE: Duration = Duration::from_secs(20);

pub const HAVE: &str = "have";
pub const REACHABLE: &str = "reachable";
pub const WANT: &str = "want";

fn root(home: &Path) -> PathBuf {
    crate::node_area::area(home).join("deps")
}

pub fn mirror_of(home: &Path, url: &str) -> PathBuf {
    let slug: String = url
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
        .collect();
    root(home).join(format!("{slug}.d"))
}

fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn git(dir: Option<&Path>, args: &[&str], stdin: Stdio) -> Result<String, String> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .stdin(stdin)
        .kill_on_drop(true);
    let out = cmd.output().await.map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

async fn reachable(url: &str) -> bool {
    matches!(
        tokio::time::timeout(
            PROBE,
            git(None, &["ls-remote", "-q", "--", url, "HEAD"], Stdio::null())
        )
        .await,
        Ok(Ok(_))
    )
}

fn rewrite(dir: &Path) -> Option<(String, String, bool)> {
    if let Ok(url) = std::fs::read_to_string(dir.join(URL_FILE)) {
        return Some((url, dir.to_string_lossy().into_owned(), true));
    }
    let url = std::fs::read_to_string(dir.join(REACHABLE_FILE)).ok()?.lines().next()?.to_string();
    Some((url.clone(), url, false))
}

async fn has(mirror: &Path, rev: &str) -> bool {
    mirror.join("HEAD").exists()
        && git(Some(mirror), &["cat-file", "-e", &format!("{rev}^{{commit}}")], Stdio::null())
            .await
            .is_ok()
}

async fn point(mirror: &Path, reference: &str, rev: &str) -> Result<(), String> {
    let held = format!("refs/heads/agentbench/{rev}");
    git(Some(mirror), &["update-ref", &held, rev], Stdio::null()).await?;
    if reference == "HEAD" {
        git(Some(mirror), &["symbolic-ref", "HEAD", &held], Stdio::null()).await?;
    } else {
        git(Some(mirror), &["update-ref", reference, rev], Stdio::null()).await?;
    }
    Ok(())
}

pub async fn serve(home: &Path, args: &[String], pack: Option<&Path>) -> Result<String, String> {
    let [verb, url, reference, rev] = args else {
        return Err("a dependency request takes a verb, url, ref and commit".into());
    };
    if url.starts_with('-') || url.contains("::") || url.chars().any(char::is_control) {
        return Err(format!("{url} is not an allowed remote"));
    }
    if reference != "HEAD" && !(reference.starts_with("refs/") && !reference.contains("..")) {
        return Err(format!("{reference} is not a ref"));
    }
    if !is_oid(rev) {
        return Err(format!("{rev} is not a commit id"));
    }
    let mirror = mirror_of(home, url);
    let known = mirror.join(URL_FILE).exists();
    match verb.as_str() {
        "need" => {
            if has(&mirror, rev).await {
                point(&mirror, reference, rev).await?;
                return Ok(HAVE.into());
            }
            let note = format!("{url}\n{rev}");
            if !known
                && (std::fs::read_to_string(mirror.join(REACHABLE_FILE)).is_ok_and(|n| n == note)
                    || reachable(url).await)
            {
                std::fs::create_dir_all(&mirror).map_err(|e| e.to_string())?;
                std::fs::write(mirror.join(REACHABLE_FILE), note).map_err(|e| e.to_string())?;
                return Ok(REACHABLE.into());
            }
            let held = if known {
                git(
                    Some(&mirror),
                    &["for-each-ref", "--format=%(objectname)", "refs/heads/agentbench"],
                    Stdio::null(),
                )
                .await?
            } else {
                String::new()
            };
            Ok(std::iter::once(WANT).chain(held.lines()).collect::<Vec<_>>().join("\n"))
        }
        "put" => {
            let pack = pack.ok_or("the pack is missing")?;
            std::fs::create_dir_all(&mirror).map_err(|e| e.to_string())?;
            git(Some(&mirror), &["init", "-q", "--bare"], Stdio::null()).await?;
            let file = std::fs::File::open(pack).map_err(|e| e.to_string())?;
            git(Some(&mirror), &["index-pack", "--stdin", "--fix-thin"], Stdio::from(file)).await?;
            point(&mirror, reference, rev).await?;
            std::fs::write(mirror.join(URL_FILE), url).map_err(|e| e.to_string())?;
            tracing::info!("the primary supplied {url} at {rev}");
            Ok(HAVE.into())
        }
        other => Err(format!("{other} is not a dependency request")),
    }
}

pub fn env(home: &Path, mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let Ok(read) = std::fs::read_dir(root(home)) else { return env };
    let mut rewrites: Vec<(String, String, bool)> =
        read.flatten().filter_map(|e| rewrite(&e.path())).collect();
    if !rewrites.iter().any(|r| r.2) {
        return env;
    }
    rewrites.sort();
    if !env.iter().any(|(k, _)| k == "GIT_CONFIG_COUNT") {
        env.extend(crate::unsigned_git_env());
    }
    let mut count: usize = env
        .iter()
        .find(|(k, _)| k == "GIT_CONFIG_COUNT")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    for (url, target, _) in rewrites {
        env.push((format!("GIT_CONFIG_KEY_{count}"), format!("url.{target}.insteadOf")));
        env.push((format!("GIT_CONFIG_VALUE_{count}"), url));
        count += 1;
    }
    env.retain(|(k, _)| k != "GIT_CONFIG_COUNT" && k != "CARGO_NET_GIT_FETCH_WITH_CLI");
    env.push(("GIT_CONFIG_COUNT".into(), count.to_string()));
    env.push(("CARGO_NET_GIT_FETCH_WITH_CLI".into(), "true".into()));
    env
}
