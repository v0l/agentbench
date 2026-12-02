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
