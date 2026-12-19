use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LOCK_PREFIX: &str = ".cargo-";
const LOCK_SUFFIX: &str = "lock";

pub fn is_cargo_lock(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(LOCK_PREFIX) && n.ends_with(LOCK_SUFFIX))
}

pub type Noted = Arc<Mutex<Option<String>>>;

#[derive(Debug, PartialEq, Eq)]
pub struct LockEntry {
    pub id: String,
    pub blocked: bool,
    pub pid: u32,
    pub inode: u64,
}

pub fn parse_locks(text: &str) -> Vec<LockEntry> {
    text.lines().filter_map(parse_lock_line).collect()
}

fn parse_lock_line(line: &str) -> Option<LockEntry> {
    let mut tokens = line.split_whitespace();
    let id = tokens.next()?.trim_end_matches(':').to_string();
    let mut kind = tokens.next()?;
    let blocked = kind == "->";
    if blocked {
        kind = tokens.next()?;
    }
    if kind != "FLOCK" {
        return None;
    }
    let pid = tokens.nth(2)?.parse().ok()?;
    let inode = tokens.next()?.rsplit(':').next()?.parse().ok()?;
    Some(LockEntry { id, blocked, pid, inode })
}

pub fn contended(entries: &[LockEntry], tree: &HashSet<u32>) -> Option<(u32, u64)> {
    let waiter = entries.iter().find(|e| e.blocked && tree.contains(&e.pid))?;
    let holder = entries.iter().find(|e| !e.blocked && e.id == waiter.id)?;
    Some((holder.pid, holder.inode))
}

pub fn note(pid: u32, command: &str) -> String {
    format!("[waiting for the cargo lock held by pid {pid} (cmd {command})]")
}

pub fn watch(root: u32, every: Duration) -> (Noted, tokio::task::JoinHandle<()>) {
    let noted: Noted = Arc::default();
    let slot = noted.clone();
    let task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            if let Some(line) = cargo_lock_note(root) {
                if let Ok(mut s) = slot.lock() {
                    *s = Some(line);
                }
                return;
            }
        }
    });
    (noted, task)
}

#[cfg(target_os = "linux")]
pub fn cargo_lock_note(root: u32) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let tree = descendants(root);
    let entries = parse_locks(&std::fs::read_to_string("/proc/locks").ok()?);
    let (holder, inode) = contended(&entries, &tree)?;
    let holds_cargo_lock = std::fs::read_dir(format!("/proc/{holder}/fd"))
        .ok()?
        .flatten()
        .filter(|fd| std::fs::metadata(fd.path()).is_ok_and(|m| m.ino() == inode))
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .any(|path| is_cargo_lock(&path));
    if !holds_cargo_lock {
        return None;
    }
    let raw = std::fs::read(format!("/proc/{holder}/cmdline")).ok()?;
    let joined = String::from_utf8_lossy(&raw).replace('\0', " ");
    let command: String = joined.trim().chars().take(agentbench_core::commands::COUNTED_WIDTH).collect();
    Some(note(holder, &command))
}

#[cfg(not(target_os = "linux"))]
pub fn cargo_lock_note(_root: u32) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn descendants(root: u32) -> HashSet<u32> {
    let mut parents = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(after) = stat.rfind(')').map(|i| &stat[i + 1..]) else {
            continue;
        };
        if let Some(ppid) = after.split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok()) {
            parents.push((pid, ppid));
        }
    }
    let mut tree = HashSet::from([root]);
    loop {
        let before = tree.len();
        for (pid, ppid) in &parents {
            if tree.contains(ppid) {
                tree.insert(*pid);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const LOCKS: &str = "1: FLOCK  ADVISORY  WRITE 4100 00:2f:777 0 EOF\n1: -> FLOCK  ADVISORY  WRITE 4200 00:2f:777 0 EOF\n2: POSIX  ADVISORY  WRITE 9 08:01:5 0 EOF\n";

    #[test]
    fn the_cargo_lock_files_are_recognised_by_name() {
        use std::path::Path;
        assert!(is_cargo_lock(Path::new("/t/debug/.cargo-lock")));
        assert!(is_cargo_lock(Path::new("/t/debug/.cargo-build-lock")));
        assert!(is_cargo_lock(Path::new("/t/debug/.cargo-artifact-lock")));
        assert!(!is_cargo_lock(Path::new("/t/debug/lockfile")));
    }

    #[test]
    fn a_blocked_waiter_in_the_tree_names_the_holder() {
        let entries = parse_locks(LOCKS);
        assert_eq!(entries.len(), 2);
        assert_eq!(contended(&entries, &HashSet::from([4200])), Some((4100, 777)));
        assert_eq!(contended(&entries, &HashSet::from([1])), None);
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn until(mut ok: impl FnMut() -> bool) -> bool {
        for _ in 0..400 {
            if ok() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn flock_missing() -> bool {
        let missing = std::process::Command::new("flock").arg("--version").output().is_err();
        if missing {
            eprintln!("skipped: flock is not installed");
        }
        missing
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn hold(lock: &std::path::Path) -> std::process::Child {
        use std::process::{Command, Stdio};
        std::fs::write(lock, "").unwrap();
        Command::new("flock").arg(lock).args(["sleep", "30"]).stdout(Stdio::null()).spawn().unwrap()
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn held(lock: &std::path::Path) -> bool {
        until(|| {
            !std::process::Command::new("flock")
                .arg("-n")
                .arg(lock)
                .arg("true")
                .status()
                .is_ok_and(|s| s.success())
        })
        .await
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_child_waiting_on_a_held_cargo_lock_names_the_holder() {
        use std::process::{Command, Stdio};
        if flock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(".cargo-build-lock");
        let mut holder = hold(&lock);
        let holder_pid = holder.id();
        assert!(held(&lock).await, "the holder never took the lock");
        let mut waiter = Command::new("sh")
            .arg("-c")
            .arg(format!("flock {} true", lock.display()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (noted, task) = watch(waiter.id(), Duration::from_millis(50));
        let got = until(|| noted.lock().unwrap().is_some()).await;
        let seen = noted.lock().unwrap().clone();
        task.abort();
        let _ = holder.kill();
        let _ = waiter.kill();
        let _ = holder.wait();
        let _ = waiter.wait();
        assert!(got, "expected a note");
        let seen = seen.expect("a note");
        assert!(seen.contains(&format!("held by pid {holder_pid}")), "{seen}");
        assert!(seen.contains("sleep 30"), "{seen}");
    }
}
