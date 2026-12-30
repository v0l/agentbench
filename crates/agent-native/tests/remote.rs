use agent_core::limits::Limits;
use agent_core::shell::Shell;
use agent_native::remote::{Node, RemoteHost, loopback};
use agent_native::{CancellationToken, Chunk, LocalHost, Place, ToolHost};
use agentbench_core::nodes::{Frame, Wire};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn session() -> agentbench_core::SessionId {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0xaa);
    thread_local!(static MINE: u64 = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    MINE.with(|n| format!("00000000-0000-4000-8000-{:012x}", u64::from(std::process::id()) << 16 | n).parse().unwrap())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ending_a_session_on_a_node_stops_the_processes_it_left() {
    let id = "00000000-0000-4000-8000-00000000dead";
    let mut left = std::process::Command::new("sleep").arg("600").env("AGENTBENCH_SESSION", id).spawn().unwrap();
    node().end(id.parse().unwrap()).await;
    let stopped = agent_core::testing::polls().into_iter().any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        left.try_wait().unwrap().is_some()
    });
    let _ = (left.kill(), left.wait());
    assert!(stopped, "the server the session left running is stopped");
}

fn pin_primary_identity() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        let config = home.join("gitconfig");
        std::fs::write(&config, "[user]\n\tname = Primary User\n\temail = primary@example.org\n").unwrap();
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", &config);
            std::env::set_var("GIT_CONFIG_SYSTEM", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            for key in ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "TMPDIR"] {
                std::env::remove_var(key);
            }
        }
    });
}

fn node() -> RemoteHost {
    pin_primary_identity();
    let (primary, far) = loopback();
    tokio::spawn(Node::default().serve(far));
    RemoteHost::new("loopback", primary)
}

fn at(root: &Path) -> Place {
    Place { session: session(), root: root.to_path_buf(), env: vec![("AGENTBENCH_SESSION".into(), session().to_string())] }
}

fn plain(text: &str, root: &Path) -> String {
    let shown = text.replace(&root.to_string_lossy().to_string(), "ROOT");
    let mut out = String::new();
    for line in shown.lines() {
        if let Some(i) = line.rfind(" in ").filter(|_| line.starts_with("[exit")) {
            out.push_str(&line[..i]);
            out.push_str("]\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

async fn file(host: &dyn ToolHost, root: &Path, tool: &str, args: Value) -> String {
    match host.file(&at(root), tool, &args).await {
        Ok(r) => format!("ok {}", plain(&r.text, root)),
        Err(e) => format!("err {}", plain(&e, root)),
    }
}

async fn bash(host: &dyn ToolHost, root: &Path, command: &str, timeout: Duration) -> String {
    let r = host
        .bash(&at(root), command, timeout, Limits::default(), Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await;
    match r {
        Ok(t) => format!("ok {}", plain(&t, root)),
        Err(e) => format!("err {}", plain(&e, root)),
    }
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                rows.push((p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
            }
        }
    }
    rows.sort();
    rows
}

#[tokio::test]
async fn file_and_bash_tools_give_the_same_answers_and_files_through_a_node() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (local, remote) = (LocalHost::default(), node());
    let source = "fn main() {\n    println!(\"hello\");\n}\n";
    let long: String = (0..5000).map(|i| format!("line {i} of a long source file\n")).collect();
    let steps: Vec<(&str, Value)> = vec![
        ("write_file", json!({"path": "src/main.rs", "content": source})),
        ("write_file", json!({"path": "long.txt", "content": long})),
        ("edit_file", json!({"path": "src/main.rs", "old": "hello", "new": "hello, node"})),
        ("edit_file", json!({"path": "src/main.rs", "old": "absent", "new": "x"})),
        ("read_file", json!({"path": "src/main.rs"})),
        ("read_file", json!({"path": "long.txt"})),
        ("read_file", json!({"path": "missing.txt"})),
        ("list_files", json!({})),
        ("search_files", json!({"pattern": "hello"})),
        ("replace_in_files", json!({"pattern": "node", "replacement": "worker", "literal": true})),
        ("read_file", json!({"path": "src/main.rs"})),
        ("save_file", json!({"from": "long.txt", "to": "copy.txt"})),
    ];
    for (tool, args) in steps {
        let a = file(&local, here.path(), tool, args.clone()).await;
        let b = file(&remote, there.path(), tool, args).await;
        assert_eq!(a, b, "{tool}");
    }
    let commands = [
        "pwd; echo $AGENTBENCH_SESSION",
        "echo oops >&2; exit 3",
        "printf 'a\\nb\\n' > made.txt; cat made.txt",
        "yes line | head -c 200000",
    ];
    for c in commands {
        let a = bash(&local, here.path(), c, Duration::from_secs(20)).await;
        let b = bash(&remote, there.path(), c, Duration::from_secs(20)).await;
        assert_eq!(a, b, "{c}");
    }
    let a = bash(&local, here.path(), "sleep 5", Duration::from_secs(1)).await;
    let b = bash(&remote, there.path(), "sleep 5", Duration::from_secs(1)).await;
    assert_eq!(a, b);
    assert!(a.contains("killed after 1s"), "{a}");
    assert_eq!(tree(here.path()), tree(there.path()));
}

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success();
    assert!(ok, "git {args:?}");
}

#[tokio::test]
async fn a_call_on_a_node_carries_the_primary_git_identity_and_commits_unsigned() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["config", "user.name", "Primary User"]);
    git(dir.path(), &["config", "user.email", "primary@example.org"]);
    git(dir.path(), &["config", "commit.gpgsign", "true"]);
    git(dir.path(), &["config", "gpg.program", "/nonexistent-gpg"]);
    let remote = node();
    let seen = bash(&remote, dir.path(), "echo $GIT_AUTHOR_NAME:$GIT_AUTHOR_EMAIL:$GIT_COMMITTER_NAME:$GIT_COMMITTER_EMAIL", Duration::from_secs(20)).await;
    assert!(seen.contains("Primary User:primary@example.org:Primary User:primary@example.org"), "{seen}");
    let made = bash(&remote, dir.path(), "echo x > f && git add f && git commit -qm one && git log -1 --format='%an <%ae> %cn <%ce> %G?'", Duration::from_secs(20)).await;
    assert!(made.contains("Primary User <primary@example.org> Primary User <primary@example.org> N"), "{made}");
}

