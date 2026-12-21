use crate::store::{Result, Store, now};
use agentbench_core::work::{
    self, BackfillReport, DiffFacts, Estimate, EstimateQuery, IssueFacts, IssueWork, Phases, Sample, WorkRow, WorkSummary,
};
use agentbench_core::{Entry, Id, Issue, IssueState, Session, SessionId, SessionStatus};
use rusqlite::{OptionalExtension, params};

pub const BACKFILL_SETTING: &str = "issue_work_backfill";

#[derive(Clone, Debug, Default)]
pub struct SummaryFilter {
    pub project: Option<Id>,
    pub label: Option<String>,
    pub model: Option<String>,
    pub since: Option<i64>,
    pub goal: Option<String>,
}

fn row_of(r: &rusqlite::Row) -> rusqlite::Result<WorkRow> {
    Ok(WorkRow {
        session_id: r.get("session_id")?,
        started_at: r.get("started_at")?,
        ended_at: r.get("ended_at")?,
        model: r.get("model")?,
        input_tokens: r.get::<_, i64>("input_tokens")? as u64,
        output_tokens: r.get::<_, i64>("output_tokens")? as u64,
        cache_read_tokens: r.get::<_, i64>("cache_read_tokens")? as u64,
        cache_write_tokens: r.get::<_, i64>("cache_write_tokens")? as u64,
        cost_usd: r.get("cost_usd")?,
        turns: r.get::<_, i64>("turns")? as u64,
        quota_units: r.get("quota_units")?,
        outcome: r.get("outcome")?,
        active_ms: r.get("active_ms")?,
        phases: Phases {
            planning_ms: r.get("planning_ms")?,
            working_ms: r.get("working_ms")?,
            tools: serde_json::from_str(&r.get::<_, String>("tools")?).unwrap_or_default(),
            review_wait_ms: r.get("review_wait_ms")?,
            provider_wait_ms: r.get("provider_wait_ms")?,
            harness_wait_ms: r.get("harness_wait_ms")?,
            first_edit_at: r.get("first_edit_at")?,
        },
    })
}

fn dominant_model(rows: &[WorkRow]) -> String {
    rows.iter()
        .filter(|r| !r.model.is_empty())
        .fold(None::<&WorkRow>, |best, r| match best {
            Some(b) if b.cost_usd >= r.cost_usd => Some(b),
            _ => Some(r),
        })
        .map(|r| r.model.clone())
        .unwrap_or_default()
}

