mod common;

use std::time::{Duration, Instant};

#[test]
fn a_lock_held_by_another_binary_fails_fast_naming_the_lock() {
    let path = std::env::temp_dir().join(format!("agentbench-hang-ceiling-{}.lock", std::process::id()));
    let open = || std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).unwrap();
    let holder = common::lock_within(open(), Duration::from_secs(5)).unwrap();
    let start = Instant::now();
    let err = common::lock_within(open(), Duration::from_millis(200)).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(err.contains("shared ui test lock"), "{err}");
    drop(holder);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_waiter_queues_past_the_ceiling_behind_a_holder_that_is_still_working() {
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
fn a_mutex_that_is_never_released_fails_fast_naming_what_it_waited_for() {
    let mutex = std::sync::Mutex::new(());
    let _held = mutex.lock().unwrap();
    let err = common::mutex_within(&mutex, "the harness build lock", Duration::from_millis(100)).unwrap_err();
    assert!(err.contains("the harness build lock"), "{err}");
}

#[test]
fn a_frame_step_that_never_returns_trips_the_watchdog_with_the_state_waited_for() {
    let (tx, rx) = std::sync::mpsc::channel();
    let _dog = common::Watchdog::arm("the countdown to send", Duration::from_millis(100), move |m| {
        tx.send(m).unwrap();
    });
    let msg = rx.recv_timeout(Duration::from_secs(5)).expect("the watchdog never fired");
    assert!(msg.contains("the countdown to send"), "{msg}");
}

#[test]
fn a_start_permit_that_never_comes_fails_fast_instead_of_spinning_forever() {
    let permits = std::sync::atomic::AtomicI64::new(0);
    let start = Instant::now();
    assert!(!common::take_permit_within(&permits, Duration::from_millis(100)));
    assert!(start.elapsed() < Duration::from_secs(5));
    permits.store(1, std::sync::atomic::Ordering::SeqCst);
    assert!(common::take_permit_within(&permits, Duration::from_millis(100)));
}

#[test]
fn a_waiter_that_keeps_stepping_never_trips_the_watchdog() {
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
