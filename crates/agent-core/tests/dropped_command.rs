#![cfg(unix)]

use agent_core::shell::Shell;
use agent_core::spawn::{Confine, prepare_with, run};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| !s.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')))
        .unwrap_or_else(|_| unsafe { libc::kill(pid, 0) == 0 } && !Path::new("/proc").exists())
}

async fn gone(pid: i32) -> bool {
    let until = Instant::now() + agent_core::testing::LOADED_CEILING;
    while alive(pid) {
        if Instant::now() > until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

async fn grandchild(command: &str, limit: Duration, dropped_after: Duration) -> i32 {
    let dir = tempfile::tempdir().unwrap();
    let confine = Confine::Open { env: Vec::new() };
    let prepared = prepare_with(Shell::current(), command, dir.path(), &confine).unwrap();
    let stop = CancellationToken::new();
    let _ = tokio::time::timeout(dropped_after, run(prepared, None, limit, &stop)).await;
    std::fs::read_to_string(dir.path().join("pid")).unwrap().trim().parse().unwrap()
}

#[tokio::test]
async fn a_dropped_command_takes_what_it_started_with_it() {
    let pid = grandchild("sleep 600 & echo $! > pid; wait", Duration::from_secs(60), Duration::from_millis(500)).await;
    assert!(gone(pid).await, "sleep {pid} outlived the dropped command");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_dropped_command_takes_a_child_with_its_own_group() {
    let pid = grandchild("setsid sleep 600 & echo $! > pid; wait", Duration::from_secs(60), Duration::from_millis(500)).await;
    assert!(gone(pid).await, "sleep {pid} outlived the dropped command");
}

#[tokio::test]
async fn a_timed_out_command_leaves_nothing_that_ignores_term() {
    let command = "(trap '' TERM; exec sleep 600) >/dev/null 2>&1 & echo $! > pid; wait";
    let pid = grandchild(command, Duration::from_millis(500), Duration::from_secs(30)).await;
    assert!(gone(pid).await, "sleep {pid} outlived the timeout");
}
