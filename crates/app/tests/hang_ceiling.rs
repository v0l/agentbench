mod common;

use std::time::{Duration, Instant};

fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_hang_outside_any_wait_aborts_and_names_the_stuck_threads() {
    const CHILD: &str = "AGENTBENCH_HANG_CHILD";
    const NAME: &str = "a_hang_outside_any_wait_aborts_and_names_the_stuck_threads";
    if std::env::var_os(CHILD).is_some() {
        common::abort_on_stall(Duration::from_millis(200));
        let (_never, blocked) = std::sync::mpsc::channel::<()>();
        let _ = blocked.recv_timeout(Duration::from_secs(30));
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([NAME, "--exact"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the stuck run passed");
    assert!(err.contains("no progress"), "{err}");
    if cfg!(target_os = "linux") {
        assert!(err.contains(&NAME[..15]), "{err}");
    }
}

#[test]
fn a_lock_held_by_another_binary_fails_fast_naming_the_lock() {
    let _serial = serial();
    let path = std::env::temp_dir().join(format!("agentbench-hang-ceiling-{}.lock", std::process::id()));
    let open = || std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).unwrap();
    let holder = common::lock_within(open(), Duration::from_secs(5)).unwrap();
    let err = common::lock_within(open(), Duration::from_millis(200)).unwrap_err();
    assert!(err.contains("timed out after 200ms"), "{err}");
    assert!(err.contains("shared ui test lock"), "{err}");
    drop(holder);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_waiter_queues_past_the_ceiling_behind_a_holder_that_is_still_working() {
    let _serial = serial();
    let path = std::env::temp_dir().join(format!("agentbench-hang-queue-{}.lock", std::process::id()));
    let open = || std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).unwrap();
    let holder = common::lock_within(open(), Duration::from_secs(5)).unwrap();
    let working = std::thread::spawn(move || {
        for _ in 0..30 {
            holder.set_modified(std::time::SystemTime::now()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let got = common::lock_within(open(), Duration::from_millis(500));
    working.join().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(got.is_ok(), "{got:?}");
}

#[test]
fn a_rig_is_past_startup_before_the_test_writes_to_its_store() {
    let _serial = serial();
    for n in 0..5 {
        let rig = common::rig();
        let session = rig.store.sessions().unwrap()[0].id;
        rig.store.set_status(session, agentbench_core::SessionStatus::Running).unwrap();
        common::http(&rig.url, "GET", "/api/health", "");
        let status = rig.store.session(session).unwrap().status;
        assert_eq!(status, agentbench_core::SessionStatus::Running, "rig {n}");
    }
}

#[test]
fn a_mutex_that_is_never_released_fails_fast_naming_what_it_waited_for() {
    let _serial = serial();
    let mutex = std::sync::Mutex::new(());
    let _held = mutex.lock().unwrap();
    let err = common::mutex_within(&mutex, "the harness build lock", Duration::from_millis(100)).unwrap_err();
    assert!(err.contains("the harness build lock"), "{err}");
}

fn keep_stepping() {
    let dog = common::Watchdog::arm("a slow holder", Duration::from_secs(60), |_| {});
    for _ in 0..30 {
        dog.frame();
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_waiter_queues_past_the_ceiling_behind_a_mutex_holder_that_is_still_stepping() {
    let _serial = serial();
    let mutex = std::sync::Mutex::new(());
    let (held, holding) = std::sync::mpsc::channel();
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            let _held = mutex.lock().unwrap();
            held.send(()).unwrap();
            keep_stepping();
        });
        holding.recv().unwrap();
        common::mutex_within(&mutex, "the harness build lock", Duration::from_millis(500)).map(drop)
    });
    assert!(got.is_ok(), "{got:?}");
}

#[test]
fn a_waiter_queues_past_the_ceiling_while_the_mutex_keeps_changing_hands() {
    let _serial = serial();
    let mutex = std::sync::Mutex::new(());
    let failed: Vec<String> = std::thread::scope(|s| {
        let queued: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    common::mutex_within(&mutex, "the harness build lock", Duration::from_millis(600))
                        .map(|_held| std::thread::sleep(Duration::from_millis(200)))
                })
            })
            .collect();
        queued.into_iter().filter_map(|t| t.join().unwrap().err()).collect()
    });
    assert!(failed.is_empty(), "{failed:?}");
}

