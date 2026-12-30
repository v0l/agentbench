use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const PROBE: &str = "--probe-running-binary";

fn main() {
    if !cfg!(unix) {
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(PROBE) {
        let marker = std::env::args().nth(2).expect("a marker file");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !Path::new(&marker).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let exe = std::env::current_exe().unwrap_or_default().display().to_string();
        println!("{exe}\t{}", agent_core::program::running().display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("agentbench-server");
    fs::copy(std::env::current_exe().unwrap(), &bin).unwrap();
    let marker = dir.path().join("replaced");
    let child = Command::new(&bin)
        .arg(PROBE)
        .arg(&marker)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let staged = dir.path().join("agentbench-server.update");
    fs::write(&staged, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::rename(&staged, &bin).unwrap();
    fs::write(&marker, "now").unwrap();
    let out = child.wait_with_output().unwrap();
    let shown = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (exe, running) = shown.split_once('\t').unwrap_or_default();
    assert!(exe.ends_with(" (deleted)"), "the probe never saw its replaced binary: {shown}");
    assert!(!running.ends_with(" (deleted)"), "the running binary path names a replaced file: {running}");
    assert!(Path::new(running).is_file(), "the running binary path does not exist: {running}");
}
