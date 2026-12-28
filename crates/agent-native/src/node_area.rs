use agentbench_core::nodes::DiskRow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const GRACE: Duration = Duration::from_secs(600);

pub const SHARED_TARGETS: &str = "/mnt/data";

pub fn area(home: &Path) -> PathBuf {
    home.join(".cache").join("agentbench")
}

pub fn tmp_root(home: &Path) -> PathBuf {
    home.join(".a").join("t")
}

pub fn legacy_tmp_name(session: &str) -> String {
    match uuid::Uuid::parse_str(session) {
        Ok(id) => id.simple().to_string().split_off(20),
        Err(_) => session.to_string(),
    }
}

pub fn tmp_name(session: &str) -> String {
    match uuid::Uuid::parse_str(session) {
        Ok(id) => id.simple().to_string().split_off(22),
        Err(_) => {
            let n = session.chars().count().saturating_sub(10);
            session.chars().skip(n).collect()
        }
    }
}

pub fn target_root(home: &Path) -> PathBuf {
    area(home).join("target")
}

pub fn tmp_for(home: &Path, session: &str) -> PathBuf {
    tmp_root(home).join(tmp_name(session))
}

pub fn remove_tmp(home: &Path, session: &str) {
    for name in [tmp_name(session), legacy_tmp_name(session), session.to_string()] {
        let _ = std::fs::remove_dir_all(tmp_root(home).join(&name));
        let _ = std::fs::remove_dir_all(area(home).join("tmp").join(&name));
    }
}

pub fn target_for(home: &Path, session: &str) -> PathBuf {
    target_root(home).join(session)
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn prepare(home: &Path, session: &str, shared_targets: bool, mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let tmp = tmp_for(home, session);
    if private_dir(&tmp).is_ok() {
        env.retain(|(k, _)| k != "TMPDIR");
        env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
    }
    if shared_targets { env } else { own_target(&target_for(home, session), env) }
}

pub fn own_target(target: &Path, mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    if !env.iter().any(|(k, _)| k == "CARGO_TARGET_DIR") && private_dir(target).is_ok() {
        env.push(("CARGO_TARGET_DIR".into(), target.to_string_lossy().into_owned()));
    }
    env
}

pub fn shared_targets_here() -> bool {
    Path::new(SHARED_TARGETS).is_dir()
}

#[cfg(unix)]
fn owned_by_me(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_me(_: &std::fs::Metadata) -> bool {
    true
}

fn sweep_root(root: &Path, proc: &Path, keep: &HashSet<String>, grace: Duration) -> usize {
    let Ok(read) = std::fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep.contains(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !owned_by_me(&meta) {
            continue;
        }
        let newest = if meta.is_dir() { agent_core::builds::last_touched(&path) } else { meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0) };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default();
        let young = now - newest < grace.as_millis() as i64;
        if young || (meta.is_dir() && agent_core::builds::used_by(proc, &path).is_some()) {
            continue;
        }
        let gone = if meta.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        if gone.is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn sweep(home: &Path, keep: &HashSet<String>, grace: Duration) -> usize {
    sweep_with_proc(home, Path::new("/proc"), keep, grace)
}

pub fn sweep_with_proc(home: &Path, proc: &Path, keep: &HashSet<String>, grace: Duration) -> usize {
    let tmp_keep: HashSet<String> = keep.iter().flat_map(|s| [tmp_name(s), legacy_tmp_name(s), s.clone()]).collect();
    sweep_root(&tmp_root(home), proc, &tmp_keep, grace)
        + sweep_root(&area(home).join("tmp"), proc, &tmp_keep, grace)
        + sweep_root(&target_root(home), proc, keep, grace)
}

#[cfg(unix)]
fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let mut at = path;
    while !at.exists() {
        at = at.parent()?;
    }
    let c = std::ffi::CString::new(at.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let unit = s.f_frsize as u64;
    Some((s.f_bavail as u64 * unit, s.f_blocks as u64 * unit))
}

#[cfg(windows)]
fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    let mut at = path;
    while !at.exists() {
        at = at.parent()?;
    }
    let wide: Vec<u16> = at.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free)
    };
    (ok != 0).then_some((free, total))
}

