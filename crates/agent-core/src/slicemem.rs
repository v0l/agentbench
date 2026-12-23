use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SliceMemory {
    pub current: u64,
    pub max: Option<u64>,
    pub oom_kill: u64,
}

pub fn parse_limit(text: &str) -> Option<u64> {
    match text.trim() {
        "max" => None,
        n => n.parse().ok(),
    }
}

pub fn parse_oom_kill(events: &str) -> u64 {
    events
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill ")?.trim().parse().ok())
        .unwrap_or(0)
}

pub fn read_dir(dir: &Path) -> Option<SliceMemory> {
    let current = std::fs::read_to_string(dir.join("memory.current")).ok()?.trim().parse().ok()?;
    let max = std::fs::read_to_string(dir.join("memory.max")).ok().and_then(|t| parse_limit(&t));
    let oom_kill =
        std::fs::read_to_string(dir.join("memory.events")).map(|t| parse_oom_kill(&t)).unwrap_or(0);
    Some(SliceMemory { current, max, oom_kill })
}

pub fn free(mem: &SliceMemory) -> Option<u64> {
    mem.max.map(|m| m.saturating_sub(mem.current))
}

pub fn holds_start(mem: &SliceMemory, job_peak: u64) -> Option<String> {
    let max = mem.max?;
    let job_peak = job_peak.min(max);
    if job_peak == 0 || max.saturating_sub(mem.current) >= job_peak {
        return None;
    }
    Some(format!(
        "held: workers slice at {} of {max} bytes, one job needs {job_peak} bytes",
        mem.current
    ))
}

pub fn status_line(mem: &SliceMemory, job_peak: u64) -> String {
    let max = mem.max.map(|m| m.to_string()).unwrap_or_else(|| "max".into());
    format!(
        "workers slice: {} of {max} bytes in use, {} oom kills, biggest job peak seen {job_peak} bytes",
        mem.current, mem.oom_kill
    )
}

pub fn killed_text(mem: &SliceMemory, others: &[(String, u64)]) -> String {
    let max = mem.max.map(|m| m.to_string()).unwrap_or_else(|| "max".into());
    let mut biggest: Vec<&(String, u64)> = others.iter().collect();
    biggest.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let names: Vec<String> = biggest.iter().take(3).map(|(n, b)| format!("{n} {b} bytes")).collect();
    let list = if names.is_empty() { String::new() } else { format!(": the biggest are {}", names.join(", ")) };
    format!(
        "{}: the workers slice is out of memory ({} of {max} bytes, {} other scopes{list}). This is a capacity limit, not your command: wait for other jobs to finish or lower RUST_TEST_THREADS, do not retry at once",
        crate::jobs::KERNEL_KILL_PREFIX,
        mem.current,
        others.len()
    )
}

pub fn threads_for(free_bytes: u64, per_thread_peak: u64, cpus: u64) -> u64 {
    if per_thread_peak == 0 {
        return cpus.max(1);
    }
    (free_bytes / per_thread_peak).clamp(1, cpus.max(1))
}

#[cfg(target_os = "linux")]
pub fn root_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let unit = format!("{}.slice", crate::cap::root_slice());
        let out = std::process::Command::new("systemctl")
            .args(["--user", "show", &unit, "-p", "ControlGroup", "--value"])
            .output()
            .ok()?;
        let group = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let dir = PathBuf::from(format!("/sys/fs/cgroup{group}"));
        (!group.is_empty() && dir.is_dir()).then_some(dir)
    })
    .clone()
}

#[cfg(not(target_os = "linux"))]
pub fn root_dir() -> Option<PathBuf> {
    None
}

pub fn read_root(root: Option<&Path>) -> Option<SliceMemory> {
    read_dir(root?)
}

pub fn slice_was_the_limit(mem: &SliceMemory, kills_before: u64, job_cap_bytes: u64) -> bool {
    let Some(max) = mem.max else { return false };
    mem.oom_kill > kills_before && max.saturating_sub(mem.current) < job_cap_bytes
}

