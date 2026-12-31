use super::*;
use serde_json::json;

fn row(at: i64, entry: Entry) -> Message {
    Message { id: at, session_id: Default::default(), created_at: at * 1000, rewound: None, reply: None, client_ids: Vec::new(), entry }
}

fn user(at: i64) -> Message {
    row(at, Entry::User { text: "go".into(), attachments: vec![], from: vec![] })
}

fn assistant(at: i64) -> Message {
    row(at, Entry::Assistant { text: "ok".into() })
}

fn tool(at: i64, name: &str, input: serde_json::Value) -> Message {
    row(at, Entry::Tool { call_id: at.to_string(), name: name.into(), input, output: Some(String::new()), error: false, live: None, media: Vec::new() })
}

fn bash(at: i64, command: &str) -> Message {
    tool(at, "bash", json!({ "command": command }))
}

fn warning(at: i64, text: &str) -> Message {
    row(at, Entry::Warning { text: text.into() })
}

fn notice(at: i64, text: &str) -> Message {
    row(at, Entry::Notice { text: text.into() })
}

fn transcript() -> Vec<Message> {
    vec![
        user(0),
        assistant(10),
        tool(20, "read_file", json!({})),
        tool(30, "edit_file", json!({})),
        bash(40, "cargo test -p x"),
        assistant(100),
        warning(110, "h m: quota exhausted, resumes at 10:00 UTC (in 16m)"),
        notice(1110, "quota available again, resuming"),
        assistant(1120),
        bash(1130, "cargo clippy"),
        assistant(1190),
        user(1200),
        assistant(1210),
    ]
}

#[test]
fn a_transcript_gives_exact_phase_times() {
    let p = phase_times(&transcript(), 1210 * 1000);
    assert_eq!(p.planning_ms, 30_000);
    assert_eq!(p.working_ms, 170_000);
    assert_eq!(p.provider_wait_ms, 1_000_000);
    assert_eq!(p.review_wait_ms, 10_000);
    assert_eq!(p.harness_wait_ms, 0);
    assert_eq!(p.first_edit_at, Some(30_000));
    assert_eq!((p.tools.model_ms, p.tools.edit_ms, p.tools.build_ms, p.tools.other_ms), (20_000, 10_000, 120_000, 20_000));
}

#[test]
fn the_tool_name_list_covers_both_styles() {
    for n in ["edit_file", "write_file", "replace_in_files", "save_file", "Edit", "Write", "MultiEdit", "NotebookEdit"] {
        assert!(is_edit_tool(n), "{n}");
    }
    assert!(!is_edit_tool("read_file") && !is_edit_tool("bash"));
}

#[test]
fn a_session_with_no_edit_is_all_planning() {
    let p = phase_times(&[user(0), assistant(5), tool(9, "read_file", json!({})), assistant(12)], 12_000);
    assert_eq!((p.planning_ms, p.working_ms, p.first_edit_at), (12_000, 0, None));
}

#[test]
fn a_restart_gap_is_harness_wait() {
    let rows = vec![user(0), tool(5, "write_file", json!({})), notice(10, "the server restarted; carrying on from the last tool call"), assistant(70)];
    let p = phase_times(&rows, 70_000);
    assert_eq!(p.harness_wait_ms, 60_000);
    assert_eq!(p.working_ms, 5_000);
}

#[test]
fn an_open_provider_wait_runs_to_now() {
    let rows = vec![user(0), tool(5, "edit_file", json!({})), warning(10, "provider unreachable, retrying (1), next at 10:01 UTC")];
    let p = phase_times(&rows, 400_000);
    assert_eq!(p.provider_wait_ms, 390_000);
}

#[test]
fn no_rows_is_nothing() {
    assert_eq!(phase_times(&[], 5), Phases::default());
}

fn cycle_rows(rounds: i64, step: i64, command: &str) -> Vec<Message> {
    let mut rows = vec![user(0), assistant(1)];
    let mut at = 1;
    for _ in 0..rounds {
        at += step;
        rows.push(tool(at, "edit_file", json!({})));
        at += 1;
        rows.push(bash(at, command));
        at += 10;
        rows.push(assistant(at));
    }
    rows
}