#[cfg(not(any(unix, windows)))]
fn space(_: &Path) -> Option<(u64, u64)> {
    None
}

pub fn disks(home: &Path) -> Vec<DiskRow> {
    let mut rows = Vec::new();
    let mut add = |label: &str, path: PathBuf| {
        if let Some((free, total)) = space(&path) {
            rows.push(DiskRow { label: label.into(), path: path.to_string_lossy().into_owned(), free, total });
        }
    };
    add("temp", tmp_root(home));
    add("target", if shared_targets_here() { PathBuf::from(SHARED_TARGETS) } else { target_root(home) });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(env: &[(String, String)], key: &str) -> Option<String> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn a_session_gets_a_private_tmpdir_under_the_home() {
        let home = tempfile::tempdir().unwrap();
        let env = prepare(home.path(), "s1", true, vec![("TMPDIR".into(), "/tmp".into()), ("A".into(), "b".into())]);
        let tmp = env_of(&env, "TMPDIR").unwrap();
        assert_eq!(Path::new(&tmp), home.path().join(".a/t/s1"));
        assert!(Path::new(&tmp).is_dir());
        assert_eq!(env.iter().filter(|(k, _)| k == "TMPDIR").count(), 1);
        assert_eq!(env_of(&env, "A").as_deref(), Some("b"));
        assert_eq!(env_of(&env, "CARGO_TARGET_DIR"), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn a_session_tmpdir_fits_a_chromium_singleton_socket() {
        let id = "a397036d-d2f9-4556-9726-aff92287b5aa";
        let home = "/Users/agentbench-super-long-username/home";
        let sock = tmp_for(Path::new(home), id).join("org.chromium.Chromium.XXXXXX/SingletonSocket");
        assert!(sock.as_os_str().len() < 108, "{} bytes: {}", sock.as_os_str().len(), sock.display());
    }

    #[test]
    fn a_session_tmpdir_leaves_room_for_the_unix_sockets_a_gui_test_puts_in_it() {
        const SUN_PATH_MACOS: usize = 104;
        let deepest = "/agent-wl.XXXX/sway-ipc.4294967295.4194304.sock";
        let id = "a397036d-d2f9-4556-9726-aff92287b5aa";
        for home in ["/home/agentbench", "/Users/agentbench", "/home/kieran", "/root"] {
            let tmp = tmp_for(Path::new(home), id);
            let len = tmp.as_os_str().len() + deepest.len();
            assert!(len < SUN_PATH_MACOS, "{len} bytes: {}{deepest}", tmp.display());
        }
        assert_ne!(tmp_for(Path::new("/h"), id), tmp_for(Path::new("/h"), "a397036d-d2f9-4556-9726-aff92287b5ab"));
    }

    #[cfg(unix)]
    #[test]
    fn the_sweep_keeps_the_tmpdir_of_a_live_session_named_by_its_full_id() {
        let home = tempfile::tempdir().unwrap();
        let id = "a397036d-d2f9-4556-9726-aff92287b5aa";
        let env = prepare(home.path(), id, true, Vec::new());
        let tmp = PathBuf::from(env_of(&env, "TMPDIR").unwrap());
        let before_upgrade = tmp_root(home.path()).join(id);
        std::fs::create_dir(&before_upgrade).unwrap();
        let keep = HashSet::from([id.to_string()]);
        assert_eq!(sweep_with_proc(home.path(), &home.path().join("noproc"), &keep, Duration::ZERO), 0);
        assert!(tmp.is_dir() && before_upgrade.is_dir());
        assert_eq!(sweep_with_proc(home.path(), &home.path().join("noproc"), &HashSet::new(), Duration::ZERO), 2);
    }

    #[test]
    fn without_a_shared_target_base_cargo_builds_under_the_home() {
        let home = tempfile::tempdir().unwrap();
        let env = prepare(home.path(), "s1", false, Vec::new());
        let target = env_of(&env, "CARGO_TARGET_DIR").unwrap();
        assert_eq!(Path::new(&target), home.path().join(".cache/agentbench/target/s1"));
        assert!(Path::new(&target).is_dir());
        let kept = prepare(home.path(), "s1", false, vec![("CARGO_TARGET_DIR".into(), "/x".into())]);
        assert_eq!(env_of(&kept, "CARGO_TARGET_DIR").as_deref(), Some("/x"));
    }

    #[cfg(unix)]
    #[test]
    fn the_sweep_removes_dead_sessions_and_keeps_live_ones_and_what_links_point_at() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let precious = outside.path().join("precious.txt");
        std::fs::write(&precious, "keep").unwrap();
        let outside_dir = outside.path().join("dir");
        std::fs::create_dir(&outside_dir).unwrap();
        std::fs::write(outside_dir.join("inner.txt"), "keep").unwrap();

        let live = tmp_for(home.path(), "live");
        let dead = tmp_for(home.path(), "dead");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&dead).unwrap();
        std::fs::write(live.join("cc1"), "x").unwrap();
        std::fs::write(dead.join("cc2"), "x").unwrap();
        std::os::unix::fs::symlink(&precious, dead.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, dead.join("dirlink")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, tmp_root(home.path()).join("toplink")).unwrap();
        std::fs::write(tmp_root(home.path()).join("stray"), "x").unwrap();
        let dead_target = target_for(home.path(), "dead");
        std::fs::create_dir_all(&dead_target).unwrap();

        let keep: HashSet<String> = ["live".to_string()].into();
        let removed = sweep(home.path(), &keep, Duration::ZERO);
        assert_eq!(removed, 4);
        assert!(live.join("cc1").exists());
        assert!(!dead.exists());
        assert!(!dead_target.exists());
        assert!(!tmp_root(home.path()).join("toplink").exists());
        assert!(!tmp_root(home.path()).join("stray").exists());
        assert_eq!(std::fs::read_to_string(&precious).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(outside_dir.join("inner.txt")).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[test]
    fn a_target_dir_with_a_fresh_debug_or_a_running_cargo_survives_an_old_top_mtime() {
        let home = tempfile::tempdir().unwrap();
        let proc = home.path().join("proc");
        std::fs::create_dir_all(&proc).unwrap();
        let fresh = target_for(home.path(), "fresh");
        std::fs::create_dir_all(fresh.join("debug/deps")).unwrap();
        std::fs::write(fresh.join("debug/deps/a.rlib"), "x").unwrap();
        let busy = target_for(home.path(), "busy");
        std::fs::create_dir_all(busy.join("debug")).unwrap();
        let pid = proc.join("7");
        std::fs::create_dir_all(&pid).unwrap();
        std::fs::write(pid.join("environ"), format!("CARGO_TARGET_DIR={}", busy.display())).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        for p in [&fresh, &busy, &busy.join("debug")] {
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        }
        let dead = target_for(home.path(), "dead");
        std::fs::create_dir_all(dead.join("debug")).unwrap();
        for p in [&dead, &dead.join("debug")] {
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        }
        let removed = sweep_with_proc(home.path(), &proc, &HashSet::new(), GRACE);
        assert_eq!(removed, 1);
        assert!(fresh.join("debug/deps/a.rlib").exists());
        assert!(busy.join("debug").exists());
        assert!(!dead.exists());
    }

    #[test]
    fn sweeping_a_home_with_no_area_does_nothing() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(sweep(home.path(), &HashSet::new(), Duration::ZERO), 0);
    }

    #[test]
    fn a_fresh_directory_inside_the_grace_period_survives_the_sweep() {
        let home = tempfile::tempdir().unwrap();
        let fresh = tmp_for(home.path(), "new");
        std::fs::create_dir_all(&fresh).unwrap();
        assert_eq!(sweep(home.path(), &HashSet::new(), GRACE), 0);
        assert!(fresh.exists());
    }

    #[test]
    fn the_disk_rows_report_the_temp_area_and_the_target_base() {
        let home = tempfile::tempdir().unwrap();
        let rows = disks(home.path());
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["temp", "target"]);
        assert!(rows.iter().all(|r| r.total > 0 && r.free <= r.total));
        assert!(rows[0].path.starts_with(&*home.path().to_string_lossy()));
    }
}
