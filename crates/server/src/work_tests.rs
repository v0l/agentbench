use super::*;
use crate::store::testing::project;
use agentbench_core::{Id, IssuePatch, NewIssue, Usage};

fn rig() -> (Store, Id, Id) {
    let s = Store::memory().unwrap();
    let (p, tree) = project(&s, "/tmp/work-rig");
    (s, p.id, tree.id)
}

fn issue(s: &Store, project: Id, labels: &[&str], body: &str) -> Id {
    s.add_issue(&NewIssue {
        project_id: project,
        title: "Do it".into(),
        body: body.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        ..Default::default()
    })
    .unwrap()
    .id
}

fn worker(s: &Store, tree: Id, issue: Id, title: &str) -> SessionId {
    s.add_session(tree, "echo", title, Some("code"), Some(issue)).unwrap().id
}

fn spend(s: &Store, id: SessionId, input: u64, cost: f64) {
    s.add_usage(id, &Usage { input_tokens: input, output_tokens: input / 10, cost_usd: cost, turns: 1, ..Default::default() }).unwrap();
}

fn complete(s: &Store, issue: Id) {
    s.update_issue(issue, &IssuePatch { state: Some(IssueState::Done), ..Default::default() }).unwrap();
}

#[test]
fn a_row_is_written_when_the_session_starts_and_follows_its_usage() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = worker(&s, tree, i, "worker");
    assert_eq!(s.work_rows(i).unwrap().len(), 1);
    spend(&s, w, 1000, 0.5);
    spend(&s, w, 500, 0.25);
    let rows = s.work_rows(i).unwrap();
    assert_eq!((rows[0].input_tokens, rows[0].output_tokens, rows[0].cost_usd, rows[0].turns), (1500, 150, 0.75, 2));
    assert_eq!(rows[0].outcome, "open");
    assert_eq!(rows[0].model, "code");
}

#[test]
fn the_row_survives_closing_and_deleting_the_session() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = worker(&s, tree, i, "worker");
    spend(&s, w, 2000, 1.0);
    s.delete_session(w).unwrap();
    assert!(s.session(w).is_err());
    let rows = s.work_rows(i).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].input_tokens, rows[0].cost_usd, rows[0].outcome.as_str()), (2000, 1.0, "closed"));
    assert!(rows[0].ended_at.is_some());
    let total = s.issue_work(i).unwrap().totals;
    assert_eq!((total.sessions, total.input_tokens), (1, 2000));
}

#[test]
fn a_stopped_or_failed_session_keeps_its_outcome_and_a_resume_reopens_it() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = worker(&s, tree, i, "worker");
    s.set_status(w, SessionStatus::Failed).unwrap();
    assert_eq!(s.work_rows(i).unwrap()[0].outcome, "failed");
    s.set_status(w, SessionStatus::Running).unwrap();
    assert_eq!(s.work_rows(i).unwrap()[0].outcome, "open");
    s.set_status(w, SessionStatus::Stopped).unwrap();
    assert_eq!(s.work_rows(i).unwrap()[0].outcome, "stopped");
}

#[test]
fn a_takeover_and_a_second_worker_add_rows_and_the_total_is_the_sum() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let a = worker(&s, tree, i, "first");
    spend(&s, a, 1000, 1.0);
    s.work_end(a, "takeover");
    let b = worker(&s, tree, i, "takeover: first");
    spend(&s, b, 3000, 2.5);
    let c = worker(&s, tree, i, "another");
    spend(&s, c, 200, 0.1);
    let w = s.issue_work(i).unwrap();
    assert_eq!(w.rows.len(), 3);
    assert_eq!(w.rows[0].outcome, "takeover");
    assert_eq!((w.totals.sessions, w.totals.input_tokens, w.totals.cost_usd), (3, 4200, 3.6));
    assert_eq!(w.times.takeovers, 1);
    assert_eq!(w.times.restarts, 1);
}

