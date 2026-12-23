#![cfg(windows)]

use agent_core::CancellationToken;
use agent_core::shell::Shell;
use agent_core::spawn::{self, Confine, Status};
use std::time::Duration;

fn open() -> Confine {
    Confine::Open { env: vec![("GREETING".into(), "hi".into())] }
}

async fn run(shell: Shell, line: &str, dir: &std::path::Path, secs: u64, stdin: Option<&str>) -> spawn::Output {
    let prepared = spawn::prepare_with(shell, line, dir, &open()).unwrap();
    spawn::run(prepared, stdin, Duration::from_secs(secs), &CancellationToken::new()).await.unwrap()
}

#[tokio::test]
async fn powershell_runs_a_line_with_quotes_unicode_and_an_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(Shell::PowerShell, "Write-Output \"caf\u{e9} $env:GREETING\"; 'it''s'; exit 3", dir.path(), 60, None).await;
    assert_eq!(out.status, Status::Exited(3), "{}", out.text);
    assert!(out.text.contains("caf\u{e9} hi") && out.text.contains("it's"), "{}", out.text);
    assert!(!out.text.contains('\r'), "{:?}", out.text);
}

#[tokio::test]
async fn powershell_reports_a_failing_native_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(Shell::PowerShell, "cmd /c exit 7", dir.path(), 60, None).await;
    assert_eq!(out.status, Status::Exited(7), "{}", out.text);
}

#[tokio::test]
async fn cmd_runs_a_line_in_a_folder_with_spaces_and_unicode() {
    let dir = tempfile::tempdir().unwrap();
    let odd = dir.path().join("sp ace \u{e9}\u{4e2d}");
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::write(odd.join("n\u{e4}me.txt"), "x").unwrap();
    let out = run(Shell::Cmd, "dir /b & echo %GREETING%", &odd, 60, None).await;
    assert_eq!(out.status, Status::Exited(0), "{}", out.text);
    assert!(out.text.contains("n\u{e4}me.txt") && out.text.contains("hi"), "{}", out.text);
}

#[tokio::test]
async fn a_timeout_kills_the_whole_tree() {
    let dir = tempfile::tempdir().unwrap();
    let marker = format!("sleeper{}", std::process::id());
    let line = format!(
        "$p = Start-Process -PassThru -WindowStyle Hidden powershell -ArgumentList '-NoProfile','-Command','$host.UI.RawUI.WindowTitle=\"{marker}\"; Start-Sleep 120'; Start-Sleep 120"
    );
    let started = std::time::Instant::now();
    let out = run(Shell::PowerShell, &line, dir.path(), 4, None).await;
    assert_eq!(out.status, Status::TimedOut);
    assert!(started.elapsed() < agent_core::testing::LOADED_CEILING);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let listing = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &format!("(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{marker}*' -and $_.ProcessId -ne $PID }} | Measure-Object).Count")])
        .output()
        .unwrap();
    let left: i32 = String::from_utf8_lossy(&listing.stdout).trim().parse().unwrap_or(-1);
    assert_eq!(left, 0, "orphans left behind");
}

#[tokio::test]
async fn a_background_job_is_read_and_killed_with_its_children() {
    use agent_core::jobs::{Jobs, Until};
    let dir = tempfile::tempdir().unwrap();
    let jobs = Jobs::default();
    let stop = CancellationToken::new();
    let h = jobs
        .start_shell("s", dir.path(), "Write-Output started; Start-Sleep 120", &open(), Default::default(), Shell::PowerShell)
        .unwrap();
    let out = jobs.output_until("s", &h, Duration::from_secs(30), Some(&Until::pattern("started").unwrap()), &stop).await.unwrap();
    assert!(out.contains("started") && out.contains("still running"), "{out}");
    assert!(jobs.kill("s", &h).await.unwrap().contains("stopped"));
    let after = jobs.output_until("s", &h, Duration::from_secs(10), Some(&Until::Exit), &stop).await.unwrap();
    assert!(after.contains("exited") || after.contains("ended"), "{after}");
}

