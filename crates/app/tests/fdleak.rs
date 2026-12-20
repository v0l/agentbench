mod common;

use common::*;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

#[test]
fn a_dropped_rig_closes_its_database() {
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
fn resetting_a_client_over_a_silent_server_releases_its_sockets() {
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
