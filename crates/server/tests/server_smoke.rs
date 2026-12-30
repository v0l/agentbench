#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LIMIT: Duration = agent_core::testing::LOADED_CEILING;
const LIVE_PORT: u16 = 7420;

struct Server {
    child: Child,
    base: String,
    token: String,
    lines: mpsc::Receiver<String>,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().unwrap().port();
    assert_ne!(port, LIVE_PORT, "refusing to use the live server port");
    drop(listener);
    assert!(
        std::net::TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_millis(300)
        )
        .is_err(),
        "port {port} is already in use, refusing to start"
    );
    port
}

fn binary() -> std::path::PathBuf {
    std::env::var_os("AGENTBENCH_SMOKE_BINARY")
        .map(Into::into)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_agentbench-server").into())
}

fn command(bin: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("AGENTBENCH_HOME", dir.join("home"))
        .env("AGENTBENCH_MEMORY", dir.join("memory"))
        .env("AGENTBENCH_WORKERS_SLICE", "agentbenchtest")
        .env("RUST_LOG", "info");
    cmd
}

fn start(bin: &Path) -> Server {
    start_with(bin, &[])
}

fn start_with(bin: &Path, env: &[(&str, std::ffi::OsString)]) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("agentbench.toml"),
        "[[agent]]\nname = \"hold\"\nprogram = \"sh\"\nargs = [\"-c\", \"read p; sleep 600\"]\n",
    )
    .unwrap();
    let out = command(bin, dir.path())
        .arg("--home")
        .arg(&home)
        .arg("token")
        .output()
        .expect("the token command");
    assert!(out.status.success(), "token failed: {}", String::from_utf8_lossy(&out.stderr));
    let token =
        String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or_default().trim().to_string();
    assert!(!token.is_empty());
    let port = free_port();
    let mut child = command(bin, dir.path())
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .arg("--home")
        .arg(&home)
        .arg("--listen")
        .arg(format!("127.0.0.1:{port}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server binary starts");
    let (tx, rx) = mpsc::channel();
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
    let mut server = Server { child, base: format!("http://127.0.0.1:{port}"), token, lines: rx, _dir: dir };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match server.lines.recv_timeout(left) {
            Ok(line) if line.contains("listening on") => break,
            Ok(line) => seen.push(line),
            Err(_) => {
                let _ = server.child.kill();
                panic!("the server never said listening on; it printed:\n{}", seen.join("\n"));
            }
        }
    }
    server
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(LIMIT))
        .build()
        .new_agent()
}