#[tokio::test]
async fn stdin_reaches_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(Shell::Cmd, "findstr /r \".*\"", dir.path(), 30, Some("from stdin\r\n")).await;
    assert!(out.text.contains("from stdin"), "{}", out.text);
}

#[tokio::test]
async fn crlf_and_oem_output_is_decoded_to_clean_text() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(Shell::Cmd, "echo one& echo two", dir.path(), 30, None).await;
    assert!(out.text.contains("one\ntwo"), "{:?}", out.text);
    assert_eq!(spawn::decode(&[0x63, 0x61, 0x66, 0x82]), "caf\u{e9}");
}

#[test]
fn the_wsl_launcher_is_not_chosen_for_bash() {
    let bash = agent_core::sandbox::shell();
    assert!(!agent_core::shell::which_posix_bash_is_wsl(&bash), "{}", bash.display());
}

#[test]
fn programs_are_found_through_pathext() {
    let found = spawn::resolve(std::path::Path::new("cmd")).unwrap();
    assert!(found.to_string_lossy().to_lowercase().ends_with("cmd.exe"), "{}", found.display());
    assert!(spawn::resolve(std::path::Path::new("no-such-program-1735")).is_none());
}

#[test]
fn paths_compare_without_case_slashes_or_the_verbatim_prefix() {
    use agent_core::grants::within;
    use std::path::Path;
    assert!(within(Path::new("C:/Users/Kiera/work/a.txt"), Path::new("c:\\users\\kiera\\work")));
    assert!(within(Path::new("\\\\?\\C:\\Users\\kiera\\work\\a"), Path::new("C:\\Users\\kiera\\work")));
    assert!(!within(Path::new("C:\\Users\\kiera\\workshop"), Path::new("C:\\Users\\kiera\\work")));
}

#[test]
fn a_path_outside_the_workspace_and_a_unc_path_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ws = agent_core::workspace::Workspace::open(dir.path()).unwrap();
    assert!(ws.resolve("C:\\Windows\\win.ini").unwrap_err().contains("outside the workspace"));
    assert!(ws.resolve("C:/Windows/win.ini").unwrap_err().contains("outside the workspace"));
    assert!(ws.resolve("\\\\server\\share\\x").unwrap_err().contains("network path"));
    let inside = dir.path().join("sub dir");
    std::fs::create_dir_all(&inside).unwrap();
    let given = inside.display().to_string().replace('\\', "/");
    assert!(ws.resolve(&given).is_ok());
}

#[test]
fn a_crlf_file_keeps_crlf_through_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let ws = agent_core::workspace::Workspace::open(dir.path()).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a\r\nb\r\nc\r\n").unwrap();
    ws.edit("a.txt", "b\nc", "B\nC", false).unwrap();
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"a\r\nB\r\nC\r\n");
}

#[tokio::test]
async fn a_foreground_command_past_its_memory_cap_dies_alone() {
    let dir = tempfile::tempdir().unwrap();
    let marker = format!("hog{}", std::process::id());
    let line = format!(
        "$ErrorActionPreference='Stop'; $host.UI.RawUI.WindowTitle='{marker}'; Write-Output before; $b = New-Object byte[] (400MB); for ($i = 0; $i -lt $b.Length; $i += 4096) {{ $b[$i] = 1 }}; Write-Output after; Start-Sleep 60"
    );
    let prepared = spawn::prepare_with(Shell::PowerShell, &line, dir.path(), &open()).unwrap();
    let started = std::time::Instant::now();
    let out = spawn::run_limited(prepared, None, Duration::from_secs(60), &CancellationToken::new(), Some(100)).await.unwrap();
    assert!(started.elapsed() < agent_core::testing::LOADED_CEILING, "{}", out.text);
    assert!(!out.text.contains("after"), "{}", out.text);
    assert_ne!(out.status, Status::Exited(0), "{}", out.text);
    assert_ne!(out.status, Status::TimedOut, "{}", out.text);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let listing = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &format!("(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{marker}*' -and $_.ProcessId -ne $PID }} | Measure-Object).Count")])
        .output()
        .unwrap();
    let left: i32 = String::from_utf8_lossy(&listing.stdout).trim().parse().unwrap_or(-1);
    assert_eq!(left, 0, "orphans left behind");
}