#[test]
fn the_identity_is_read_from_the_session_root_every_time() {
    pin_primary_identity();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for (dir, who) in [(a.path(), "Repo A"), (b.path(), "Repo B")] {
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.name", who]);
        git(dir, &["config", "user.email", "x@example.org"]);
    }
    let name = |dir: &Path| {
        agent_native::remote::git_identity_env(dir).into_iter().find(|(k, _)| k == "GIT_AUTHOR_NAME").map(|(_, v)| v)
    };
    assert_eq!(name(a.path()).as_deref(), Some("Repo A"));
    assert_eq!(name(b.path()).as_deref(), Some("Repo B"));
}

#[test]
fn a_second_read_for_the_same_root_does_not_spawn_again() {
    let cache = agent_native::remote::IdentityByRoot::default();
    let reads = std::cell::Cell::new(0);
    let read = |_: &Path| {
        reads.set(reads.get() + 1);
        vec![("GIT_AUTHOR_NAME".to_string(), "X".to_string())]
    };
    let root = Path::new("/one");
    assert_eq!(cache.get(root, read), cache.get(root, read));
    assert_eq!(reads.get(), 1);
    cache.get(Path::new("/two"), read);
    assert_eq!(reads.get(), 2);
}

#[tokio::test]
async fn a_call_on_the_primary_has_no_identity_env_added() {
    pin_primary_identity();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["config", "user.name", "Primary User"]);
    let seen = bash(&LocalHost::default(), dir.path(), "echo [$GIT_AUTHOR_NAME]", Duration::from_secs(20)).await;
    assert!(seen.contains("[]"), "{seen}");
}

