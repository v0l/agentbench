use crate::Id;
use serde::{Deserialize, Serialize};

pub const API_ISSUE_WORK: u32 = 23;
pub const API_WORK_PHASES: u32 = 40;
pub const ESTIMATE_MIN: usize = 3;
pub const ESTIMATE_ENOUGH: usize = 8;

pub const OUTCOME_OPEN: &str = "open";
pub const OUTCOMES: [&str; 6] = ["open", "merged", "stopped", "failed", "takeover", "closed"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkRow {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub quota_units: Option<f64>,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub active_ms: i64,
    #[serde(default)]
    pub phases: Phases,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Phases {
    #[serde(default)]
    pub planning_ms: i64,
    #[serde(default)]
    pub working_ms: i64,
    #[serde(default)]
    pub tools: ToolSplit,
    #[serde(default)]
    pub review_wait_ms: i64,
    #[serde(default)]
    pub provider_wait_ms: i64,
    #[serde(default)]
    pub harness_wait_ms: i64,
    #[serde(default)]
    pub first_edit_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolSplit {
    #[serde(default)]
    pub model_ms: i64,
    #[serde(default)]
    pub edit_ms: i64,
    #[serde(default)]
    pub read_ms: i64,
    #[serde(default)]
    pub build_ms: i64,
    #[serde(default)]
    pub shell_ms: i64,
    #[serde(default)]
    pub other_ms: i64,
    #[serde(default)]
    pub slow_commands: u32,
    #[serde(default)]
    pub slow_secs: u64,
    #[serde(default)]
    pub broad_runs: u32,
    #[serde(default)]
    pub broad_cycle_secs: u64,
    #[serde(default)]
    pub narrow_secs: u64,
    #[serde(default)]
    pub other_secs: u64,
    #[serde(default)]
    pub active_secs: u64,
    #[serde(default)]
    pub counted: Vec<String>,
}

impl Phases {
    pub fn add(&mut self, o: &Phases) {
        self.planning_ms += o.planning_ms;
        self.working_ms += o.working_ms;
        self.tools.model_ms += o.tools.model_ms;
        self.tools.edit_ms += o.tools.edit_ms;
        self.tools.read_ms += o.tools.read_ms;
        self.tools.build_ms += o.tools.build_ms;
        self.tools.shell_ms += o.tools.shell_ms;
        self.tools.other_ms += o.tools.other_ms;
        self.tools.slow_commands += o.tools.slow_commands;
        self.tools.slow_secs += o.tools.slow_secs;
        self.tools.broad_runs += o.tools.broad_runs;
        self.tools.broad_cycle_secs += o.tools.broad_cycle_secs;
        self.tools.narrow_secs += o.tools.narrow_secs;
        self.tools.other_secs += o.tools.other_secs;
        self.tools.active_secs += o.tools.active_secs;
        self.tools.counted.extend(o.tools.counted.iter().cloned());
        self.review_wait_ms += o.review_wait_ms;
        self.provider_wait_ms += o.provider_wait_ms;
        self.harness_wait_ms += o.harness_wait_ms;
        self.first_edit_at = match (self.first_edit_at, o.first_edit_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }

    pub fn recorded(&self) -> bool {
        self.planning_ms + self.working_ms + self.review_wait_ms + self.provider_wait_ms + self.harness_wait_ms > 0
    }
}

pub fn phase_line(p: &Phases) -> String {
    let m = |ms: i64| fmt_ms(ms as f64);
    let t = &p.tools;
    let mut parts = vec![
        format!("planning {}", m(p.planning_ms)),
        format!("working {} (build and test {}, model {}, edits {})", m(p.working_ms), m(t.build_ms), m(t.model_ms), m(t.edit_ms)),
        format!("review {}", m(p.review_wait_ms)),
        format!("provider wait {}", m(p.provider_wait_ms)),
    ];
    if p.harness_wait_ms > 0 {
        parts.push(format!("harness wait {}", m(p.harness_wait_ms)));
    }
    parts.join(", ")
}

pub fn command_line(t: &ToolSplit) -> Option<String> {
    let (broad, narrow, other) = crate::commands::shares(t)?;
    if t.broad_runs == 0 && t.narrow_secs == 0 && t.other_secs == 0 && t.slow_commands == 0 {
        return None;
    }
    Some(format!(
        "commands: check cycles {broad} percent ({} broad runs, {}), narrow runs {narrow} percent, other commands {other} percent, slow commands {} ({})",
        t.broad_runs,
        fmt_ms(t.broad_cycle_secs as f64 * 1000.0),
        t.slow_commands,
        fmt_ms(t.slow_secs as f64 * 1000.0),
    ))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkTotals {
    #[serde(default)]
    pub sessions: usize,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkTimes {
    #[serde(default)]
    pub elapsed_ms: i64,
    #[serde(default)]
    pub active_ms: i64,
    #[serde(default)]
    pub waiting_ms: i64,
    #[serde(default)]
    pub restarts: usize,
    #[serde(default)]
    pub takeovers: usize,
    #[serde(default)]
    pub judge_rounds: usize,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub phases: Phases,
    #[serde(default)]
    pub slow_planning: Option<String>,
    #[serde(default)]
    pub waits: Waits,
    #[serde(default)]
    pub unattributed_ms: Option<i64>,
    #[serde(default)]
    pub flag: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Waits {
    #[serde(default)]
    pub queued_ms: Option<i64>,
    #[serde(default)]
    pub queued_reason: String,
    #[serde(default)]
    pub idle_between_turns_ms: Option<i64>,
    #[serde(default)]
    pub judge_wait_ms: Option<i64>,
    #[serde(default)]
    pub merge_wait_ms: Option<i64>,
    #[serde(default)]
    pub no_session_ms: Option<i64>,
}

pub fn lifespan_union(rows: &[WorkRow], end: i64) -> i64 {
    let mut spans: Vec<(i64, i64)> = rows.iter().map(|r| (r.started_at, r.ended_at.unwrap_or(end).min(end).max(r.started_at))).collect();
    spans.sort();
    let mut total = 0;
    let mut reach = i64::MIN;
    for (s, e) in spans {
        let s = s.max(reach);
        if e > s {
            total += e - s;
        }
        reach = reach.max(e);
    }
    total
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PhaseTotals {
    #[serde(default)]
    pub issues: usize,
    #[serde(default)]
    pub elapsed_ms: i64,
    #[serde(default)]
    pub active_ms: i64,
    #[serde(default)]
    pub provider_wait_ms: i64,
    #[serde(default)]
    pub harness_wait_ms: i64,
    #[serde(default)]
    pub queued_ms: i64,
    #[serde(default)]
    pub idle_between_turns_ms: i64,
    #[serde(default)]
    pub judge_wait_ms: i64,
    #[serde(default)]
    pub merge_wait_ms: i64,
    #[serde(default)]
    pub no_session_ms: i64,
    #[serde(default)]
    pub unknown_no_session: usize,
    #[serde(default)]
    pub unattributed_ms: i64,
    #[serde(default)]
    pub uncomputable_ms: i64,
    #[serde(default)]
    pub uncomputable_issues: usize,
    #[serde(default)]
    pub unknown_queued: usize,
    #[serde(default)]
    pub unknown_idle: usize,
    #[serde(default)]
    pub unknown_judge: usize,
    #[serde(default)]
    pub unknown_merge: usize,
    #[serde(default)]
    pub flagged: usize,
}

pub fn split_waits(gaps: &[(i64, i64)], verdicts: &[(i64, bool)]) -> (i64, i64, i64) {
    let (mut idle, mut judge, mut merge) = (0, 0, 0);
    for &(s, e) in gaps {
        let e = e.max(s);
        let pass = verdicts.iter().filter(|(v, p)| *p && *v >= s && *v <= e).map(|(v, _)| *v).min();
        let any = verdicts.iter().filter(|(v, _)| *v >= s && *v <= e).map(|(v, _)| *v).min();
        match (pass, any) {
            (Some(v), _) => {
                judge += v - s;
                merge += e - v;
            }
            (None, Some(v)) => {
                judge += v - s;
                idle += e - v;
            }
            _ => idle += e - s,
        }
    }
    (idle, judge, merge)
}

pub fn busy_union(rows: &[WorkRow], end: i64) -> i64 {
    let mut spans: Vec<(i64, i64)> = rows
        .iter()
        .map(|r| {
            let stop = r.ended_at.unwrap_or(end).min(end).max(r.started_at);
            (r.started_at, (r.started_at + r.active_ms.max(0)).min(stop))
        })
        .filter(|(s, e)| e > s)
        .collect();
    spans.sort();
    let mut total = 0;
    let mut reach = i64::MIN;
    for (s, e) in spans {
        let s = s.max(reach);
        if e > s {
            total += e - s;
        }
        reach = reach.max(e);
    }
    total
}

pub fn explain(times: &mut WorkTimes, waits: Waits) {
    let t = &times.phases;
    let known = times.active_ms
        + waits.no_session_ms.unwrap_or(0)
        + t.provider_wait_ms
        + t.harness_wait_ms
        + waits.idle_between_turns_ms.unwrap_or(0)
        + waits.judge_wait_ms.unwrap_or(0)
        + waits.merge_wait_ms.unwrap_or(0);
    let complete = waits.idle_between_turns_ms.is_some() && waits.judge_wait_ms.is_some();
    times.unattributed_ms = complete.then_some(times.elapsed_ms - known);
    if let Some(rest) = times.unattributed_ms
        && rest < 0
        && times.flag.is_none()
    {
        times.flag = Some(format!("phases add up to {} more than elapsed", fmt_ms((-rest) as f64)));
    }
    times.waits = waits;
}

pub fn phase_totals(samples: &[Sample]) -> PhaseTotals {
    let mut t = PhaseTotals { issues: samples.len(), ..Default::default() };
    for s in samples {
        t.elapsed_ms += s.elapsed_ms;
        t.active_ms += s.active_ms;
        t.provider_wait_ms += s.provider_wait_ms;
        t.harness_wait_ms += s.harness_wait_ms;
        let w = &s.waits;
        for (value, sum, unknown) in [
            (w.queued_ms, &mut t.queued_ms, &mut t.unknown_queued),
            (w.idle_between_turns_ms, &mut t.idle_between_turns_ms, &mut t.unknown_idle),
            (w.judge_wait_ms, &mut t.judge_wait_ms, &mut t.unknown_judge),
            (w.merge_wait_ms, &mut t.merge_wait_ms, &mut t.unknown_merge),
            (w.no_session_ms, &mut t.no_session_ms, &mut t.unknown_no_session),
        ] {
            match value {
                Some(v) => *sum += v,
                None => *unknown += 1,
            }
        }
        match s.unattributed_ms {
            Some(u) => t.unattributed_ms += u.max(0),
            None => {
                let named = s.waits.judge_wait_ms.unwrap_or(0) + s.waits.merge_wait_ms.unwrap_or(0) + s.waits.no_session_ms.unwrap_or(0);
                t.uncomputable_ms += (s.elapsed_ms - s.active_ms - s.provider_wait_ms - s.harness_wait_ms - named).max(0);
                t.uncomputable_issues += 1;
            }
        }
        if s.flag.is_some() {
            t.flagged += 1;
        }
    }
    t
}

pub fn phase_table(t: &PhaseTotals) -> String {
    let pct = |ms: i64| if t.elapsed_ms > 0 { format!("{:.0}%", ms as f64 * 100.0 / t.elapsed_ms as f64) } else { "0%".into() };
    let row = |name: &str, ms: i64, unknown: usize| {
        let note = if unknown > 0 { format!(" ({unknown} unknown)") } else { String::new() };
        format!("  {name:<22}{:>10} {:>5}{note}\n", fmt_ms(ms as f64), pct(ms))
    };
    let mut out = format!("time over {} issues\n", t.issues);
    out.push_str(&row("elapsed", t.elapsed_ms, 0));
    out.push_str(&row("active", t.active_ms, 0));
    out.push_str(&row("provider wait", t.provider_wait_ms, 0));
    out.push_str(&row("harness wait", t.harness_wait_ms, 0));
    out.push_str(&row("idle between turns", t.idle_between_turns_ms, t.unknown_idle));
    out.push_str(&row("judge wait", t.judge_wait_ms, t.unknown_judge));
    out.push_str(&row("merge wait", t.merge_wait_ms, t.unknown_merge));
    out.push_str(&row("no session alive", t.no_session_ms, t.unknown_no_session));
    out.push_str(&row("unattributed", t.unattributed_ms, 0));
    out.push_str(&row("not computable", t.uncomputable_ms, t.uncomputable_issues));
    out.push_str(&format!("  queued before the first session (not in elapsed): {}{}\n", fmt_ms(t.queued_ms as f64), if t.unknown_queued > 0 { format!(" ({} unknown)", t.unknown_queued) } else { String::new() }));
    if t.flagged > 0 {
        out.push_str(&format!("  {} rows flagged as not trusted\n", t.flagged));
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IssueFacts {
    #[serde(default)]
    pub project_id: Id,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub model_level: Option<String>,
    #[serde(default)]
    pub body_len: usize,
    #[serde(default)]
    pub steps: usize,
    #[serde(default)]
    pub lines_added: u64,
    #[serde(default)]
    pub lines_removed: u64,
    #[serde(default)]
    pub files_touched: u64,
    #[serde(default)]
    pub tests_added: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub has_diff: bool,
    #[serde(default)]
    pub completed_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Range {
    #[serde(default)]
    pub p25: f64,
    #[serde(default)]
    pub median: f64,
    #[serde(default)]
    pub p75: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub sample: usize,
    #[serde(default)]
    pub issues: Vec<Id>,
    #[serde(default)]
    pub active_ms: Option<Range>,
    #[serde(default)]
    pub elapsed_ms: Option<Range>,
    #[serde(default)]
    pub cost_usd: Option<Range>,
    #[serde(default)]
    pub judge_rounds: Option<Range>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IssueWork {
    #[serde(default)]
    pub issue_id: Id,
    #[serde(default)]
    pub rows: Vec<WorkRow>,
    #[serde(default)]
    pub totals: WorkTotals,
    #[serde(default)]
    pub times: WorkTimes,
    #[serde(default)]
    pub facts: Option<IssueFacts>,
    #[serde(default)]
    pub estimate: Option<Estimate>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub issue_id: Id,
    #[serde(default)]
    pub project_id: Id,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub body_len: usize,
    #[serde(default)]
    pub diff_size: Option<u64>,
    #[serde(default)]
    pub active_ms: i64,
    #[serde(default)]
    pub elapsed_ms: i64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub judge_rounds: usize,
    #[serde(default)]
    pub completed_at: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub broad_cycle_pct: f64,
    #[serde(default)]
    pub narrow_pct: f64,
    #[serde(default)]
    pub other_pct: f64,
    #[serde(default)]
    pub provider_wait_ms: i64,
    #[serde(default)]
    pub harness_wait_ms: i64,
    #[serde(default)]
    pub waits: Waits,
    #[serde(default)]
    pub unattributed_ms: Option<i64>,
    #[serde(default)]
    pub flag: Option<String>,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub lines_added: u64,
    #[serde(default)]
    pub files_touched: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub p25: f64,
    #[serde(default)]
    pub median: f64,
    #[serde(default)]
    pub p75: f64,
    #[serde(default)]
    pub max: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkGroup {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub elapsed_ms: Spread,
    #[serde(default)]
    pub active_ms: Spread,
    #[serde(default)]
    pub input_tokens: Spread,
    #[serde(default)]
    pub output_tokens: Spread,
    #[serde(default)]
    pub cost_usd: Spread,
    #[serde(default)]
    pub judge_rounds: Spread,
    #[serde(default)]
    pub broad_cycle_pct: Spread,
    #[serde(default)]
    pub narrow_pct: Spread,
    #[serde(default)]
    pub other_pct: Spread,
    #[serde(default)]
    pub first_pass_pct: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cuts {
    #[serde(default)]
    pub sample: usize,
    #[serde(default)]
    pub body_len: usize,
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub lines_added: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkSummary {
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub groups: Vec<WorkGroup>,
    #[serde(default)]
    pub phases: PhaseTotals,
    #[serde(default)]
    pub cuts: Option<Cuts>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EstimateQuery {
    #[serde(default)]
    pub project_id: Id,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub body_len: usize,
    #[serde(default)]
    pub diff_size: Option<u64>,
    #[serde(default)]
    pub exclude: Option<Id>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BackfillReport {
    #[serde(default)]
    pub issues: usize,
    #[serde(default)]
    pub sessions: usize,
    #[serde(default)]
    pub lacked_usage: usize,
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        1 => sorted[0],
        n => {
            let h = (n - 1) as f64 * p;
            let lo = h.floor() as usize;
            let hi = h.ceil() as usize;
            sorted[lo] + (sorted[hi] - sorted[lo]) * (h - lo as f64)
        }
    }
}

pub fn spread(values: &[f64]) -> Spread {
    let mut v: Vec<f64> = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Spread {
        count: v.len(),
        p25: percentile(&v, 0.25),
        median: percentile(&v, 0.5),
        p75: percentile(&v, 0.75),
        max: v.last().copied().unwrap_or(0.0),
    }
}

fn range(values: &[f64]) -> Range {
    let s = spread(values);
    Range { p25: s.p25, median: s.median, p75: s.p75 }
}

pub fn totals(rows: &[WorkRow]) -> WorkTotals {
    let mut t = WorkTotals { sessions: rows.len(), ..Default::default() };
    for r in rows {
        t.input_tokens += r.input_tokens;
        t.output_tokens += r.output_tokens;
        t.cache_read_tokens += r.cache_read_tokens;
        t.cache_write_tokens += r.cache_write_tokens;
        t.cost_usd += r.cost_usd;
        t.turns += r.turns;
    }
    t
}

pub fn times(rows: &[WorkRow], judge_rounds: usize, completed_at: Option<i64>, now: i64) -> WorkTimes {
    let Some(start) = rows.iter().map(|r| r.started_at).min() else {
        return WorkTimes { judge_rounds, ..Default::default() };
    };
    let end = completed_at.unwrap_or(now);
    let elapsed_ms = (end - start).max(0);
    let mut phases = Phases::default();
    for r in rows {
        phases.add(&r.phases);
    }
    let mut active_ms: i64 = rows.iter().map(|r| (r.active_ms - r.phases.provider_wait_ms - r.phases.harness_wait_ms).max(0)).sum();
    let mut flag = None;
    if active_ms > elapsed_ms {
        let recorded = active_ms;
        active_ms = busy_union(rows, end).min(elapsed_ms);
        flag = Some(format!("active time {} is above elapsed {}, recomputed from the session intervals as {}", fmt_ms(recorded as f64), fmt_ms(elapsed_ms as f64), fmt_ms(active_ms as f64)));
    }
    let takeovers = rows.iter().filter(|r| r.outcome == "takeover").count();
    WorkTimes {
        elapsed_ms,
        active_ms,
        waiting_ms: (elapsed_ms - active_ms).max(0),
        restarts: (rows.len() - 1).saturating_sub(takeovers),
        takeovers,
        judge_rounds,
        finished: completed_at.is_some(),
        phases,
        slow_planning: None,
        waits: Waits::default(),
        unattributed_ms: None,
        flag,
    }
}

fn label_set(labels: &[String]) -> Vec<String> {
    labels.iter().map(|l| l.trim().to_ascii_lowercase()).collect()
}

fn nearness(s: &Sample, q: &EstimateQuery) -> f64 {
    let body = (s.body_len as f64 - q.body_len as f64).abs();
    let diff = match (s.diff_size, q.diff_size) {
        (Some(a), Some(b)) => (a as f64 - b as f64).abs(),
        _ => 0.0,
    };
    body + diff
}

pub fn estimate(samples: &[Sample], q: &EstimateQuery) -> Estimate {
    let wanted = label_set(&q.labels);
    let mut found: Vec<&Sample> = samples
        .iter()
        .filter(|s| s.project_id == q.project_id)
        .filter(|s| q.exclude != Some(s.issue_id))
        .filter(|s| {
            let have = label_set(&s.labels);
            wanted.iter().all(|w| have.contains(w))
        })
        .filter(|s| q.model.as_deref().is_none_or(|m| s.model.eq_ignore_ascii_case(m)))
        .collect();
    found.sort_by(|a, b| {
        nearness(a, q)
            .partial_cmp(&nearness(b, q))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.issue_id.cmp(&b.issue_id))
    });
    let n = found.len();
    let issues: Vec<Id> = found.iter().map(|s| s.issue_id).collect();
    if n < ESTIMATE_MIN {
        return Estimate {
            status: "none".into(),
            note: format!(
                "no estimate: {n} comparable completed issues, and a figure needs at least {ESTIMATE_MIN}"
            ),
            sample: n,
            issues,
            ..Default::default()
        };
    }
    let col = |f: fn(&Sample) -> f64| -> Vec<f64> { found.iter().map(|s| f(s)).collect() };
    let (status, note) = if n < ESTIMATE_ENOUGH {
        (
            "too_few",
            format!("too few to say: only {n} comparable completed issues, and {ESTIMATE_ENOUGH} are needed to rely on the range"),
        )
    } else {
        ("ok", format!("{n} comparable completed issues"))
    };
    Estimate {
        status: status.into(),
        note,
        sample: n,
        issues,
        active_ms: Some(range(&col(|s| s.active_ms as f64))),
        elapsed_ms: Some(range(&col(|s| s.elapsed_ms as f64))),
        cost_usd: Some(range(&col(|s| s.cost_usd))),
        judge_rounds: Some(range(&col(|s| s.judge_rounds as f64))),
    }
}

pub fn slow_planning(planning_ms: i64, history: &[i64]) -> Option<String> {
    if planning_ms <= 0 {
        return None;
    }
    if history.len() < ESTIMATE_ENOUGH {
        return Some(format!("planning {} (too few completed issues to say what is typical: {} of {})", fmt_ms(planning_ms as f64), history.len(), ESTIMATE_ENOUGH));
    }
    let s = spread(&history.iter().map(|h| *h as f64).collect::<Vec<_>>());
    let iqr = s.p75 - s.p25;
    if planning_ms as f64 > s.median + iqr {
        Some(format!("slow planning: planning {} against a typical {}", fmt_ms(planning_ms as f64), fmt_ms(s.median)))
    } else {
        None
    }
}

pub fn fmt_ms(ms: f64) -> String {
    let secs = (ms / 1000.0).round() as i64;
    let (h, m) = (secs / 3600, secs % 3600 / 60);
    match (h, m) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

fn span(r: &Range, f: impl Fn(f64) -> String) -> String {
    format!("{} (range {} to {})", f(r.median), f(r.p25), f(r.p75))
}

pub fn estimate_text(e: &Estimate) -> String {
    let (Some(active), Some(elapsed), Some(cost), Some(rounds)) = (&e.active_ms, &e.elapsed_ms, &e.cost_usd, &e.judge_rounds) else {
        return e.note.clone();
    };
    let ids: Vec<String> = e.issues.iter().take(ESTIMATE_ENOUGH).map(|i| format!("#{i}")).collect();
    format!(
        "Median with the 25 to 75 percent range, from {} comparable completed issues ({}{}): active {}, elapsed {}, cost {}, judge rounds {}.{}",
        e.sample,
        ids.join(", "),
        if e.issues.len() > ids.len() { ", and more" } else { "" },
        span(active, fmt_ms),
        span(elapsed, fmt_ms),
        span(cost, |c| format!("${c:.2}")),
        span(rounds, |r| format!("{r:.0}")),
        if e.status == "ok" { String::new() } else { format!(" {}.", e.note) },
    )
}

pub fn group_key(s: &Sample, by: &str) -> Vec<String> {
    match by {
        "label" => {
            if s.labels.is_empty() {
                vec!["(none)".into()]
            } else {
                s.labels.clone()
            }
        }
        "model" => vec![match (s.level.is_empty(), s.model.is_empty()) {
            (false, _) => s.level.clone(),
            (true, false) => s.model.clone(),
            (true, true) => "(unknown)".into(),
        }],
        "goal" => vec![s.goal.clone().unwrap_or_else(|| "(none)".into())],
        "kind" => vec![if s.kind.is_empty() { "(unknown)".into() } else { s.kind.clone() }],
        "project" => vec![s.project_id.to_string()],
        _ => vec!["all".into()],
    }
}

pub fn summarise(samples: &[Sample], by: &str) -> WorkSummary {
    let mut keys: Vec<String> = Vec::new();
    let mut members: Vec<Vec<&Sample>> = Vec::new();
    for s in samples {
        for k in group_key(s, by) {
            match keys.iter().position(|x| *x == k) {
                Some(i) => members[i].push(s),
                None => {
                    keys.push(k);
                    members.push(vec![s]);
                }
            }
        }
    }
    let mut groups: Vec<WorkGroup> = keys
        .into_iter()
        .zip(members)
        .map(|(key, m)| {
            let col = |f: fn(&Sample) -> f64| -> Vec<f64> { m.iter().map(|s| f(s)).collect() };
            WorkGroup {
                key,
                count: m.len(),
                elapsed_ms: spread(&col(|s| s.elapsed_ms as f64)),
                active_ms: spread(&col(|s| s.active_ms as f64)),
                input_tokens: spread(&col(|s| s.input_tokens as f64)),
                output_tokens: spread(&col(|s| s.output_tokens as f64)),
                cost_usd: spread(&col(|s| s.cost_usd)),
                judge_rounds: spread(&col(|s| s.judge_rounds as f64)),
                broad_cycle_pct: spread(&col(|s| s.broad_cycle_pct)),
                narrow_pct: spread(&col(|s| s.narrow_pct)),
                other_pct: spread(&col(|s| s.other_pct)),
                first_pass_pct: m.iter().filter(|s| s.judge_rounds == 0).count() as f64 * 100.0 / m.len() as f64,
            }
        })
        .collect();
    groups.sort_by(|a, b| a.key.cmp(&b.key));
    WorkSummary { by: by.into(), groups, phases: phase_totals(samples), cuts: derive_cuts(samples) }
}

pub fn derive_cuts(samples: &[Sample]) -> Option<Cuts> {
    let clean: Vec<&Sample> = samples.iter().filter(|s| s.level == "med" && s.judge_rounds == 0 && s.diff_size.is_some()).collect();
    if clean.len() < ESTIMATE_MIN {
        return None;
    }
    let median = |f: fn(&Sample) -> f64| spread(&clean.iter().map(|s| f(s)).collect::<Vec<_>>()).median.round();
    Some(Cuts {
        sample: clean.len(),
        body_len: median(|s| s.body_len as f64) as usize,
        files: median(|s| s.files_touched as f64) as u64,
        lines_added: median(|s| s.lines_added as f64) as u64,
    })
}

pub fn cuts_text(c: &Option<Cuts>) -> String {
    match c {
        Some(c) => format!(
            "model rule: medium is chosen for a bug or feature that names files, steps and a check, with a body up to {} characters and at most {} files; the cuts are the medians of the {} medium issues that finished with no follow-up round (median {} lines added)",
            c.body_len, c.files, c.sample, c.lines_added
        ),
        None => format!("model rule: fewer than {ESTIMATE_MIN} medium issues finished with no follow-up round, so there is no cut and nothing is chosen medium"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub level: crate::ModelLevel,
    pub reason: String,
}

const HIGH_PHRASES: [&str; 8] = ["unknown cause", "root cause", "redesign", "design the", "design of", "pull request", "review pr", "takeover"];

fn named_files(text: &str) -> usize {
    let mut seen: Vec<String> = Vec::new();
    for token in text.split_whitespace() {
        let t = token.trim_matches(|c: char| !(c.is_alphanumeric() || c == '/' || c == '.' || c == '_' || c == '-')).trim_end_matches('.');
        if (is_source_path(t) || t.contains("crates/") || t.contains("src/")) && !seen.iter().any(|s| s == t) {
            seen.push(t.to_string());
        }
    }
    seen.len()
}

pub fn choose_level(title: &str, body: &str, labels: &[String], cuts: Option<&Cuts>) -> Choice {
    use crate::ModelLevel::{High, Med};
    let high = |reason: String| Choice { level: High, reason };
    let kind = kind_of(labels, title);
    if matches!(kind, "design" | "review" | "release") {
        return high(format!("kind {kind}"));
    }
    let text = format!("{title}\n{body}").to_ascii_lowercase();
    if let Some(p) = HIGH_PHRASES.iter().find(|p| text.contains(*p)) {
        return high(format!("the text says \"{p}\""));
    }
    let Some(cuts) = cuts else {
        return high("no medium record to derive a cut from".into());
    };
    let files = named_files(body) as u64;
    if files > cuts.files {
        return high(format!("names {files} files, over the {} file cut", cuts.files));
    }
    let len = body.chars().count();
    if len > cuts.body_len {
        return high(format!("body is {len} characters, over the {} cut", cuts.body_len));
    }
    let lower = body.to_ascii_lowercase();
    let checks = ["test", "check", "verify"].iter().any(|w| lower.contains(w));
    if files == 0 || acceptance_steps(body) == 0 || !checks {
        return high("the body does not name files, steps and a check".into());
    }
    Choice { level: Med, reason: format!("kind {kind}, {files} files, {} steps, {len} characters, within the cuts", acceptance_steps(body)) }
}

pub const CSV_HEADER: &str = "group,count,elapsed_p25_ms,elapsed_median_ms,elapsed_p75_ms,elapsed_max_ms,active_p25_ms,active_median_ms,active_p75_ms,active_max_ms,tokens_in_p25,tokens_in_median,tokens_in_p75,tokens_in_max,tokens_out_p25,tokens_out_median,tokens_out_p75,tokens_out_max,cost_p25_usd,cost_median_usd,cost_p75_usd,cost_max_usd,judge_rounds_p25,judge_rounds_median,judge_rounds_p75,judge_rounds_max";

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() }
}

fn csv_num(n: f64) -> String {
    if n.fract() == 0.0 { format!("{}", n as i64) } else { format!("{n:.4}") }
}

pub fn summary_csv(summary: &WorkSummary) -> String {
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for g in &summary.groups {
        let mut cells = vec![csv_field(&g.key), g.count.to_string()];
        for s in [&g.elapsed_ms, &g.active_ms, &g.input_tokens, &g.output_tokens, &g.cost_usd, &g.judge_rounds] {
            for n in [s.p25, s.median, s.p75, s.max] {
                cells.push(csv_num(n));
            }
        }
        out.push_str(&cells.join(","));
        out.push('\n');
    }
    out
}

pub fn acceptance_steps(body: &str) -> usize {
    body.lines()
        .filter(|l| {
            let t = l.trim_start();
            let todo = ["- [ ]", "- [x]", "- [X]", "* [ ]", "* [x]", "* [X]"].iter().any(|p| t.starts_with(p));
            let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
            let numbered = digits > 0 && t[digits..].starts_with(['.', ')']) && t[digits + 1..].starts_with(' ');
            todo || numbered
        })
        .count()
}

pub fn kind_of(labels: &[String], title: &str) -> &'static str {
    let labels = label_set(labels);
    let title = title.to_ascii_lowercase();
    let has = |words: &[&str]| labels.iter().any(|l| words.contains(&l.as_str()));
    let starts = |words: &[&str]| words.iter().any(|w| title.starts_with(w));
    if has(&["bug", "fix", "regression"]) || starts(&["fix", "bug"]) {
        "bug"
    } else if has(&["release"]) || starts(&["release"]) {
        "release"
    } else if has(&["design", "rfc"]) || starts(&["design"]) {
        "design"
    } else if has(&["review"]) || starts(&["review"]) {
        "review"
    } else {
        "feature"
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiffFacts {
    pub lines_added: u64,
    pub lines_removed: u64,
    pub files_touched: u64,
    pub tests_added: u64,
}

const SOURCE_EXTENSIONS: [&str; 22] = [
    "rs", "ts", "tsx", "kt", "swift", "py", "sh", "c", "h", "cpp", "cc", "hpp", "cu", "wgsl", "metal", "sql", "html", "css", "java", "go", "lua", "gcad",
];
const EXCLUDED_PARTS: [&str; 8] = ["vendor/", "node_modules/", "target/", "dist/", "fixtures/", "generated", ".min.", "third_party/"];

pub fn is_source_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if EXCLUDED_PARTS.iter().any(|p| lower.contains(p)) {
        return false;
    }
    lower.rsplit_once('.').is_some_and(|(_, ext)| SOURCE_EXTENSIONS.contains(&ext))
}

fn is_test_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("#[test]") || t.starts_with("#[tokio::test") || t.starts_with("test(") || t.starts_with("it(") || t.starts_with("def test_")
}

pub fn diff_facts(patch: &str) -> DiffFacts {
    let mut facts = DiffFacts::default();
    let mut counting = false;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map(|(_, b)| b).unwrap_or(rest);
            counting = is_source_path(path);
            if counting {
                facts.files_touched += 1;
            }
        } else if !counting || line.starts_with("+++") || line.starts_with("---") {
        } else if let Some(added) = line.strip_prefix('+') {
            facts.lines_added += 1;
            if is_test_line(added) {
                facts.tests_added += 1;
            }
        } else if line.starts_with('-') {
            facts.lines_removed += 1;
        }
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: Id, active: i64, cost: f64) -> Sample {
        Sample { issue_id: id, project_id: 1, labels: vec!["bug".into()], active_ms: active, elapsed_ms: active * 3, cost_usd: cost, body_len: id as usize * 10, ..Default::default() }
    }

    #[test]
    fn the_model_level_follows_recorded_issue_facts() {
        use crate::ModelLevel::{High, Med};
        let cuts = Cuts { sample: 9, body_len: 400, files: 3, lines_added: 120 };
        let spec = "Change crates/server/src/work.rs.\n1. add the field\n2. print it\nCheck: run the work tests.";
        let long = format!("{spec} {}", "x".repeat(500));
        let many = "Touch a.rs b.rs c.rs d.rs.\n1. edit\nVerify with a test.";
        let rows: [(&str, &str, &[&str], Option<&Cuts>, crate::ModelLevel); 10] = [
            ("Add a column", spec, &[], Some(&cuts), Med),
            ("Fix the crash", spec, &["bug"], Some(&cuts), Med),
            ("Add a column", spec, &["design"], Some(&cuts), High),
            ("Review PR 4", spec, &[], Some(&cuts), High),
            ("Add a column", &long, &[], Some(&cuts), High),
            ("Add a column", many, &[], Some(&cuts), High),
            ("Add a column", "Unknown cause, find it. crates/a.rs\n1. look\ntest", &[], Some(&cuts), High),
            ("Redesign the panel", spec, &[], Some(&cuts), High),
            ("Add a column", "make it nicer", &[], Some(&cuts), High),
            ("Add a column", spec, &[], None, High),
        ];
        for (title, body, labels, cuts, want) in rows {
            let labels: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
            let got = choose_level(title, body, &labels, cuts);
            assert_eq!(got.level, want, "{title} {body:?}: {}", got.reason);
            assert!(!got.reason.is_empty());
        }
    }

    #[test]
    fn the_cuts_are_medians_of_clean_medium_issues() {
        let s = |level: &str, rounds, body, files, lines| Sample {
            level: level.into(),
            judge_rounds: rounds,
            body_len: body,
            files_touched: files,
            lines_added: lines,
            diff_size: Some(lines),
            ..Default::default()
        };
        let all = [s("med", 0, 100, 1, 10), s("med", 0, 300, 3, 50), s("med", 0, 200, 2, 30), s("med", 2, 9000, 40, 900), s("high", 0, 9000, 40, 900)];
        let c = derive_cuts(&all).unwrap();
        assert_eq!((c.sample, c.body_len, c.files, c.lines_added), (3, 200, 2, 30));
        assert_eq!(derive_cuts(&all[..2]), None);
        let summary = summarise(&all, "model");
        let med = summary.groups.iter().find(|g| g.key == "med").unwrap();
        assert_eq!((med.count, med.first_pass_pct.round()), (4, 75.0));
        assert!(cuts_text(&summary.cuts).contains("3 medium issues"));
    }

    #[test]
    fn quartiles_on_a_fixed_set_interpolate_between_ranks() {
        let s = spread(&[10.0, 20.0, 30.0, 40.0, 50.0]);
        assert_eq!((s.count, s.p25, s.median, s.p75, s.max), (5, 20.0, 30.0, 40.0, 50.0));
        let even = spread(&[4.0, 1.0, 3.0, 2.0]);
        assert_eq!((even.p25, even.median, even.p75, even.max), (1.75, 2.5, 3.25, 4.0));
        assert_eq!(spread(&[]), Spread::default());
        assert_eq!(spread(&[7.0]).median, 7.0);
    }

    #[test]
    fn wall_time_active_time_and_waiting_add_up_from_the_rows() {
        let rows = vec![
            WorkRow { session_id: "a".into(), started_at: 1_000, active_ms: 2_000, outcome: "takeover".into(), ..Default::default() },
            WorkRow { session_id: "b".into(), started_at: 5_000, active_ms: 3_000, outcome: "merged".into(), ..Default::default() },
            WorkRow { session_id: "c".into(), started_at: 6_000, active_ms: 1_000, outcome: "merged".into(), ..Default::default() },
        ];
        let t = times(&rows, 2, Some(21_000), 99_000);
        assert_eq!((t.elapsed_ms, t.active_ms, t.waiting_ms), (20_000, 6_000, 14_000));
        assert_eq!((t.restarts, t.takeovers, t.judge_rounds, t.finished), (1, 1, 2, true));
        let open = times(&rows, 0, None, 11_000);
        assert_eq!((open.elapsed_ms, open.waiting_ms, open.finished), (10_000, 4_000, false));
        assert_eq!(times(&[], 3, None, 5).judge_rounds, 3);
    }

    #[test]
    fn a_row_shaped_like_2436_is_recomputed_from_the_union_of_session_intervals_and_flagged() {
        let hour = 3_600_000;
        let rows = vec![
            WorkRow { session_id: "a".into(), started_at: 0, ended_at: Some(2 * hour), active_ms: 90 * hour, ..Default::default() },
            WorkRow { session_id: "b".into(), started_at: hour, ended_at: Some(155 * 60_000), active_ms: 5_500 * 60_000, ..Default::default() },
        ];
        let t = times(&rows, 0, Some(155 * 60_000), 0);
        assert_eq!(t.elapsed_ms, 155 * 60_000);
        assert!(t.active_ms <= t.elapsed_ms, "{t:?}");
        assert_eq!(t.active_ms, 155 * 60_000);
        assert!(t.flag.as_deref().unwrap().contains("above elapsed"));
    }

    #[test]
    fn overlapping_sessions_are_not_summed_twice() {
        let rows = vec![
            WorkRow { started_at: 0, ended_at: Some(10_000), active_ms: 10_000, ..Default::default() },
            WorkRow { started_at: 5_000, ended_at: Some(15_000), active_ms: 10_000, ..Default::default() },
        ];
        assert_eq!(busy_union(&rows, 20_000), 15_000);
    }

    #[test]
    fn waits_split_a_gap_at_the_verdict_and_leave_unknown_unknown() {
        let (idle, judge, merge) = split_waits(&[(0, 100), (200, 300)], &[(40, true), (250, false)]);
        assert_eq!((idle, judge, merge), (50, 90, 60));
        let mut t = WorkTimes { elapsed_ms: 1_000, active_ms: 400, ..Default::default() };
        explain(&mut t, Waits { idle_between_turns_ms: Some(100), judge_wait_ms: Some(200), merge_wait_ms: Some(100), ..Default::default() });
        assert_eq!(t.unattributed_ms, Some(200));
        let mut u = WorkTimes { elapsed_ms: 1_000, active_ms: 400, ..Default::default() };
        explain(&mut u, Waits::default());
        assert_eq!(u.unattributed_ms, None);
    }

    #[test]
    fn the_phase_table_names_unknown_rows_and_the_remainder() {
        let mut s = sample(1, 100, 1.0);
        s.waits = Waits { idle_between_turns_ms: Some(50), judge_wait_ms: Some(50), merge_wait_ms: Some(0), queued_ms: Some(10), ..Default::default() };
        s.unattributed_ms = Some(100);
        let other = sample(2, 100, 1.0);
        let t = phase_totals(&[s, other]);
        assert_eq!((t.unknown_idle, t.unknown_queued), (1, 1));
        let text = phase_table(&t);
        assert!(text.contains("unattributed") && text.contains("1 unknown"), "{text}");
    }

    #[test]
    fn totals_are_the_sum_of_the_rows() {
        let rows = vec![
            WorkRow { input_tokens: 5, output_tokens: 1, cost_usd: 0.5, turns: 2, ..Default::default() },
            WorkRow { input_tokens: 7, output_tokens: 2, cost_usd: 0.25, turns: 1, cache_read_tokens: 9, ..Default::default() },
        ];
        let t = totals(&rows);
        assert_eq!((t.sessions, t.input_tokens, t.output_tokens, t.cache_read_tokens, t.cost_usd, t.turns), (2, 12, 3, 9, 0.75, 3));
    }

    #[test]
    fn an_estimate_refuses_under_three_and_says_too_few_under_eight() {
        let q = EstimateQuery { project_id: 1, labels: vec!["bug".into()], ..Default::default() };
        let two: Vec<Sample> = (1..=2).map(|i| sample(i, i * 1000, 1.0)).collect();
        let e = estimate(&two, &q);
        assert_eq!((e.status.as_str(), e.sample), ("none", 2));
        assert!(e.active_ms.is_none() && e.cost_usd.is_none());
        let five: Vec<Sample> = (1..=5).map(|i| sample(i, i * 1000, i as f64)).collect();
        let e = estimate(&five, &q);
        assert_eq!(e.status, "too_few");
        assert!(e.note.contains("too few to say"));
        assert_eq!(e.active_ms.as_ref().unwrap().median, 3000.0);
        let ten: Vec<Sample> = (1..=10).map(|i| sample(i, i * 1000, i as f64)).collect();
        let e = estimate(&ten, &q);
        assert_eq!((e.status.as_str(), e.sample), ("ok", 10));
        let r = e.active_ms.unwrap();
        assert_eq!((r.p25, r.median, r.p75), (3250.0, 5500.0, 7750.0));
        assert_eq!(e.issues.len(), 10);
    }

    #[test]
    fn an_estimate_keeps_to_the_project_labels_and_model_and_orders_by_size() {
        let mut other_project = sample(20, 1, 1.0);
        other_project.project_id = 2;
        let mut other_label = sample(21, 1, 1.0);
        other_label.labels = vec!["ui".into()];
        let mut small = sample(1, 1, 1.0);
        small.body_len = 100;
        let mut big = sample(2, 1, 1.0);
        big.body_len = 5000;
        let mut mid = sample(3, 1, 1.0);
        mid.body_len = 900;
        let q = EstimateQuery { project_id: 1, labels: vec!["Bug".into()], body_len: 1000, ..Default::default() };
        let e = estimate(&[other_project, other_label, small, big, mid], &q);
        assert_eq!(e.issues, vec![3, 1, 2]);
        let none = estimate(&[], &EstimateQuery { project_id: 1, exclude: Some(3), ..Default::default() });
        assert_eq!(none.sample, 0);
        let mut modelled = sample(5, 1, 1.0);
        modelled.model = "high".into();
        let q = EstimateQuery { project_id: 1, model: Some("HIGH".into()), ..Default::default() };
        assert_eq!(estimate(&[modelled, sample(6, 1, 1.0)], &q).sample, 1);
    }

    #[test]
    fn summaries_group_by_label_and_export_csv() {
        let mut a = sample(1, 1000, 1.0);
        a.labels = vec!["bug".into(), "ui".into()];
        let b = sample(2, 3000, 3.0);
        let s = summarise(&[a, b], "label");
        let keys: Vec<&str> = s.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["bug", "ui"]);
        assert_eq!(s.groups[0].count, 2);
        assert_eq!(s.groups[0].active_ms.median, 2000.0);
        let csv = summary_csv(&s);
        let mut lines = csv.lines();
        assert_eq!(lines.next().unwrap(), CSV_HEADER);
        assert!(lines.next().unwrap().starts_with("bug,2,"));
        assert_eq!(summarise(&[], "project").groups.len(), 0);
    }

    #[test]
    fn steps_kinds_and_diff_facts_come_from_the_text() {
        assert_eq!(acceptance_steps("intro\n1. one\n2) two\n- [ ] three\n  - [x] four\nplain 5. no"), 4);
        assert_eq!(kind_of(&["Bug".into()], "x"), "bug");
        assert_eq!(kind_of(&[], "Release the app"), "release");
        assert_eq!(kind_of(&["design".into()], "x"), "design");
        assert_eq!(kind_of(&[], "Review the PR"), "review");
        assert_eq!(kind_of(&[], "Add a table"), "feature");
        let patch = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,3 @@\n-old\n+new\n+#[test]\n+fn t() {}\n\
diff --git a/Cargo.lock b/Cargo.lock\n+++ b/Cargo.lock\n+junk\n\
diff --git a/vendor/x.rs b/vendor/x.rs\n+++ b/vendor/x.rs\n+junk\n\
diff --git a/crates/core/tests/fixtures/api/v1/a.json b/crates/core/tests/fixtures/api/v1/a.json\n+junk\n";
        assert_eq!(diff_facts(patch), DiffFacts { lines_added: 3, lines_removed: 1, files_touched: 1, tests_added: 1 });
    }
}
