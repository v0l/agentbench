#![cfg(target_os = "linux")]

use agent_core::{cap, jobs::scope, leftovers};
use std::collections::HashSet;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn isolate() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var(cap::ROOT_SLICE_ENV, "agentbenchleft") });
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

fn under_slice(session: &str, marker: &str) -> Child {
    Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", &format!("--slice={}", cap::slice_name(session)), "--", "sleep", marker])
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_for(marker: &str) -> u32 {
    for _ in 0..100 {
        let procs = leftovers::read_procs();
        if let Some(p) = pids_of(marker, &procs) {
            return p;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no process sleeping {marker}");
}

fn pids_of(marker: &str, _procs: &[leftovers::Proc]) -> Option<u32> {
    let out = Command::new("pgrep").args(["-f", &format!("sleep {marker}$")]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()
}

fn gone(pid: u32) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn closing_a_session_stops_its_scope_and_leaves_others() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate();
    if !scope::available() {
        return;
    }
    let mut closed = under_slice("t2093-closed", "7001.1");
    let mut live = under_slice("t2093-live", "7002.1");
    let mut outside = Command::new("sleep").arg("7003.1").spawn().unwrap();
    let (c, l) = (wait_for("7001.1"), wait_for("7002.1"));
    leftovers::stop_session("t2093-closed");
    assert!(gone(c), "the closed session's process is stopped");
    assert!(alive(l), "a live session's process is untouched");
    assert!(alive(outside.id()), "a process outside our slices is untouched");
    leftovers::stop_session("t2093-live");
    assert!(gone(l));
    let _ = outside.kill();
    let _ = closed.wait();
    let _ = live.wait();
    let _ = outside.wait();
}

#[test]
fn the_sweep_stops_a_closed_sessions_leftovers_and_names_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate();
    if !scope::available() {
        return;
    }
    let mut closed = under_slice("t2093-gone", "7011.1");
    let mut live = under_slice("t2093-alive", "7012.1");
    let mut outside = Command::new("sleep").arg("7013.1").spawn().unwrap();
    let (c, l) = (wait_for("7011.1"), wait_for("7012.1"));
    let keep: HashSet<String> = [cap::slice_name("t2093-alive")].into();
    let lines = leftovers::sweep(&keep, &[], &[]);
    assert!(gone(c));
    assert!(alive(l));
    assert!(alive(outside.id()));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("stopped 1 leftover process of closed session t2093gone"), "{lines:?}");
    leftovers::stop_session("t2093-alive");
    let _ = outside.kill();
    let _ = closed.wait();
    let _ = live.wait();
    let _ = outside.wait();
}