#[test]
fn active_time_counts_only_the_time_a_turn_was_running_with_an_injected_clock() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = worker(&s, tree, i, "worker");
    let start = s.session(w).unwrap().created_at;
    s.set_status(w, SessionStatus::Running).unwrap();
    s.work_sync_at(w, start + 1_000).unwrap();
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET running_since = ?1 WHERE session_id = ?2", params![start + 1_000, w]).unwrap();
    }
    s.set_status(w, SessionStatus::Idle).unwrap();
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET active_ms = 4000, running_since = NULL WHERE session_id = ?1", [w]).unwrap();
    }
    s.set_status(w, SessionStatus::Running).unwrap();
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET running_since = ?1 WHERE session_id = ?2", params![start + 10_000, w]).unwrap();
    }
    let at = start + 16_000;
    let report = s.issue_work_at(i, at).unwrap();
    assert_eq!(report.times.active_ms, 4_000 + 6_000);
    assert_eq!(report.times.elapsed_ms, 16_000);
    assert_eq!(report.times.waiting_ms, 6_000);
    assert!(!report.times.finished);
    s.work_end_at(w, "merged", at).unwrap();
    let row = &s.work_rows(i).unwrap()[0];
    assert_eq!((row.active_ms, row.outcome.as_str(), row.ended_at), (10_000, "merged", Some(at)));
}

#[test]
fn completing_an_issue_stores_its_facts_and_judge_rounds() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &["bug", "ui"], "Steps\n1. one\n2. two\n- [ ] three");
    let w = worker(&s, tree, i, "worker");
    spend(&s, w, 100, 0.2);
    for verdict in ["needs_followup", "needs_followup", "concluded_pass"] {
        s.add_verdict(w, Some(i), None, verdict, "r", Some("f"), "reply", w).unwrap();
    }
    s.work_record_diff(i, &DiffFacts { lines_added: 30, lines_removed: 4, files_touched: 2, tests_added: 1 }).unwrap();
    complete(&s, i);
    let report = s.issue_work(i).unwrap();
    let facts = report.facts.unwrap();
    assert_eq!((facts.project_id, facts.steps, facts.kind.as_str()), (p, 3, "bug"));
    assert_eq!((facts.lines_added, facts.lines_removed, facts.files_touched, facts.tests_added), (30, 4, 2, 1));
    assert_eq!(facts.body_len, "Steps\n1. one\n2. two\n- [ ] three".len());
    assert_eq!(report.times.judge_rounds, 2);
    assert!(report.times.finished);
    assert_eq!(report.rows[0].outcome, "merged");
    s.update_issue(i, &IssuePatch { state: Some(IssueState::Doing), ..Default::default() }).unwrap();
    assert!(s.issue_work(i).unwrap().facts.is_none());
}

fn finished(s: &Store, tree: Id, p: Id, n: usize) -> Vec<Id> {
    (0..n)
        .map(|k| {
            let i = issue(s, p, &["bug"], &"x".repeat(100 + k));
            let w = worker(s, tree, i, "worker");
            spend(s, w, 1000 * (k as u64 + 1), 1.0 + k as f64);
            complete(s, i);
            i
        })
        .collect()
}

#[test]
fn the_estimate_says_none_under_three_too_few_under_eight_and_gives_a_range_after() {
    let (s, p, tree) = rig();
    finished(&s, tree, p, 2);
    let fresh = issue(&s, p, &["bug"], &"x".repeat(100));
    let none = s.issue_work(fresh).unwrap().estimate.unwrap();
    assert_eq!((none.status.as_str(), none.sample), ("none", 2));
    assert!(none.cost_usd.is_none());
    finished(&s, tree, p, 4);
    let few = s.issue_work(fresh).unwrap().estimate.unwrap();
    assert_eq!((few.status.as_str(), few.sample), ("too_few", 6));
    assert!(few.note.contains("too few to say"));
    finished(&s, tree, p, 4);
    let ok = s.issue_work(fresh).unwrap().estimate.unwrap();
    assert_eq!((ok.status.as_str(), ok.sample, ok.issues.len()), ("ok", 10, 10), "{ok:?}");
    let cost = ok.cost_usd.unwrap();
    assert!(cost.p25 <= cost.median && cost.median <= cost.p75);
    let other = issue(&s, p, &["ui"], "x");
    assert_eq!(s.issue_work(other).unwrap().estimate.unwrap().sample, 0);
}

