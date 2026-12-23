#![cfg(target_os = "linux")]

use agent_core::cap;
use agent_core::jobs::{Jobs, Until, scope};
use agent_core::limits::Limits;
use agent_core::spawn::Confine;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TEST_ROOT: &str = "agentbenchtest";

fn isolate() -> String {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let root = format!("{TEST_ROOT}{}", std::process::id());
    ONCE.call_once(|| unsafe { std::env::set_var(cap::ROOT_SLICE_ENV, &root) });
    assert_eq!(cap::root_slice(), root, "the root slice was read before the test set its own");
    root
}

fn systemctl(args: &[&str]) {
    let slices: Vec<&&str> = args.iter().filter(|a| a.ends_with(".slice")).collect();
    assert!(!slices.is_empty() && slices.iter().all(|s| s.starts_with(TEST_ROOT)), "not a test slice: {args:?}");
    let _ = std::process::Command::new("systemctl").arg("--user").args(args).status();
}

fn forget_drop_ins(root: &str) {
    let control = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("systemd/user.control");
    cap::sweep_old_caps(&control, root, Some(&Default::default())).unwrap();
    for unit in [format!("{root}.slice"), format!("{root}-t3461nocontroller.slice"), format!("{root}-t3461hungry.slice")] {
        let _ = std::fs::remove_dir_all(control.join(format!("{unit}.d")));
    }
}

const SHOW_LIMITS: &str = "python3 -c 'b = bytearray(1536 << 20); b[::4096] = bytes(len(b[::4096])); print(\"held\", len(b) >> 20)'; \
    g=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); \
    echo scope $(cat $g/memory.max) $(cat $g/memory.swap.max); \
    echo slice $(cat $g/../memory.max) $(cat $g/../memory.swap.max); \
    echo workers $(cat $g/../../memory.max) $(cat $g/../../memory.swap.max)";

#[tokio::test]
async fn an_asked_memory_cap_is_enforced_where_the_slice_has_no_memory_controller() {
    let _serial = SERIAL.lock().await;
    let root = isolate();
    let _units = scope::tracked_units();
    if !scope::available() {
        eprintln!("no systemd user scope here, skipped");
        return;
    }
    let session = "t-3461-nocontroller";
    let slice = format!("{root}-t3461nocontroller.slice");
    assert_eq!(cap::slice_name(session), slice);
    systemctl(&["start", &slice]);
    systemctl(&["set-property", "--runtime", &slice, "DisableControllers=memory"]);
    let dir = tempfile::tempdir().unwrap();
    let jobs = Jobs::default();
    let hog = "python3 -c 'b = bytearray(300 << 20); import time; time.sleep(8)'";
    let handle = jobs
        .start_limited(session, dir.path(), hog, &Confine::Open { env: Vec::new() }, Limits::from_args(&json!({"memory_mb": 64})))
        .unwrap();
    let out = jobs
        .output_until(session, &handle, Duration::from_secs(60), Some(&Until::Exit), &CancellationToken::new())
        .await
        .unwrap();
    systemctl(&["stop", &slice]);
    forget_drop_ins(&root);
    assert!(out.contains("over memory_mb 64"), "{out}");
}

#[tokio::test]
async fn a_memory_hungry_job_finishes_and_neither_its_scope_nor_its_slice_is_limited() {
    let _serial = SERIAL.lock().await;
    let root = isolate();
    let _units = scope::tracked_units();
    if !scope::available() {
        eprintln!("no systemd user scope here, skipped");
        return;
    }
    let session = "t-3461-hungry";
    let dir = tempfile::tempdir().unwrap();
    let slices = [format!("{root}-t3461hungry.slice"), format!("{root}.slice")];
    assert_eq!(cap::slice_name(session), slices[0]);
    for slice in &slices {
        systemctl(&["set-property", "--runtime", slice, "MemoryMax=64M", "MemorySwapMax=0"]);
    }
    cap::lift_old_caps();
    let jobs = Jobs::default();
    let handle = jobs
        .start_limited(session, dir.path(), SHOW_LIMITS, &Confine::Open { env: Vec::new() }, Limits::from_args(&json!({})))
        .unwrap();
    let out = jobs
        .output_until(session, &handle, Duration::from_secs(60), Some(&Until::Exit), &CancellationToken::new())
        .await
        .unwrap();
    systemctl(&["stop", &slices[0], &slices[1]]);
    forget_drop_ins(&root);
    assert!(out.contains("held 1536") && out.contains("exited 0"), "{out}");
    assert!(out.contains("scope max max"), "{out}");
    assert!(out.contains("slice max max"), "{out}");
    assert!(out.contains("workers max max"), "{out}");
}
