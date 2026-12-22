mod common;

use common::*;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

fn open_sockets() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .filter(|t| t.to_string_lossy().starts_with("socket:"))
        .count()
}

fn socket_bound(baseline: usize) -> usize {
    baseline + 2 * agentbench::client::REQUEST_KINDS_AT_ONCE
}

fn socket_bound_source(baseline: usize) -> String {
    format!(
        "baseline {baseline} sockets open before sampling + 2 ends x REQUEST_KINDS_AT_ONCE {} concurrent reads (client.rs, both ends live in this process)",
        agentbench::client::REQUEST_KINDS_AT_ONCE
    )
}

#[test]
fn an_idle_app_keeps_few_sockets_and_asks_in_bounded_numbers() {
    let _one = one_at_a_time();
    let rig = rig();
    eprintln!("rig up");
    let s = long_chat(&rig, 4);
    eprintln!("chat made");
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    eprintln!("harness up");
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    eprintln!("overview");
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 20);
    let baseline = open_sockets();
    let start = Instant::now();
    let mut peak = 0;
    let leaked: Vec<std::net::TcpStream> = (0..std::env::var("FDLEAK_LEAK").ok().and_then(|v| v.parse().ok()).unwrap_or(0))
        .map(|_| std::net::TcpStream::connect(rig.url.trim_start_matches("http://")).unwrap())
        .collect();
    while start.elapsed() < Duration::from_secs(15) {
        h.step();
        std::thread::sleep(Duration::from_millis(30));
        peak = peak.max(open_sockets());
    }
    for (path, n) in agentbench::client::request_counts() {
        eprintln!("requests {n:>6} {path}");
    }
    eprintln!("sockets peak {peak} now {}", open_sockets());
    let bound = socket_bound(baseline);
    drop(leaked);
    assert!(peak <= bound, "{peak} sockets, bound {bound} = {}", socket_bound_source(baseline));
}

#[test]
fn a_dropped_rig_closes_its_database() {
    let _one = one_at_a_time();
    drop(rig());
    let before = open_fds();
    for _ in 0..5 {
        drop(rig());
    }
    let after = open_fds();
    assert!(
        after <= before + 2,
        "five dropped rigs left {} more descriptors",
        after.saturating_sub(before)
    );
}

struct Silent {
    url: String,
    stop: Arc<AtomicBool>,
}

fn silent_server() -> Silent {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(true).unwrap();
                    held.push(s);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
            held.retain(|mut s| {
                let mut buf = [0u8; 4096];
                !matches!(std::io::Read::read(&mut s, &mut buf), Ok(0))
                    && !matches!(std::io::Read::read(&mut s, &mut buf), Err(e) if e.kind() != std::io::ErrorKind::WouldBlock)
            });
        }
    });
    Silent { url, stop }
}

fn settle(what: &str, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn many_reads_at_once_hold_no_more_sockets_than_the_cap() {
    let _one = one_at_a_time();
    let server = silent_server();
    let _guard = agentbench::runtime().enter();
    let baseline = open_sockets();
    let mut client = agentbench::client::Client::new(agentbench::client::Server::new(server.url.clone(), "t"), || {});
    for _ in 0..500 {
        client.overview();
    }
    std::thread::sleep(Duration::from_millis(800));
    let held = (open_sockets() - baseline) / 2;
    eprintln!("held {held} cap {}", agentbench::client::REQUEST_KINDS_AT_ONCE);
    assert!(held <= agentbench::client::REQUEST_KINDS_AT_ONCE + 1, "{held} sockets for 500 reads");
    server.stop.store(true, Ordering::SeqCst);
}

#[test]
fn resetting_a_client_over_a_silent_server_releases_its_sockets() {
    let _one = one_at_a_time();
    let server = silent_server();
    let _guard = agentbench::runtime().enter();
    let baseline = open_sockets();
    let mut client = agentbench::client::Client::new(agentbench::client::Server::new(server.url.clone(), "t"), || {});
    let mut peak = 0;
    for _ in 0..200 {
        client.overview();
        client.watch(0);
        client.reset();
        peak = peak.max(open_sockets());
    }
    settle("the sockets of reset requests were not released", || open_sockets() <= baseline + 2);
    eprintln!("baseline {baseline} peak {peak} after {}", open_sockets());
    server.stop.store(true, Ordering::SeqCst);
}
