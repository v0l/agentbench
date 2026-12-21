use crate::store::{Result, Store};
use agentbench_core::work::{self, WorkRow, Waits};
use agentbench_core::{Id, SessionId};
use rusqlite::params;

pub fn reason_of(line: &str) -> Option<&'static str> {
    if line.contains("quota") {
        Some("quota")
    } else if line.contains("waiting on #") {
        Some("dependency")
    } else if line.contains("pressure") {
        Some("memory pressure")
    } else if line.contains("worker cap") || line.contains("at the cap") {
        Some("cap")
    } else {
        None
    }
}

impl Store {
    fn queued_reason(&self, issue: Id, from: i64, to: i64) -> String {
        let lines: Vec<String> = {
            let db = self.db();
            let Ok(mut stmt) = db.prepare("SELECT text FROM autopilot_log WHERE issue_id = ?1 AND created_at >= ?2 AND created_at <= ?3 ORDER BY id DESC") else {
                return String::new();
            };
            let Ok(found) = stmt.query_map(params![issue, from, to], |r| r.get::<_, String>(0)) else { return String::new() };
            found.filter_map(|r| r.ok()).collect()
        };
        lines.iter().find_map(|l| reason_of(l)).unwrap_or_default().to_string()
    }

    fn ledger_waits(&self, issue: Id, completed: Option<i64>) -> Option<(i64, i64, Option<i64>)> {
        let db = self.db();
        let judged: (i64, i64) = db
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(MAX(closed_at - arrived_at, 0)), 0) FROM supervisor_log
                 WHERE kind = 'judge' AND issue_id = ?1 AND closed_at IS NOT NULL AND action != 'stale'",
                [issue],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        let pass: Option<i64> = db
            .query_row(
                "SELECT MAX(created_at) FROM verdicts WHERE verdict = 'concluded_pass' AND (issue = ?1 OR session IN (SELECT session_id FROM issue_work WHERE issue_id = ?1))",
                [issue],
                |r| r.get(0),
            )
            .ok()?;
        if judged.0 == 0 && pass.is_none() {
            return None;
        }
        let merge = match (pass, completed) {
            (Some(v), Some(c)) => (c - v).max(0),
            _ => 0,
        };
        Some((judged.1, merge, pass))
    }

    pub fn compute_waits(&self, issue: Id, rows: &[WorkRow], completed: Option<i64>, now: i64) -> Waits {
        let mut waits = Waits::default();
        let todo_at: i64 = self.db().query_row("SELECT todo_at FROM issues WHERE id = ?1", [issue], |r| r.get(0)).unwrap_or(0);
        if let Some(first) = rows.iter().map(|r| r.started_at).min()
            && todo_at > 0
            && first >= todo_at
        {
            waits.queued_ms = Some(first - todo_at);
            waits.queued_reason = self.queued_reason(issue, todo_at, first);
        }
        let verdicts: Vec<(i64, bool)> = {
            let db = self.db();
            let Ok(mut stmt) = db.prepare(
                "SELECT created_at, verdict FROM verdicts WHERE issue = ?1 OR session IN (SELECT session_id FROM issue_work WHERE issue_id = ?1)",
            ) else {
                return waits;
            };
            let Ok(found) = stmt.query_map([issue], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)? == "concluded_pass"))) else { return waits };
            found.filter_map(|r| r.ok()).collect()
        };
        let finish = completed.unwrap_or(now);
        let mut window_end = finish;
        if let Some((judge, merge, pass)) = self.ledger_waits(issue, completed) {
            waits.judge_wait_ms = Some(judge);
            waits.merge_wait_ms = Some(merge);
            if let (Some(p), Some(_)) = (pass, completed) {
                window_end = window_end.min(p);
            }
        }
        if let Some(first) = rows.iter().map(|r| r.started_at).min() {
            waits.no_session_ms = Some(((window_end - first).max(0) - work::lifespan_union(rows, window_end)).max(0));
        }
        let mut gaps = Vec::new();
        if rows.is_empty() {
            return waits;
        }
        let derived_idle = (work::lifespan_union(rows, window_end) - work::busy_union(rows, window_end) - waits.judge_wait_ms.unwrap_or(0)).max(0);
        for r in rows {
            let from_messages = r.session_id.parse::<SessionId>().ok().and_then(|sid| self.messages(sid, 0).ok()).filter(|m| !m.is_empty());
            let Some(m) = from_messages else {
                waits.idle_between_turns_ms = Some(derived_idle);
                return waits;
            };
            let end = r.ended_at.unwrap_or(finish).min(finish).max(r.started_at);
            gaps.extend(crate::phases::turn_gaps(&agentbench_core::shown(&m), end));
        }
        let (idle, judge, merge) = work::split_waits(&gaps, &verdicts);
        waits.idle_between_turns_ms = Some(idle);
        waits.judge_wait_ms = Some(judge);
        waits.merge_wait_ms = Some(merge);
        waits
    }

    pub fn waits_of_completed(&self, issue: Id, rows: &[WorkRow], completed: i64) -> Waits {
        let fresh: bool = self.db().query_row("SELECT stale = 0 FROM issue_waits WHERE issue_id = ?1", [issue], |r| r.get(0)).unwrap_or(false);
        if fresh {
            return self.stored_waits(issue);
        }
        let waits = self.waits_for(issue, rows, Some(completed), completed);
        let _ = self.work_store_waits(issue, &waits);
        waits
    }

    pub fn work_store_waits(&self, issue: Id, w: &Waits) -> Result<()> {
        self.db().execute(
            "INSERT INTO issue_waits (issue_id, queued_ms, queued_reason, idle_ms, judge_ms, merge_ms, nosession_ms, stale) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)
             ON CONFLICT(issue_id) DO UPDATE SET queued_ms = excluded.queued_ms, queued_reason = excluded.queued_reason,
             idle_ms = excluded.idle_ms, judge_ms = excluded.judge_ms, merge_ms = excluded.merge_ms, nosession_ms = excluded.nosession_ms, stale = 0",
            params![issue, w.queued_ms, w.queued_reason, w.idle_between_turns_ms, w.judge_wait_ms, w.merge_wait_ms, w.no_session_ms],
        )?;
        Ok(())
    }

    pub fn stored_waits(&self, issue: Id) -> Waits {
        self.db()
            .query_row("SELECT queued_ms, queued_reason, idle_ms, judge_ms, merge_ms, nosession_ms FROM issue_waits WHERE issue_id = ?1", [issue], |r| {
                Ok(Waits { queued_ms: r.get(0)?, queued_reason: r.get(1)?, idle_between_turns_ms: r.get(2)?, judge_wait_ms: r.get(3)?, merge_wait_ms: r.get(4)?, no_session_ms: r.get(5)? })
            })
            .unwrap_or_default()
    }

    pub fn waits_for(&self, issue: Id, rows: &[WorkRow], completed: Option<i64>, now: i64) -> Waits {
        let computed = self.compute_waits(issue, rows, completed, now);
        let stored = self.stored_waits(issue);
        let reason = if computed.queued_reason.is_empty() { stored.queued_reason.clone() } else { computed.queued_reason.clone() };
        Waits {
            queued_ms: computed.queued_ms.or(stored.queued_ms),
            queued_reason: reason,
            idle_between_turns_ms: computed.idle_between_turns_ms.or(stored.idle_between_turns_ms),
            judge_wait_ms: computed.judge_wait_ms.or(stored.judge_wait_ms),
            merge_wait_ms: computed.merge_wait_ms.or(stored.merge_wait_ms),
            no_session_ms: computed.no_session_ms.or(stored.no_session_ms),
        }
    }

    pub fn work_recompute_waits(&self) -> Result<(usize, usize)> {
        let ids: Vec<(Id, i64)> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT issue_id, completed_at FROM issue_record ORDER BY issue_id")?;
            let found = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            found.collect::<rusqlite::Result<_>>()?
        };
        let (mut known, mut unknown) = (0, 0);
        for (id, at) in ids {
            let rows = self.work_rows(id)?;
            let waits = self.compute_waits(id, &rows, Some(at), at);
            if waits.idle_between_turns_ms.is_some() {
                known += 1;
            } else {
                unknown += 1;
            }
            if waits.idle_between_turns_ms.is_some() || waits.judge_wait_ms.is_some() || waits.queued_ms.is_some() || waits.no_session_ms.is_some() {
                self.work_store_waits(id, &waits)?;
            }
        }
        Ok((known, unknown))
    }
}