impl Store {
    pub fn work_sync_at(&self, id: SessionId, now: i64) -> Result<()> {
        let Ok(session) = self.session(id) else { return Ok(()) };
        let Some(issue) = session.issue_id else { return Ok(()) };
        let phases = self.messages(id, 0).ok().filter(|m| !m.is_empty()).filter(|_| session.status != SessionStatus::Running).map(|m| crate::phases::phase_times_with(&agentbench_core::shown(&m), now, crate::phases::command_limits(self)));
        let db = self.db();
        db.execute(
            "INSERT OR IGNORE INTO issue_work (issue_id, session_id, started_at) VALUES (?1, ?2, ?3)",
            params![issue, id, session.created_at],
        )?;
        let (since, active, outcome): (Option<i64>, i64, String) = db.query_row(
            "SELECT running_since, active_ms, outcome FROM issue_work WHERE issue_id = ?1 AND session_id = ?2",
            params![issue, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let running = session.status == SessionStatus::Running;
        let (since, active) = match since {
            Some(s) if !running => (None, active + (now - s).max(0)),
            None if running => (Some(now), active),
            other => (other, active),
        };
        let reopened = matches!(outcome.as_str(), "stopped" | "failed");
        let (outcome, ended) = match session.status {
            SessionStatus::Stopped if outcome == work::OUTCOME_OPEN => ("stopped".to_string(), Some(now)),
            SessionStatus::Failed if outcome == work::OUTCOME_OPEN => ("failed".to_string(), Some(now)),
            SessionStatus::Running | SessionStatus::Idle | SessionStatus::Waiting if reopened => (work::OUTCOME_OPEN.to_string(), None),
            _ => (outcome, db.query_row(
                "SELECT ended_at FROM issue_work WHERE issue_id = ?1 AND session_id = ?2",
                params![issue, id],
                |r| r.get::<_, Option<i64>>(0),
            )?),
        };
        let u = &session.usage;
        let model = if u.model.is_empty() { session.model.clone().unwrap_or_default() } else { u.model.clone() };
        db.execute(
            "UPDATE issue_work SET model = ?3, input_tokens = ?4, output_tokens = ?5, cache_read_tokens = ?6,
             cache_write_tokens = ?7, cost_usd = ?8, turns = ?9, active_ms = ?10, running_since = ?11,
             outcome = ?12, ended_at = ?13 WHERE issue_id = ?1 AND session_id = ?2",
            params![
                issue,
                id,
                model,
                u.input_tokens as i64,
                u.output_tokens as i64,
                u.cache_read_tokens as i64,
                u.cache_write_tokens as i64,
                u.cost_usd,
                u.turns as i64,
                active,
                since,
                outcome,
                ended
            ],
        )?;
        if let Some(p) = phases {
            db.execute(
                "UPDATE issue_work SET planning_ms = ?3, working_ms = ?4, tools = ?5, review_wait_ms = ?6,
                 provider_wait_ms = ?7, harness_wait_ms = ?8, first_edit_at = ?9 WHERE issue_id = ?1 AND session_id = ?2",
                params![
                    issue,
                    id,
                    p.planning_ms,
                    p.working_ms,
                    serde_json::to_string(&p.tools).unwrap_or_else(|_| "{}".into()),
                    p.review_wait_ms,
                    p.provider_wait_ms,
                    p.harness_wait_ms,
                    p.first_edit_at
                ],
            )?;
        }
        Ok(())
    }

    pub fn work_sync(&self, id: SessionId) {
        let _ = self.work_sync_at(id, now());
    }

    pub fn work_end_at(&self, id: SessionId, outcome: &str, now: i64) -> Result<()> {
        self.work_sync_at(id, now)?;
        let db = self.db();
        db.execute(
            "UPDATE issue_work SET outcome = ?2, ended_at = COALESCE(ended_at, ?3),
             active_ms = active_ms + CASE WHEN running_since IS NULL THEN 0 ELSE MAX(?3 - running_since, 0) END,
             running_since = NULL
             WHERE session_id = ?1 AND outcome IN ('open', 'stopped', 'failed')",
            params![id, outcome, now],
        )?;
        Ok(())
    }

    pub fn work_end(&self, id: SessionId, outcome: &str) {
        let _ = self.work_end_at(id, outcome, now());
    }

    pub fn work_close(&self, id: SessionId, now: i64) -> Result<()> {
        self.work_end_at(id, "closed", now)
    }

    pub fn work_rows(&self, issue: Id) -> Result<Vec<WorkRow>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT * FROM issue_work WHERE issue_id = ?1 ORDER BY started_at, rowid")?;
        let rows = stmt.query_map([issue], row_of)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn judge_rounds(&self, issue: Id) -> Result<usize> {
        let n: i64 = self.db().query_row(
            "SELECT COUNT(*) FROM verdicts WHERE verdict = 'needs_followup'
             AND (issue = ?1 OR session IN (SELECT session_id FROM issue_work WHERE issue_id = ?1))",
            [issue],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    pub fn work_record_diff(&self, issue: Id, facts: &DiffFacts) -> Result<()> {
        self.db().execute(
            "INSERT INTO issue_diff (issue_id, lines_added, lines_removed, files_touched, tests_added)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(issue_id) DO UPDATE SET lines_added = excluded.lines_added,
             lines_removed = excluded.lines_removed, files_touched = excluded.files_touched,
             tests_added = excluded.tests_added",
            params![issue, facts.lines_added as i64, facts.lines_removed as i64, facts.files_touched as i64, facts.tests_added as i64],
        )?;
        Ok(())
    }

    fn diff_of(&self, issue: Id) -> Result<Option<DiffFacts>> {
        Ok(self
            .db()
            .query_row(
                "SELECT lines_added, lines_removed, files_touched, tests_added FROM issue_diff WHERE issue_id = ?1",
                [issue],
                |r| {
                    Ok(DiffFacts {
                        lines_added: r.get::<_, i64>(0)? as u64,
                        lines_removed: r.get::<_, i64>(1)? as u64,
                        files_touched: r.get::<_, i64>(2)? as u64,
                        tests_added: r.get::<_, i64>(3)? as u64,
                    })
                },
            )
            .optional()?)
    }

    fn facts_of(&self, issue: &Issue, completed_at: i64) -> IssueFacts {
        let level = issue.model_level.map(|l| l.as_str().to_string());
        IssueFacts {
            project_id: issue.project_id,
            labels: issue.labels.clone(),
            priority: issue.priority,
            goal: issue.goal.clone(),
            model_level: level,
            body_len: issue.body.chars().count(),
            steps: work::acceptance_steps(&issue.body),
            kind: work::kind_of(&issue.labels, &issue.title).into(),
            completed_at,
            ..Default::default()
        }
    }

    pub fn work_complete_at(&self, issue: Id, now: i64) -> Result<()> {
        let it = self.issue(issue)?;
        let sessions: Vec<SessionId> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT session_id FROM issue_work WHERE issue_id = ?1 ORDER BY started_at, rowid")?;
            let rows = stmt.query_map([issue], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for s in &sessions {
            self.work_end_at(*s, "closed", now)?;
        }
        if let Some(last) = sessions.last() {
            self.db().execute(
                "UPDATE issue_work SET outcome = 'merged' WHERE issue_id = ?1 AND session_id = ?2 AND outcome IN ('open', 'stopped', 'failed', 'closed')",
                params![issue, last],
            )?;
        }
        let facts = serde_json::to_string(&self.facts_of(&it, now)).unwrap_or_else(|_| "{}".into());
        let rounds = self.judge_rounds(issue)? as i64;
        self.db().execute(
            "INSERT INTO issue_record (issue_id, project_id, completed_at, judge_rounds, facts) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(issue_id) DO UPDATE SET project_id = excluded.project_id, completed_at = excluded.completed_at,
             judge_rounds = excluded.judge_rounds, facts = excluded.facts",
            params![issue, it.project_id, now, rounds, facts],
        )?;
        self.db().execute("DELETE FROM issue_waits WHERE issue_id = ?1", [issue])?;
        Ok(())
    }

    pub fn work_reopen(&self, issue: Id) -> Result<()> {
        self.db().execute("DELETE FROM issue_record WHERE issue_id = ?1", [issue])?;
        self.db().execute("DELETE FROM issue_waits WHERE issue_id = ?1", [issue])?;
        Ok(())
    }

    fn record_of(&self, issue: Id) -> Result<Option<(i64, i64, IssueFacts)>> {
        let found: Option<(i64, i64, String)> = self
            .db()
            .query_row(
                "SELECT completed_at, judge_rounds, facts FROM issue_record WHERE issue_id = ?1",
                [issue],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((at, rounds, facts)) = found else { return Ok(None) };
        let mut facts: IssueFacts = serde_json::from_str(&facts).unwrap_or_default();
        if let Some(d) = self.diff_of(issue)? {
            facts.lines_added = d.lines_added;
            facts.lines_removed = d.lines_removed;
            facts.files_touched = d.files_touched;
            facts.tests_added = d.tests_added;
            facts.has_diff = true;
        }
        Ok(Some((at, rounds, facts)))
    }

    pub fn work_samples(&self) -> Result<Vec<Sample>> {
        let ids: Vec<Id> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT issue_id FROM issue_record ORDER BY issue_id")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let titles: std::collections::HashMap<Id, String> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT id, title FROM issues")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::new();
        let started = std::time::Instant::now();
        let mut phase = [std::time::Duration::ZERO; 4];
        for id in ids {
            let t0 = std::time::Instant::now();
            let Some((at, rounds, facts)) = self.record_of(id)? else { continue };
            let t1 = std::time::Instant::now();
            let rows = self.work_rows(id)?;
            let t2 = std::time::Instant::now();
            let t = work::totals(&rows);
            let mut times = work::times(&rows, rounds as usize, Some(at), at);
            let waits = self.waits_of_completed(id, &rows, at);
            let t3 = std::time::Instant::now();
            work::explain(&mut times, waits);
            let (broad, narrow, other) = agentbench_core::commands::shares(&times.phases.tools).map_or((0.0, 0.0, 0.0), |(a, b, c)| (a as f64, b as f64, c as f64));
            let title = titles.get(&id).cloned().unwrap_or_default();
            let model = dominant_model(&rows);
            out.push(Sample {
                level: self.level_of(&facts, &model),
                lines_added: facts.lines_added,
                files_touched: facts.files_touched,
                kind: work::kind_of(&facts.labels, &title).to_string(),
                broad_cycle_pct: broad,
                narrow_pct: narrow,
                other_pct: other,
                issue_id: id,
                project_id: facts.project_id,
                labels: facts.labels.clone(),
                goal: facts.goal.clone(),
                model,
                body_len: facts.body_len,
                diff_size: facts.has_diff.then_some(facts.lines_added + facts.lines_removed),
                active_ms: times.active_ms,
                elapsed_ms: times.elapsed_ms,
                input_tokens: t.input_tokens,
                output_tokens: t.output_tokens,
                cost_usd: t.cost_usd,
                judge_rounds: rounds as usize,
                completed_at: at,
                provider_wait_ms: times.phases.provider_wait_ms,
                harness_wait_ms: times.phases.harness_wait_ms,
                waits: times.waits.clone(),
                unattributed_ms: times.unattributed_ms,
                flag: times.flag.clone(),
            });
            phase[0] += t1 - t0;
            phase[1] += t2 - t1;
            phase[2] += t3 - t2;
            phase[3] += t3.elapsed();
        }
        tracing::info!(
            samples = out.len(),
            record_ms = phase[0].as_millis() as u64,
            rows_ms = phase[1].as_millis() as u64,
            waits_ms = phase[2].as_millis() as u64,
            rest_ms = phase[3].as_millis() as u64,
            total_ms = started.elapsed().as_millis() as u64,
            "work samples built"
        );
        Ok(out)
    }

    fn level_of(&self, facts: &IssueFacts, model: &str) -> String {
        if let Some(l) = facts.model_level.as_deref().and_then(agentbench_core::ModelLevel::parse) {
            return l.as_str().into();
        }
        let table: Option<crate::agent::native::Model> = self.setting("model").ok().flatten().and_then(|t| serde_json::from_str(&t).ok());
        let Some(table) = table else { return String::new() };
        let named = |l: &crate::agent::native::Level| !l.model.is_empty() && l.model == model;
        if named(&table.high) {
            "high".into()
        } else if named(&table.medium) {
            "med".into()
        } else if named(&table.low) {
            "low".into()
        } else {
            String::new()
        }
    }

    pub fn work_summary(&self, filter: &SummaryFilter, by: &str) -> Result<WorkSummary> {
        let label = filter.label.as_deref().map(str::to_ascii_lowercase);
        let samples: Vec<Sample> = self
            .work_samples()?
            .into_iter()
            .filter(|s| filter.project.is_none_or(|p| s.project_id == p))
            .filter(|s| label.as_ref().is_none_or(|l| s.labels.iter().any(|x| x.eq_ignore_ascii_case(l))))
            .filter(|s| filter.model.as_ref().is_none_or(|m| s.model.eq_ignore_ascii_case(m)))
            .filter(|s| filter.since.is_none_or(|t| s.completed_at >= t))
            .filter(|s| filter.goal.as_ref().is_none_or(|g| s.goal.as_deref() == Some(g.as_str())))
            .collect();
        Ok(work::summarise(&samples, by))
    }

    pub fn work_estimate(&self, query: &EstimateQuery) -> Result<Estimate> {
        Ok(work::estimate(&self.work_samples()?, query))
    }

    pub fn work_query_for(&self, issue: &Issue) -> EstimateQuery {
        EstimateQuery {
            project_id: issue.project_id,
            labels: issue.labels.clone(),
            model: None,
            body_len: issue.body.chars().count(),
            diff_size: None,
            exclude: Some(issue.id),
        }
    }

    pub fn issue_work_at(&self, id: Id, now: i64) -> Result<IssueWork> {
        let issue = self.issue(id)?;
        let rows = self.work_rows(id)?;
        let record = self.record_of(id)?;
        let rounds = match &record {
            Some((_, r, _)) => *r as usize,
            None => self.judge_rounds(id)?,
        };
        let completed = record.as_ref().map(|(at, _, _)| *at);
        let mut rows_now = rows.clone();
        for r in rows_now.iter_mut() {
            r.active_ms += self.running_extra(id, &r.session_id, now);
            if r.outcome == work::OUTCOME_OPEN
                && let Ok(sid) = r.session_id.parse::<SessionId>()
                && let Ok(m) = self.messages(sid, 0)
                && !m.is_empty()
            {
                r.phases = crate::phases::phase_times_with(&agentbench_core::shown(&m), now, crate::phases::command_limits(self));
            }
        }
        let estimate = self.work_estimate(&self.work_query_for(&issue))?;
        let mut times = work::times(&rows_now, rounds, completed, now);
        let waits = self.waits_for(id, &rows_now, completed, now);
        work::explain(&mut times, waits);
        times.slow_planning = work::slow_planning(times.phases.planning_ms, &self.planning_history(issue.project_id, id)?);
        Ok(IssueWork {
            issue_id: id,
            totals: work::totals(&rows),
            times,
            facts: record.map(|(_, _, f)| f),
            estimate: Some(estimate),
            rows: rows_now,
        })
    }

    pub fn planning_history(&self, project: Id, exclude: Id) -> Result<Vec<i64>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT SUM(w.planning_ms) FROM issue_work w JOIN issue_record r ON r.issue_id = w.issue_id
             WHERE r.project_id = ?1 AND r.issue_id != ?2 GROUP BY r.issue_id HAVING SUM(w.planning_ms) > 0
             ORDER BY r.completed_at DESC LIMIT 50",
        )?;
        let rows = stmt.query_map(params![project, exclude], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn running_extra(&self, issue: Id, session: &str, now: i64) -> i64 {
        self.db()
            .query_row(
                "SELECT running_since FROM issue_work WHERE issue_id = ?1 AND session_id = ?2",
                params![issue, session],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
            .map(|s| (now - s).max(0))
            .unwrap_or(0)
    }

    pub fn issue_work(&self, id: Id) -> Result<IssueWork> {
        self.issue_work_at(id, now())
    }

    pub fn work_store_phases(&self, issue: Id, session: SessionId, p: &Phases) -> Result<()> {
        self.db().execute(
            "UPDATE issue_work SET planning_ms = ?3, working_ms = ?4, tools = ?5, review_wait_ms = ?6,
             provider_wait_ms = ?7, harness_wait_ms = ?8, first_edit_at = ?9 WHERE issue_id = ?1 AND session_id = ?2",
            params![
                issue,
                session,
                p.planning_ms,
                p.working_ms,
                serde_json::to_string(&p.tools).unwrap_or_else(|_| "{}".into()),
                p.review_wait_ms,
                p.provider_wait_ms,
                p.harness_wait_ms,
                p.first_edit_at
            ],
        )?;
        Ok(())
    }

    pub fn work_recompute(&self, all: bool) -> Result<(usize, usize)> {
        let rows: Vec<(Id, SessionId, i64)> = {
            let db = self.db();
            let sql = if all {
                "SELECT issue_id, session_id, planning_ms + working_ms + review_wait_ms + provider_wait_ms FROM issue_work"
            } else {
                "SELECT issue_id, session_id, planning_ms + working_ms + review_wait_ms + provider_wait_ms FROM issue_work
                 WHERE planning_ms + working_ms + review_wait_ms + provider_wait_ms = 0"
            };
            let mut stmt = db.prepare(sql)?;
            let found = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            found.collect::<rusqlite::Result<_>>()?
        };
        let (mut done, mut gone) = (0, 0);
        for (issue, session, _) in rows {
            let m = self.messages(session, 0).unwrap_or_default();
            if m.is_empty() {
                gone += 1;
                continue;
            }
            let at = m.last().map_or(0, |l| l.created_at);
            let p = crate::phases::phase_times_with(&agentbench_core::shown(&m), at, crate::phases::command_limits(self));
            self.work_store_phases(issue, session, &p)?;
            done += 1;
        }
        Ok((done, gone))
    }

    pub fn work_backfilled(&self) -> Result<Option<BackfillReport>> {
        Ok(self.setting(BACKFILL_SETTING)?.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn work_backfill(&self) -> Result<BackfillReport> {
        let issues: Vec<Issue> = self.issues()?.into_iter().filter(|i| i.state == IssueState::Done).collect();
        let sessions = self.sessions()?;
        let order: std::collections::HashMap<SessionId, usize> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT id FROM sessions ORDER BY created_at, rowid")?;
            let ids: Vec<SessionId> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            ids.into_iter().enumerate().map(|(n, id)| (id, n)).collect()
        };
        let mut report = BackfillReport::default();
        for issue in issues {
            let mut mine: Vec<&Session> = sessions.iter().filter(|s| s.issue_id == Some(issue.id)).collect();
            mine.sort_by_key(|s| order.get(&s.id).copied());
            if mine.is_empty() {
                continue;
            }
            report.issues += 1;
            let completed = issue.updated_at;
            for (i, s) in mine.iter().enumerate() {
                let outcome = match mine.get(i + 1) {
                    None => "merged",
                    Some(next) if next.title.starts_with("takeover") => "takeover",
                    Some(_) => match s.status {
                        SessionStatus::Failed => "failed",
                        SessionStatus::Stopped => "stopped",
                        _ => "closed",
                    },
                };
                let u = &s.usage;
                if u.turns == 0 && u.cost_usd == 0.0 && u.input_tokens == 0 && u.output_tokens == 0 {
                    report.lacked_usage += 1;
                }
                report.sessions += 1;
                let active = self.active_from_messages(s.id)?;
                let model = if u.model.is_empty() { s.model.clone().unwrap_or_default() } else { u.model.clone() };
                let ended = if i + 1 == mine.len() { completed.max(s.updated_at) } else { s.updated_at };
                self.db().execute(
                    "INSERT OR IGNORE INTO issue_work (issue_id, session_id, started_at, ended_at, model, input_tokens,
                     output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, turns, outcome, active_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        issue.id,
                        s.id,
                        s.created_at,
                        ended,
                        model,
                        u.input_tokens as i64,
                        u.output_tokens as i64,
                        u.cache_read_tokens as i64,
                        u.cache_write_tokens as i64,
                        u.cost_usd,
                        u.turns as i64,
                        outcome,
                        active
                    ],
                )?;
            }
            let facts = serde_json::to_string(&self.facts_of(&issue, completed)).unwrap_or_else(|_| "{}".into());
            let rounds = self.judge_rounds(issue.id)? as i64;
            self.db().execute(
                "INSERT OR IGNORE INTO issue_record (issue_id, project_id, completed_at, judge_rounds, facts)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![issue.id, issue.project_id, completed, rounds, facts],
            )?;
        }
        self.set_setting(BACKFILL_SETTING, &serde_json::to_string(&report).unwrap_or_default())?;
        Ok(report)
    }

    fn active_from_messages(&self, session: SessionId) -> Result<i64> {
        let rows: Vec<(String, i64)> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT entry, created_at FROM messages WHERE session_id = ?1 ORDER BY id")?;
            let rows = stmt.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut total = 0;
        let mut start: Option<i64> = None;
        let mut last = 0;
        for (entry, at) in rows {
            let user = serde_json::from_str::<Entry>(&entry).is_ok_and(|e| matches!(e, Entry::User { .. }));
            if user {
                if let Some(s) = start {
                    total += (last - s).max(0);
                }
                start = Some(at);
            }
            last = at;
        }
        if let Some(s) = start {
            total += (last - s).max(0);
        }
        Ok(total)
    }
}

pub fn diff_since_base(dir: &std::path::Path, base: &str, tip: &str) -> Option<DiffFacts> {
    let patch = crate::git::diff_patch(dir, base, tip).ok()?;
    Some(work::diff_facts(&patch))
}

pub fn note_estimate(store: &Store, issue: &Issue) {
    if issue.body.trim().is_empty() || issue.goal.is_none() {
        return;
    }
    let started = std::time::Instant::now();
    let Ok(estimate) = store.work_estimate(&store.work_query_for(issue)) else { return };
    let body = format!("Estimate from the record: {}", work::estimate_text(&estimate));
    let _ = store.add_comment(issue.id, &agentbench_core::NewComment { author: Some("estimate".into()), body });
    tracing::info!(issue = issue.id, estimate_ms = started.elapsed().as_millis() as u64, "estimate comment written");
}

pub fn note_estimate_later(store: &Store, issue: &Issue) {
    if issue.body.trim().is_empty() || issue.goal.is_none() {
        return;
    }
    let (store, issue) = (store.clone(), issue.clone());
    std::thread::spawn(move || note_estimate(&store, &issue));
}

pub fn parse_since(text: &str, now: i64) -> Option<i64> {
    agentbench_core::supervisor_log::parse_since(text, now)
}

fn cell(s: &work::Spread, f: fn(f64) -> String) -> String {
    format!("{} ({} to {}, max {})", f(s.median), f(s.p25), f(s.p75), f(s.max))
}

fn tokens(n: f64) -> String {
    if n >= 1_000_000.0 { format!("{:.1}M", n / 1_000_000.0) } else if n >= 1000.0 { format!("{:.0}k", n / 1000.0) } else { format!("{n:.0}") }
}

pub fn summary_text(s: &WorkSummary) -> String {
    if s.groups.is_empty() {
        return "no completed issues match".into();
    }
    let mut out = String::new();
    for g in &s.groups {
        out.push_str(&format!(
            "{} ({} issues)\n  elapsed {}\n  active {}\n  tokens in {}\n  tokens out {}\n  cost {}\n  judge rounds {}\n  first pass clean {:.0}%\n  share of active time: check cycles {}, narrow runs {}, other commands {}\n",
            g.key,
            g.count,
            cell(&g.elapsed_ms, work::fmt_ms),
            cell(&g.active_ms, work::fmt_ms),
            cell(&g.input_tokens, tokens),
            cell(&g.output_tokens, tokens),
            cell(&g.cost_usd, |c| format!("${c:.2}")),
            cell(&g.judge_rounds, |r| format!("{r:.0}")),
            g.first_pass_pct,
            cell(&g.broad_cycle_pct, |p| format!("{p:.0}%")),
            cell(&g.narrow_pct, |p| format!("{p:.0}%")),
            cell(&g.other_pct, |p| format!("{p:.0}%")),
        ));
    }
    out.push_str("Each figure is the median, then the 25 to 75 percent range and the max.\n");
    if s.by == "model" {
        out.push_str(&work::cuts_text(&s.cuts));
        out.push('\n');
    }
    out.push_str(work::phase_table(&s.phases).trim_end());
    out
}

pub fn wait_lines(t: &agentbench_core::work::WorkTimes) -> String {
    let m = |v: Option<i64>| v.map_or_else(|| "unknown".to_string(), |v| work::fmt_ms(v as f64));
    let w = &t.waits;
    let reason = if w.queued_reason.is_empty() { String::new() } else { format!(" ({})", w.queued_reason) };
    let mut out = format!(
        "time: elapsed {}, active {}, provider wait {}, harness wait {}, idle between turns {}, judge wait {}, merge wait {}, unattributed {}; queued before the first session {}{}\n",
        work::fmt_ms(t.elapsed_ms as f64),
        work::fmt_ms(t.active_ms as f64),
        work::fmt_ms(t.phases.provider_wait_ms as f64),
        work::fmt_ms(t.phases.harness_wait_ms as f64),
        m(w.idle_between_turns_ms),
        m(w.judge_wait_ms),
        m(w.merge_wait_ms),
        m(t.unattributed_ms),
        m(w.queued_ms),
        reason,
    );
    if let Some(f) = &t.flag {
        out.push_str(&format!("not trusted: {f}\n"));
    }
    out
}

pub fn issue_text(w: &IssueWork) -> String {
    let mut out = format!(
        "#{}: {} sessions, tokens in {} out {}, cost ${:.2}\n",
        w.issue_id,
        w.totals.sessions,
        tokens(w.totals.input_tokens as f64),
        tokens(w.totals.output_tokens as f64),
        w.totals.cost_usd
    );
    out.push_str(&format!(
        "elapsed {}, active {}, waiting {}, restarts {}, takeovers {}, judge rounds {}{}\n",
        work::fmt_ms(w.times.elapsed_ms as f64),
        work::fmt_ms(w.times.active_ms as f64),
        work::fmt_ms(w.times.waiting_ms as f64),
        w.times.restarts,
        w.times.takeovers,
        w.times.judge_rounds,
        if w.times.finished { "" } else { " (still open)" },
    ));
    if w.times.phases.recorded() || w.times.unattributed_ms.is_some() {
        out.push_str(&format!("{}\n", work::phase_line(&w.times.phases)));
        if let Some(line) = work::command_line(&w.times.phases.tools) {
            out.push_str(&format!("{line}\n"));
        }
    }
    out.push_str(&wait_lines(&w.times));
    if let Some(s) = &w.times.slow_planning {
        out.push_str(&format!("{s}\n"));
    }
    for r in &w.rows {
        out.push_str(&format!(
            "  {} {} {} in {} out {} ${:.2} {}\n",
            &r.session_id[..r.session_id.len().min(8)],
            r.outcome,
            if r.model.is_empty() { "unknown" } else { &r.model },
            tokens(r.input_tokens as f64),
            tokens(r.output_tokens as f64),
            r.cost_usd,
            work::fmt_ms(r.active_ms as f64)
        ));
    }
    if let Some(e) = &w.estimate {
        out.push_str(&format!("estimate: {}\n", work::estimate_text(e)));
    }
    out.trim_end().to_string()
}

pub fn estimate_for_draft(store: &Store, project: Id, labels: &[String], body: &str, model: Option<String>) -> Result<Estimate> {
    store.work_estimate(&EstimateQuery {
        project_id: project,
        labels: labels.to_vec(),
        model,
        body_len: body.chars().count(),
        diff_size: None,
        exclude: None,
    })
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
