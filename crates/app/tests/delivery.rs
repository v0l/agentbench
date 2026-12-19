use agentbench::App;
use egui_kittest::Harness;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

mod common;
use common::*;

const OPEN: u8 = 0;
const DOWN: u8 = 1;
const LOSE_THE_ACK: u8 = 2;

struct Link {
    url: String,
    mode: Arc<AtomicU8>,
}

fn flaky(upstream: &str) -> Link {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let mode = Arc::new(AtomicU8::new(OPEN));
    let seen = mode.clone();
    let upstream = upstream.to_string();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            if seen.load(Ordering::SeqCst) == DOWN {
                let _ = client.shutdown(Shutdown::Both);
                continue;
            }
            let Ok(up) = TcpStream::connect(&upstream) else { continue };
            let mode = seen.clone();
            let (mut from, mut to) = (client.try_clone().unwrap(), up.try_clone().unwrap());
            let cut = client.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    match mode.load(Ordering::SeqCst) {
                        DOWN => break,
                        LOSE_THE_ACK if buf[..n].starts_with(b"POST /api/sessions/") => {
                            let _ = to.write_all(&buf[..n]);
                            std::thread::sleep(Duration::from_millis(400));
                            mode.store(OPEN, Ordering::SeqCst);
                            let _ = cut.shutdown(Shutdown::Both);
                            break;
                        }
                        _ => {
                            if to.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = to.shutdown(Shutdown::Both);
            });
            let (mut from, mut to) = (up, client);
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 || to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Link { url, mode }
}