fn get(s: &Server, path: &str) -> (u16, Duration, String) {
    let started = Instant::now();
    let mut res = agent()
        .get(&format!("{}{path}", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .call()
        .unwrap_or_else(|e| panic!("GET {path} did not answer within {}s: {e}", LIMIT.as_secs()));
    let status = res.status().as_u16();
    let body = res.body_mut().read_to_string().unwrap_or_else(|e| {
        panic!("GET {path} body did not arrive within {}s: {e}", LIMIT.as_secs())
    });
    (status, started.elapsed(), body)
}

fn post(s: &Server, path: &str, body: Value) -> Value {
    let mut res = agent()
        .post(&format!("{}{path}", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .header("content-type", "application/json")
        .send(body.to_string())
        .unwrap_or_else(|e| panic!("POST {path} failed: {e}"));
    assert!(res.status().is_success(), "POST {path} answered {}", res.status());
    serde_json::from_str(&res.body_mut().read_to_string().unwrap()).unwrap_or(Value::Null)
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "commit.gpgsign", "false"],
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git").arg("-C").arg(dir).args(&args).status().unwrap().success());
    }
}

fn seed(s: &Server) {
    let repo_dir = s._dir.path().join("demo");
    repo(&repo_dir);
    let project = post(s, "/api/projects", json!({"path": repo_dir.display().to_string()}));
    let id = project["id"].as_i64().expect("the project id");
    let put = agent()
        .put(&format!("{}/api/projects/{id}/vision", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .header("content-type", "application/json")
        .send(
            json!({"summary": "ship", "goals": [{"id": "g1", "text": "ship"}], "non_goals": []})
                .to_string(),
        )
        .unwrap();
    assert!(put.status().is_success());
    for (title, state, goal) in [
        ("plain backlog", "backlog", None),
        ("a todo with a goal", "todo", Some("g1")),
        ("profile with nvidia-smi", "todo", Some("g1")),
        ("build the apk on the android emulator", "todo", Some("g1")),
        ("in review", "review", None),
        ("finished", "done", None),
    ] {
        post(
            s,
            "/api/issues",
            json!({"project_id": id, "title": title, "state": state, "goal": goal}),
        );
    }
}

fn run_checks(bin: &Path) {
    let s = start(bin);
    let (status, _, body) = get(&s, "/health");
    assert_eq!(status, 200, "/health: {body}");
    seed(&s);
    for path in [
        "/api/overview",
        "/api/autopilot",
        "/api/sessions",
        "/api/projects",
        "/api/issues",
        "/api/nodes",
        "/api/usage",
        "/api/agents",
        "/api/caps",
        "/api/approvals",
        "/api/supervisor/log",
        "/api/changes",
    ] {
        let (status, _, body) = get(&s, path);
        assert_eq!(status, 200, "GET {path} answered {status}: {body}");
        serde_json::from_str::<Value>(&body)
            .unwrap_or_else(|e| panic!("GET {path} is not json: {e}"));
    }
    let (_, _, body) = get(&s, "/api/overview");
    let overview: agentbench_core::Overview =
        serde_json::from_str(&body).expect("the overview the terminal app reads");
    assert_eq!(overview.api_version, agentbench_core::API_VERSION);
    assert!(overview.issues.len() >= 6, "the seeded issues are in the overview");
    let (_, _, body) = get(&s, "/api/autopilot");
    let state: agentbench_core::AutopilotState =
        serde_json::from_str(&body).expect("the autopilot state the terminal app reads");
    assert!(state.pressure.is_some());
    assert!(!state.waiting_for_host.is_empty(), "the capability waiting issue shows up: {body}");
}

#[cfg(unix)]
#[cfg(target_os = "linux")]
#[test]
fn a_start_over_hundreds_of_old_capped_slices_lifts_the_workers_slice_at_once() {
    use std::os::unix::fs::PermissionsExt;
    let fake = tempfile::tempdir().unwrap();
    let control = fake.path().join("systemd/user.control");
    let cap = |unit: &str| {
        let dir = control.join(format!("{unit}.d"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("50-MemoryMax.conf"), "[Slice]\nMemoryMax=18060673024\n").unwrap();
        std::fs::write(dir.join("50-MemorySwapMax.conf"), "[Slice]\nMemorySwapMax=0\n").unwrap();
    };
    cap("agentbenchtest.slice");
    for i in 0..500 {
        cap(&format!("agentbenchtest-{i:032x}.slice"));
    }
    let systemctl = fake.path().join("systemctl");
    let calls = fake.path().join("calls");
    std::fs::write(
        &systemctl,
        format!(
            "#!/bin/sh\necho \"$*\" >> {calls}\n\
             [ \"$2\" = list-units ] && printf '%s loaded active active x\\n' agentbenchtest.slice agentbenchtest-{live:032x}.slice\n\
             [ \"$2\" = set-property ] || exit 0\nsleep 0.05\n\
             for f in {control}/\"$4\".d/50-Memory*.conf; do sed -i 's/=.*/=infinity/' \"$f\"; done\n",
            live = 7,
            calls = calls.display(),
            control = control.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = fake.path().as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let s = start_with(&binary(), &[("PATH", path), ("XDG_RUNTIME_DIR", fake.path().into())]);
    let root = control.join("agentbenchtest.slice.d/50-MemoryMax.conf");
    wait_for("the workers slice to lose its cap", || {
        std::fs::read_to_string(&root).is_ok_and(|t| t.contains("=infinity"))
    });
    wait_for("the log of what was looked at and lifted", || {
        s.lines.try_iter().any(|l| l.contains("old memory caps") && l.contains("looked") && l.contains("501"))
    });
    let made = std::fs::read_to_string(&calls).unwrap_or_default();
    let set: Vec<&str> = made.lines().filter_map(|l| l.strip_prefix("--user set-property --runtime ")?.split(' ').next()).collect();
    assert_eq!(set, ["agentbenchtest.slice", &format!("agentbenchtest-{:032x}.slice", 7)], "the workers slice first, then only loaded ones");
    assert_eq!(std::fs::read_dir(&control).unwrap().count(), 2, "old drop-ins of unloaded slices stay behind");
}

#[test]
fn the_built_server_answers_every_gui_read_in_three_seconds() {
    run_checks(&binary());
}

fn device(s: &Server, session: &str, args: &[&str]) -> (i32, String) {
    let out = Command::new(binary())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", s._dir.path())
        .env("AGENTBENCH_HOME", s._dir.path().join("home"))
        .env("AGENTBENCH_URL", &s.base)
        .env("AGENTBENCH_TOKEN", &s.token)
        .env("AGENTBENCH_SESSION", session)
        .arg("device")
        .args(args)
        .output()
        .expect("the device command");
    let text =
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

fn patch(s: &Server, path: &str, body: Value) {
    let res = agent()
        .patch(&format!("{}{path}", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .header("content-type", "application/json")
        .send(body.to_string())
        .unwrap();
    assert!(res.status().is_success(), "PATCH {path} answered {}", res.status());
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "never saw: {what}");
        std::thread::yield_now();
    }
}

#[cfg(unix)]
#[test]
fn the_device_cli_leases_over_http_and_a_stopped_holder_goes_stale() {
    let s = start(&binary());
    let repo_dir = s._dir.path().join("rig");
    repo(&repo_dir);
    let project = post(&s, "/api/projects", json!({"path": repo_dir.display().to_string()}));
    let pid = project["id"].as_i64().unwrap();
    patch(
        &s,
        &format!("/api/projects/{pid}"),
        json!({"devices": [{"name": "tv", "pattern": "webos-install\\.sh"}]}),
    );
    let issue =
        post(&s, "/api/issues", json!({"project_id": pid, "title": "tv work", "state": "todo"}));
    let new = |title: &str, issue: Option<i64>| {
        post(
            &s,
            "/api/sessions",
            json!({"project_id": pid, "agent": "hold", "title": title, "issue_id": issue, "prompt": "go"}),
        )
    };
    let a = new("first worker", issue["id"].as_i64());
    let b = new("second worker", None);
    let (a_id, b_id) =
        (a["id"].as_str().unwrap().to_string(), b["id"].as_str().unwrap().to_string());

    let (code, text) = device(&s, &a_id, &["acquire", "tv", "install", "build", "7"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = device(&s, &b_id, &["acquire", "tv", "me too"]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("first worker") && text.contains(&format!("#{}", issue["id"])), "{text}");
    let (code, text) = device(&s, &b_id, &["status", "tv"]);
    assert_eq!(code, 0);
    assert!(text.contains("first worker") && text.contains("install build 7"), "{text}");
    let (code, text) = device(&s, &b_id, &["release", "tv"]);
    assert_eq!(code, 3, "{text}");
    let (code, text) = device(&s, &a_id, &["acquire", "nothing", "x"]);
    assert_eq!(code, 1, "{text}");
    let (_, _, body) = get(&s, "/api/overview");
    let overview: agentbench_core::Overview = serde_json::from_str(&body).unwrap();
    assert_eq!(overview.leases.len(), 1);

    let res = agent()
        .post(&format!("{}/api/sessions/{a_id}/interrupt", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .send_empty()
        .unwrap();
    assert!(res.status().is_success());
    wait_for("the stopped holder's lease is gone", || {
        let (_, _, body) = get(&s, "/api/devices");
        body.trim() == "[]"
    });
    let (code, text) = device(&s, &b_id, &["acquire", "tv", "takeover"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = device(&s, &b_id, &["steal", "tv", "again"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = device(&s, &b_id, &["release", "tv"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = device(&s, &b_id, &["status", "tv"]);
    assert!(code == 0 && text.trim() == "free", "{text}");
}

const NOT_RUN: &[(&str, &str)] = &[
    ("speak", "needs a speech engine: run against a fake one in speech_engine.rs"),
    ("serve", "long running: logs on purpose"),
    ("worker", "long running: logs on purpose"),
    ("chat", "interactive terminal"),
    ("stall-check", "starts a window on lavapipe"),
    ("play-check", "opens a GPU and a sound output, and is refused by the server binary"),
    ("restart", "restarts the server"),
    ("node-proxy", "hidden shim for agents"),
    ("help", "clap help"),
    ("api-timing", "needs a store copy and logs with --verbose"),
    ("add", "needs a checkout and writes the store"),
    ("compact-memory", "calls a model"),
    ("github-sync", "needs GitHub"),
    ("github", "needs GitHub"),
    ("code", "starts language servers"),
    ("projects", "every action needs a named project"),
    ("ctx", "every action needs a stored session"),
    ("message", "every action needs a stored session"),
];

const CLI_RUNS: &[(&str, &[&str])] = &[
    ("session", &["list"]),
    ("models", &[]),
    ("device", &["status", "tv"]),
    ("worker-link", &[]),
    ("autopilot", &[]),
    ("workers-slice", &[]),
    ("gate-scope", &["--dir", env!("CARGO_MANIFEST_DIR"), "--base", "HEAD"]),
    ("fds", &[]),
    ("disk", &[]),
    ("approvals", &[]),
    ("routes", &[]),
    ("nodes", &[]),
    ("issue", &["list"]),
    ("work", &["summary"]),
    ("token", &[]),
    ("tls", &["fingerprint"]),
    ("connect", &[]),
    ("agents", &[]),
    ("config", &["get"]),
    ("supervisor", &["log"]),
];

fn with_soft_limit_below_hard(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            let mut now = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut now);
            let soft = 1024.min(now.rlim_max.saturating_sub(1));
            let lowered = libc::rlimit { rlim_cur: soft, rlim_max: now.rlim_max };
            libc::setrlimit(libc::RLIMIT_NOFILE, &lowered);
            Ok(())
        });
    }
}

fn log_line(stderr: &str) -> Option<&str> {
    stderr.lines().find(|l| {
        let mut plain = String::new();
        let mut chars = l.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for e in chars.by_ref() {
                    if e.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                plain.push(c);
            }
        }
        [" INFO ", " WARN ", " ERROR ", " DEBUG "].iter().any(|p| plain.contains(p))
    })
}

#[test]
fn every_cli_command_keeps_log_lines_off_stderr() {
    use clap::CommandFactory;
    let s = start(&binary());
    let names: Vec<String> = agentbench_server::cli::Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect();
    let uncovered: Vec<&String> = names
        .iter()
        .filter(|n| !NOT_RUN.iter().any(|(m, _)| m == n) && !CLI_RUNS.iter().any(|(m, _)| m == n))
        .collect();
    assert!(
        uncovered.is_empty(),
        "new subcommands need an entry in CLI_RUNS or NOT_RUN with a reason: {uncovered:?}"
    );
    let mut offenders = Vec::new();
    for (name, args) in CLI_RUNS {
        assert!(names.iter().any(|n| n == name), "{name} is not a subcommand any more");
        let mut cmd = command(&binary(), s._dir.path());
        cmd.env("AGENTBENCH_URL", &s.base)
            .env("AGENTBENCH_TOKEN", &s.token)
            .env("AGENTBENCH_SESSION", "none")
            .arg("--home")
            .arg(s._dir.path().join("home"))
            .arg(name)
            .args(*args)
            .stdin(Stdio::null());
        with_soft_limit_below_hard(&mut cmd);
        let out = cmd.output().expect("the command runs");
        let stderr = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if let Some(line) = log_line(&stderr) {
            offenders.push(format!("{name} {args:?}: {line}"));
        }
    }
    assert!(offenders.is_empty(), "log lines on stderr:\n{}", offenders.join("\n"));
}
