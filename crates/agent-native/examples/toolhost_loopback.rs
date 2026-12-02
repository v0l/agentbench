use agent_core::shell::Shell;
use agent_core::spawn::{self, Confine};
use agent_core::workspace::Workspace;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const CHUNK: usize = 256 << 10;
const VERSION: &str = env!("CARGO_PKG_VERSION");

type Pending = Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<Value>>>>;

#[derive(Default)]
struct Meter {
    up: AtomicU64,
    down: AtomicU64,
}

impl Meter {
    fn take(&self) -> (u64, u64) {
        (self.up.swap(0, Ordering::SeqCst), self.down.swap(0, Ordering::SeqCst))
    }
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, v: &Value) -> std::io::Result<usize> {
    let body = serde_json::to_vec(v)?;
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    w.write_all(&frame).await?;
    w.flush().await?;
    Ok(frame.len())
}

async fn recv<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<(Value, usize)> {
    let n = r.read_u32().await? as usize;
    let mut body = vec![0; n];
    r.read_exact(&mut body).await?;
    Ok((serde_json::from_slice(&body)?, n + 4))
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing `{key}`"))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("blocking task")
}

async fn serve(
    tool: &str,
    args: &Value,
    ws: &Workspace,
    stop: &CancellationToken,
    chunk: &(dyn Fn(Value) + Send + Sync),
) -> Result<String, String> {
    let (ws, a) = (ws.clone(), args.clone());
    match tool {
        "read_file" => blocking(move || ws.read(text(&a, "path")?, None, None)).await,
        "write_file" => blocking(move || ws.write(text(&a, "path")?, text(&a, "content")?)).await,
        "edit_file" => blocking(move || ws.edit(text(&a, "path")?, text(&a, "old")?, text(&a, "new")?, false)).await,
        "blob" => {
            let file = ws.resolve(text(args, "path")?)?;
            let bytes = blocking(move || std::fs::read(file)).await.map_err(|e| e.to_string())?;
            for part in bytes.chunks(CHUNK) {
                chunk(json!(base64::engine::general_purpose::STANDARD.encode(part)));
            }
            Ok(format!("{} bytes", bytes.len()))
        }
        "bash" => run(ws.root(), text(args, "command")?, stop, chunk).await,
        other => Err(format!("no tool {other}")),
    }
}

async fn run(
    cwd: &Path,
    command: &str,
    stop: &CancellationToken,
    chunk: &(dyn Fn(Value) + Send + Sync),
) -> Result<String, String> {
    let prepared = spawn::prepare_with(Shell::Posix, command, cwd, &Confine::Open { env: Vec::new() })?;
    let mut cmd = prepared.command;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let mut buf = vec![0u8; 8192];
    let mut tail: Vec<u8> = Vec::new();
    let status = loop {
        tokio::select! {
            n = out.read(&mut buf) => match n {
                Ok(0) | Err(_) => break child.wait().await.ok(),
                Ok(n) => {
                    chunk(json!(String::from_utf8_lossy(&buf[..n])));
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 30_000 {
                        tail.drain(..tail.len() - 30_000);
                    }
                }
            },
            _ = stop.cancelled() => {
                if let Some(pid) = pid {
                    spawn::signal_group(pid, "-KILL").await;
                }
                let _ = child.kill().await;
                return Err(format!("stopped after {:.2}s", started.elapsed().as_secs_f32()));
            }
        }
    };
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    let text = String::from_utf8_lossy(&tail).to_string();
    let line = format!("{text}\n[exit {code} in {:.1}s]", started.elapsed().as_secs_f32());
    if code == 0 { Ok(line) } else { Err(line) }
}

async fn worker<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S, root: PathBuf) {
    let (mut r, mut w) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(v) = rx.recv().await {
            if send(&mut w, &v).await.is_err() {
                break;
            }
        }
    });
    let _ = tx.send(json!({"type": "hello", "version": VERSION, "node": "loopback"}));
    let running: Arc<Mutex<HashMap<u64, CancellationToken>>> = Arc::default();
    let ws = Workspace::open(&root).expect("worker workspace");
    while let Ok((msg, _)) = recv(&mut r).await {
        let id = msg["id"].as_u64().unwrap_or(0);
        match msg["type"].as_str() {
            Some("ping") => {
                let _ = tx.send(json!({"type": "pong", "id": id}));
            }
            Some("cancel") => {
                if let Some(t) = running.lock().unwrap().get(&id) {
                    t.cancel();
                }
            }
            Some("call") => {
                let stop = CancellationToken::new();
                running.lock().unwrap().insert(id, stop.clone());
                let (tx, ws, running) = (tx.clone(), ws.clone(), running.clone());
                tokio::spawn(async move {
                    let out_tx = tx.clone();
                    let chunk = move |data: Value| {
                        let _ = out_tx.send(json!({"type": "chunk", "id": id, "data": data}));
                    };
                    let tool = msg["tool"].as_str().unwrap_or_default();
                    let out = serve(tool, &msg["args"], &ws, &stop, &chunk).await;
                    running.lock().unwrap().remove(&id);
                    let (ok, text) = match out {
                        Ok(t) => (true, t),
                        Err(e) => (false, e),
                    };
                    let _ = tx.send(json!({"type": "done", "id": id, "ok": ok, "text": text}));
                });
            }
            _ => {}
        }
    }
}

