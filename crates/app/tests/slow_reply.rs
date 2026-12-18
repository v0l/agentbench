use agentbench::client::{Client, Reply, Server};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const TOKEN: &str = "test-token";

struct Capture(std::sync::Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        self.0.lock().unwrap().push(r.args().to_string());
    }
    fn flush(&self) {}
}

static CAPTURE: Capture = Capture(std::sync::Mutex::new(Vec::new()));

fn capture_logs() {
    let _ = log::set_logger(&CAPTURE);
    log::set_max_level(log::LevelFilter::Info);
}

#[derive(Clone, Copy)]
enum Behaviour {
    Delay(Duration),
    Chunks(Duration),
    Unauthorized,
    ResetBeforeReply,
    ResetInBody,
}

fn read_request(s: &mut TcpStream) {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        seen.push(byte[0]);
    }
}

fn serve(behaviour: Behaviour) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                read_request(&mut s);
                match behaviour {
                    Behaviour::Delay(d) => {
                        std::thread::sleep(d);
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
                    }
                    Behaviour::Chunks(gap) => {
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n");
                        for part in ["[", " ", " ", "]"] {
                            std::thread::sleep(gap);
                            let _ = s.write_all(part.as_bytes());
                            let _ = s.flush();
                        }
                    }
                    Behaviour::Unauthorized => {
                        let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    Behaviour::ResetBeforeReply => {}
                    Behaviour::ResetInBody => {
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n[");
                    }
                }
            });
        }
    });
    url
}

fn client(url: String) -> (Client, Receiver<()>) {
    let (tx, rx) = channel();
    let c = Client::new(Server::new(url, TOKEN), move || {
        let _ = tx.send(());
    });
    (c, rx)
}

fn replies(c: &mut Client, woke: &Receiver<()>, within: Duration) -> Vec<Reply> {
    let start = Instant::now();
    loop {
        let got = c.poll();
        if !got.is_empty() {
            return got;
        }
        assert!(start.elapsed() < within, "no reply at all in {within:?}");
        let _ = woke.recv_timeout(Duration::from_millis(50));
    }
}

fn ask(c: &mut Client) {
    c.messages(agentbench_core::SessionId::default(), 0, 10);
}

fn is_offline(r: &Reply) -> bool {
    matches!(r, Reply::Offline(_) | Reply::LoadFailed(_, _, _, true))
}

#[test]
fn a_reply_slower_than_any_patience_is_delivered_not_offline() {
    capture_logs();
    let (c, woke) = client(serve(Behaviour::Delay(Duration::from_millis(1500))));
    let mut c = c.with_watch_wait(0);
    ask(&mut c);
    let got = replies(&mut c, &woke, Duration::from_secs(10));
    assert!(matches!(got.as_slice(), [Reply::Messages(_, rows)] if rows.is_empty()), "{}", describe(&got));
    let lines = CAPTURE.0.lock().unwrap().clone();
    let line = lines.iter().find(|l| l.contains("slow reply")).expect("a slow reply line");
    assert!(line.contains("GET /api/sessions/") && line.contains("connection alive: true"), "{line}");
    assert!(!line.contains(TOKEN), "{line}");
}

#[test]
fn a_body_that_arrives_slowly_in_chunks_is_delivered_whole() {
    let (mut c, woke) = client(serve(Behaviour::Chunks(Duration::from_millis(400))));
    ask(&mut c);
    let got = replies(&mut c, &woke, Duration::from_secs(10));
    assert!(matches!(got.as_slice(), [Reply::Messages(_, rows)] if rows.is_empty()), "{}", describe(&got));
}

fn describe(got: &[Reply]) -> String {
    got.iter()
        .map(|r| match r {
            Reply::Offline(e) => format!("Offline({e})"),
            Reply::LoadFailed(_, _, e, offline) => format!("LoadFailed({e}, offline {offline})"),
            Reply::Messages(..) => "Messages".into(),
            _ => "other".into(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn every_real_transport_failure_is_still_offline() {
    let refused = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("127.0.0.1:{}", l.local_addr().unwrap().port())
    };
    let cases = [
        ("connect refused", refused),
        ("reset before the reply", serve(Behaviour::ResetBeforeReply)),
        ("reset inside the body", serve(Behaviour::ResetInBody)),
    ];
    for (name, url) in cases {
        let (mut c, woke) = client(url);
        ask(&mut c);
        let got = replies(&mut c, &woke, Duration::from_secs(10));
        assert!(got.iter().all(is_offline), "{name}: {}", describe(&got));
    }
}

#[test]
fn a_refused_token_still_says_so() {
    let (mut c, woke) = client(serve(Behaviour::Unauthorized));
    ask(&mut c);
    let got = replies(&mut c, &woke, Duration::from_secs(10));
    assert!(
        matches!(got.as_slice(), [Reply::LoadFailed(_, _, e, true)] if e == "the server refused the token"),
        "{}",
        describe(&got)
    );
}
