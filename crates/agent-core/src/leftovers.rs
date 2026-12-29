use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub cgroup: String,
    pub cwd: Option<String>,
    pub env_session: Option<String>,
    pub cpu_secs: f64,
    pub age_secs: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Leftover {
    pub pid: u32,
    pub session: String,
    pub cpu_secs: f64,
    pub age_secs: f64,
}

pub fn slice_of(cgroup: &str, root: &str) -> Option<String> {
    let prefix = format!("{root}-");
    cgroup.split('/').find(|c| c.starts_with(&prefix) && c.ends_with(".slice")).map(str::to_string)
}

pub fn in_worker_slice(cgroup: &str, root: &str) -> bool {
    slice_of(cgroup, root).is_some()
}

#[cfg(target_os = "linux")]
pub fn current_cgroup() -> String {
    std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("0::")).map(str::to_string))
        .unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
pub fn current_cgroup() -> String {
    String::new()
}

pub fn session_label(slice: &str, root: &str) -> String {
    slice.trim_start_matches(&format!("{root}-")).trim_end_matches(".slice").to_string()
}

fn deleted_dir(cwd: &str) -> Option<&str> {
    cwd.strip_suffix(" (deleted)")
}

pub fn slice_name_in(root: &str, session: &str) -> String {
    let id: String = session.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{root}-{id}.slice")
}

fn session_slice(p: &Proc, root: &str) -> Option<String> {
    slice_of(&p.cgroup, root).or_else(|| {
        p.env_session.as_deref().filter(|_| p.cgroup.ends_with(".scope")).map(|s| slice_name_in(root, s))
    })
}

pub fn closed_slices(procs: &[Proc], root: &str, known: &HashSet<String>) -> HashSet<String> {
    procs.iter().filter_map(|p| session_slice(p, root)).filter(|s| !known.contains(s)).collect()
}

#[derive(Default)]
pub struct Tracker {
    seen: std::sync::Mutex<HashSet<(u32, String)>>,
    confirmed: std::sync::Mutex<Vec<Leftover>>,
}

