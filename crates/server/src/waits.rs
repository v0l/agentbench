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
        let mut gaps = Vec::new();
        for r in rows {
            let Ok(sid) = r.session_id.parse::<SessionId>() else { return waits };
            let Ok(m) = self.messages(sid, 0) else { return waits };
            if m.is_empty() {
                return waits;
            }
            let end = r.ended_at.unwrap_or(finish).min(finish).max(r.started_at);
            gaps.extend(crate::phases::turn_gaps(&agentbench_core::shown(&m), end));
        }
        let (idle, judge, merge) = work::split_waits(&gaps, &verdicts);
        waits.idle_between_turns_ms = Some(idle);
        waits.judge_wait_ms = Some(judge);
        waits.merge_wait_ms = Some(merge);
        waits
    }

    pub fn work_store_waits(&self, issue: Id, w: &Waits) -> Result<()> {
        self.db().execute(
            "INSERT INTO issue_waits (issue_id, queued_ms, queued_reason, idle_ms, judge_ms, merge_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(issue_id) DO UPDATE SET queued_ms = excluded.queued_ms, queued_reason = excluded.queued_reason,
             idle_ms = excluded.idle_ms, judge_ms = excluded.judge_ms, merge_ms = excluded.merge_ms",
            params![issue, w.queued_ms, w.queued_reason, w.idle_between_turns_ms, w.judge_wait_ms, w.merge_wait_ms],
        )?;
        Ok(())
    }

    pub fn stored_waits(&self, issue: Id) -> Waits {
        self.db()
            .query_row("SELECT queued_ms, queued_reason, idle_ms, judge_ms, merge_ms FROM issue_waits WHERE issue_id = ?1", [issue], |r| {
                Ok(Waits { queued_ms: r.get(0)?, queued_reason: r.get(1)?, idle_between_turns_ms: r.get(2)?, judge_wait_ms: r.get(3)?, merge_wait_ms: r.get(4)? })
            })
            .unwrap_or_default()
    }

    pub fn waits_for(&self, issue: Id, rows: &[WorkRow], completed: Option<i64>, now: i64) -> Waits {
        let computed = self.compute_waits(issue, rows, completed, now);
        if computed.idle_between_turns_ms.is_some() {
            return computed;
        }
        let stored = self.stored_waits(issue);
        let reason = if computed.queued_reason.is_empty() { stored.queued_reason.clone() } else { computed.queued_reason.clone() };
        Waits { queued_ms: computed.queued_ms.or(stored.queued_ms), queued_reason: reason, ..stored }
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
                self.work_store_waits(id, &waits)?;
            } else {
                unknown += 1;
                let mut stored = self.stored_waits(id);
                if stored.queued_ms.is_none() {
                    stored.queued_ms = waits.queued_ms;
                    stored.queued_reason = waits.queued_reason;
                    self.work_store_waits(id, &stored)?;
                }
            }
        }
        Ok((known, unknown))
    }
}
