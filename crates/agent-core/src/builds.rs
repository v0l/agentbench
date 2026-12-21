use std::path::Path;

pub const STALE_MS: i64 = 6 * 3_600_000;

pub fn under(value: &str, path: &str) -> bool {
    value == path || value.strip_prefix(path).is_some_and(|r| r.starts_with(['/', '\\']))
}

pub struct Holders {
    procs: Vec<(u32, Vec<String>)>,
}

impl Holders {
    pub fn read(proc: &Path) -> Holders {
        let mut procs = Vec::new();
        for entry in std::fs::read_dir(proc).into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let dir = entry.path();
            let mut named = Vec::new();
            if let Ok(env) = std::fs::read(dir.join("environ")) {
                for value in env.split(|b| *b == 0).filter_map(|kv| std::str::from_utf8(kv).ok()).filter_map(|kv| kv.split_once('=').map(|(_, v)| v)) {
                    named.extend(value.split(if cfg!(windows) { ';' } else { ':' }).map(|p| p.trim_end_matches(['/', '\\']).to_string()));
                }
            }
            if let Ok(t) = std::fs::read_link(dir.join("cwd")) {
                named.push(t.to_string_lossy().into_owned());
            }
            for fd in std::fs::read_dir(dir.join("fd")).into_iter().flatten().flatten() {
                if let Ok(t) = std::fs::read_link(fd.path()) {
                    named.push(t.to_string_lossy().into_owned());
                }
            }
            procs.push((pid, named));
        }
        Holders { procs }
    }

    pub fn user_of(&self, path: &Path) -> Option<u32> {
        let path = path.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
        self.procs.iter().find(|(_, named)| named.iter().any(|n| under(n, &path))).map(|(pid, _)| *pid)
    }
}

pub fn used_by(proc: &Path, path: &Path) -> Option<u32> {
    Holders::read(proc).user_of(path)
}

fn modified(path: &Path) -> i64 {
    std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn last_touched(path: &Path) -> i64 {
    let mut latest = modified(path);
    for child in std::fs::read_dir(path).into_iter().flatten().flatten() {
        let p = child.path();
        latest = latest.max(modified(&p));
        if p.is_dir() && !p.is_symlink() {
            for grand in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                latest = latest.max(modified(&grand.path()));
            }
        }
    }
    latest
}

pub fn size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    let own = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            meta.blocks() * 512
        }
        #[cfg(not(unix))]
        {
            meta.len()
        }
    };
    if !meta.is_dir() {
        return own;
    }
    own + std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| size(&e.path())).sum::<u64>()
}

pub fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\']) && name != ".."
}