#[tokio::test]
async fn the_memory_cap_message_is_the_local_one() {
    let _units = agent_core::jobs::scope::tracked_units();
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (local, remote) = (LocalHost::default(), node());
    let eat = "python3 -c \"x = bytearray(300 * 1024 * 1024); import time; time.sleep(30)\"";
    let limits = Limits { memory_mb: Some(64) };
    let a = local
        .bash(&at(here.path()), eat, Duration::from_secs(20), limits, Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await;
    let b = remote
        .bash(&at(there.path()), eat, Duration::from_secs(20), limits, Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await;
    let (a, b) = (a.unwrap_err(), b.unwrap_err());
    let unmeasured = |s: &str| regex::Regex::new(r"used \d+ MB").unwrap().replace_all(s, "used N MB").into_owned();
    assert_eq!(unmeasured(&plain(&a, here.path())), unmeasured(&plain(&b, there.path())));
    assert!(a.contains("over memory_mb 64") || a.contains("worker memory cap"), "{a}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streaming_command_arrives_in_order_and_a_ping_stays_fast() {
    let dir = tempfile::tempdir().unwrap();
    let remote = Arc::new(node());
    let lines = 100;
    let command = format!("for i in $(seq {lines}); do echo row $i; sleep 0.1; done");
    let seen = Arc::new(Mutex::new(String::new()));
    let sink = seen.clone();
    let pings = Arc::new(Mutex::new(Vec::new()));
    let (p, stop) = (pings.clone(), CancellationToken::new());
    let (side, halt) = (remote.clone(), stop.clone());
    let pinger = tokio::spawn(async move {
        while !halt.is_cancelled() {
            let took = side.ping().await.unwrap();
            p.lock().unwrap().push(took);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let out = remote
        .bash(
            &at(dir.path()),
            &command,
            Duration::from_secs(60),
            Limits::default(),
            Shell::Posix,
            &move |c: Chunk| {
                if let Chunk::Out(s) = c {
                    sink.lock().unwrap().push_str(&s);
                }
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    stop.cancel();
    pinger.await.unwrap();
    let got = seen.lock().unwrap().clone();
    let rows: Vec<String> = got.lines().map(str::to_string).collect();
    let want: Vec<String> = (1..=lines).map(|i| format!("row {i}")).collect();
    assert_eq!(rows, want);
    assert!(out.contains("row 100") && out.contains("[exit 0 in"), "{out}");
    let mut p = pings.lock().unwrap().clone();
    p.sort();
    let typical = p[p.len() / 2];
    assert!(typical < Duration::from_millis(5), "median ping {typical:?}, slowest {:?}", p[p.len() - 1]);
}

#[tokio::test]
async fn a_node_hands_over_what_a_command_prints_before_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let remote = node();
    let at = at(dir.path());
    let wait_for_go = "echo early; while [ ! -e go ]; do sleep 0.05; done";
    let go = dir.path().join("go");
    let trip = go.clone();
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        remote.bash(
            &at,
            wait_for_go,
            Duration::from_secs(30),
            Limits::default(),
            Shell::Posix,
            &move |c: Chunk| {
                if matches!(c, Chunk::Out(s) if s.contains("early")) {
                    std::fs::write(&trip, "").unwrap();
                }
            },
            &CancellationToken::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out.contains("early"), "{out}");

    std::fs::remove_file(&go).unwrap();
    let handle = remote.job_start(&at, wait_for_go, Limits::default(), Shell::Posix).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !remote.jobs(at.session).await.iter().any(|j| j.handle == handle && j.running && j.text.contains("early")) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&go, "").unwrap();
}

#[tokio::test]
async fn cancel_leaves_no_process_in_the_group() {
    let dir = tempfile::tempdir().unwrap();
    let remote = node();
    let stop = CancellationToken::new();
    let trip = stop.clone();
    let seen = Arc::new(Mutex::new(String::new()));
    let sink = seen.clone();
    let r = remote
        .bash(
            &at(dir.path()),
            "echo $$; sleep 1000 & sleep 1000 & sleep 1000",
            Duration::from_secs(1200),
            Limits::default(),
            Shell::Posix,
            &move |c: Chunk| {
                if let Chunk::Out(s) = c {
                    sink.lock().unwrap().push_str(&s);
                    trip.cancel();
                }
            },
            &stop,
        )
        .await;
    let why = r.unwrap_err();
    assert_eq!(why, "stopped");
    let pid = seen.lock().unwrap().trim().to_string();
    assert!(!pid.is_empty());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let left = std::process::Command::new("pgrep").args(["-g", &pid]).output().unwrap();
    assert!(String::from_utf8_lossy(&left.stdout).trim().is_empty(), "left: {}", String::from_utf8_lossy(&left.stdout));
}

#[tokio::test]
async fn a_24_mb_file_crosses_in_one_call_and_back() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let remote = node();
    let big: String = "abcdefghij".repeat(24 << 18);
    assert!(big.len() >= 24 << 20);
    let wrote = remote.file(&at(there.path()), "write_file", &json!({"path": "big.txt", "content": big})).await;
    assert!(wrote.is_ok(), "{wrote:?}");
    assert_eq!(std::fs::read(there.path().join("big.txt")).unwrap(), big.as_bytes());
    let local = LocalHost::default();
    let a = local.file(&at(here.path()), "write_file", &json!({"path": "big.txt", "content": big})).await.unwrap();
    assert_eq!(a, wrote.unwrap());
    let saved = remote.file(&at(there.path()), "save_file", &json!({"from": "big.txt", "to": "again.txt"})).await;
    assert!(saved.is_ok());
    assert_eq!(std::fs::metadata(there.path().join("again.txt")).unwrap().len() as usize, big.len());
}

#[tokio::test]
async fn pictures_travel_as_raw_bytes_and_arrive_whole() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let png = png_bytes();
    std::fs::write(here.path().join("p.png"), &png).unwrap();
    std::fs::write(there.path().join("p.png"), &png).unwrap();
    let local = LocalHost::default().file(&at(here.path()), "read_file", &json!({"path": "p.png"})).await.unwrap();
    let remote = node().file(&at(there.path()), "read_file", &json!({"path": "p.png"})).await.unwrap();
    assert_eq!(local, remote);
    assert!(remote.parts.iter().any(|p| p["image_url"]["url"].as_str().is_some_and(|u| u.starts_with("data:image/png;base64,"))));
}

fn png_bytes() -> Vec<u8> {
    use base64::Engine;
    let mut v = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhWpq9QAAAABJRU5ErkJggg==")
        .unwrap();
    v.extend((0..4000u32).map(|i| (i * 7 % 251) as u8));
    v
}

#[tokio::test]
async fn sound_samples_reach_the_primary_for_transcription() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let rate = 16000u32;
    let pcm: Vec<i16> = (0..rate).map(|i| ((i as f32 / 20.0).sin() * 8000.0) as i16).collect();
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32 * 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32 * 2).to_le_bytes());
    for s in &pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(here.path().join("s.wav"), &wav).unwrap();
    std::fs::write(there.path().join("s.wav"), &wav).unwrap();
    let args = json!({"path": "s.wav"});
    let a = LocalHost::default().samples(&at(here.path()), &args).await.unwrap();
    let b = node().samples(&at(there.path()), &args).await.unwrap();
    assert_eq!(a, b);
    assert_eq!(a.1.len(), rate as usize);
}

#[tokio::test]
async fn a_background_job_runs_reads_until_a_pattern_is_killed_and_is_listed() {
    let dir = tempfile::tempdir().unwrap();
    let remote = node();
    let place = at(dir.path());
    let stop = CancellationToken::new();
    let handle = remote
        .job_start(&place, "echo starting; sleep 1; echo serving; sleep 600", Limits::default(), Shell::Posix)
        .await
        .unwrap();
    assert_eq!(handle, "job-1");
    let out = remote.job_output(&place, Some(&handle), Duration::from_secs(10), Some("serving"), &stop).await.unwrap();
    assert!(out.contains("serving") && out.contains("still running"), "{out}");
    let mut listed = Vec::new();
    for _ in agent_core::testing::polls() {
        listed = remote.jobs(session()).await;
        if listed.iter().any(|j| j.text.contains("serving")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(listed.len(), 1);
    assert!(listed[0].running && listed[0].command.contains("serving"), "{listed:?}");
    let all = remote.job_output(&place, None, Duration::ZERO, None, &stop).await.unwrap();
    assert!(all.contains("job-1"), "{all}");
    let killed = remote.job_kill(&place, &handle).await.unwrap();
    assert!(!killed.is_empty());
    let mut after = Vec::new();
    for _ in agent_core::testing::polls() {
        after = remote.jobs(session()).await;
        if after.iter().all(|j| !j.running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(after.iter().all(|j| !j.running), "{after:?}");
    let bad = remote.job_output(&place, Some("job-9"), Duration::ZERO, None, &stop).await.unwrap_err();
    assert!(bad.contains("no background command"), "{bad}");
    remote.end(session()).await;
    assert!(remote.jobs(session()).await.is_empty());
}

fn small_crate(root: &Path) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 {\n    42\n}\n\npub struct Thing;\n").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_tools_through_a_node_match_local() {
    if std::process::Command::new("rust-analyzer").arg("--version").output().is_err() {
        eprintln!("skipped: rust-analyzer is not installed");
        return;
    }
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    small_crate(here.path());
    small_crate(there.path());
    let (local, remote) = (LocalHost::default(), node());
    let stop = CancellationToken::new();
    let seen = Mutex::new(Vec::new());
    let sink = |c: Chunk| {
        if let Chunk::Status(rows) = c {
            seen.lock().unwrap().push(rows);
        }
    };
    let outline = json!({"path": "src/lib.rs"});
    let a = local.code(&at(here.path()), "code_outline", &outline, &|_c: Chunk| {}, &stop).await;
    let b = remote.code(&at(there.path()), "code_outline", &outline, &sink, &stop).await;
    assert!(a.is_ok(), "{a:?}");
    assert_eq!(plain(&a.unwrap(), here.path()), plain(&b.unwrap(), there.path()));
    let a = local.code(&at(here.path()), "code_diagnostics", &outline, &|_c: Chunk| {}, &stop).await;
    let b = remote.code(&at(there.path()), "code_diagnostics", &outline, &sink, &stop).await;
    assert_eq!(plain(&a.unwrap(), here.path()), plain(&b.unwrap(), there.path()));
    assert!(!seen.lock().unwrap().is_empty(), "the node reported language server status");
    assert_eq!(local.languages(here.path()).await, remote.languages(there.path()).await);
    assert!(remote.languages(there.path()).await.contains(&"rust".to_string()));
    assert!(!remote.status(there.path()).await.is_empty());

    let broken = "pub fn answer() -> u32 {\n    \"no\"\n}\n";
    std::fs::write(here.path().join("src/lib.rs"), broken).unwrap();
    std::fs::write(there.path().join("src/lib.rs"), broken).unwrap();
    let mut mine = std::collections::HashSet::new();
    let mut theirs = std::collections::HashSet::new();
    let edited_here = [here.path().join("src/lib.rs")];
    let edited_there = [there.path().join("src/lib.rs")];
    let a = local.after_edit(&at(here.path()), &edited_here, &mut mine, &|_c: Chunk| {}, &stop).await;
    let b = remote.after_edit(&at(there.path()), &edited_there, &mut theirs, &sink, &stop).await;
    assert!(a.is_some(), "the local server saw the type error");
    assert_eq!(a.map(|t| plain(&t, here.path())), b.map(|t| plain(&t, there.path())));
    assert_eq!(mine.len(), theirs.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_and_screenshot_run_on_the_node() {
    if std::process::Command::new("google-chrome").arg("--version").output().is_err() {
        eprintln!("skipped: no Chrome on the path");
        return;
    }
    let there = tempfile::tempdir().unwrap();
    std::fs::write(
        there.path().join("page.html"),
        "<html><title>Node page</title><body><h1>Hello from the node</h1><button>Go</button></body></html>",
    )
    .unwrap();
    let remote = node();
    let stop = CancellationToken::new();
    let grid = remote.browser(&at(there.path()), &json!({"action": "goto", "url": "page.html"}), &stop).await.unwrap();
    assert!(grid.text.contains("Hello from the node"), "{}", grid.text);
    remote.end(session()).await;
    let shot = remote.screenshot(&at(there.path()), &json!({"url": "page.html"}), &stop).await.unwrap();
    let part = shot
        .parts
        .iter()
        .find(|p| p["image_url"]["url"].as_str().is_some_and(|u| u.starts_with("data:image/png;base64,")))
        .unwrap_or_else(|| panic!("{:?}", shot.text));
    assert!(part["image_url"]["url"].as_str().unwrap().len() > 200);
}

#[tokio::test]
async fn the_system_prompt_files_come_from_the_node_worktree() {
    let there = tempfile::tempdir().unwrap();
    std::fs::write(there.path().join("AGENTS.md"), "\nUse the node rules.\n").unwrap();
    let skill = there.path().join(".agents/skills/probe");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: probe\ndescription: Probe the node.\n---\nbody\n").unwrap();
    std::fs::write(there.path().join(".mcp.json"), r#"{"mcpServers": {"board": {"command": "true"}}}"#).unwrap();
    let files = node().prompt_files(there.path()).await;
    assert_eq!(files.instructions.as_deref(), Some("Use the node rules."));
    assert!(files.skills.iter().any(|s| s.name == "probe"), "{:?}", files.skills);
    assert!(files.mcp.is_some_and(|m| m.contains("board")));
}

#[tokio::test]
async fn the_sweep_frame_deletes_only_stale_named_dirs_inside_the_node_home() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = home.path().join("cargo-target");
    std::fs::create_dir_all(root.join("demo-4/debug")).unwrap();
    std::fs::create_dir_all(root.join("keep")).unwrap();
    std::fs::write(root.join("demo-4/debug/a"), vec![1u8; 16384]).unwrap();
    std::fs::create_dir_all(outside.path().join("demo-4")).unwrap();
    let (primary, far) = loopback();
    tokio::spawn(Node::at_home(home.path().to_path_buf()).serve(far));
    let host = RemoteHost::new("loopback", primary);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let fresh = host.git(&root, &s(&["@sweep", "3600000", "demo-4"])).await.unwrap();
    assert_eq!(fresh, "", "a fresh dir is kept");
    assert!(host.git(outside.path(), &s(&["@sweep", "0", "demo-4"])).await.is_err());
    assert!(outside.path().join("demo-4").exists());
    let out = host.git(&root, &s(&["@sweep", "-1000000", "demo-4", "../escape", "keep-not-named"])).await.unwrap();
    let (name, bytes) = out.split_once('\t').unwrap();
    assert_eq!(name, "demo-4");
    assert!(bytes.parse::<u64>().unwrap() >= 16384, "{out}");
    assert!(!root.join("demo-4").exists() && root.join("keep").exists());
}

#[tokio::test]
async fn the_git_frame_refuses_what_could_run_a_command_or_leave_the_home() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let repo = home.path().join("r");
    std::fs::create_dir_all(&repo).unwrap();
    let (primary, far) = loopback();
    tokio::spawn(Node::at_home(home.path().to_path_buf()).serve(far));
    let host = RemoteHost::new("loopback", primary);
    let mark = home.path().join("ran");
    let touch = format!("touch {}", mark.display());
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let up = repo.join("..").join("..");
    let refused = [
        (repo.as_path(), s(&["-c", &format!("core.sshCommand={touch}"), "status"])),
        (repo.as_path(), s(&["fetch", &format!("--upload-pack={touch}"), "/nowhere"])),
        (repo.as_path(), s(&["config", "alias.x", &format!("!{touch}")])),
        (repo.as_path(), s(&["status", "--exec-path=/tmp"])),
        (repo.as_path(), s(&["status", "--git-dir=/etc"])),
        (repo.as_path(), s(&["diff", "../../etc"])),
        (repo.as_path(), s(&["clone", &format!("ext::sh -c {touch}"), "x"])),
        (repo.as_path(), s(&["daemon"])),
        (outside.path(), s(&["status"])),
        (up.as_path(), s(&["status"])),
    ];
    for (root, args) in refused {
        let r = host.git(root, &args).await;
        assert!(r.is_err(), "{args:?} in {} was allowed: {r:?}", root.display());
    }
    assert!(!mark.exists());
    assert!(host.git(&repo, &s(&["init", "-q"])).await.is_err());
    let allowed = host.git(&repo, &s(&["rev-parse", "--is-inside-work-tree"])).await;
    assert!(allowed.is_err(), "not a repo yet: {allowed:?}");
    assert_eq!(host.git(Path::new(""), &s(&["@home"])).await.unwrap(), home.path().to_string_lossy());
}

#[tokio::test]
async fn a_placed_bash_call_gets_a_tmpdir_under_the_node_home_and_the_primary_does_not() {
    pin_primary_identity();
    let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (primary, far) = loopback();
    tokio::spawn(Node::at_home(home.path().to_path_buf()).serve(far));
    let placed = RemoteHost::new("home", primary);
    let out = bash(&placed, root.path(), "echo $TMPDIR", Duration::from_secs(20)).await;
    let want = agent_native::node_area::tmp_for(home.path(), &session().to_string());
    assert!(out.contains(&want.to_string_lossy().to_string()), "{out}");
    assert!(want.is_dir());

    let plain_node = node();
    let out = bash(&plain_node, root.path(), "echo \"[$TMPDIR]\"", Duration::from_secs(20)).await;
    assert!(!out.contains(".cache/agentbench"), "{out}");
}

#[tokio::test]
async fn a_node_session_env_holds_the_nodes_binary_and_short_tmpdir_not_the_primarys() {
    pin_primary_identity();
    let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (primary, far) = loopback();
    tokio::spawn(Node::at_home(home.path().to_path_buf()).serve(far));
    let placed = RemoteHost::new("home", primary);
    let primarys = [("AGENTBENCH_BIN", "/primary/only/agentbench-server"), ("TMPDIR", "/primary/only/tmp")];
    let env = primarys.map(|(k, v)| (k.to_string(), v.to_string())).to_vec();
    let at = Place { env, ..at(root.path()) };
    let out = placed
        .bash(&at, "printf '%s\\n' \"$AGENTBENCH_BIN\" \"$TMPDIR\"", Duration::from_secs(20), Limits::default(), Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await
        .unwrap();
    let bin = agent_core::program::running();
    let tmp = agent_native::node_area::tmp_for(home.path(), &session().to_string());
    assert_eq!(out.lines().take(2).collect::<Vec<_>>(), vec![bin.to_str().unwrap(), tmp.to_str().unwrap()], "{out}");
    assert_eq!(tmp.strip_prefix(home.path()).unwrap().parent().unwrap(), Path::new("tmp"));
}

fn host_file_operations_the_primary_asks_for() -> Vec<String> {
    let source = include_str!("../src/native.rs");
    let source = source.split("\nmod tests {").next().unwrap();
    let quoted = |text: &str| text.split('"').skip(1).step_by(2).map(str::to_string).collect::<Vec<_>>();
    let mut ops = Vec::new();
    for (i, _) in source.match_indices("host.file(") {
        let second = source[i..].split(',').nth(1).unwrap().trim();
        if second == "name" {
            let pattern = source[..i].rsplit_once("=>").unwrap().0;
            ops.extend(quoted(pattern.rsplit(['{', '}', ',', ';']).next().unwrap()));
        } else {
            assert!(second.starts_with('"'), "a host file call names its operation in a way this test cannot read: {second}");
            ops.extend(quoted(second));
        }
    }
    ops.sort();
    ops.dedup();
    ops
}

#[tokio::test]
async fn a_node_answers_every_host_file_operation_the_primary_asks_for() {
    let ops = host_file_operations_the_primary_asks_for();
    assert_eq!(
        ops,
        ["edit_file", "file_bytes", "list_files", "load_skill", "put_bytes", "read_file", "replace_in_files", "save_file", "search_files", "write_file"]
    );
    let root = tempfile::tempdir().unwrap();
    let remote = node();
    for op in ops {
        let out = file(&remote, root.path(), &op, json!({})).await;
        assert!(!out.contains("is not a file tool") && !out.contains("older build"), "{op}: {out}");
    }
}

#[tokio::test]
async fn a_node_too_old_for_a_file_operation_is_named_with_how_to_update_it() {
    for op in host_file_operations_the_primary_asks_for() {
        let (primary, mut far) = loopback();
        let remote = RemoteHost::new("i9", primary);
        let refusal = format!("{op} is not a file tool");
        tokio::spawn(async move {
            while let Some(frame) = far.rx.recv().await {
                if let Wire::Call { id, .. } = frame.head {
                    let done = Wire::Done { id, ok: false, text: refusal.clone(), parts: Vec::new(), spans: Vec::new() };
                    far.tx.send(Frame::new(done)).unwrap();
                }
            }
        });
        let root = tempfile::tempdir().unwrap();
        let out = file(&remote, root.path(), &op, json!({})).await;
        assert!(out.contains("node i9") && out.contains("agentbench nodes update"), "{op}: {out}");
    }
}