struct Remote {
    tx: mpsc::UnboundedSender<Value>,
    pending: Pending,
    next: AtomicU64,
    meter: Arc<Meter>,
}

impl Remote {
    async fn open<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S) -> Result<Remote, String> {
        let (mut r, mut w) = tokio::io::split(stream);
        let meter = Arc::new(Meter::default());
        let (hello, n) = recv(&mut r).await.map_err(|e| e.to_string())?;
        meter.down.fetch_add(n as u64, Ordering::SeqCst);
        if hello["type"] != "hello" || hello["version"] != VERSION {
            return Err(format!("refused node: {hello}"));
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let up = meter.clone();
        tokio::spawn(async move {
            while let Some(v) = rx.recv().await {
                match send(&mut w, &v).await {
                    Ok(n) => up.up.fetch_add(n as u64, Ordering::SeqCst),
                    Err(_) => break,
                };
            }
        });
        let pending: Pending = Arc::default();
        let (routes, down) = (pending.clone(), meter.clone());
        tokio::spawn(async move {
            while let Ok((msg, n)) = recv(&mut r).await {
                down.down.fetch_add(n as u64, Ordering::SeqCst);
                let id = msg["id"].as_u64().unwrap_or(0);
                if let Some(to) = routes.lock().unwrap().get(&id) {
                    let _ = to.send(msg);
                }
            }
            routes.lock().unwrap().clear();
        });
        Ok(Remote { tx, pending, next: AtomicU64::new(1), meter })
    }

    async fn ping(&self) -> Duration {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (etx, mut erx) = mpsc::unbounded_channel();
        self.pending.lock().unwrap().insert(id, etx);
        let at = Instant::now();
        let _ = self.tx.send(json!({"type": "ping", "id": id}));
        let _ = erx.recv().await;
        self.pending.lock().unwrap().remove(&id);
        at.elapsed()
    }

    async fn call(
        &self,
        tool: &str,
        args: Value,
        on_chunk: &mut (dyn FnMut(&Value) + Send),
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (etx, mut erx) = mpsc::unbounded_channel();
        self.pending.lock().unwrap().insert(id, etx);
        let _ = self.tx.send(json!({"type": "call", "id": id, "tool": tool, "args": args}));
        let mut cancelled = false;
        loop {
            tokio::select! {
                m = erx.recv() => {
                    let Some(m) = m else { return Err("node lost".into()) };
                    match m["type"].as_str() {
                        Some("chunk") => on_chunk(&m["data"]),
                        Some("done") => {
                            self.pending.lock().unwrap().remove(&id);
                            let text = m["text"].as_str().unwrap_or_default().to_string();
                            return if m["ok"].as_bool().unwrap_or(false) { Ok(text) } else { Err(text) };
                        }
                        _ => {}
                    }
                }
                _ = stop.cancelled(), if !cancelled => {
                    cancelled = true;
                    let _ = self.tx.send(json!({"type": "cancel", "id": id}));
                }
            }
        }
    }
}

fn identity() -> (Vec<u8>, Vec<u8>) {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("certificate");
    (made.cert.der().to_vec(), made.signing_key.serialize_der())
}

fn acceptor(cert: &[u8], key: &[u8]) -> tokio_rustls::TlsAcceptor {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rustls::pki_types::PrivateKeyDer::try_from(key.to_vec()).expect("key");
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(vec![rustls::pki_types::CertificateDer::from(cert.to_vec())], key)
        .expect("server config");
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

async fn dial(addr: std::net::SocketAddr, pin: &str) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let config = agentbench_core::pin::client_config(Some(pin));
    let tcp = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
    tcp.set_nodelay(nodelay()).map_err(|e| e.to_string())?;
    let name = rustls::pki_types::ServerName::try_from("localhost").expect("name");
    tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.map_err(|e| e.to_string())
}

