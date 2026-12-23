mod common;

use agentbench::client::{Client, Reply, Server};
use agentbench_core::{NewIssue, Overview};
use common::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Heads = Arc<Mutex<Vec<String>>>;

fn read_head(s: &mut TcpStream) -> String {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).unwrap_or(0) == 0 {
            break;
        }
        seen.push(byte[0]);
    }
    String::from_utf8_lossy(&seen).to_string()
}

fn if_none_match(head: &str) -> Option<String> {
    head.lines()
        .find_map(|l| l.to_ascii_lowercase().starts_with("if-none-match:").then(|| l[14..].trim().to_string()))
}

fn recording_proxy(upstream: String) -> (String, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heads: Heads = Arc::default();
    let seen = heads.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (upstream, seen) = (upstream.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut client = stream;
                let head = read_head(&mut client);
                if head.starts_with("GET /api/overview") {
                    seen.lock().unwrap().push(head.clone());
                }
                let Ok(mut up) = TcpStream::connect(upstream.trim_start_matches("http://")) else { return };
                let forwarded = head.replacen("\r\n", "\r\nConnection: close\r\n", 1);
                let _ = up.write_all(forwarded.as_bytes());
                let mut reply = Vec::new();
                let _ = up.read_to_end(&mut reply);
                let _ = client.write_all(&reply);
            });
        }
    });
    (url, heads)
}

fn stub(status: &'static str, body: String, etag: &'static str) -> (String, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heads: Heads = Arc::default();
    let seen = heads.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (body, seen) = (body.clone(), seen.clone());
            std::thread::spawn(move || {
                let mut s = stream;
                let head = read_head(&mut s);
                if head.starts_with("GET /api/overview") {
                    seen.lock().unwrap().push(head);
                    let body = if status.starts_with("304") { String::new() } else { body };
                    let _ = write!(
                        s,
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\netag: {etag}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    let _ = write!(s, "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                }
            });
        }
    });
    (url, heads)
}

fn client(url: &str) -> (Client, Receiver<()>) {
    let (tx, rx) = channel();
    let c = Client::new(Server::new(url, TOKEN), move || {
        let _ = tx.send(());
    });
    (c, rx)
}

fn next_overview_reply(c: &mut Client, woke: &Receiver<()>) -> Reply {
    let start = Instant::now();
    loop {
        for r in c.poll() {
            if matches!(r, Reply::Overview(_) | Reply::Failed(_) | Reply::Offline(_)) {
                return r;
            }
        }
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "no overview reply");
        let _ = woke.recv_timeout(Duration::from_millis(50));
    }
}

fn overview_of(r: Reply) -> Overview {
    match r {
        Reply::Overview(o) => o,
        Reply::Offline(e) => panic!("went offline: {e}"),
        Reply::Failed(e) => panic!("failed: {e}"),
        _ => panic!("not an overview"),
    }
}

#[test]
fn the_first_poll_sends_no_validator() {
    let rig = rig();
    let (url, heads) = recording_proxy(rig.url.clone());
    let (mut c, woke) = client(&url);
    c.overview();
    overview_of(next_overview_reply(&mut c, &woke));
    let heads = heads.lock().unwrap();
    assert_eq!(heads.len(), 1);
    assert_eq!(if_none_match(&heads[0]), None);
}

#[test]
fn an_unchanged_store_answers_304_and_the_same_overview_comes_back() {
    let rig = rig();
    let (url, heads) = recording_proxy(rig.url.clone());
    let (mut c, woke) = client(&url);
    c.overview();
    let first = overview_of(next_overview_reply(&mut c, &woke));
    c.overview();
    let second = overview_of(next_overview_reply(&mut c, &woke));
    assert_eq!(first, second);
    let heads = heads.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(if_none_match(&heads[1]).is_some_and(|t| t.starts_with('"')), "{}", heads[1]);
}

#[test]
fn a_change_gets_a_fresh_200_with_a_new_overview() {
    let rig = rig();
    let (url, heads) = recording_proxy(rig.url.clone());
    let (mut c, woke) = client(&url);
    c.overview();
    let first = overview_of(next_overview_reply(&mut c, &woke));
    let project = first.projects.iter().find(|p| !p.name.is_empty()).unwrap().id;
    rig.store
        .add_issue(&NewIssue { project_id: project, title: "A brand new issue".into(), ..Default::default() })
        .unwrap();
    c.overview();
    let second = overview_of(next_overview_reply(&mut c, &woke));
    assert_ne!(first, second);
    assert!(second.cursor > first.cursor);
    assert!(if_none_match(&heads.lock().unwrap()[1]).is_some());
}

#[test]
fn a_server_older_than_conditional_get_is_polled_without_a_validator() {
    let mut body = recorded_overview();
    body["api_version"] = (agentbench_core::API_CONDITIONAL_GET - 1).into();
    let (url, heads) = stub("200 OK", body.to_string(), "\"old\"");
    let (mut c, woke) = client(&url);
    c.overview();
    let first = overview_of(next_overview_reply(&mut c, &woke));
    assert_eq!(first.api_version, agentbench_core::API_CONDITIONAL_GET - 1);
    c.overview();
    overview_of(next_overview_reply(&mut c, &woke));
    let heads = heads.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(heads.iter().all(|h| if_none_match(h).is_none()));
}

#[test]
fn a_reset_forgets_the_cache_and_the_validator() {
    let rig = rig();
    let (url, heads) = recording_proxy(rig.url.clone());
    let (mut c, woke) = client(&url);
    c.overview();
    overview_of(next_overview_reply(&mut c, &woke));
    c.reset();
    c.overview();
    overview_of(next_overview_reply(&mut c, &woke));
    let heads = heads.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert_eq!(if_none_match(&heads[1]), None);
}

#[test]
fn a_304_with_nothing_cached_is_a_failure_not_an_empty_overview() {
    let (url, heads) = stub("304 Not Modified", String::new(), "\"x\"");
    let (mut c, woke) = client(&url);
    c.overview();
    match next_overview_reply(&mut c, &woke) {
        Reply::Failed(e) => assert!(!e.is_empty()),
        Reply::Overview(_) => panic!("an empty overview was accepted"),
        Reply::Offline(e) => panic!("a 304 counted as offline: {e}"),
        _ => unreachable!(),
    }
    assert_eq!(if_none_match(&heads.lock().unwrap()[0]), None);
}