#[test]
fn the_summary_filters_and_groups_the_record() {
    let (s, p, tree) = rig();
    let ids = finished(&s, tree, p, 4);
    let all = s.work_summary(&SummaryFilter::default(), "label").unwrap();
    assert_eq!(all.groups.len(), 1);
    assert_eq!(all.groups[0].key, "bug");
    assert_eq!(all.groups[0].count, 4);
    assert_eq!(all.groups[0].cost_usd.median, 2.5);
    assert_eq!(all.groups[0].cost_usd.max, 4.0);
    let none = s.work_summary(&SummaryFilter { label: Some("ui".into()), ..Default::default() }, "label").unwrap();
    assert!(none.groups.is_empty());
    let late = s.work_summary(&SummaryFilter { since: Some(i64::MAX), ..Default::default() }, "all").unwrap();
    assert!(late.groups.is_empty());
    let one = s.work_summary(&SummaryFilter { project: Some(p), ..Default::default() }, "project").unwrap();
    assert_eq!(one.groups[0].key, p.to_string());
    assert_eq!(ids.len(), 4);
}

#[test]
fn the_backfill_orders_sessions_created_in_the_same_millisecond_by_insertion() {
    for _ in 0..8 {
        let (s, p, tree) = rig();
        let a = issue(&s, p, &[], "");
        let first = worker(&s, tree, a, "first");
        let second = worker(&s, tree, a, "takeover: first");
        {
            let db = s.db_for_test();
            db.execute("UPDATE sessions SET created_at = 1000", []).unwrap();
            db.execute("DELETE FROM issue_work", []).unwrap();
        }
        complete(&s, a);
        s.work_backfill().unwrap();
        let rows = s.work_rows(a).unwrap();
        let order: Vec<String> = rows.iter().map(|r| r.session_id.clone()).collect();
        assert_eq!(order, vec![first.to_string(), second.to_string()]);
    }
}

#[test]
fn the_backfill_builds_rows_from_done_issues_and_reports_what_it_covered() {
    let (s, p, tree) = rig();
    let a = issue(&s, p, &["bug"], "body");
    let w1 = worker(&s, tree, a, "first");
    spend(&s, w1, 100, 0.1);
    let w2 = worker(&s, tree, a, "takeover: first");
    spend(&s, w2, 300, 0.3);
    s.add_verdict(w1, Some(a), None, "needs_followup", "r", Some("f"), "x", w1).unwrap();
    let b = issue(&s, p, &[], "");
    let _empty = worker(&s, tree, b, "quiet");
    let open = issue(&s, p, &[], "");
    let _w = worker(&s, tree, open, "still going");
    let nobody = issue(&s, p, &[], "");
    {
        let db = s.db_for_test();
        db.execute("DELETE FROM issue_work", []).unwrap();
        db.execute("UPDATE issues SET state = 'done' WHERE id IN (?1, ?2, ?3)", params![a, b, nobody]).unwrap();
    }
    let report = s.work_backfill().unwrap();
    assert_eq!(report, BackfillReport { issues: 2, sessions: 3, lacked_usage: 1 });
    let rows = s.work_rows(a).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].outcome.as_str(), rows[1].outcome.as_str()), ("takeover", "merged"));
    assert_eq!(s.issue_work(a).unwrap().totals.input_tokens, 400);
    assert_eq!(s.issue_work(a).unwrap().times.judge_rounds, 1);
    assert_eq!(s.work_rows(open).unwrap().len(), 0);
    assert_eq!(s.work_backfilled().unwrap().unwrap(), report);
    let again = s.work_backfill().unwrap();
    assert_eq!(s.work_rows(a).unwrap().len(), 2);
    assert_eq!(again.issues, 2);
}