fn nodelay() -> bool {
    std::env::var("NAGLE").is_err()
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

fn noop() -> impl Fn(Value) + Send + Sync {
    |_v: Value| {}
}

async fn local(tool: &str, args: Value, ws: &Workspace) -> Result<String, String> {
    serve(tool, &args, ws, &CancellationToken::new(), &noop()).await
}

async fn remote(r: &Remote, tool: &str, args: Value) -> Result<String, String> {
    r.call(tool, args, &mut |_v: &Value| {}, &CancellationToken::new()).await
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let stream_secs: u64 = std::env::var("STREAM_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let scratch = std::env::var("SCRATCH").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let base = tempfile::tempdir_in(&scratch).expect("scratch dir");
    let (here, there) = (base.path().join("primary"), base.path().join("node"));
    for d in [&here, &there] {
        std::fs::create_dir_all(d).unwrap();
    }
    let local_ws = Workspace::open(&here).unwrap();

    let (cert, key) = identity();
    let pin = agentbench_core::pin::fingerprint(&cert);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = acceptor(&cert, &key);

    let wrong = agentbench_core::pin::fingerprint(b"another certificate");
    let refused = {
        let a = acceptor.clone();
        let accept = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ = a.accept(tcp).await;
            listener
        });
        let r = dial(addr, &wrong).await;
        (accept.await.unwrap(), r)
    };
    let (listener, wrong_pin) = refused;
    println!("wrong pin: {}", wrong_pin.err().unwrap_or_else(|| "ACCEPTED (bad)".into()));

    let at = Instant::now();
    let node_root = there.clone();
    let node = tokio::spawn(async move {
        let s = dial(addr, &pin).await.expect("pinned dial");
        worker(s, node_root).await;
    });
    let (tcp, _) = listener.accept().await.unwrap();
    tcp.set_nodelay(nodelay()).unwrap();
    let tls = acceptor.accept(tcp).await.unwrap();
    let r = Remote::open(tls).await.expect("node accepted");
    println!("connect, TLS handshake and hello: {:.2} ms", at.elapsed().as_secs_f64() * 1e3);
    r.meter.take();

    let mut pings = Vec::new();
    for _ in 0..1000 {
        pings.push(r.ping().await);
    }
    line("ping round trip", &pings);
    let (up, down) = r.meter.take();
    println!("  bytes per ping: {} up, {} down", up / 1000, down / 1000);

    let small = "x".repeat(1000);
    for d in [&here, &there] {
        std::fs::write(d.join("small.txt"), &small).unwrap();
    }
    let (mut l, mut rm) = (Vec::new(), Vec::new());
    for _ in 0..300 {
        let t = Instant::now();
        let a = local("read_file", json!({"path": "small.txt"}), &local_ws).await;
        l.push(t.elapsed());
        let t = Instant::now();
        let b = remote(&r, "read_file", json!({"path": "small.txt"})).await;
        rm.push(t.elapsed());
        assert_eq!(a, b);
    }
    line("read_file 1 KB local", &l);
    line("read_file 1 KB remote", &rm);
    let (up, down) = r.meter.take();
    println!("  bytes per call: {} up, {} down", up / 300, down / 300);

    let long: String = (0..5000).map(|i| format!("line {i} of a long source file with some text\n")).collect();
    for d in [&here, &there] {
        std::fs::write(d.join("long.rs"), &long).unwrap();
    }
    let (mut l, mut rm) = (Vec::new(), Vec::new());
    for _ in 0..100 {
        let t = Instant::now();
        let a = local("read_file", json!({"path": "long.rs"}), &local_ws).await;
        l.push(t.elapsed());
        let t = Instant::now();
        let b = remote(&r, "read_file", json!({"path": "long.rs"})).await;
        rm.push(t.elapsed());
        assert_eq!(a, b);
    }
    line("read_file one page (50 KB) local", &l);
    line("read_file one page (50 KB) remote", &rm);
    let (up, down) = r.meter.take();
    println!("  bytes per call: {} up, {} down", up / 100, down / 100);

    let (mut l, mut rm) = (Vec::new(), Vec::new());
    for _ in 0..50 {
        let t = Instant::now();
        let _ = local("bash", json!({"command": "true"}), &local_ws).await;
        l.push(t.elapsed());
        let t = Instant::now();
        let _ = remote(&r, "bash", json!({"command": "true"})).await;
        rm.push(t.elapsed());
    }
    line("bash `true` local", &l);
    line("bash `true` remote", &rm);
    r.meter.take();

    let source = "fn main() {\n    println!(\"hello\");\n}\n";
    let steps = [
        ("write_file", json!({"path": "src/main.rs", "content": source})),
        ("edit_file", json!({"path": "src/main.rs", "old": "hello", "new": "hello, node"})),
        ("edit_file", json!({"path": "src/main.rs", "old": "absent", "new": "x"})),
        ("read_file", json!({"path": "src/main.rs"})),
    ];
    let mut same = true;
    for (tool, args) in steps {
        let a = local(tool, args.clone(), &local_ws).await;
        let b = remote(&r, tool, args).await;
        same &= a == b;
    }
    let bytes_same = std::fs::read(here.join("src/main.rs")).unwrap() == std::fs::read(there.join("src/main.rs")).unwrap();
    println!("write, edit, failed edit, read: results identical {same}, files identical {bytes_same}");
    let (up, down) = r.meter.take();
    println!("  bytes for the four calls: {up} up, {down} down");

    for (name, size) in [("picture.png", 512usize << 10), ("medium.bin", 5 << 20), ("budget.bin", 24 << 20)] {
        let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        std::fs::write(there.join(name), &data).unwrap();
        std::fs::write(here.join(name), &data).unwrap();
        let t = Instant::now();
        let _ = std::fs::read(here.join(name)).unwrap();
        let lt = t.elapsed();
        let mut got = Vec::new();
        let t = Instant::now();
        let out = r
            .call(
                "blob",
                json!({"path": name}),
                &mut |v: &Value| {
                    got.extend(base64::engine::general_purpose::STANDARD.decode(v.as_str().unwrap_or_default()).unwrap())
                },
                &CancellationToken::new(),
            )
            .await;
        let rt = t.elapsed();
        let (_, down) = r.meter.take();
        println!(
            "blob {name:<12} {:>6} KB local {:>7.2} ms remote {:>8.2} ms {:>7.1} MB/s wire {} bytes ({:.3}x) ok {}",
            size >> 10,
            lt.as_secs_f64() * 1e3,
            rt.as_secs_f64() * 1e3,
            size as f64 / rt.as_secs_f64() / 1e6,
            down,
            down as f64 / size as f64,
            out.is_ok() && got == data
        );
    }

    let cancel = CancellationToken::new();
    let stopper = cancel.clone();
    let mut pid = String::new();
    let t = Instant::now();
    let fired = Arc::new(Mutex::new(None::<Instant>));
    let mark = fired.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        *mark.lock().unwrap() = Some(Instant::now());
        stopper.cancel();
    });
    let out = r
        .call(
            "bash",
            json!({"command": "echo $$; sleep 1000 & sleep 1000 & cargo_like() { sleep 1000; }; cargo_like"}),
            &mut |v: &Value| pid.push_str(v.as_str().unwrap_or_default()),
            &cancel,
        )
        .await;
    let after = fired.lock().unwrap().map(|f| f.elapsed()).unwrap_or_default();
    let pid = pid.trim().to_string();
    let left = std::process::Command::new("pgrep").args(["-g", &pid]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    println!(
        "cancel: {:?} {:.1} ms after the cancel ({:.0} ms total), processes left in group {pid}: {}",
        out.err().unwrap_or_default(),
        after.as_secs_f64() * 1e3,
        t.elapsed().as_secs_f64() * 1e3,
        if left.is_empty() { "none".to_string() } else { left }
    );
    r.meter.take();

    let r = Arc::new(r);
    let lines = stream_secs * 10;
    let command = format!(
        "for i in $(seq {lines}); do printf '%s compiling crate %s of {lines}, warning: unused variable\\n' $(date +%s%N) $i; sleep 0.1; done"
    );
    let delays = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::new(AtomicU64::new(0));
    let (d2, s2) = (delays.clone(), seen.clone());
    let done = CancellationToken::new();
    let stop_pings = done.clone();
    let pinger = r.clone();
    let side = tokio::spawn(async move {
        let mut during = Vec::new();
        while !stop_pings.is_cancelled() {
            during.push(pinger.ping().await);
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        during
    });
    let t = Instant::now();
    let mut partial = String::new();
    let out = r
        .call(
            "bash",
            json!({"command": command}),
            &mut |v: &Value| {
                partial.push_str(v.as_str().unwrap_or_default());
                while let Some(i) = partial.find('\n') {
                    let row: String = partial.drain(..=i).collect();
                    if let Some(ns) = row.split_whitespace().next().and_then(|w| w.parse::<u128>().ok()) {
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
                        d2.lock().unwrap().push(Duration::from_nanos(now.saturating_sub(ns) as u64));
                        s2.fetch_add(1, Ordering::SeqCst);
                    }
                }
            },
            &CancellationToken::new(),
        )
        .await;
    done.cancel();
    let during = side.await.unwrap();
    let (up, down) = r.meter.take();
    println!(
        "stream {stream_secs}s build: {} lines in {:.1}s, ok {}, {down} bytes down, {up} bytes up",
        seen.load(Ordering::SeqCst),
        t.elapsed().as_secs_f64(),
        out.is_ok()
    );
    line("  line print to primary", &delays.lock().unwrap());
    line("  ping during the stream", &during);

    drop(r);
    node.abort();
}
