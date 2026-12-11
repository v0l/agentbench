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
    row(at, Entry::Tool { call_id: at.to_string(), name: name.into(), input, output: Some(String::new()), error: false })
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
