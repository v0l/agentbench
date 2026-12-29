#![cfg(target_os = "linux")]

use agent_core::jobs::scope;
use agent_core::leftovers::{self, Proc, Tracker, slice_name_in};
use std::collections::HashSet;
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

static ROOT: LazyLock<String> = LazyLock::new(|| format!("ableftA{}", std::process::id()));
static OTHER: LazyLock<String> = LazyLock::new(|| format!("ableftB{}", std::process::id()));

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Slices;

impl Drop for Slices {
    fn drop(&mut self) {
        let _ = Command::new("systemctl").args(["--user", "stop", &format!("{}.slice", *ROOT), &format!("{}.slice", *OTHER)]).status();
    }
}

struct Guard {
    _slices: Slices,
    _units: scope::TrackedUnits,
    _serial: std::sync::MutexGuard<'static, ()>,
}

fn guard() -> Option<Guard> {
    if !scope::available() {
        return None;
    }
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    Some(Guard { _slices: Slices, _units: scope::tracked_units(), _serial: serial })
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

fn gone(pid: u32) -> bool {
    for _ in agent_core::testing::polls() {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn under_slice(root: &str, session: &str, marker: &str) -> Child {
    Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", &format!("--unit={}", scope::fresh_unit()), &format!("--slice={}", slice_name_in(root, session)), "--", "sleep", marker])
        .env_remove("AGENTBENCH_SESSION")
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

fn mine() -> Vec<Proc> {
    leftovers::read_procs()
        .into_iter()
        .filter(|p| [&*ROOT, &*OTHER].iter().any(|r| p.cgroup.contains(&format!("/{r}.slice/")) || p.cgroup.contains(&format!("/{r}-"))))
        .collect()
}

fn wait_for(root: &str, session: &str) -> u32 {
    for _ in agent_core::testing::polls() {
        let procs = mine();
        let slice = slice_name_in(root, session);
        if procs.iter().any(|p| p.cgroup.contains(&slice)) {
            let sleeper = procs.iter().filter(|p| p.cgroup.contains(&slice)).map(|p| p.pid).find(|pid| {
                std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "sleep")
            });
            if let Some(pid) = sleeper {
                return pid;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no process under {root} {session}");
}

fn stop_all(sessions: &[(&str, &str)]) {
    for (root, s) in sessions {
        leftovers::stop_session_in(&mine(), s, root);
    }
}

#[test]
fn closing_a_session_kills_a_stray_in_another_slice_without_stopping_that_slice() {
    let Some(_g) = guard() else { return };
    let mut neighbour = under_slice(&ROOT, "keep", "7004.1");
    let n = wait_for(&ROOT, "keep");
    let mut stray = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", &format!("--unit={}", scope::fresh_unit()), &format!("--slice={}", slice_name_in(&ROOT, "keep")), "--", "sleep", "7005.1"])
        .env("AGENTBENCH_SESSION", "cd34")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let s = agent_core::testing::polls()
        .into_iter()
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            mine().into_iter().find(|p| p.env_session.as_deref() == Some("cd34") && std::fs::read_to_string(format!("/proc/{}/comm", p.pid)).is_ok_and(|c| c.trim() == "sleep")).map(|p| p.pid)
        })
        .expect("the stray runs");
    leftovers::stop_session_in(&mine(), "cd34", &ROOT);
    assert!(gone(s), "the closed session's stray is stopped");
    assert!(alive(n), "the session whose slice it ran in keeps running");
    stop_all(&[(&ROOT, "keep")]);
    let _ = (neighbour.wait(), stray.wait());
}

#[test]
fn closing_a_session_stops_only_its_own_slice_and_not_a_prefix_sibling() {
    let Some(_g) = guard() else { return };
    let mut closed = under_slice(&ROOT, "ab12", "7001.1");
    let mut prefixed = under_slice(&ROOT, "ab123", "7002.1");
    let mut other_root = under_slice(&OTHER, "ab12", "7003.1");
    let (c, p, o) = (wait_for(&ROOT, "ab12"), wait_for(&ROOT, "ab123"), wait_for(&OTHER, "ab12"));
    leftovers::stop_session_in(&mine(), "ab12", &ROOT);
    assert!(gone(c), "the closed session's process is stopped");
    assert!(alive(p), "a session whose id extends this one is untouched");
    assert!(alive(o), "the same id under another root is untouched");
    stop_all(&[(&ROOT, "ab123"), (&OTHER, "ab12")]);
    let _ = (closed.wait(), prefixed.wait(), other_root.wait());
}

#[test]
fn the_sweep_waits_for_two_sightings_and_only_stops_closed_slices() {
    let Some(_g) = guard() else { return };
    let mut closed = under_slice(&ROOT, "gone1", "7011.1");
    let mut live = under_slice(&ROOT, "live1", "7012.1");
    let mut other = under_slice(&OTHER, "gone1", "7013.1");
    let (c, l, o) = (wait_for(&ROOT, "gone1"), wait_for(&ROOT, "live1"), wait_for(&OTHER, "gone1"));
    let known: HashSet<String> = [slice_name_in(&ROOT, "live1")].into();
    let tracker = Tracker::default();
    let first = leftovers::sweep_with(&mine(), &ROOT, &known, &[], &[], &tracker);
    assert!(first.is_empty(), "one sighting kills nothing: {first:?}");
    assert!(alive(c));
    let lines = leftovers::sweep_with(&mine(), &ROOT, &known, &[], &[], &tracker);
    assert!(gone(c));
    assert!(alive(l), "a known session is never touched");
    assert!(alive(o), "a slice under another root is never touched");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("stopped 1 leftover process of closed session gone1"), "{lines:?}");
    stop_all(&[(&ROOT, "live1"), (&OTHER, "gone1")]);
    let _ = (closed.wait(), live.wait(), other.wait());
}

#[test]
fn real_looking_live_slices_are_not_touched_even_with_a_tiny_known_set() {
    let procs = vec![
        Proc { pid: 1, cgroup: "/u/agentbench-workers.slice/agentbench-workers-084f6b97.slice/run-p1.scope".into(), cwd: None, env_session: None, cpu_secs: 1.0, age_secs: 1.0 },
        Proc { pid: 2, cgroup: "/u/agentbench-workers.slice/agentbench-workers-92a409df.slice/run-p2.scope".into(), cwd: None, env_session: None, cpu_secs: 1.0, age_secs: 1.0 },
    ];
    let tracker = Tracker::default();
    let known: HashSet<String> = HashSet::new();
    for _ in 0..3 {
        let lines = leftovers::sweep_with(&procs, "ableftA", &known, &[], &[], &tracker);
        assert!(lines.is_empty());
    }
}