thread_local! {
    static WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn walks_on_this_thread() -> u64 {
    WALKS.with(|w| w.get())
}

fn scope_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    WALKS.with(|w| w.set(w.get() + 1));
    let is_dir = |e: &std::fs::DirEntry| e.file_type().map(|t| t.is_dir()).unwrap_or(false);
    let mut out = Vec::new();
    let Ok(sessions) = std::fs::read_dir(root) else { return out };
    for s in sessions.flatten().filter(is_dir) {
        let Ok(inner) = std::fs::read_dir(s.path()) else { continue };
        for scope in inner.flatten() {
            let name = scope.file_name().to_string_lossy().to_string();
            if name.ends_with(".scope") && is_dir(&scope) {
                out.push((name, scope.path()));
            }
        }
    }
    out
}

pub fn scopes_under(root: &Path) -> Vec<(String, u64)> {
    scope_dirs(root).into_iter().filter_map(|(name, path)| read_dir(&path).map(|m| (name, m.current))).collect()
}

fn holds_nothing(slice: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(slice) else { return false };
    let no_scope = entries.flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".scope"));
    let no_procs = std::fs::read_to_string(slice.join("cgroup.procs")).is_ok_and(|p| p.trim().is_empty());
    no_scope && no_procs
}

pub fn empty_slices(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".slice") && e.path().is_dir() && holds_nothing(&e.path()))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

pub fn clean_empty_slices(root: &Path) -> usize {
    remove_slices(root, &empty_slices(root))
}

pub fn remove_slices(root: &Path, slices: &[String]) -> usize {
    let removed = slices.iter().filter(|s| std::fs::remove_dir(root.join(s)).is_ok()).count();
    if removed > 0 {
        tracing::info!(count = removed, "removed empty worker slices");
    }
    removed
}

pub fn killed_note_since(oom_before: Option<u64>, job_cap_mb: u64) -> Option<String> {
    killed_note_in(&root_dir()?, oom_before, job_cap_mb)
}

pub fn killed_note_in(root: &Path, oom_before: Option<u64>, job_cap_mb: u64) -> Option<String> {
    let before = oom_before?;
    let mem = read_dir(root)?;
    if !slice_was_the_limit(&mem, before, job_cap_mb << 20) {
        return None;
    }
    Some(killed_text(&mem, &scopes_under(root)))
}

pub fn scope_peaks_under(root: &Path) -> u64 {
    scope_dirs(root)
        .into_iter()
        .map(|(_, path)| std::fs::read_to_string(path.join("memory.peak")).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0))
        .max()
        .unwrap_or(0)
}

pub fn job_peak_from(root: Option<&Path>, table_peak: u64) -> u64 {
    root.map(scope_peaks_under).unwrap_or(0).max(table_peak)
}

pub fn oom_kills_now() -> Option<u64> {
    read_root(root_dir().as_deref()).map(|m| m.oom_kill)
}

pub fn report() -> String {
    let Some(root) = root_dir() else { return "workers slice: not found".into() };
    let Some(mem) = read_dir(&root) else { return format!("workers slice: {} unreadable", root.display()) };
    let walked = std::time::Instant::now();
    let mut scopes = scopes_under(&root);
    let walk_ms = walked.elapsed().as_secs_f64() * 1000.0;
    scopes.sort_by_key(|s| std::cmp::Reverse(s.1));
    let mut out = format!("{}\ncgroup {}\n{} scopes, walk {walk_ms:.1} ms", status_line(&mem, largest_job_peak_bytes(Some(&root))), root.display(), scopes.len());
    for (n, b) in scopes.iter().take(5) {
        out.push_str(&format!("\n  {n} {b} bytes"));
    }
    out
}

