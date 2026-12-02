use agent_core::limits::Limits;
use agent_core::shell::Shell;
use agent_native::remote::{Node, RemoteHost, loopback};
use agent_native::{CancellationToken, Chunk, LocalHost, Place, ToolHost};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn session() -> agentbench_core::SessionId {
    "00000000-0000-4000-8000-0000000000bb".parse().unwrap()
}

fn at(root: &Path) -> Place {
    Place { session: session(), root: root.to_path_buf(), env: Vec::new() }
}

fn micros(d: &[Duration], p: f64) -> f64 {
    let mut v: Vec<f64> = d.iter().map(|x| x.as_secs_f64() * 1e6).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return 0.0;
    }
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn line(name: &str, d: &[Duration]) {
    println!(
        "{name:<34} n={:<5} p50={:>9.1}us p95={:>9.1}us max={:>9.1}us",
        d.len(),
        micros(d, 0.5),
        micros(d, 0.95),
        micros(d, 1.0)
    );
}

async fn sh(host: &dyn ToolHost, root: &Path, command: &str, out: &(dyn Fn(Chunk) + Send + Sync), stop: &CancellationToken) -> Result<String, String> {
    host.bash(&at(root), command, Duration::from_secs(3600), Limits::default(), Shell::Posix, out, stop).await
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let stream_secs: u64 = std::env::var("STREAM_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let scratch = std::env::var("SCRATCH").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let base = tempfile::tempdir_in(&scratch).expect("scratch dir");
    let (here, there) = (base.path().join("primary"), base.path().join("node"));
    for d in [&here, &there] {
        std::fs::create_dir_all(d).unwrap();
    }
    let local = LocalHost::default();
    let (primary, far) = loopback();
    tokio::spawn(Node::default().serve(far));
    let remote = Arc::new(RemoteHost::new("loopback", primary));
    let none = CancellationToken::new();

    let mut pings = Vec::new();
    for _ in 0..1000 {
        pings.push(remote.ping().await.unwrap());
    }
    line("ping round trip", &pings);

    let small = "x".repeat(1000);
    let long: String = (0..5000).map(|i| format!("line {i} of a long source file with some text\n")).collect();
    for d in [&here, &there] {
        std::fs::write(d.join("small.txt"), &small).unwrap();
        std::fs::write(d.join("long.rs"), &long).unwrap();
    }
    for (name, path, n) in [("read_file 1 KB", "small.txt", 300), ("read_file one page (50 KB)", "long.rs", 100)] {
        let (mut l, mut r) = (Vec::new(), Vec::new());
        for _ in 0..n {
            let args = json!({"path": path});
            let t = Instant::now();
            let a = local.file(&at(&here), "read_file", &args).await;
            l.push(t.elapsed());
            let t = Instant::now();
            let b = remote.file(&at(&there), "read_file", &args).await;
            r.push(t.elapsed());
            assert_eq!(a, b);
        }
        line(&format!("{name} local"), &l);
        line(&format!("{name} remote"), &r);
    }

    let (mut l, mut r) = (Vec::new(), Vec::new());
    for _ in 0..50 {
        let t = Instant::now();
        let _ = sh(&local, &here, "true", &|_| {}, &none).await;
        l.push(t.elapsed());
        let t = Instant::now();
        let _ = sh(remote.as_ref(), &there, "true", &|_| {}, &none).await;
        r.push(t.elapsed());
    }
    line("bash `true` local", &l);
    line("bash `true` remote", &r);

    let source = "fn main() {\n    println!(\"hello\");\n}\n";
    let steps: Vec<(&str, Value)> = vec![
        ("write_file", json!({"path": "src/main.rs", "content": source})),
        ("edit_file", json!({"path": "src/main.rs", "old": "hello", "new": "hello, node"})),
        ("edit_file", json!({"path": "src/main.rs", "old": "absent", "new": "x"})),
        ("read_file", json!({"path": "src/main.rs"})),
    ];
    let mut same = true;
    for (tool, args) in steps {
        let a = local.file(&at(&here), tool, &args).await;
        let b = remote.file(&at(&there), tool, &args).await;
        same &= a == b;
    }
    let files_same = std::fs::read(here.join("src/main.rs")).unwrap() == std::fs::read(there.join("src/main.rs")).unwrap();
    println!("write, edit, failed edit, read: results identical {same}, files identical {files_same}");

    for (name, size) in [("picture.png", 512usize << 10), ("medium.txt", 5 << 20), ("budget.txt", 24 << 20)] {
        let data: String = (0..size).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let t = Instant::now();
        let a = local.file(&at(&here), "write_file", &json!({"path": name, "content": data})).await;
        let lt = t.elapsed();
        let t = Instant::now();
        let b = remote.file(&at(&there), "write_file", &json!({"path": name, "content": data})).await;
        let rt = t.elapsed();
        println!(
            "write {name:<12} {:>6} KB local {:>7.2} ms remote {:>8.2} ms {:>7.1} MB/s identical {}",
            size >> 10,
            lt.as_secs_f64() * 1e3,
            rt.as_secs_f64() * 1e3,
            size as f64 / rt.as_secs_f64() / 1e6,
            a == b && std::fs::read(here.join(name)).unwrap() == std::fs::read(there.join(name)).unwrap()
        );
    }

    let stop = CancellationToken::new();
    let trip = stop.clone();
    let fired = Arc::new(Mutex::new(None::<Instant>));
    let mark = fired.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        *mark.lock().unwrap() = Some(Instant::now());
        trip.cancel();
    });
    let pid = Arc::new(Mutex::new(String::new()));
    let p2 = pid.clone();
    let out = sh(
        remote.as_ref(),
        &there,
        "echo $$; sleep 1000 & sleep 1000 & cargo_like() { sleep 1000; }; cargo_like",
        &move |c| {
            if let Chunk::Out(s) = c {
                p2.lock().unwrap().push_str(&s);
            }
        },
        &stop,
    )
    .await;
    let after = fired.lock().unwrap().map(|f| f.elapsed()).unwrap_or_default();
    let pid = pid.lock().unwrap().trim().to_string();
    let left = std::process::Command::new("pgrep").args(["-g", &pid]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    println!(
        "cancel: {:?} {:.1} ms after the cancel, processes left in group {pid}: {}",
        out.err().unwrap_or_default(),
        after.as_secs_f64() * 1e3,
        if left.is_empty() { "none".to_string() } else { left }
    );

    let lines = stream_secs * 10;
    let command = format!(
        "for i in $(seq {lines}); do printf '%s compiling crate %s of {lines}, warning: unused variable\\n' $(date +%s%N) $i; sleep 0.1; done"
    );
    let delays = Arc::new(Mutex::new(Vec::new()));
    let order_ok = Arc::new(Mutex::new((0u64, true)));
    let done = CancellationToken::new();
    let halt = done.clone();
    let pinger = remote.clone();
    let side = tokio::spawn(async move {
        let mut during = Vec::new();
        while !halt.is_cancelled() {
            during.push(pinger.ping().await.unwrap());
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        during
    });
    let (d2, o2) = (delays.clone(), order_ok.clone());
    let partial = Mutex::new(String::new());
    let t = Instant::now();
    let result = sh(
        remote.as_ref(),
        &there,
        &command,
        &move |c| {
            let Chunk::Out(s) = c else { return };
            let mut p = partial.lock().unwrap();
            p.push_str(&s);
            while let Some(i) = p.find('\n') {
                let row: String = p.drain(..=i).collect();
                let mut w = row.split_whitespace();
                if let Some(ns) = w.next().and_then(|w| w.parse::<u128>().ok()) {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
                    d2.lock().unwrap().push(Duration::from_nanos(now.saturating_sub(ns) as u64));
                    let n: u64 = w.nth(2).and_then(|x| x.parse().ok()).unwrap_or(0);
                    let mut o = o2.lock().unwrap();
                    o.1 &= n == o.0 + 1;
                    o.0 = n;
                }
            }
        },
        &none,
    )
    .await;
    done.cancel();
    let during = side.await.unwrap();
    let (seen, ordered) = *order_ok.lock().unwrap();
    println!("stream {stream_secs}s build: {seen} of {lines} lines in order {ordered} in {:.1}s, ok {}", t.elapsed().as_secs_f64(), result.is_ok());
    line("  line print to primary", &delays.lock().unwrap());
    line("  ping during the stream", &during);
}
