use crate::store::Store;
use agentbench_core::{Session, SessionId};
use std::path::Path;

pub const PART_CHARS: usize = 24_000;
pub const FIRST_PART_CHARS: usize = 24_000;

pub fn is_generated(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    let low = path.to_lowercase();
    if base == "Cargo.lock" || base == "bun.lock" || base == "package-lock.json" || base == "yarn.lock" || base == "pnpm-lock.yaml" || base == "Gemfile.lock" {
        return true;
    }
    if low.contains("/fixtures/api/") || low.contains("tests/fixtures/") || low.ends_with(".snap") {
        return true;
    }
    if low.ends_with(".generated.rs") || low.ends_with(".generated.ts") || low.ends_with(".gen.rs") || low.ends_with(".gen.ts") {
        return true;
    }
    if low.contains("/generated/") || low.contains("/gen/") {
        return true;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub patch: String,
    pub generated: bool,
}

pub fn parse_name_status(out: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in out.lines() {
        let mut it = line.split('\t');
        let Some(status) = it.next() else { continue };
        match status.chars().next() {
            Some('R') | Some('C') => {
                let _ = it.next();
                if let Some(new) = it.next() {
                    paths.push(new.to_string());
                }
            }
            Some('A') | Some('M') | Some('D') | Some('T') => {
                if let Some(p) = it.next() {
                    paths.push(p.to_string());
                }
            }
            _ => {}
        }
    }
    paths
}

pub fn split_into_parts(patch: &str, max_chars: usize) -> Vec<String> {
    if patch.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    for line in patch.split_inclusive('\n') {
        if !current.is_empty() && current.len() + line.len() > max_chars {
            parts.push(std::mem::take(&mut current));
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

pub struct ChangedFiles {
    pub head: Option<String>,
    pub base: Option<String>,
    pub files: Vec<FileDiff>,
    pub error: Option<String>,
    pub main_checkout: bool,
}

pub fn changed_files(store: &Store, session: &Session) -> ChangedFiles {
    let (Ok(project), Ok(tree)) = (store.project(session.project_id), store.worktree(session.worktree_id)) else {
        return ChangedFiles { head: None, base: None, files: Vec::new(), error: Some("the project or worktree is gone".into()), main_checkout: false };
    };
    let head = crate::git::head(Path::new(&tree.path));
    if tree.main {
        return ChangedFiles { head, base: None, files: Vec::new(), error: None, main_checkout: true };
    }
    let Some(default) = crate::git::default_branch(Path::new(&project.path), project.default_branch.as_deref()) else {
        return ChangedFiles { head, base: None, files: Vec::new(), error: Some("the default branch is unknown".into()), main_checkout: false };
    };
    let Some(tip) = &head else {
        return ChangedFiles { head: None, base: None, files: Vec::new(), error: Some("the branch has no head".into()), main_checkout: false };
    };
    let dir = Path::new(&tree.path);
    let mb = match crate::git::merge_base(dir, &default, tip) {
        Ok(mb) => mb,
        Err(e) => return ChangedFiles { head, base: Some(default), files: Vec::new(), error: Some(e), main_checkout: false },
    };
    let range = format!("{mb}..{tip}");
    let name_status = match crate::git::run_pub(dir, &["diff", "--name-status", "-M", &range]) {
        Ok(s) => s,
        Err(e) => return ChangedFiles { head, base: Some(default), files: Vec::new(), error: Some(e), main_checkout: false },
    };
    let mut files = Vec::new();
    for path in parse_name_status(&name_status) {
        let patch = crate::git::run_pub(dir, &["diff", "--no-color", "--no-ext-diff", "-U3", &format!("{mb}..{tip}"), "--", &path]).unwrap_or_default();
        files.push(FileDiff { generated: is_generated(&path), patch, path });
    }
    ChangedFiles { head, base: Some(default), files, error: None, main_checkout: false }
}

fn key(session: SessionId) -> String {
    format!("judge_diff_read_{session}")
}

fn put_read(store: &Store, session: SessionId, head: &str, path: &str) -> Result<(), String> {
    let mut entries: Vec<(String, Vec<String>)> = read_all(store, session).unwrap_or_default();
    entries.retain(|(h, _)| h == head);
    match entries.iter_mut().find(|(h, _)| h == head) {
        Some(entry) if !entry.1.iter().any(|p| p == path) => entry.1.push(path.to_string()),
        Some(_) => {}
        None => entries.push((head.to_string(), vec![path.to_string()])),
    }
    store.set_setting(&key(session), &serde_json::to_string(&entries).map_err(|e| e.to_string())?).map_err(|e| e.0)
}

pub fn record_read(store: &Store, session: SessionId, head: &str, path: &str) -> Result<(), String> {
    put_read(store, session, head, path)
}

pub fn record_part(store: &Store, session: SessionId, head: &str, path: &str, part: usize) -> Result<(), String> {
    put_read(store, session, head, &format!("{path}#{part}"))
}

pub fn all_parts_read(store: &Store, session: SessionId, head: &str, path: &str, count: usize) -> bool {
    let read = read_paths(store, session, head);
    (0..count).all(|i| read.iter().any(|p| p == &format!("{path}#{i}")))
}

pub fn read_all(store: &Store, session: SessionId) -> Option<Vec<(String, Vec<String>)>> {
    let raw = store.setting(&key(session)).ok().flatten()?;
    serde_json::from_str(&raw).ok()
}

pub fn read_paths(store: &Store, session: SessionId, head: &str) -> Vec<String> {
    read_all(store, session)
        .and_then(|entries| entries.into_iter().find(|(h, _)| h == head).map(|(_, paths)| paths))
        .unwrap_or_default()
}

pub fn unread_files(store: &Store, session: SessionId, changed: &ChangedFiles) -> Vec<String> {
    let Some(head) = &changed.head else { return Vec::new() };
    changed.files.iter().filter(|f| !f.generated && {
        let count = split_into_parts(&f.patch, PART_CHARS).len().max(1);
        !(read_paths(store, session, head).iter().any(|p| p == &f.path) && count == 1 || all_parts_read(store, session, head, &f.path, count))
    }).map(|f| f.path.clone()).collect()
}

pub fn validate_review(review: &str, changed: &ChangedFiles) -> Result<(), String> {
    let lower = review.to_lowercase();
    for (label, needle) in [("duplicate", "duplicate"), ("boundary", "boundary"), ("acceptance", "acceptance")] {
        if !lower.contains(needle) {
            return Err(format!("the review needs a {label} section"));
        }
    }
    let reviewable: Vec<&str> = changed.files.iter().filter(|f| !f.generated).map(|f| f.path.as_str()).collect();
    if reviewable.is_empty() {
        return Ok(());
    }
    let missing: Vec<&str> = reviewable.into_iter().filter(|p| !review.contains(p)).collect();
    if !missing.is_empty() {
        return Err(format!("the review must name every reviewed file, missing: {}", missing.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_files_are_listed_not_reviewed() {
        for p in ["Cargo.lock", "crates/core/tests/fixtures/api/v99/schema.json", "src/x.snap", "src/gen/mod.rs"] {
            assert!(is_generated(p), "{p}");
        }
        for p in ["crates/server/src/tools.rs", "crates/core/src/lib.rs", "README.md", "fixtures/manual.txt"] {
            assert!(!is_generated(p), "{p}");
        }
    }

    #[test]
    fn name_status_parses_renames_to_the_new_path() {
        let out = "M\tsrc/a.rs\nR100\tsrc/old.rs\tsrc/new.rs\nA\tcrates/x.rs\n";
        assert_eq!(parse_name_status(out), vec!["src/a.rs", "src/new.rs", "crates/x.rs"]);
    }

    #[test]
    fn parts_never_split_a_line() {
        let patch = "one\ntwo\nthree\nfour\n";
        let parts = split_into_parts(patch, 8);
        assert!(parts.iter().all(|p| p.ends_with('\n')));
        assert_eq!(parts.concat(), patch);
    }

    #[test]
    fn review_must_cover_each_section_and_file() {
        let changed = ChangedFiles {
            head: Some("abc".into()),
            base: None,
            main_checkout: false,
            files: vec![
                FileDiff { path: "src/a.rs".into(), patch: String::new(), generated: false },
                FileDiff { path: "Cargo.lock".into(), patch: String::new(), generated: true },
            ],
            error: None,
        };
        assert!(validate_review("duplicate check src/a.rs boundary check acceptance criteria src/a.rs", &changed).is_ok());
        assert!(validate_review("duplicate check boundary acceptance", &changed).is_err());
    }
}