fn stamp(s: &Store, session: SessionId, offsets_s: &[i64]) {
    let ids: Vec<i64> = s.messages(session, 0).unwrap().iter().map(|m| m.id).collect();
    let db = s.db_for_test();
    for (id, at) in ids.iter().zip(offsets_s) {
        db.execute("UPDATE messages SET created_at = ?1 WHERE id = ?2", params![at * 1000, id]).unwrap();
    }
}

fn quota_session(s: &Store, tree: Id, i: Id) -> SessionId {
    use agentbench_core::Entry;
    let w = worker(s, tree, i, "worker");
    let say = |e: Entry| {
        s.add_message(w, &e).unwrap();
    };
    say(Entry::User { text: "go".into(), attachments: vec![], from: vec![] });
    say(Entry::Assistant { text: "plan".into() });
    say(Entry::Tool { call_id: "1".into(), name: "edit_file".into(), input: serde_json::json!({}), output: Some(String::new()), error: false, live: None, media: Vec::new() });
    say(Entry::Warning { text: "h m: quota exhausted, resumes at 10:00 UTC (in 1h)".into() });
    say(Entry::Notice { text: "quota available again, resuming".into() });
    say(Entry::Assistant { text: "done".into() });
    say(Entry::User { text: "followup".into(), attachments: vec![], from: vec![] });
    say(Entry::Assistant { text: "fixed".into() });
    stamp(s, w, &[0, 10, 20, 30, 3630, 3640, 3700, 3710]);
    w
}

#[test]
fn provider_wait_is_stored_and_left_out_of_active_time() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    let row = &s.work_rows(i).unwrap()[0];
    assert_eq!(row.phases.planning_ms, 20_000);
    assert_eq!(row.phases.provider_wait_ms, 3_600_000);
    assert_eq!(row.phases.review_wait_ms, 60_000);
    assert_eq!(row.phases.first_edit_at, Some(20_000));
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET active_ms = 3700000, started_at = 0", []).unwrap();
    }
    let report = s.issue_work(i).unwrap();
    assert_eq!(report.times.active_ms, 100_000);
    let text = crate::work::issue_text(&report);
    assert!(text.contains("provider wait 1h"), "{text}");
    assert!(text.contains("planning 20s"), "{text}");
}

#[test]
fn phase_totals_survive_a_restart_and_deleting_the_session() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    s.set_status(w, SessionStatus::Running).unwrap();
    s.set_status(w, SessionStatus::Idle).unwrap();
    assert_eq!(s.work_rows(i).unwrap()[0].phases.provider_wait_ms, 3_600_000);
    s.delete_session(w).unwrap();
    let rows = s.work_rows(i).unwrap();
    assert_eq!(rows[0].phases.provider_wait_ms, 3_600_000);
    assert_eq!(rows[0].phases.planning_ms, 20_000);
}

#[test]
fn recompute_fills_rows_that_have_messages_and_counts_the_ones_without() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let _w = quota_session(&s, tree, i);
    let _gone = worker(&s, tree, issue(&s, p, &[], ""), "gone");
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET planning_ms = 0, provider_wait_ms = 0", []).unwrap();
    }
    let (done, none) = s.work_recompute(false).unwrap();
    assert_eq!((done, none), (1, 1));
    assert_eq!(s.work_rows(i).unwrap()[0].phases.provider_wait_ms, 3_600_000);
}

#[test]
fn an_old_database_gets_the_phase_columns_with_zero_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let steps = crate::store::schema_steps();
        for (n, step) in steps[..steps.len() - 1].iter().enumerate() {
            conn.execute_batch(step).unwrap();
            conn.pragma_update(None, "user_version", n as i64 + 1).unwrap();
        }
        conn.execute("INSERT INTO issue_work (issue_id, session_id, started_at, active_ms) VALUES (5, 'abc', 1000, 777)", []).unwrap();
    }
    let s = Store::open(&path).unwrap();
    let rows = s.work_rows(5).unwrap();
    assert_eq!(rows[0].active_ms, 777);
    assert_eq!(rows[0].phases, Default::default());
}