impl Tracker {
    pub fn confirm(&self, found: Vec<Leftover>) -> Vec<Leftover> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let confirmed: Vec<Leftover> = found.iter().filter(|l| seen.contains(&(l.pid, l.session.clone()))).cloned().collect();
        *seen = found.into_iter().map(|l| (l.pid, l.session)).collect();
        *self.confirmed.lock().unwrap_or_else(|e| e.into_inner()) = confirmed.clone();
        confirmed
    }

    pub fn confirmed(&self) -> Vec<Leftover> {
        self.confirmed.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub fn find(procs: &[Proc], root: &str, closed: &HashSet<String>, tree_roots: &[String], live_trees: &[String]) -> Vec<Leftover> {
    let mut out = Vec::new();
    for p in procs {
        let label = match session_slice(p, root) {
            Some(slice) if closed.contains(&slice) => session_label(&slice, root),
            Some(_) => continue,
            None => {
                let Some(dir) = p.cwd.as_deref().and_then(deleted_dir) else { continue };
                let under = |base: &String| dir.strip_prefix(base.as_str()).is_some_and(|r| r.starts_with('/'));
                let Some(base) = tree_roots.iter().find(|b| under(b)) else { continue };
                if live_trees.iter().any(|t| dir == t || dir.starts_with(&format!("{t}/"))) {
                    continue;
                }
                let name = dir[base.len() + 1..].split('/').next().unwrap_or("");
                format!("removed worktree {name}")
            }
        };
        out.push(Leftover { pid: p.pid, session: label, cpu_secs: p.cpu_secs, age_secs: p.age_secs });
    }
    out
}

pub fn in_dir(procs: &[Proc], root: &str, dir: &str) -> Vec<Leftover> {
    let inside = |cwd: &str| {
        let cwd = deleted_dir(cwd).unwrap_or(cwd);
        cwd.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    procs
        .iter()
        .filter(|p| p.env_session.is_some() || in_worker_slice(&p.cgroup, root))
        .filter(|p| p.cwd.as_deref().is_some_and(inside))
        .map(|p| Leftover { pid: p.pid, session: p.env_session.clone().unwrap_or_default(), cpu_secs: p.cpu_secs, age_secs: p.age_secs })
        .collect()
}

pub fn stop_in_dir(dir: &std::path::Path) -> usize {
    let found = in_dir(&read_procs(), crate::cap::root_slice(), &dir.to_string_lossy());
    kill(found.iter().map(|l| l.pid));
    if !found.is_empty() {
        tracing::info!(dir = %dir.display(), pids = ?found.iter().map(|l| l.pid).collect::<Vec<_>>(), "stopped processes of a removed worktree");
    }
    found.len()
}

fn kill(pids: impl Iterator<Item = u32>) {
    #[cfg(unix)]
    for pid in pids {
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    pids.for_each(drop);
}

pub fn cores(found: &[Leftover]) -> f64 {
    found.iter().map(|l| if l.age_secs > 0.0 { l.cpu_secs / l.age_secs } else { 0.0 }).sum()
}

fn cores_text(found: &[Leftover]) -> String {
    let n = cores(found).round() as u64;
    if n == 0 { String::new() } else { format!(", freed {n} core{}", if n == 1 { "" } else { "s" }) }
}

pub fn log_lines(found: &[Leftover]) -> Vec<String> {
    let mut by: BTreeMap<&str, Vec<Leftover>> = BTreeMap::new();
    for l in found {
        by.entry(l.session.as_str()).or_default().push(l.clone());
    }
    by.into_iter()
        .map(|(session, group)| {
            let what = if session.starts_with("removed worktree") { session.to_string() } else { format!("closed session {session}") };
            format!(
                "stopped {} leftover process{} of {what}{}",
                group.len(),
                if group.len() == 1 { "" } else { "es" },
                cores_text(&group)
            )
        })
        .collect()
}

pub fn note(found: &[Leftover]) -> Option<String> {
    if found.is_empty() {
        return None;
    }
    let n = cores(found).round() as u64;
    let hours = found.iter().map(|l| l.age_secs).fold(0.0, f64::max) / 3600.0;
    Some(format!(
        "{} process{} of closed sessions use {n} core{} and have run for up to {hours:.0} h",
        found.len(),
        if found.len() == 1 { "" } else { "es" },
        if n == 1 { "" } else { "s" }
    ))
}

#[cfg(target_os = "linux")]
pub fn read_procs() -> Vec<Proc> {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::geteuid() };
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|t| t.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .unwrap_or(0.0);
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return out };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || e.metadata().map(|m| m.uid() != me).unwrap_or(true) {
            continue;
        }
        let base = e.path();
        let Ok(cg) = std::fs::read_to_string(base.join("cgroup")) else { continue };
        let cgroup = cg.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("").to_string();
        let cwd = std::fs::read_link(base.join("cwd")).ok().map(|p| p.to_string_lossy().into_owned());
        let (mut cpu_secs, mut age_secs) = (0.0, 0.0);
        if let Ok(stat) = std::fs::read_to_string(base.join("stat"))
            && let Some(rest) = stat.rsplit_once(')').map(|r| r.1)
        {
            let f: Vec<&str> = rest.split_whitespace().collect();
            let num = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            cpu_secs = (num(11) + num(12)) / ticks;
            age_secs = (uptime - num(19) / ticks).max(0.0);
        }
        let env_session = std::fs::read(base.join("environ")).ok().and_then(|raw| {
            raw.split(|b| *b == 0).find_map(|kv| {
                std::str::from_utf8(kv).ok()?.strip_prefix("AGENTBENCH_SESSION=").map(str::to_string)
            })
        });
        out.push(Proc { pid, cgroup, cwd, env_session, cpu_secs, age_secs });
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn read_procs() -> Vec<Proc> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn systemctl_stop(unit: &str) {
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "stop", unit])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(target_os = "linux"))]
fn systemctl_stop(_unit: &str) {}

pub fn stop_session(session: &str) -> usize {
    stop_session_in(&read_procs(), session, crate::cap::root_slice())
}

pub fn stop_session_in(procs: &[Proc], session: &str, root: &str) -> usize {
    let slice = slice_name_in(root, session);
    systemctl_stop(&slice);
    let mine: Vec<Leftover> = procs
        .iter()
        .filter(|p| p.env_session.as_deref() == Some(session) || slice_of(&p.cgroup, root).as_deref() == Some(slice.as_str()))
        .map(|p| Leftover { pid: p.pid, session: session.to_string(), cpu_secs: p.cpu_secs, age_secs: p.age_secs })
        .collect();
    stop(procs, &mine, root)
}

pub fn stop(procs: &[Proc], found: &[Leftover], root: &str) -> usize {
    let pids: HashSet<u32> = found.iter().map(|l| l.pid).collect();
    let mut units = HashSet::new();
    for p in procs.iter().filter(|p| pids.contains(&p.pid)) {
        match slice_of(&p.cgroup, root) {
            Some(s) => units.insert(s),
            None => p.cgroup.rsplit('/').next().filter(|c| c.ends_with(".scope")).is_some_and(|c| units.insert(c.to_string())),
        };
    }
    for u in &units {
        systemctl_stop(u);
    }
    kill(pids.iter().copied());
    pids.len()
}

pub fn sweep_with(
    procs: &[Proc],
    root: &str,
    known: &HashSet<String>,
    tree_roots: &[String],
    live_trees: &[String],
    tracker: &Tracker,
) -> Vec<String> {
    let closed = closed_slices(procs, root, known);
    let confirmed = tracker.confirm(find(procs, root, &closed, tree_roots, live_trees));
    if confirmed.is_empty() {
        return Vec::new();
    }
    let lines = log_lines(&confirmed);
    stop(procs, &confirmed, root);
    lines
}

