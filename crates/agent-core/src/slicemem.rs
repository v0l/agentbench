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
        "killed by the kernel: the workers slice is out of memory ({} of {max} bytes, {} other scopes{list}). This is a capacity limit, not your command: wait for other jobs to finish or lower RUST_TEST_THREADS, do not retry at once",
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

pub fn read_root() -> Option<SliceMemory> {
    read_dir(&root_dir()?)
}

pub fn slice_was_the_limit(mem: &SliceMemory, kills_before: u64, job_cap_bytes: u64) -> bool {
    let Some(max) = mem.max else { return false };
    mem.oom_kill > kills_before && max.saturating_sub(mem.current) < job_cap_bytes
}

pub fn scopes_under(root: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let Ok(sessions) = std::fs::read_dir(root) else { return out };
    for s in sessions.flatten().filter(|e| e.path().is_dir()) {
        let Ok(inner) = std::fs::read_dir(s.path()) else { continue };
        for scope in inner.flatten().filter(|e| e.path().is_dir()) {
            let name = scope.file_name().to_string_lossy().to_string();
            if !name.ends_with(".scope") {
                continue;
            }
            if let Some(m) = read_dir(&scope.path()) {
                out.push((name, m.current));
            }
        }
    }
    out
}

pub fn killed_note_since(oom_before: Option<u64>, job_cap_mb: u64) -> Option<String> {
    let before = oom_before?;
    let root = root_dir()?;
    let mem = read_dir(&root)?;
    if !slice_was_the_limit(&mem, before, job_cap_mb << 20) {
        return None;
    }
    Some(killed_text(&mem, &scopes_under(&root)))
}

pub fn oom_kills_now() -> Option<u64> {
    read_root().map(|m| m.oom_kill)
}

pub fn report() -> String {
    let Some(root) = root_dir() else { return "workers slice: not found".into() };
    let Some(mem) = read_dir(&root) else { return format!("workers slice: {} unreadable", root.display()) };
    let mut scopes = scopes_under(&root);
    scopes.sort_by_key(|s| std::cmp::Reverse(s.1));
    let mut out = format!("{}\ncgroup {}\n{} scopes", status_line(&mem, largest_job_peak_bytes()), root.display(), scopes.len());
    for (n, b) in scopes.iter().take(5) {
        out.push_str(&format!("\n  {n} {b} bytes"));
    }
    out
}

pub fn largest_job_peak_bytes() -> u64 {
    crate::cap::usage().iter().map(|u| u.peak_mb << 20).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
