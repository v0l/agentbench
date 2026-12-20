use agentbench_core::Entry;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

mod common;
use common::*;

fn slow_reads(upstream: &str) -> (String, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let hold = Arc::new(AtomicU64::new(0));
    let held = hold.clone();
    let upstream = upstream.to_string();
    std::thread::spawn(move || {
        for down in listener.incoming().flatten() {
            let Ok(up) = TcpStream::connect(&upstream) else { continue };
            let held = held.clone();
            let (mut from, mut to) = (down.try_clone().unwrap(), up.try_clone().unwrap());
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let head = String::from_utf8_lossy(&buf[..n.min(120)]).to_string();
                    if head.starts_with("GET /api/sessions/") && head.contains("/messages") {
                        std::thread::sleep(Duration::from_millis(held.load(Ordering::SeqCst)));
                    }
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
            let (mut from, mut to) = (up, down);
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 || to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (format!("http://{url}"), hold)
}

#[test]
fn a_chat_keeps_updating_after_the_client_was_reset_with_a_load_in_flight() {
    for resets in [1, 20] {
        let rig = rig();
        let s = long_chat(&rig, 2);
        let (url, hold) = slow_reads(&rig.url);
        let mut h = harness_at(url, [1280.0, 800.0]);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        hold.store(1500, Ordering::SeqCst);
        h.state_mut().open_session(s.id, s.project_id);
        h.run_steps(3);
        for _ in 0..resets {
            h.state_mut().drop_connection();
            h.run_steps(2);
            std::thread::sleep(Duration::from_millis(50));
        }
        hold.store(0, Ordering::SeqCst);
        let before = h.state().transcript_len(s.id);
        rig.store.add_message(s.id, &Entry::user("after the reset".to_string())).unwrap();
        until(&mut h, "the message sent after the reset", |h| h.state().transcript_len(s.id) > before);
    }
}

#[test]
fn a_send_in_flight_at_a_reset_still_ends_sent() {
    let rig = rig();
    let s = long_chat(&rig, 2);
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    h.state_mut().send_from_composer(s.id, "sent across a reset", Vec::new(), false, None);
    h.state_mut().drop_connection();
    until(&mut h, "the send to leave the outbox", |h| h.state().pending_sends(s.id) == 0);
    until(&mut h, "the sent message in the chat", |_h| {
        rig.store.messages(s.id, 0).unwrap().iter().any(|m| format!("{:?}", m.entry).contains("sent across a reset"))
    });
}

#[test]
fn the_long_poll_restarts_after_a_reset() {
    let rig = rig();
    let s = long_chat(&rig, 2);
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    for _ in 0..5 {
        h.state_mut().drop_connection();
        h.run_steps(2);
    }
    let before = h.state().transcript_len(s.id);
    rig.store.add_message(s.id, &Entry::user("after five resets".to_string())).unwrap();
    until(&mut h, "the change after five resets", |h| h.state().transcript_len(s.id) > before);
}