pub fn sweep_named(root: &Path, proc: &Path, now: i64, stale_ms: i64, names: &[String]) -> Vec<(String, u64)> {
    let mut freed = Vec::new();
    for name in names.iter().filter(|n| safe_name(n)) {
        let path = root.join(name);
        if !path.is_dir() || path.is_symlink() {
            continue;
        }
        if now - last_touched(&path) < stale_ms || used_by(proc, &path).is_some() {
            continue;
        }
        let bytes = size(&path);
        if std::fs::remove_dir_all(&path).is_ok() {
            freed.push((name.clone(), bytes));
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn used_by_per_directory(proc: &Path, path: &Path) -> Option<u32> {
        fn link_under(link: &Path, path: &str) -> bool {
            std::fs::read_link(link).is_ok_and(|t| under(&t.to_string_lossy(), path))
        }
        let path = path.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
        let mut entries: Vec<_> = std::fs::read_dir(proc).ok()?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let dir = entry.path();
            if let Ok(env) = std::fs::read(dir.join("environ")) {
                let named = env
                    .split(|b| *b == 0)
                    .filter_map(|kv| std::str::from_utf8(kv).ok())
                    .filter_map(|kv| kv.split_once('=').map(|(_, v)| v))
                    .any(|v| v.split(':').any(|part| under(part.trim_end_matches(['/', '\\']), &path)));
                if named {
                    return Some(pid);
                }
            }
            if link_under(&dir.join("cwd"), &path) {
                return Some(pid);
            }
            if let Ok(fds) = std::fs::read_dir(dir.join("fd"))
                && fds.flatten().any(|fd| link_under(&fd.path(), &path))
            {
                return Some(pid);
            }
        }
        None
    }

    #[cfg(unix)]
    #[test]
    fn one_read_of_proc_names_the_same_holder_as_a_read_per_directory() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().join("proc");
        let fake = |pid: u32, env: Option<&str>, cwd: Option<&str>, fd: Option<&str>| {
            let d = proc.join(pid.to_string());
            std::fs::create_dir_all(d.join("fd")).unwrap();
            if let Some(env) = env {
                std::fs::write(d.join("environ"), env).unwrap();
            }
            if let Some(cwd) = cwd {
                std::os::unix::fs::symlink(cwd, d.join("cwd")).unwrap();
            }
            if let Some(fd) = fd {
                std::os::unix::fs::symlink(fd, d.join("fd/3")).unwrap();
            }
        };
        std::fs::create_dir_all(&proc).unwrap();
        std::fs::create_dir_all(proc.join("self")).unwrap();
        fake(10, Some("HOME=/h\0CARGO_TARGET_DIR=/t/by-env\0"), None, None);
        fake(11, Some("PATH=/x:/t/in-path/bin:/y\0"), None, None);
        fake(12, None, Some("/t/by-cwd/src"), None);
        fake(13, None, None, Some("/t/by-fd/debug/lib.rlib"));
        fake(14, Some("X=/a/bc\0"), Some("/a/bcd"), Some("/a/bc/file"));
        fake(15, Some("X=/t/other/\0"), None, None);
        let paths = [
            "/t/by-env",
            "/t/by-env/",
            "/t/in-path",
            "/t/by-cwd",
            "/t/by-fd",
            "/t/by-fd/debug",
            "/t/nothing",
            "/t/by-en",
            "/a/b",
            "/a/bc",
            "/a/bcd",
            "/t/other",
            "/a",
        ];
        let holders = Holders::read(&proc);
        for p in paths {
            let p = Path::new(p);
            assert_eq!(holders.user_of(p), used_by_per_directory(&proc, p), "{}", p.display());
            assert_eq!(used_by(&proc, p), used_by_per_directory(&proc, p), "{}", p.display());
        }
        assert_eq!(holders.user_of(Path::new("/t/by-env")), Some(10));
        assert_eq!(holders.user_of(Path::new("/a/b")), None);
        assert_eq!(holders.user_of(Path::new("/t/by-cwd")), Some(12));
        assert_eq!(holders.user_of(Path::new("/t/nothing")), None);
    }

    #[test]
    fn a_name_with_a_separator_or_dots_is_never_swept() {
        assert!(safe_name("demo-7"));
        assert!(!safe_name("../x"));
        assert!(!safe_name(".."));
        assert!(!safe_name("a/b"));
        assert!(!safe_name(""));
    }

    #[cfg(unix)]
    #[test]
    fn only_stale_unused_named_dirs_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("t");
        let proc = dir.path().join("proc");
        std::fs::create_dir_all(root.join("demo-1/debug")).unwrap();
        std::fs::create_dir_all(root.join("demo-2")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::create_dir_all(&proc).unwrap();
        std::fs::write(root.join("demo-1/debug/a"), vec![1u8; 8192]).unwrap();
        let now = last_touched(&root.join("demo-1")) + STALE_MS * 2;
        let busy = proc.join("9");
        std::fs::create_dir_all(&busy).unwrap();
        std::fs::write(busy.join("environ"), format!("CARGO_TARGET_DIR={}", root.join("demo-2").display())).unwrap();
        let names: Vec<String> = ["demo-1", "demo-2", "../escape"].iter().map(|s| s.to_string()).collect();
        let freed = sweep_named(&root, &proc, now, STALE_MS, &names);
        assert_eq!(freed.len(), 1);
        assert_eq!(freed[0].0, "demo-1");
        assert!(freed[0].1 >= 8192);
        assert!(!root.join("demo-1").exists() && root.join("demo-2").exists() && root.join("other").exists());
    }
}