#[test]
fn a_mutex_holder_queued_behind_a_working_binary_does_not_fail_its_own_waiters() {
    let _serial = serial();
    let path = std::env::temp_dir().join(format!("agentbench-hang-nested-{}.lock", std::process::id()));
    let open = || std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).unwrap();
    let other_binary = common::lock_within(open(), Duration::from_secs(5)).unwrap();
    let mutex = std::sync::Mutex::new(());
    let (held, holding) = std::sync::mpsc::channel();
    let got = std::thread::scope(|s| {
        s.spawn(move || {
            for _ in 0..30 {
                other_binary.set_modified(std::time::SystemTime::now()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        s.spawn(|| {
            let _held = mutex.lock().unwrap();
            held.send(()).unwrap();
            common::lock_within(open(), Duration::from_secs(5)).unwrap();
        });
        holding.recv().unwrap();
        common::mutex_within(&mutex, "the harness build lock", Duration::from_millis(500)).map(drop)
    });
    std::fs::remove_file(&path).unwrap();
    assert!(got.is_ok(), "{got:?}");
}

#[test]
fn a_start_permit_granted_late_by_a_test_that_is_still_stepping_is_taken() {
    let _serial = serial();
    let permits = std::sync::atomic::AtomicI64::new(0);
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            keep_stepping();
            permits.store(1, std::sync::atomic::Ordering::SeqCst);
        });
        common::take_permit_within(&permits, Duration::from_millis(500))
    });
    assert!(got);
}

#[test]
fn a_state_wait_outlasts_the_ceiling_while_other_waits_keep_finishing() {
    let _serial = serial();
    let mutex = std::sync::Mutex::new(());
    let done = std::sync::atomic::AtomicBool::new(false);
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..30 {
                drop(common::mutex_within(&mutex, "a free lock", Duration::from_secs(5)).unwrap());
                std::thread::sleep(Duration::from_millis(50));
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        common::settled_within(Duration::from_millis(500), || {
            std::thread::sleep(Duration::from_millis(5));
            done.load(std::sync::atomic::Ordering::SeqCst).then_some(())
        })
    });
    assert!(got.is_some());
}

#[test]
fn a_state_wait_that_is_never_met_fails_even_while_frames_are_stepped() {
    let _serial = serial();
    let over = std::sync::atomic::AtomicBool::new(false);
    let start = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            let dog = common::Watchdog::arm("a busy test", Duration::from_secs(60), |_| {});
            while !over.load(std::sync::atomic::Ordering::SeqCst) && start.elapsed() < agent_core::testing::LOADED_CEILING * 2 {
                dog.frame();
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let got = common::settled_within(Duration::from_millis(200), || {
            std::thread::sleep(Duration::from_millis(5));
            None::<()>
        });
        over.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(got.is_none());
    });
    assert!(start.elapsed() < agent_core::testing::LOADED_CEILING);
}

#[test]
fn a_frame_step_that_never_returns_trips_the_watchdog_with_the_state_waited_for() {
    let _serial = serial();
    let (tx, rx) = std::sync::mpsc::channel();
    let _dog = common::Watchdog::arm("the countdown to send", Duration::from_millis(100), move |m| {
        tx.send(m).unwrap();
    });
    let msg = rx.recv_timeout(Duration::from_secs(5)).expect("the watchdog never fired");
    assert!(msg.contains("the countdown to send"), "{msg}");
}

#[test]
fn a_start_permit_that_never_comes_fails_fast_instead_of_spinning_forever() {
    let _serial = serial();
    let permits = std::sync::atomic::AtomicI64::new(0);
    assert!(!common::take_permit_within(&permits, Duration::from_millis(100)));
    permits.store(1, std::sync::atomic::Ordering::SeqCst);
    assert!(common::take_permit_within(&permits, Duration::from_millis(100)));
}

#[test]
fn a_waiter_that_keeps_stepping_never_trips_the_watchdog() {
    let _serial = serial();
    let (tx, rx) = std::sync::mpsc::channel();
    let dog = common::Watchdog::arm("a busy wait", Duration::from_millis(100), move |m| {
        tx.send(m).unwrap();
    });
    for _ in 0..10 {
        dog.frame();
        std::thread::sleep(Duration::from_millis(40));
    }
    drop(dog);
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}