#[test]
fn waits_name_judge_idle_and_merge_time_from_messages_and_verdicts_and_leave_gone_sessions_unknown() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    s.add_verdict(w, Some(i), None, "concluded_pass", "r", None, "x", w).unwrap();
    {
        let db = s.db_for_test();
        db.execute("UPDATE verdicts SET created_at = 3_680_000", []).unwrap();
        db.execute("UPDATE issue_work SET started_at = 0, ended_at = 4_000_000", []).unwrap();
    }
    let rows = s.work_rows(i).unwrap();
    let waits = s.compute_waits(i, &rows, Some(4_000_000), 4_000_000);
    assert_eq!((waits.idle_between_turns_ms, waits.judge_wait_ms, waits.merge_wait_ms), (Some(290_000), Some(40_000), Some(20_000)));
    s.delete_session(w).unwrap();
    let rows = s.work_rows(i).unwrap();
    let gone = s.compute_waits(i, &rows, Some(4_000_000), 4_000_000);
    assert!(gone.idle_between_turns_ms.is_some() && gone.no_session_ms.is_some());
}

#[test]
fn queued_time_runs_from_todo_to_the_first_session_with_the_autopilot_reason() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    {
        let db = s.db_for_test();
        db.execute("UPDATE issues SET todo_at = 1000 WHERE id = ?1", [i]).unwrap();
    }
    let w = worker(&s, tree, i, "worker");
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET started_at = 61000", []).unwrap();
        db.execute("INSERT INTO autopilot_log (project_id, issue_id, text, created_at) VALUES (?1, ?2, 'queued: worker cap reached', 5000)", params![p, i]).unwrap();
    }
    let _ = w;
    let waits = s.compute_waits(i, &s.work_rows(i).unwrap(), None, 70_000);
    assert_eq!((waits.queued_ms, waits.queued_reason.as_str()), (Some(60_000), "cap"));
    for (line, reason) in [("quota paused", "quota"), ("skipped #1: waiting on #2", "dependency"), ("host pressure on the primary", "memory pressure")] {
        assert_eq!(crate::waits::reason_of(line), Some(reason));
    }
}

#[test]
fn the_summary_shows_the_phase_table_with_the_unattributed_remainder() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    complete(&s, i);
    let text = crate::work::summary_text(&s.work_summary(&SummaryFilter::default(), "all").unwrap());
    assert!(text.contains("unattributed") && text.contains("judge wait") && text.contains("idle between turns"), "{text}");
}

#[test]
fn an_old_store_without_waits_gets_the_table_and_column_and_old_rows_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let steps = crate::store::schema_steps();
        for (n, step) in steps[..steps.len() - 1].iter().enumerate() {
            conn.execute_batch(step).unwrap();
            conn.pragma_update(None, "user_version", n as i64 + 1).unwrap();
        }
        conn.execute("INSERT INTO issue_work (issue_id, session_id, started_at, active_ms) VALUES (5, 'abc', 1000, 777)", []).unwrap();
    }
    let s = Store::open(&path).unwrap();
    let db = s.db_for_test();
    let tables: i64 = db.query_row("SELECT COUNT(*) FROM pragma_table_info('issue_waits')", [], |r| r.get(0)).unwrap();
    let column: i64 = db.query_row("SELECT COUNT(*) FROM pragma_table_info('issues') WHERE name = 'todo_at'", [], |r| r.get(0)).unwrap();
    drop(db);
    assert_eq!((tables, column), (8, 1));
    assert_eq!(s.work_rows(5).unwrap()[0].active_ms, 777);
}

