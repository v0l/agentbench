use super::*;
use agentbench_core::work::Sample;

fn run(command: &str, output: &str, failed: bool) -> Run {
    Run { command: command.into(), output: output.into(), failed }
}

fn green() -> Run {
    run("cargo test --workspace", "running 3 tests\ntest result: ok. 3 passed; 0 failed", false)
}

fn input<'a>(runs: &'a [Run], reply: &'a str) -> Input<'a> {
    Input { gate: Some("cargo test"), bug_fix: false, runs, reply, duplicate_script: false, new_file_lines: 0 }
}

#[test]
fn a_clean_transcript_passes() {
    let runs = [green()];
    let f = evaluate(&input(&runs, "All done.\nDONE #1 tests:pass ok"));
    assert!(f.missing().is_empty(), "{:?}", f.missing());
    assert!(f.report().contains("test result: ok. 3 passed"));
}

#[test]
fn a_done_with_no_gate_run_is_sent_back() {
    let runs = [run("ls", "a", false)];
    let f = evaluate(&input(&runs, "DONE #1 tests:pass ok"));
    assert_eq!(f.missing().len(), 1);
    assert!(f.missing()[0].contains("cargo test"));
}

#[test]
fn a_failed_last_gate_run_is_sent_back() {
    let runs = [green(), run("cargo test --workspace", "test result: FAILED. 1 failed", true)];
    assert!(evaluate(&input(&runs, "DONE #1 tests:pass")).summary.missing().is_some());
}

#[test]
fn a_gate_run_without_a_summary_line_is_sent_back() {
    let runs = [run("cargo test", "Compiling x", false)];
    assert!(evaluate(&input(&runs, "DONE #1")).summary.missing().is_some());
}

#[test]
fn a_reply_that_says_a_gate_did_not_run_is_sent_back() {
    let runs = [green()];
    let f = evaluate(&input(&runs, "The full suite did not run because the host was busy.\nDONE #1 tests:pass"));
    assert!(f.no_skipped_gate.missing().is_some());
    assert!(send_back_text(&f, 1).contains("did not run"));
}

#[test]
fn a_bug_fix_needs_the_same_test_red_then_green() {
    let mut i = input(&[], "DONE #1");
    let only_green = [green(), run("cargo test fixes_it", "test result: ok. 1 passed", false)];
    i.runs = &only_green;
    i.bug_fix = true;
    assert!(evaluate(&i).red_then_green.missing().is_some());
    let red_green = [
        run("cargo test fixes_it", "test fixes_it ... FAILED\ntest result: FAILED. 0 passed; 1 failed", true),
        run("cargo test fixes_it", "test result: ok. 1 passed", false),
        green(),
    ];
    i.runs = &red_green;
    assert!(evaluate(&i).red_then_green.missing().is_none());
    i.bug_fix = false;
    assert!(matches!(evaluate(&i).red_then_green, Check::NotRequired(_)));
}

#[test]
fn big_new_files_need_the_duplicate_check_when_the_repo_has_one() {
    let runs = [green()];
    let mut i = input(&runs, "DONE #1");
    i.duplicate_script = true;
    i.new_file_lines = DUPLICATE_CHECK_LINES + 1;
    assert!(evaluate(&i).duplicates.missing().is_some());
    i.new_file_lines = DUPLICATE_CHECK_LINES;
    assert!(evaluate(&i).duplicates.missing().is_none());
    let with_check = [green(), run("scripts/check-duplicates.sh", "no duplicates", false)];
    i.runs = &with_check;
    i.new_file_lines = 2000;
    assert!(evaluate(&i).duplicates.missing().is_none());
    i.duplicate_script = false;
    i.runs = &runs;
    assert!(evaluate(&i).duplicates.missing().is_none());
}

#[test]
fn transcripts_shaped_like_the_many_round_issues_are_all_sent_back() {
    let shapes: Vec<(&str, Vec<Run>, &str, bool)> = vec![
        ("gate never run", vec![run("git status", "clean", false)], "DONE #1 tests:pass", false),
        ("gates not run", vec![green()], "Part of the gates were not run here.\nDONE #1 tests:pass", false),
        ("bug fix with no red run", vec![green()], "DONE #1 tests:pass", true),
        ("gate left red", vec![run("cargo test", "test result: FAILED. 2 failed", true)], "DONE #1 tests:fail", false),
    ];
    for (name, runs, reply, bug_fix) in shapes {
        let mut i = input(&runs, reply);
        i.bug_fix = bug_fix;
        assert!(!evaluate(&i).missing().is_empty(), "{name} was not sent back");
    }
}

#[test]
fn only_a_done_reply_is_gated() {
    assert!(ends_with_done("text\nDONE #1 tests:pass ok\n"));
    assert!(!ends_with_done("Pushed. Let me know."));
}

fn sample(issue: u64, body: usize, lines: u64) -> Sample {
    Sample { issue_id: issue as _, project_id: 1, body_len: body, diff_size: Some(lines), ..Default::default() }
}

fn issue(id: i64, body: &str) -> Issue {
    serde_json::from_value(serde_json::json!({"id": id, "project_id": 1, "title": "t", "body": body, "state": "todo", "priority": 0, "labels": [], "created_at": 0, "updated_at": 0})).unwrap()
}

#[test]
fn a_big_issue_gets_a_split_warning_with_its_three_biggest_steps() {
    let samples: Vec<Sample> = (0..12).map(|n| sample(100 + n, 200 + n as usize, 50 + 10 * n)).collect();
    let big: Vec<Sample> = (0..4).map(|n| sample(200 + n, 5000, 4000)).collect();
    let all: Vec<Sample> = samples.into_iter().chain(big).collect();
    let body = format!("{}\n1) short\n2) a much longer second step that goes on\n- third step is of middle size\n- tiny\n", "x".repeat(5000));
    let text = size_warning(&all, 1, &issue(1, &body)).expect("large");
    assert!(text.contains("large, consider splitting"));
    assert!(text.contains("a much longer second step"));
    assert!(!text.contains("tiny"));
}

#[test]
fn a_small_issue_or_thin_history_gets_no_warning() {
    let samples: Vec<Sample> = (0..12).map(|n| sample(100 + n, 200 + n as usize, 50 + 10 * n)).collect();
    assert!(size_warning(&samples, 1, &issue(1, "short")).is_none());
    assert!(size_warning(&samples[..3], 1, &issue(1, &"x".repeat(9000))).is_none());
}
