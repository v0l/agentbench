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
    if low.ends_with(".snap") || low.ends_with(".json") && low.contains("/fixtures/api/") || low.ends_with(".png") || low.ends_with(".svg") || low.ends_with(".jpg") || low.ends_with(".gif") || low.ends_with(".webp") || low.ends_with(".mp3") || low.ends_with(".wav") || low.ends_with(".mp4") || low.ends_with(".woff2") || low.ends_with(".ttf") || low.ends_with(".ico") || low.ends_with(".pdf") {
        return true;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub patch: String,
    pub generated: bool,
    pub error: Option<String>,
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
        let (patch, error) = match crate::git::run_pub(dir, &["diff", "--no-color", "--no-ext-diff", "-U3", &format!("{mb}..{tip}"), "--", &path]) {
            Ok(patch) => (patch, None),
            Err(e) => (String::new(), Some(e)),
        };
        files.push(FileDiff { generated: is_generated(&path), patch, error, path });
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

pub fn render_diff_section(changed: &ChangedFiles, budget: usize, session_id: SessionId) -> (String, Vec<(String, Option<usize>)>) {
    let mut out = String::new();
    let mut delivered = Vec::new();
    let mut used = 0usize;
    for file in &changed.files {
        if file.generated {
            out.push_str(&format!("\n- {} (generated, listed only)", file.path));
            continue;
        }
        if let Some(err) = &file.error {
            out.push_str(&format!("\n- {} (diff failed: {err})", file.path));
            continue;
        }
        let parts = split_into_parts(&file.patch, PART_CHARS);
        out.push_str(&format!("\n- {} ({} diff part(s))", file.path, parts.len()));
        let mut inlined = 0usize;
        for (i, part) in parts.iter().enumerate() {
            if used + part.len() > budget {
                break;
            }
            used += part.len();
            out.push_str(&format!("\n--- {} part {i} of {} ---\n{part}", file.path, parts.len()));
            inlined = i + 1;
        }
        if inlined == parts.len() && !parts.is_empty() {
            if parts.len() == 1 {
                delivered.push((file.path.clone(), None));
            } else {
                for i in 0..parts.len() {
                    delivered.push((file.path.clone(), Some(i)));
                }
            }
        }
        if inlined < parts.len() {
            let first = inlined;
            out.push_str(&format!("\n... read the remaining {} part(s) of {} with read_diff_part id={} path={} part={}..{}", parts.len() - inlined, file.path, session_id, file.path, first, parts.len() - 1));
            for i in 0..inlined {
                delivered.push((file.path.clone(), Some(i)));
            }
        }
    }
    (out, delivered)
}

pub fn error_files(changed: &ChangedFiles) -> Vec<String> {
    changed.files.iter().filter(|f| !f.generated && f.error.is_some()).map(|f| f.path.clone()).collect()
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
    changed.files.iter().filter(|f| !f.generated && (f.error.is_some() || {
        let count = split_into_parts(&f.patch, PART_CHARS).len().max(1);
        !(read_paths(store, session, head).iter().any(|p| p == &f.path) && count == 1 || all_parts_read(store, session, head, &f.path, count))
    })).map(|f| f.path.clone()).collect()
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
        for p in ["Cargo.lock", "crates/core/tests/fixtures/api/v99/schema.json", "src/x.snap", "src/x.png", "assets/logo.svg"] {
            assert!(is_generated(p), "{p}");
        }
        for p in ["crates/server/src/tools.rs", "crates/core/src/lib.rs", "README.md", "fixtures/manual.txt", "tests/fixtures/helper.rs", "src/gen/mod.rs", "src/generated/script.ts", "tests/fixtures/api/v99/helper.rs", "crates/x/src/lib.rs"] {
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
    fn budget_stops_inlining_and_only_inlined_parts_count_as_delivered() {
        let changed = ChangedFiles {
            head: Some("abc".into()),
            base: None,
            main_checkout: false,
            error: None,
            files: vec![
                FileDiff { path: "src/a.rs".into(), patch: "a\n".repeat(10), generated: false, error: None },
                FileDiff { path: "src/b.rs".into(), patch: "b\n".repeat(10), generated: false, error: None },
                FileDiff { path: "src/c.rs".into(), patch: "c\n".repeat(10), generated: false, error: None },
            ],
        };
        let (text, delivered) = render_diff_section(&changed, 25, SessionId(uuid::Uuid::new_v4()));
        assert!(text.contains("src/a.rs"));
        assert!(!text.contains("src/c.rs part 0"), "{text}");
        assert!(text.contains("read_diff_part"), "{text}");
        assert_eq!(delivered, vec![("src/a.rs".to_string(), None)]);
        let inlined: usize = delivered.iter().map(|_| 1).sum();
        assert_eq!(inlined, 1);
    }

    #[test]
    fn error_file_is_not_readable_and_blocks_a_pass() {
        let changed = ChangedFiles {
            head: Some("abc".into()),
            base: None,
            main_checkout: false,
            error: None,
            files: vec![FileDiff { path: "src/bad.rs".into(), patch: String::new(), generated: false, error: Some("boom".into()) }],
        };
        assert_eq!(error_files(&changed), vec!["src/bad.rs"]);
        let store = Store::memory().unwrap();
        let session = SessionId(uuid::Uuid::new_v4());
        assert_eq!(unread_files(&store, session, &changed), vec!["src/bad.rs"]);
        let (text, delivered) = render_diff_section(&changed, FIRST_PART_CHARS, session);
        assert!(text.contains("diff failed: boom"), "{text}");
        assert!(delivered.is_empty());
    }

    #[test]
    fn review_must_cover_each_section_and_file() {
        let changed = ChangedFiles {
            head: Some("abc".into()),
            base: None,
            main_checkout: false,
            files: vec![
                FileDiff { path: "src/a.rs".into(), patch: String::new(), generated: false, error: None },
                FileDiff { path: "Cargo.lock".into(), patch: String::new(), generated: true, error: None },
            ],
            error: None,
        };
        assert!(validate_review("duplicate check src/a.rs boundary check acceptance criteria src/a.rs", &changed).is_ok());
        assert!(validate_review("duplicate check boundary acceptance", &changed).is_err());
    }
}