#[test]
fn time_with_no_session_and_gone_sessions_are_named_from_the_row_intervals_and_the_judge_ledger() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let a = worker(&s, tree, i, "first");
    let b = worker(&s, tree, i, "second");
    s.delete_session(a).unwrap();
    s.delete_session(b).unwrap();
    {
        let db = s.db_for_test();
        db.execute("UPDATE issue_work SET started_at = 0, ended_at = 100000, active_ms = 40000 WHERE session_id = ?1", [a]).unwrap();
        db.execute("UPDATE issue_work SET started_at = 300000, ended_at = 400000, active_ms = 50000 WHERE session_id = ?1", [b]).unwrap();
        db.execute(
            "INSERT INTO supervisor_log (kind, issue_id, arrived_at, closed_at, action) VALUES ('judge', ?1, 400000, 430000, 'judge_session')",
            [i],
        )
        .unwrap();
    }
    let rows = s.work_rows(i).unwrap();
    let w = s.compute_waits(i, &rows, Some(500_000), 500_000);
    assert_eq!(w.no_session_ms, Some(300_000));
    assert_eq!(w.judge_wait_ms, Some(30_000));
    assert_eq!(w.idle_between_turns_ms, Some(80_000));
}

#[test]
fn slow_planning_needs_eight_samples_and_then_the_quartile_range() {
    let history: Vec<i64> = (1..=8).map(|n| n * 60_000).collect();
    let text = work::slow_planning(22 * 60_000, &history).unwrap();
    assert_eq!(text, "slow planning: planning 22m against a typical 4m");
    assert_eq!(work::slow_planning(5 * 60_000, &history), None);
    let few = work::slow_planning(22 * 60_000, &history[..3]).unwrap();
    assert!(few.contains("too few"), "{few}");
}

#[test]
fn the_check_in_hint_names_slow_planning_only_with_enough_history() {
    let (s, p, tree) = rig();
    let past = finished(&s, tree, p, 8);
    {
        let db = s.db_for_test();
        for (n, i) in past.iter().enumerate() {
            db.execute("UPDATE issue_work SET planning_ms = ?1 WHERE issue_id = ?2", params![(n as i64 + 1) * 60_000, i]).unwrap();
        }
    }
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    stamp(&s, w, &[0, 600, 1320, 1330, 4930, 4940, 4990, 5000]);
    let session = s.session(w).unwrap();
    assert_eq!(crate::checkin::planning_hint(&s, &session).unwrap(), "slow planning: planning 22m against a typical 4m");
    {
        let db = s.db_for_test();
        db.execute("DELETE FROM issue_record WHERE issue_id != ?1", [past[0]]).unwrap();
    }
    assert_eq!(crate::checkin::planning_hint(&s, &session), None);
}

#[test]
fn the_cli_text_for_a_session_with_provider_wait_shows_the_phase_line() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    let text = crate::work::issue_text(&s.issue_work(i).unwrap());
    let line = text.lines().find(|l| l.starts_with("planning")).unwrap();
    assert_eq!(line, "planning 20s, working 30s (build and test 0s, model 0s, edits 10s), review 1m, provider wait 1h");
}

#[test]
fn the_rest_shape_carries_the_phases() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = quota_session(&s, tree, i);
    s.set_status(w, SessionStatus::Idle).unwrap();
    let v = serde_json::to_value(s.issue_work(i).unwrap()).unwrap();
    assert_eq!(v["times"]["phases"]["provider_wait_ms"], 3_600_000);
    assert_eq!(v["rows"][0]["phases"]["planning_ms"], 20_000);
}

fn cycling_session(s: &Store, tree: Id, i: Id, command: &str) -> SessionId {
    use agentbench_core::Entry;
    let w = worker(s, tree, i, "worker");
    let say = |e: Entry| {
        s.add_message(w, &e).unwrap();
    };
    let tool = |name: &str, input: serde_json::Value| Entry::Tool { call_id: "1".into(), name: name.into(), input, output: Some(String::new()), error: false, live: None, media: Vec::new() };
    say(Entry::User { text: "go".into(), attachments: vec![], from: vec![] });
    let mut stamps = vec![0];
    let mut at = 0;
    for _ in 0..10 {
        say(tool("edit_file", serde_json::json!({})));
        stamps.push(at);
        at += 10;
        say(tool("bash", serde_json::json!({"command": command})));
        stamps.push(at);
        at += 40;
    }
    say(Entry::Assistant { text: "done".into() });
    stamps.push(at);
    stamp(s, w, &stamps);
    w
}

