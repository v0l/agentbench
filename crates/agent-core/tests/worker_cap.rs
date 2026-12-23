#![cfg(target_os = "linux")]

use agent_core::cap;
use agent_core::jobs::{Jobs, Until, scope};
use agent_core::limits::Limits;
use agent_core::spawn::Confine;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn isolate() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var(cap::ROOT_SLICE_ENV, format!("agentbenchtest{}", std::process::id())) });
}

fn show(slice: &str, prop: &str) -> u64 {
    let out = std::process::Command::new("systemctl")
        .args(["--user", "show", slice, "-p", prop, "--value"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
}

async fn wait_active(slice: &str) {
    for _ in 0..600 {
        let out = std::process::Command::new("systemctl")
            .args(["--user", "show", slice, "-p", "ActiveState", "--value"])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&out.stdout).trim() == "active" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{slice} never became active");
}

#[tokio::test]
async fn a_slice_cap_follows_the_host_and_never_drops_under_use() {
    let _serial = SERIAL.lock().await;
    let _units = scope::tracked_units();
    isolate();
    if !scope::available() {
        return;
    }
    let session = "t-1953-follow";
    let slice = cap::slice_name(session);
    cap::set_ceiling_mb(Some(3584));
    let dir = tempfile::tempdir().unwrap();
    let jobs = Jobs::default();
    let handle = jobs
        .start_limited(session, dir.path(), "python3 -c 'b = bytearray(2 << 30); b[::4096] = bytes(len(b[::4096])); import time; time.sleep(20)'", &Confine::Open { env: Vec::new() }, Limits { memory_mb: None })
        .unwrap();
    wait_active(&slice).await;
    assert_eq!(show(&slice, "MemoryMax"), 3584 << 20, "capped while the desktop is busy");
    cap::set_ceiling_mb(Some(30_000));
    cap::refresh();
    assert_eq!(show(&slice, "MemoryMax"), 30_000 << 20, "raised when the desktop is quiet");
    for _ in 0..600 {
        if show(&slice, "MemoryCurrent") >= 2 << 30 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    cap::set_ceiling_mb(Some(100));
    let notes = cap::refresh();
    let max = show(&slice, "MemoryMax");
    let current = show(&slice, "MemoryCurrent");
    assert!(max >= current && max > 100 << 20, "held at use: max {max} current {current}");
    assert!(notes.iter().any(|n| n.contains("held at")), "{notes:?}");
    let _ = jobs.kill(session, &handle).await;
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "stop", &slice, &format!("{}.slice", cap::root_slice())])
        .status();
    cap::set_ceiling_mb(None);
}

#[tokio::test]
async fn an_allocating_child_over_the_ceiling_is_killed_alone() {
    let _serial = SERIAL.lock().await;
    let _units = scope::tracked_units();
    isolate();
    if !scope::available() {
        eprintln!("no systemd user scope here, skipped");
        return;
    }
    let ceiling_mb: u64 = 1024;
    let hog_mb = ceiling_mb * 2;
    cap::set_ceiling_mb(Some(ceiling_mb));
    assert_eq!(cap::ceiling_mb(), Some(ceiling_mb));

    let mut bystander = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let jobs = Jobs::default();
    let sibling = jobs
        .start_limited(
            "t-1722-sibling",
            dir.path(),
            "sleep 60",
            &Confine::Open { env: Vec::new() },
            Limits { memory_mb: None },
        )
        .unwrap();
    let hog = format!("python3 -c 'b = bytearray({hog_mb} << 20); import time; time.sleep(60)'");
    let handle = jobs
        .start_limited(
            "t-1722-hog",
            dir.path(),
            &hog,
            &Confine::Open { env: Vec::new() },
            Limits { memory_mb: None },
        )
        .unwrap();
    let out = jobs
        .output_until(
            "t-1722-hog",
            &handle,
            Duration::from_secs(60),
            Some(&Until::Exit),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(out.contains("killed"), "{out}");

    assert!(alive(std::process::id()), "the server stays up");
    assert!(alive(bystander.id()), "an unrelated process stays up");
    let sib = jobs
        .output_until(
            "t-1722-sibling",
            &sibling,
            Duration::from_millis(300),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(sib.contains("running") || !sib.contains("killed"), "{sib}");
    let _ = jobs.kill("t-1722-sibling", &sibling).await;
    let _ = bystander.kill();
    let _ = bystander.wait();
    let _ = std::process::Command::new("systemctl")
        .args([
            "--user",
            "stop",
            &cap::slice_name("t-1722-hog"),
            &cap::slice_name("t-1722-sibling"),
            &format!("{}.slice", cap::root_slice()),
        ])
        .status();
}