pub fn sweep(known: &HashSet<String>, tree_roots: &[String], live_trees: &[String], tracker: &Tracker) -> Vec<String> {
    if let Some(root) = crate::slicemem::root_dir() {
        std::thread::spawn(move || {
            crate::slicemem::clean_empty_slices(&root);
        });
    }
    sweep_with(&read_procs(), crate::cap::root_slice(), known, tree_roots, live_trees, tracker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, cgroup: &str, cwd: Option<&str>) -> Proc {
        Proc { pid, cgroup: cgroup.into(), cwd: cwd.map(str::to_string), env_session: None, cpu_secs: 3600.0, age_secs: 3600.0 }
    }

    #[test]
    fn a_process_in_a_session_slice_counts_as_inside_a_session() {
        let root = "agentbench-workers";
        for inside in [
            "/user.slice/agentbench-workers-abc.slice/app.scope",
            "/user.slice/agentbench-workers-abc.slice",
        ] {
            assert!(in_worker_slice(inside, root), "{inside}");
        }
        for outside in ["", "/user.slice/agentbench.service", "/user.slice/other-abc.slice/app.scope", "/user.slice/agentbench-workers.slice"] {
            assert!(!in_worker_slice(outside, root), "{outside}");
        }
    }

    #[test]
    fn a_removed_worktree_takes_the_agent_processes_working_in_it() {
        let slice = "/u/w.slice/w-live.slice/x.scope";
        let env = |mut p: Proc| {
            p.env_session = Some("abc".into());
            p
        };
        let procs = vec![
            proc(1, slice, Some("/w/gone (deleted)")),
            proc(2, slice, Some("/w/gone/packages/app (deleted)")),
            env(proc(3, "/u/agentbench.service", Some("/w/gone/packages/app"))),
            proc(4, "/u/session-2.scope", Some("/w/gone (deleted)")),
            proc(5, slice, Some("/w/gone2")),
            env(proc(6, slice, Some("/w"))),
            env(proc(7, slice, None)),
        ];
        let pids: Vec<u32> = in_dir(&procs, "w", "/w/gone").iter().map(|l| l.pid).collect();
        assert_eq!(pids, vec![1, 2, 3]);
    }

    #[test]
    fn only_closed_sessions_and_deleted_worktree_cwds_are_found() {
        let closed: HashSet<String> = ["w-dead.slice".to_string()].into();
        let procs = vec![
            proc(1, "/u/w.slice/w-dead.slice/run-p1.scope", None),
            proc(2, "/u/w.slice/w-live.slice/run-p2.scope", None),
            proc(3, "/u/app.service", Some("/home/x/.worktrees/gone/crate (deleted)")),
            proc(4, "/u/app.service", Some("/home/x/.worktrees/alive/crate (deleted)")),
            proc(5, "/u/app.service", Some("/elsewhere/crate (deleted)")),
            proc(6, "/u/app.service", Some("/home/x/.worktrees/gone2")),
            proc(7, "/u/w.slice/w-live.slice/x.scope", Some("/home/x/.worktrees/gone/y (deleted)")),
        ];
        let found = find(&procs, "w", &closed, &["/home/x/.worktrees".into()], &["/home/x/.worktrees/alive".into()]);
        let pids: Vec<u32> = found.iter().map(|l| l.pid).collect();
        assert_eq!(pids, vec![1, 3]);
        assert_eq!(found[0].session, "dead");
        assert_eq!(found[1].session, "removed worktree gone");
    }

    #[test]
    fn a_merge_gate_slice_is_known_and_never_swept() {
        let slice = crate::leftovers::slice_name_in("w", crate::cap::MERGE_GATE_SLICE);
        let known: HashSet<String> = [slice.clone()].into();
        assert!(known.contains(&slice), "{known:?}");
        let procs = vec![proc(1, &format!("/u/w.slice/{slice}/run-p1.scope"), None)];
        let tracker = Tracker::default();
        for _ in 0..2 {
            let lines = sweep_with(&procs, "w", &known, &[], &[], &tracker);
            assert!(lines.is_empty(), "{lines:?}");
            assert!(tracker.confirmed().is_empty());
        }
    }

    #[test]
    fn the_log_line_names_the_session_and_the_cores() {
        let l = |pid, s: &str| Leftover { pid, session: s.into(), cpu_secs: 3600.0, age_secs: 3600.0 };
        let lines = log_lines(&[l(1, "abc"), l(2, "abc"), l(3, "abc")]);
        assert_eq!(lines, vec!["stopped 3 leftover processes of closed session abc, freed 3 cores"]);
        assert!(note(&[l(1, "abc")]).unwrap().contains("1 process of closed sessions use 1 core"));
        assert_eq!(note(&[]), None);
    }
}