fn wait(h: &mut Harness<'_, App>, what: &str, ok: impl Fn(&Harness<'_, App>) -> bool) {
    let start = Instant::now();
    while !ok(h) {
        assert!(start.elapsed() < Duration::from_secs(40), "timed out waiting for {what}");
        h.step();
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn user_rows(rig: &Rig, sid: agentbench_core::SessionId, text: &str) -> usize {
    rig.store
        .messages(sid, 0)
        .unwrap()
        .iter()
        .filter(|m| matches!(&m.entry, agentbench_core::Entry::User { text: t, .. } if t == text))
        .count()
}

fn open(link: &Link, size: [f32; 2]) -> (Harness<'static, App>, agentbench_core::SessionId) {
    let mut h = harness_at(link.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    (h, agentbench_core::SessionId::default())
}

fn first_session(rig: &Rig) -> agentbench_core::Session {
    rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap()
}

#[test]
fn a_message_sent_while_the_network_is_down_waits_then_goes_once_and_is_delivered() {
    let rig = rig();
    let link = flaky(rig.url.trim_start_matches("http://").trim_start_matches("https://"));
    let (mut h, _) = open(&link, [390.0, 844.0]);
    let session = first_session(&rig);
    h.state_mut().open_session(session.id, session.project_id);
    wait(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);

    link.mode.store(DOWN, Ordering::SeqCst);
    h.state_mut().send_from_composer(session.id, "squash lumina", Vec::new(), false, None);
    wait(&mut h, "waiting", |h| {
        h.state().send_states(session.id) == [("squash lumina".to_string(), "waiting for network".to_string())]
    });
    assert_eq!(user_rows(&rig, session.id, "squash lumina"), 0, "nothing reached the server");
    h.run_steps(3);
    shot(&mut h, "send-waiting-390");

    link.mode.store(OPEN, Ordering::SeqCst);
    wait(&mut h, "the message to reach the chat", |h| h.state().delivered_count(session.id) >= 1);
    assert_eq!(user_rows(&rig, session.id, "squash lumina"), 1, "sent once");
    h.run_steps(3);
    shot(&mut h, "send-delivered-390");
}

#[test]
fn a_lost_acknowledgement_does_not_send_the_message_twice() {
    let rig = rig();
    let link = flaky(rig.url.trim_start_matches("http://").trim_start_matches("https://"));
    let (mut h, _) = open(&link, [390.0, 844.0]);
    let session = first_session(&rig);
    h.state_mut().open_session(session.id, session.project_id);
    wait(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);

    link.mode.store(LOSE_THE_ACK, Ordering::SeqCst);
    h.state_mut().send_from_composer(session.id, "squash lumina", Vec::new(), false, None);
    wait(&mut h, "the message to reach the chat", |h| h.state().delivered_count(session.id) >= 1);
    std::thread::sleep(Duration::from_secs(3));
    h.run_steps(5);
    assert_eq!(user_rows(&rig, session.id, "squash lumina"), 1, "the retry carried the same client id");
}

#[test]
fn a_refused_message_shows_failed_with_the_reason_and_never_sent() {
    let rig = rig();
    let link = flaky(rig.url.trim_start_matches("http://").trim_start_matches("https://"));
    let (mut h, _) = open(&link, [390.0, 844.0]);
    let session = first_session(&rig);
    h.state_mut().open_session(session.id, session.project_id);
    wait(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);
    h.state_mut().send_from_composer(session.id, "   ", Vec::new(), false, None);
    wait(&mut h, "failed", |h| {
        h.state().send_states(session.id).first().is_some_and(|(_, s)| s == "failed")
    });
    h.run_steps(3);
    shot(&mut h, "send-failed-390");
}

#[test]
fn every_slash_command_the_server_runs_ends_delivered_and_a_refused_one_failed_with_its_reason() {
    slash_commands_at([390.0, 844.0], "390");
    slash_commands_at([1280.0, 720.0], "1280");
}

fn slash_commands_at(size: [f32; 2], tag: &str) {
    let rig = rig();
    let link = flaky(rig.url.trim_start_matches("http://").trim_start_matches("https://"));
    let (mut h, _) = open(&link, size);
    let session = first_session(&rig);
    h.state_mut().open_session(session.id, session.project_id);
    wait(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);
    let accepted = agentbench_core::SLASH.iter().filter(|c| matches!(c.name, "model" | "thinking" | "title" | "clear"));
    for (n, c) in accepted.enumerate() {
        let text = match c.name {
            "model" => "/model high".to_string(),
            "thinking" => "/thinking low".to_string(),
            "title" => "/title a name".to_string(),
            other => format!("/{other}"),
        };
        h.state_mut().send_from_composer(session.id, &text, Vec::new(), false, None);
        let want = n + 1;
        wait(&mut h, &format!("{text} to be delivered"), |h| h.state().delivered_count(session.id) >= want);
        assert_eq!(user_rows(&rig, session.id, &text), 1, "{text} is one stored row");
        assert_eq!(h.state().pending_sends(session.id), 0, "{text} left the outbox");
    }
    h.run_steps(3);
    shot(&mut h, &format!("slash-delivered-{tag}"));

    h.state_mut().send_from_composer(session.id, "/thinking nope", Vec::new(), false, None);
    wait(&mut h, "failed", |h| h.state().send_states(session.id).iter().any(|(_, s)| s == "failed"));
    let labels = h.state_mut().outbox_for_test().labels(session.id);
    assert!(labels[0].1.contains("thinking is one of"), "{labels:?}");
    assert_eq!(user_rows(&rig, session.id, "/thinking nope"), 0);
    h.run_steps(3);
    shot(&mut h, &format!("slash-failed-{tag}"));
}

#[test]
fn the_chat_keeps_its_rows_and_says_reconnecting_when_the_load_fails() {
    let rig = rig();
    let link = flaky(rig.url.trim_start_matches("http://").trim_start_matches("https://"));
    let (mut h, _) = open(&link, [390.0, 844.0]);
    let session = first_session(&rig);
    h.state_mut().open_session(session.id, session.project_id);
    wait(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);
    let before = h.state().transcript_len(session.id);

    link.mode.store(DOWN, Ordering::SeqCst);
    rig.store.add_message(session.id, &agentbench_core::Entry::user("while offline")).unwrap();
    h.state_mut().refresh_chat_for_test(session.id);
    wait(&mut h, "a load error", |h| h.state().load_state(session.id).0.is_some());
    run_settled(&mut h, 3);
    assert_eq!(h.state().transcript_len(session.id), before, "the rows stay, no empty screen");
    shot(&mut h, "reconnecting-390");

    link.mode.store(OPEN, Ordering::SeqCst);
    wait(&mut h, "the retry to load the new row", |h| h.state().transcript_len(session.id) > before);
    assert!(h.state().load_state(session.id).0.is_none());
}
