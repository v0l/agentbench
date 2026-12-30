use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub struct Listening {
    pub child: Child,
    pub base: String,
    pub before: Vec<String>,
    pub lines: mpsc::Receiver<String>,
}

pub fn serve_on_a_spare_port(mut cmd: Command) -> Listening {
    let mut child = cmd
        .args(["--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server binary starts");
    let (tx, lines) = mpsc::channel();
    for stream in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
    }
    let mut before = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => match line.split_once("listening on ") {
                Some((_, url)) => {
                    let address = url.trim().split_once("://").map_or(url, |(_, a)| a);
                    let base = format!("http://{address}");
                    return Listening { child, base, before, lines };
                }
                None => before.push(line),
            },
            Err(_) => {
                let _ = child.kill();
                panic!("the server never said listening on; it printed:\n{}", before.join("\n"));
            }
        }
    }
}
