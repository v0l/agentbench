use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub type Stamp = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

fn stamp_of(path: &Path) -> (PathBuf, Option<(SystemTime, u64)>) {
    let seen = std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    (path.to_path_buf(), seen)
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn git_dir(dir: &Path) -> Option<PathBuf> {
    let dot = dir.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    if dot.is_file() {
        let text = read(&dot)?;
        let target = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
        return Some(if target.is_absolute() { target } else { dir.join(target) });
    }
    (dir.join("HEAD").is_file() && dir.join("objects").is_dir()).then(|| dir.to_path_buf())
}

pub fn common_dir(git_dir: &Path) -> PathBuf {
    match read(&git_dir.join("commondir")) {
        Some(rel) => {
            let p = PathBuf::from(rel);
            if p.is_absolute() { p } else { git_dir.join(p) }
        }
        None => git_dir.to_path_buf(),
    }
}

fn is_sha(text: &str) -> bool {
    text.len() >= 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn ref_sha(common: &Path, name: &str) -> Option<String> {
    if let Some(text) = read(&common.join(name)) {
        return is_sha(&text).then_some(text);
    }
    let packed = read(&common.join("packed-refs"))?;
    packed.lines().find_map(|l| {
        let (sha, r) = l.split_once(' ')?;
        (r == name && is_sha(sha)).then(|| sha.to_string())
    })
}

fn loose_refs(dir: &Path, name: &str, out: &mut std::collections::BTreeMap<String, String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(part) = e.file_name().into_string() else { continue };
        let name = if name.is_empty() { part } else { format!("{name}/{part}") };
        if e.path().is_dir() {
            loose_refs(&e.path(), &name, out);
        } else if let Some(sha) = read(&e.path()).filter(|t| is_sha(t)) {
            out.insert(name, sha);
        }
    }
}

pub fn refs_under(dir: &Path, prefix: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let Some(common) = git_dir(dir).map(|g| common_dir(&g)) else { return out };
    for l in read(&common.join("packed-refs")).unwrap_or_default().lines() {
        if let Some((sha, name)) = l.split_once(' ')
            && let Some(name) = name.strip_prefix(prefix)
            && is_sha(sha)
        {
            out.insert(name.to_string(), sha.to_string());
        }
    }
    loose_refs(&common.join(prefix), "", &mut out);
    out
}

pub fn head_sha(dir: &Path) -> Option<String> {
    let gd = git_dir(dir)?;
    let common = common_dir(&gd);
    let head = read(&gd.join("HEAD"))?;
    match head.strip_prefix("ref:") {
        Some(name) => ref_sha(&common, name.trim()),
        None => is_sha(&head).then_some(head),
    }
}

pub fn branch_sha(dir: &Path, branch: &str) -> Option<String> {
    let common = common_dir(&git_dir(dir)?);
    ref_sha(&common, &format!("refs/heads/{branch}"))
}

pub fn origin_head(dir: &Path) -> Option<String> {
    let common = common_dir(&git_dir(dir)?);
    let text = read(&common.join("refs/remotes/origin/HEAD"))?;
    let target = text.strip_prefix("ref:")?.trim();
    target.strip_prefix("refs/remotes/origin/").map(str::to_string)
}

pub fn remote_names(common: &Path) -> Vec<String> {
    let text = read(&common.join("config")).unwrap_or_default();
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|l| {
            l.trim().strip_prefix("[remote \"")?.strip_suffix("\"]").map(str::to_string)
        })
        .collect();
    if let Some(i) = names.iter().position(|n| n == "origin") {
        names.swap(0, i);
    }
    names
}

pub fn status_stamp(dir: &Path) -> Option<Stamp> {
    let gd = git_dir(dir)?;
    let common = common_dir(&gd);
    let head = gd.join("HEAD");
    let mut out =
        vec![stamp_of(&head), stamp_of(&gd.join("index")), stamp_of(&common.join("packed-refs"))];
    if let Some(name) =
        read(&head).and_then(|t| t.strip_prefix("ref:").map(|n| n.trim().to_string()))
    {
        out.push(stamp_of(&common.join(name)));
    }
    Some(out)
}

pub fn worktree_stamp(dir: &Path) -> Option<Stamp> {
    let gd = git_dir(dir)?;
    let common = common_dir(&gd);
    let mut gits = vec![common.clone()];
    let listed = common.join("worktrees");
    let mut out = vec![stamp_of(&common.join("packed-refs")), stamp_of(&listed)];
    if let Ok(entries) = std::fs::read_dir(&listed) {
        let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        names.sort();
        for p in names {
            out.push(stamp_of(&p.join("gitdir")));
            out.push(stamp_of(&p.join("locked")));
            gits.push(p);
        }
    }
    for g in gits {
        let head = g.join("HEAD");
        out.push(stamp_of(&head));
        if let Some(name) =
            read(&head).and_then(|t| t.strip_prefix("ref:").map(|n| n.trim().to_string()))
        {
            out.push(stamp_of(&common.join(name)));
        }
    }
    Some(out)
}
