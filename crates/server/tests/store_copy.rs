#![cfg(unix)]

mod common;

use std::path::Path;
use std::process::{Child, Command};

struct Server {
    child: Child,
    base: String,
    token: String,
    log: Vec<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(dir: &Path, home: &Path, extra: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agentbench-server"));
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("AGENTBENCH_HOME", dir.join("default-home"))
        .env("AGENTBENCH_MEMORY", dir.join("memory"))
        .env("AGENTBENCH_WORKERS_SLICE", "agentbenchtest")
        .env("RUST_LOG", "info")
        .arg("--home")
        .arg(home);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd
}

fn start(dir: &Path, home: &Path, extra: &[(&str, &str)]) -> Server {
    std::fs::create_dir_all(home).unwrap();
    let out = command(dir, home, extra).arg("token").output().unwrap();
    let token = String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or_default().trim().to_string();
    let up = common::serve_on_a_spare_port(command(dir, home, extra));
    Server { child: up.child, base: up.base, token, log: up.before }
}

fn overview(s: &Server) -> serde_json::Value {
    let mut res = ureq::get(&format!("{}/api/overview", s.base))
        .header("authorization", &format!("Bearer {}", s.token))
        .call()
        .unwrap();
    serde_json::from_str(&res.body_mut().read_to_string().unwrap()).unwrap()
}

fn stop(mut s: Server) {
    let _ = s.child.kill();
    let _ = s.child.wait();
}

#[test]
fn a_backup_of_the_store_comes_up_with_agents_disabled_and_the_original_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let first = start(dir.path(), &live, &[]);
    assert!(overview(&first)["agents_disabled"].is_null());
    assert!(!first.log.iter().any(|l| l.contains("no turn is resumed")));
    stop(first);

    let again = start(dir.path(), &live, &[]);
    assert!(overview(&again)["agents_disabled"].is_null(), "a real restart still owns its store");
    stop(again);

    let copy = dir.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for name in ["agentbench.db", "agentbench.db-wal", "agentbench.db-shm"] {
        let from = live.join(name);
        if from.exists() {
            std::fs::copy(&from, copy.join(name)).unwrap();
        }
    }
    let second = start(dir.path(), &copy, &[]);
    assert_eq!(overview(&second)["agents_disabled"], "copy of the store, agents disabled");
    assert!(second.log.iter().any(|l| l.contains("no turn is resumed")), "{:?}", second.log);
    stop(second);

    let adopted = start(dir.path(), &copy, &[("AGENTBENCH_ADOPT_STORE", "1")]);
    assert!(overview(&adopted)["agents_disabled"].is_null());
}

#[test]
fn the_no_resume_env_disables_agents_on_any_store() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(dir.path(), &dir.path().join("live"), &[("AGENTBENCH_NO_RESUME", "1")]);
    assert_eq!(overview(&s)["agents_disabled"], "agents were turned off for this server");
}

#[test]
fn the_install_check_passes_when_run_from_an_agent_session() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let first = start(dir.path(), &live, &[]);
    let live_token = first.token.clone();
    stop(first);

    let binary = dir.path().join("agentbench-server");
    std::fs::write(&binary, format!("#!/bin/sh\ncase \"$*\" in *'--listen 127.0.0.1:0') ;; *--listen*) echo 'Address already in use'; exit 1 ;; esac\nAGENTBENCH_SESSION=worker AGENTBENCH_WORKERS_SLICE=agentbenchtest exec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_agentbench-server"))).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-check.sh"))
        .arg(&binary)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .env("AGENTBENCH_HOME", &live)
        .env("AGENTBENCH_CHECK_LIMIT", "60")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}{}", String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("ok   [fresh] GET /api/overview"), "{said}");
    assert!(said.contains("ok   [copy] GET /api/overview"), "{said}");

    let after = command(dir.path(), &live, &[]).arg("token").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&after.stdout).trim(), live_token, "the live store keeps its token");
}

#[test]
fn the_install_check_starts_every_server_with_agents_disabled() {
    let script = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-check.sh")).unwrap();
    let env_line = script.lines().find(|l| l.trim_start().trim_start_matches("exec ").starts_with("env -i")).expect("the clean env line");
    assert!(env_line.contains("AGENTBENCH_NO_RESUME=1"), "{env_line}");
}