#[test]
fn the_transcript_records_broad_cycle_narrow_and_other_seconds_and_the_slow_count() {
    let mut rows = cycle_rows(5, 4, "cargo test --workspace");
    rows.push(bash(200, "ssh box uptime"));
    rows.push(assistant(230));
    rows.push(bash(231, "cargo test -p core -- one"));
    rows.push(assistant(241));
    rows.push(tool(242, "edit_file", json!({})));
    rows.push(bash(243, "cargo build --release"));
    rows.push(assistant(343));
    let p = phase_times(&rows, 343_000);
    let t = &p.tools;
    assert_eq!((t.broad_runs, t.broad_cycle_secs), (6, 150));
    assert_eq!((t.narrow_secs, t.other_secs), (10, 30));
    assert_eq!((t.slow_commands, t.slow_secs), (1, 100));
    assert!(t.counted.iter().any(|c| c.contains("cargo build --release")), "{:?}", t.counted);
    assert_eq!(t.active_secs, 343);
    assert_eq!(agentbench_core::commands::shares(t), Some((43, 2, 8)));
}

#[test]
fn review_and_provider_waits_are_not_session_time_for_the_share() {
    let mut rows = cycle_rows(2, 4, "cargo test --workspace");
    rows.push(warning(100, "provider unreachable, retrying (1), next at 10:01 UTC"));
    rows.push(notice(900, "quota available again, resuming"));
    rows.push(assistant(910));
    let p = phase_times(&rows, 910_000);
    assert_eq!(p.tools.active_secs, 110);
}

#[test]
fn a_label_free_transcript_of_other_commands_never_counts_a_cycle() {
    let rows = cycle_rows(20, 4, "git status -sb");
    let p = phase_times(&rows, 600_000);
    assert_eq!((p.tools.broad_runs, p.tools.broad_cycle_secs), (0, 0));
    assert_eq!(p.tools.other_secs, 200);
}

#[test]
fn retry_next_at_reads_the_notice_time() {
    let midnight = 86_400_000;
    let ten = 10 * 3_600_000;
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 10:00 UTC", ten + 10_000), Some(ten + 10_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 10:01 UTC", ten + 50_000), Some(ten + 60_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 00:05 UTC", midnight - 5 * 60_000 + 10_000), Some(midnight + 5 * 60_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 23:59 UTC", midnight - 50_000), Some(midnight - 50_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 00:05 UTC", midnight - 5 * 60_000), Some(midnight + 5 * 60_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 23:59 UTC", midnight - 10 * 60_000), Some(midnight - 10 * 60_000 + 9 * 60_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 10:30 UTC", 10 * 3_600_000), Some(10 * 3_600_000 + 30 * 60_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 10:00 UTC", 10 * 3_600_000), Some(10 * 3_600_000));
    assert_eq!(retry_next_at("provider unreachable, retrying (1), next at 24:00 UTC", midnight), None);
    assert_eq!(retry_next_at("provider unreachable, retrying (1)", midnight), None);
    assert_eq!(retry_next_at("quota exhausted, resumes at 10:00 UTC", midnight), None);
}

#[test]
fn a_queued_wait_that_is_over_is_not_a_current_provider_wait() {
    let store = crate::store::Store::memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("demo");
    crate::git::testing::repo(&repo);
    let project = crate::projects::add(&store, &repo, None, false).unwrap();
    let tree = store.main_worktree(project.id).unwrap();
    let sid = store.add_session(tree.id, "echo", "echo", None, None).unwrap().id;
    store.add_message(sid, &Entry::Notice { text: queued_text(120_000) }).unwrap();
    assert_eq!(provider_wait(&store, sid), None);
}

#[test]
fn provider_wait_reads_the_last_notice_only() {
    let store = crate::store::Store::memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("demo");
    crate::git::testing::repo(&repo);
    let project = crate::projects::add(&store, &repo, None, false).unwrap();
    let tree = store.main_worktree(project.id).unwrap();
    let sid = store.add_session(tree.id, "echo", "echo", None, None).unwrap().id;
    assert_eq!(provider_wait(&store, sid), None);
    let first = store.add_message(sid, &Entry::User { text: "go".into(), attachments: vec![], from: vec![] }).unwrap().created_at;
    std::thread::sleep(std::time::Duration::from_millis(3));
    let at = store.add_message(sid, &Entry::Warning { text: "provider unreachable, retrying (1), next at 23:59 UTC".into() }).unwrap().created_at;
    assert!(at > first);
    let next = retry_next_at("provider unreachable, retrying (1), next at 23:59 UTC", at).unwrap();
    assert_eq!(provider_wait(&store, sid), Some((at, next)));
    store.add_message(sid, &Entry::Assistant { text: "carrying on".into() }).unwrap();
    assert_eq!(provider_wait(&store, sid), None);
}