#[test]
fn the_issue_text_the_judge_request_and_the_summary_show_the_three_shares() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &["bug"], "");
    let w = cycling_session(&s, tree, i, "cargo test --workspace");
    s.set_status(w, SessionStatus::Idle).unwrap();
    let text = crate::work::issue_text(&s.issue_work(i).unwrap());
    assert!(text.contains("commands: check cycles 80 percent (10 broad runs, 6m), narrow runs 0 percent, other commands 0 percent"), "{text}");
    let session = s.session(w).unwrap();
    let request = crate::autopilot::judge_request(&s, &session);
    assert!(request.contains("Bash time in the issue record: commands: check cycles 80 percent"), "{request}");
    complete(&s, i);
    for by in ["kind", "project", "all"] {
        let summary = s.work_summary(&SummaryFilter::default(), by).unwrap();
        assert_eq!(summary.groups[0].broad_cycle_pct.median, 80.0, "{by}");
        let shown = crate::work::summary_text(&summary);
        assert!(shown.contains("share of active time: check cycles 80% (80% to 80%, max 80%)"), "{shown}");
    }
    let kinds = s.work_summary(&SummaryFilter::default(), "kind").unwrap();
    assert_eq!(kinds.groups[0].key, "bug");
}

#[test]
fn an_issue_of_other_commands_shows_no_check_cycles() {
    let (s, p, tree) = rig();
    let i = issue(&s, p, &[], "");
    let w = cycling_session(&s, tree, i, "ssh box journalctl -n 5");
    s.set_status(w, SessionStatus::Idle).unwrap();
    let text = crate::work::issue_text(&s.issue_work(i).unwrap());
    assert!(text.contains("check cycles 0 percent (0 broad runs, 0s)") && text.contains("other commands 80 percent"), "{text}");
}

fn stale_flag(s: &Store, i: Id) -> bool {
    s.db_for_test().query_row("SELECT stale FROM issue_waits WHERE issue_id = ?1", [i], |r| r.get::<_, i64>(0)).unwrap() == 1
}