pub fn largest_job_peak_bytes(root: Option<&Path>) -> u64 {
    let table = crate::cap::usage().iter().map(|u| u.peak_mb << 20).max().unwrap_or(0);
    job_peak_from(root, table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_slice(root: &Path, name: &str, procs: &str, scope: bool) {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("cgroup.procs"), procs).unwrap();
        if scope {
            std::fs::create_dir_all(d.join("run-1.scope")).unwrap();
        }
    }

    #[test]
    fn only_slices_with_no_scope_and_no_process_are_cleaned() {
        let d = tempfile::tempdir().unwrap();
        fake_slice(d.path(), "w-empty.slice", "", false);
        fake_slice(d.path(), "w-scoped.slice", "", true);
        fake_slice(d.path(), "w-busy.slice", "123\n", false);
        std::fs::create_dir_all(d.path().join("not-a-unit")).unwrap();
        assert_eq!(empty_slices(d.path()), vec!["w-empty.slice".to_string()]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_slice_that_got_a_job_after_it_was_listed_is_left_running() {
        if !crate::jobs::scope::available() {
            return;
        }
        let root = format!("abt{}sweep", std::process::id());
        let (idle, busy) = (format!("{root}-idle.slice"), format!("{root}-busy.slice"));
        let run = |slice: &str, program: &[&str]| {
            let mut c = std::process::Command::new("systemd-run");
            c.args(["--user", "--scope", "--quiet", &format!("--slice={slice}"), "--"]).args(program);
            c
        };
        let systemctl = |args: &[&str]| {
            let out = std::process::Command::new("systemctl").arg("--user").args(args).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        for slice in [&idle, &busy] {
            assert!(run(slice, &["true"]).status().unwrap().success());
        }
        let group = systemctl(&["show", &format!("{root}.slice"), "-p", "ControlGroup", "--value"]);
        let dir = PathBuf::from(format!("/sys/fs/cgroup{group}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while empty_slices(&dir).len() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let listed = empty_slices(&dir);
        let mut job = run(&busy, &["sleep", "30"]).spawn().unwrap();
        while empty_slices(&dir).contains(&busy) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let removed = remove_slices(&dir, &listed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let ended = job.try_wait().unwrap();
        let idle_left = dir.join(&idle).exists();
        let _ = job.kill();
        let _ = job.wait();
        systemctl(&["stop", &format!("{root}.slice")]);
        assert_eq!(listed.len(), 2, "{listed:?}");
        assert!(ended.is_none(), "the running job was killed: {ended:?}");
        assert!(!idle_left, "the idle slice is still there");
        assert_eq!(removed, 1);
    }

    #[test]
    fn a_big_slice_walk_finds_only_the_scopes_and_skips_control_files() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            let s = d.path().join(format!("s{i}"));
            std::fs::create_dir_all(&s).unwrap();
            for f in 0..47 {
                std::fs::write(s.join(format!("memory.f{f}")), "0").unwrap();
            }
            if i % 300 == 0 {
                let scope = s.join("run.scope");
                std::fs::create_dir_all(&scope).unwrap();
                std::fs::write(scope.join("memory.peak"), (i + 1).to_string()).unwrap();
                std::fs::write(scope.join("memory.current"), "5").unwrap();
            }
            std::fs::write(s.join("file.scope"), "9999999").unwrap();
        }
        assert_eq!(scope_peaks_under(d.path()), 1801);
        assert_eq!(scopes_under(d.path()).len(), 7);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_scope_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("s0").join("run.scope");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("memory.peak"), "5").unwrap();
        std::fs::write(real.join("memory.current"), "5").unwrap();
        let decoy = d.path().join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::write(decoy.join("memory.peak"), "99999999").unwrap();
        std::fs::write(decoy.join("memory.current"), "99999999").unwrap();
        std::os::unix::fs::symlink(&decoy, d.path().join("s0").join("linked.scope")).unwrap();
        assert_eq!(scope_peaks_under(d.path()), 5);
        assert_eq!(scopes_under(d.path()).len(), 1);
    }

    fn faked_slice(peaks: &[(&str, &str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (session, scope, peak) in peaks {
            let dir = d.path().join(session).join(scope);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("memory.peak"), peak).unwrap();
        }
        d
    }

    #[test]
    fn a_fresh_process_takes_the_job_peak_from_the_scope_memory_peak_files() {
        let d = faked_slice(&[("s1", "run-a.scope", "500\n"), ("s2", "run-b.scope", "900\n"), ("s2", "x.service", "9999\n")]);
        assert_eq!(scope_peaks_under(d.path()), 900);
        assert_eq!(job_peak_from(Some(d.path()), 0), 900);
        assert_eq!(job_peak_from(Some(d.path()), 1200), 1200);
        assert_eq!(job_peak_from(None, 0), 0);
        let full = SliceMemory { current: 1000, max: Some(1100), oom_kill: 0 };
        assert_eq!(holds_start(&full, 0), None);
        assert!(holds_start(&full, job_peak_from(Some(d.path()), 0)).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_kernel_kill_in_a_test_slice_gives_the_killed_text() {
        let _units = crate::jobs::scope::tracked_units();
        let unit = format!("--unit={}", crate::jobs::scope::fresh_unit());
        let sh = |args: &[&str]| std::process::Command::new(args[0]).args(&args[1..]).output().ok();
        let started = sh(&["systemd-run", "--user", &unit, "--slice=ab-test.slice", "-p", "MemoryMax=64M", "--scope", "--quiet", "true"]);
        if !started.map(|o| o.status.success()).unwrap_or(false) {
            return;
        }
        let group = sh(&["systemctl", "--user", "show", "ab-test.slice", "-p", "ControlGroup", "--value"])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let dir = PathBuf::from(format!("/sys/fs/cgroup{group}"));
        if group.is_empty() || !dir.is_dir() {
            return;
        }
        sh(&["systemctl", "--user", "set-property", "ab-test.slice", "MemoryMax=64M"]);
        let before = read_dir(&dir).unwrap().oom_kill;
        let run = sh(&["systemd-run", "--user", &format!("--unit={}", crate::jobs::scope::fresh_unit()), "--slice=ab-test.slice", "-p", "MemoryMax=64M", "-p", "MemorySwapMax=0", "--scope", "--quiet", "tail", "/dev/zero"]).unwrap();
        assert!(!run.status.success());
        let after = read_dir(&dir).unwrap();
        assert!(after.oom_kill > before, "{after:?} before {before}");
        let text = killed_note_in(&dir, Some(before), 200).expect("kill text");
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            let _ = std::fs::remove_dir_all(PathBuf::from(runtime).join("systemd/user.control/ab-test.slice.d"));
        }
        eprintln!("{text}");
        assert!(text.starts_with("killed by the kernel: the workers slice is out of memory"), "{text}");
    }

    #[test]
    fn the_reader_parses_a_faked_cgroup_dir() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("memory.current"), "4179382272\n").unwrap();
        std::fs::write(d.path().join("memory.max"), "32957792256\n").unwrap();
        std::fs::write(d.path().join("memory.events"), "low 0\nhigh 0\nmax 1651\noom 42\noom_kill 42\noom_group_kill 0\n").unwrap();
        let m = read_dir(d.path()).unwrap();
        assert_eq!(m, SliceMemory { current: 4179382272, max: Some(32957792256), oom_kill: 42 });
        std::fs::write(d.path().join("memory.max"), "max\n").unwrap();
        assert_eq!(read_dir(d.path()).unwrap().max, None);
        assert_eq!(read_dir(&d.path().join("none")), None);
    }

    #[test]
    fn a_kill_is_the_slices_when_a_counter_rose_and_the_slice_had_no_room_for_the_jobs_cap() {
        const GB: u64 = 1 << 30;
        let mem = |current, max, kills| SliceMemory { current, max, oom_kill: kills };
        let cases = [
            (mem(20 * GB, Some(25 * GB), 5), 4, 12 * GB, true),
            (mem(20 * GB, Some(25 * GB), 4), 4, 12 * GB, false),
            (mem(5 * GB, Some(25 * GB), 5), 4, 12 * GB, false),
            (mem(20 * GB, None, 5), 4, 12 * GB, false),
        ];
        for (m, before, cap, want) in cases {
            assert_eq!(slice_was_the_limit(&m, before, cap), want, "{m:?}");
        }
    }

    #[test]
    fn kills_are_counted_from_memory_events_because_the_local_file_stays_zero() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("memory.current"), "100").unwrap();
        std::fs::write(d.path().join("memory.max"), "120").unwrap();
        std::fs::write(d.path().join("memory.events"), "oom 6\noom_kill 5\n").unwrap();
        std::fs::write(d.path().join("memory.events.local"), "oom 0\noom_kill 0\n").unwrap();
        let m = read_dir(d.path()).unwrap();
        assert_eq!(m.oom_kill, 5);
        assert!(slice_was_the_limit(&m, 4, 50));
    }

    #[test]
    fn scopes_are_found_two_levels_down() {
        let d = tempfile::tempdir().unwrap();
        for (slice, scope, cur) in [("a.slice", "run-1.scope", "300"), ("b.slice", "run-2.scope", "900"), ("b.slice", "other.service", "5")] {
            let p = d.path().join(slice).join(scope);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("memory.current"), cur).unwrap();
        }
        let mut got = scopes_under(d.path());
        got.sort();
        assert_eq!(got, vec![("run-1.scope".to_string(), 300), ("run-2.scope".to_string(), 900)]);
    }

    #[test]
    fn the_start_hold_is_decided_over_current_max_and_job_peak() {
        const GB: u64 = 1 << 30;
        let mem = |current, max| SliceMemory { current, max, oom_kill: 0 };
        let cases: [(SliceMemory, u64, bool); 7] = [
            (mem(11 * GB, Some(25 * GB)), 8 * GB, false),
            (mem(17 * GB, Some(25 * GB)), 8 * GB, false),
            (mem(18 * GB, Some(25 * GB)), 8 * GB, true),
            (mem(30 * GB, Some(25 * GB)), 8 * GB, true),
            (mem(24 * GB, None), 8 * GB, false),
            (mem(24 * GB, Some(25 * GB)), 0, false),
            (mem(0, Some(25 * GB)), 25 * GB, false),
        ];
        for (m, peak, held) in cases {
            assert_eq!(holds_start(&m, peak).is_some(), held, "{m:?} {peak}");
        }
        let text = holds_start(&mem(18 * GB, Some(25 * GB)), 8 * GB).unwrap();
        assert!(text.starts_with(&format!("held: workers slice at {} of {} bytes", 18 * GB, 25 * GB)), "{text}");
    }

    #[test]
    fn a_killed_scope_reads_as_a_capacity_problem_naming_the_biggest_scopes() {
        let mem = SliceMemory { current: 100, max: Some(120), oom_kill: 3 };
        let others = vec![("run-a.scope".to_string(), 10), ("run-b.scope".to_string(), 50), ("run-c.scope".to_string(), 30), ("run-d.scope".to_string(), 5)];
        let text = killed_text(&mem, &others);
        assert!(text.starts_with("killed by the kernel: the workers slice is out of memory (100 of 120 bytes, 4 other scopes: the biggest are run-b.scope 50 bytes, run-c.scope 30 bytes, run-a.scope 10 bytes)"), "{text}");
        assert!(killed_text(&mem, &[]).contains("0 other scopes)"));
    }

    #[test]
    fn test_threads_follow_free_memory_and_the_per_thread_peak() {
        assert_eq!(threads_for(10, 3, 48), 3);
        assert_eq!(threads_for(1000, 3, 8), 8);
        assert_eq!(threads_for(1, 3, 8), 1);
        assert_eq!(threads_for(1, 0, 8), 8);
    }
}