type Event = (&'static str, fn(&Store, Id, SessionId));

const EVENTS: &[Event] = &[
    ("a work row is inserted", |s, i, _| {
        s.db_for_test().execute("INSERT INTO issue_work (issue_id, session_id, started_at) VALUES (?1, 'late', 9)", [i]).unwrap();
    }),
    ("a work row is updated by usage", |s, _, w| spend(s, w, 10, 0.1)),
    ("a work row is closed", |s, _, w| s.work_close(w, 6_000_000).unwrap()),
    ("a work row is deleted", |s, i, _| {
        s.db_for_test().execute("DELETE FROM issue_work WHERE issue_id = ?1", [i]).unwrap();
    }),
    ("a message is added", |s, _, w| {
        s.add_message(w, &agentbench_core::Entry::user("late")).unwrap();
    }),
    ("a message is edited", |s, _, w| {
        let m = s.messages(w, 0).unwrap()[0].id;
        s.update_message(m, &agentbench_core::Entry::user("edited")).unwrap();
    }),
    ("a message is rewound", |s, _, w| {
        let m = s.messages(w, 0).unwrap()[0].id;
        s.rewind_after(w, m, "x").unwrap();
    }),
    ("a message is deleted", |s, _, w| {
        s.db_for_test().execute("DELETE FROM messages WHERE session_id = ?1", [w]).unwrap();
    }),
    ("a verdict is recorded for the session", |s, _, w| {
        s.add_verdict(w, None, None, "concluded_pass", "r", None, "x", w).unwrap();
    }),
    ("a verdict is recorded for the issue", |s, i, w| {
        s.add_verdict(SessionId(uuid::Uuid::new_v4()), Some(i), None, "needs_followup", "r", None, "x", w).unwrap();
    }),
    ("a verdict is reopened", |s, _, w| {
        s.add_verdict(w, None, None, "concluded_pass", "r", None, "x", w).unwrap();
        s.db_for_test().execute("UPDATE issue_waits SET stale = 0", []).unwrap();
        s.reopen_verdict(w).unwrap();
    }),
    ("a judge request is logged", |s, i, _| {
        s.add_log(&crate::store::NewLogItem { kind: "judge", asker: "x", issue_id: Some(i), question: "q", needs_answer: true, ..Default::default() }).unwrap();
    }),
    ("a judge request is closed", |s, i, _| {
        let id = s.add_log(&crate::store::NewLogItem { kind: "judge", asker: "x", issue_id: Some(i), question: "q", needs_answer: true, ..Default::default() }).unwrap();
        s.db_for_test().execute("UPDATE issue_waits SET stale = 0", []).unwrap();
        s.close_log(id, &crate::store::Closing::new("replied")).unwrap();
    }),
    ("an autopilot line is logged", |s, i, _| s.log_autopilot(None, Some(i), "at the cap").unwrap()),
    ("the issue is queued again", |s, i, _| {
        s.db_for_test().execute("UPDATE issues SET todo_at = todo_at + 1 WHERE id = ?1", [i]).unwrap();
    }),
    ("the record is rewritten by completing again", |s, i, _| s.work_complete_at(i, 7_000_000).unwrap()),
    ("the issue is reopened", |s, i, _| s.work_reopen(i).unwrap()),
];

#[test]
fn every_event_that_changes_what_the_waits_summarise_marks_the_stored_row_stale() {
    for (name, event) in EVENTS {
        let (s, p, tree) = rig();
        let i = issue(&s, p, &[], "");
        let w = worker(&s, tree, i, "worker");
        s.add_message(w, &agentbench_core::Entry::user("first")).unwrap();
        s.add_message(w, &agentbench_core::Entry::Assistant { text: "second".into() }).unwrap();
        complete(&s, i);
        let rows = s.work_rows(i).unwrap();
        s.waits_of_completed(i, &rows, 5_000_000);
        assert!(!stale_flag(&s, i), "{name}: waits were stored fresh");
        event(&s, i, w);
        let rows = s.work_rows(i).unwrap();
        assert!(stale_flag(&s, i), "{name} left the stored waits fresh");
        let recomputed = s.waits_of_completed(i, &rows, 5_000_000);
        assert_eq!(recomputed, s.waits_for(i, &rows, Some(5_000_000), 5_000_000), "{name}");
        assert!(!stale_flag(&s, i), "{name}: recomputing stores a fresh row");
    }
}

#[test]
fn the_samples_are_the_same_bytes_cold_cached_and_after_the_rows_change() {
    let (s, p, tree) = rig();
    let ids = finished(&s, tree, p, 4);
    for (k, i) in ids.iter().enumerate() {
        let w = s.work_rows(*i).unwrap()[0].session_id.parse::<SessionId>().unwrap();
        s.add_message(w, &agentbench_core::Entry::user(format!("ask {k}"))).unwrap();
        s.add_message(w, &agentbench_core::Entry::Assistant { text: "done".into() }).unwrap();
        s.set_status(w, SessionStatus::Idle).unwrap();
    }
    let cached_equals_cold = |s: &Store| {
        let cached = serde_json::to_string(&s.work_samples().unwrap()).unwrap();
        s.db_for_test().execute("UPDATE issue_waits SET stale = 1", []).unwrap();
        let cold = serde_json::to_string(&s.work_samples().unwrap()).unwrap();
        assert_eq!(cached, cold);
        cold
    };
    let first = cached_equals_cold(&s);
    assert_eq!(first, cached_equals_cold(&s));
    let changed = ids[1];
    let w = s.work_rows(changed).unwrap()[0].session_id.parse::<SessionId>().unwrap();
    let late = s.add_message(w, &agentbench_core::Entry::user("a much later ask")).unwrap();
    s.db_for_test().execute("UPDATE messages SET created_at = created_at + 600_000 WHERE id = ?1", [late.id]).unwrap();
    let after = cached_equals_cold(&s);
    assert_ne!(first, after, "the changed rows must show up");
}
