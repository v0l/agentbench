use super::*;
use agentbench_core::work::{self, IssueWork, Range, WorkGroup, WorkSummary};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WorkSort {
    Group,
    Count,
    Elapsed,
    Active,
    TokensIn,
    TokensOut,
    Cost,
    Rounds,
}

impl WorkSort {
    const ALL: [(WorkSort, &'static str); 8] = [
        (WorkSort::Group, "group"),
        (WorkSort::Count, "issues"),
        (WorkSort::Elapsed, "elapsed"),
        (WorkSort::Active, "active"),
        (WorkSort::TokensIn, "tokens in"),
        (WorkSort::TokensOut, "tokens out"),
        (WorkSort::Cost, "cost"),
        (WorkSort::Rounds, "judge rounds"),
    ];

    fn value(self, g: &WorkGroup) -> f64 {
        match self {
            WorkSort::Group => 0.0,
            WorkSort::Count => g.count as f64,
            WorkSort::Elapsed => g.elapsed_ms.median,
            WorkSort::Active => g.active_ms.median,
            WorkSort::TokensIn => g.input_tokens.median,
            WorkSort::TokensOut => g.output_tokens.median,
            WorkSort::Cost => g.cost_usd.median,
            WorkSort::Rounds => g.judge_rounds.median,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorkView {
    pub project: Id,
    pub sort: WorkSort,
    pub descending: bool,
}

pub fn sorted_groups(summary: &WorkSummary, sort: WorkSort, descending: bool) -> Vec<WorkGroup> {
    let mut groups = summary.groups.clone();
    groups.sort_by(|a, b| {
        let order = match sort {
            WorkSort::Group => a.key.cmp(&b.key),
            other => other.value(a).partial_cmp(&other.value(b)).unwrap_or(std::cmp::Ordering::Equal).then(a.key.cmp(&b.key)),
        };
        if descending { order.reverse() } else { order }
    });
    groups
}

fn span(ms: f64) -> String {
    work::fmt_ms(ms)
}

fn money(c: f64) -> String {
    format!("${c:.2}")
}

fn count(n: f64) -> String {
    format!("{n:.0}")
}

fn range_line(r: &Range, f: fn(f64) -> String) -> String {
    format!("{} (range {} to {})", f(r.median), f(r.p25), f(r.p75))
}

fn group_cell(s: &work::Spread, f: fn(f64) -> String) -> String {
    format!("{} ({} to {})", f(s.median), f(s.p25), f(s.p75))
}

fn token_text(n: f64) -> String {
    tokens(n as u64)
}

pub fn summary_copy(summary: &WorkSummary) -> String {
    work::summary_csv(summary)
}

impl App {
    pub(super) fn ask_work(&mut self, issue: Id) {
        if !self.server_has(issue, agentbench_core::API_ISSUE_WORK) {
            return;
        }
        if let Some(c) = &mut self.client {
            c.issue_work(issue);
        }
    }

    pub fn open_work(&mut self, project: Id) {
        self.work_view = Some(WorkView { project, sort: WorkSort::Group, descending: false });
        if let Some(c) = &mut self.client {
            c.work_summary(project);
        }
    }

    pub fn work_report(&self, issue: Id) -> Option<&IssueWork> {
        self.work.get(&issue)
    }

    pub fn work_summary(&self, project: Id) -> Option<&WorkSummary> {
        self.work_summaries.get(&project)
    }

    pub(super) fn work_section(&mut self, ui: &mut Ui, issue: &Issue) {
        if !self.server_has(issue.id, agentbench_core::API_ISSUE_WORK) {
            return;
        }
        let Some(report) = self.work.get(&issue.id).cloned() else {
            return;
        };
        ui.add_space(6.0);
        Line::new().legend("work").size(10.0).show(ui);
        let done = report.times.finished;
        if let Some(e) = &report.estimate {
            let head = if done { "actual versus estimate" } else { "estimate" };
            match (&e.active_ms, &e.elapsed_ms, &e.cost_usd, &e.judge_rounds) {
                (Some(a), Some(el), Some(c), Some(j)) => {
                    note(ui, format!("{head}: {} comparable completed issues", e.sample), LEGEND);
                    if !e.note.is_empty() && e.status != "ok" {
                        note(ui, &e.note, FAULT);
                    }
                    let rows: [(&str, String, Option<String>); 4] = [
                        ("active", range_line(a, span), done.then(|| span(report.times.active_ms as f64))),
                        ("elapsed", range_line(el, span), done.then(|| span(report.times.elapsed_ms as f64))),
                        ("cost", range_line(c, money), done.then(|| money(report.totals.cost_usd))),
                        ("judge rounds", range_line(j, count), done.then(|| count(report.times.judge_rounds as f64))),
                    ];
                    for (name, est, actual) in rows {
                        let text = match actual {
                            Some(a) => format!("{est}, actual {a}"),
                            None => est,
                        };
                        ui.horizontal_wrapped(|ui| {
                            Line::new().legend(name).gap(8.0).value(text).size(11.5).show(ui);
                        });
                    }
                }
                _ => note(ui, format!("{head}: {}", e.note), LEGEND),
            }
            ui.add_space(4.0);
        }
        let t = &report.totals;
        ui.horizontal_wrapped(|ui| {
            Line::new()
                .legend("sessions")
                .gap(6.0)
                .value(t.sessions.to_string())
                .size(11.5)
                .show(ui);
            Line::new()
                .legend("tokens")
                .gap(6.0)
                .value(format!("{} in, {} out", tokens(t.input_tokens), tokens(t.output_tokens)))
                .size(11.5)
                .show(ui);
            Line::new().legend("cost").gap(6.0).value(money(t.cost_usd)).size(11.5).show(ui);
        });
        let w = &report.times;
        ui.horizontal_wrapped(|ui| {
            for (name, value) in [
                ("elapsed", span(w.elapsed_ms as f64)),
                ("active", span(w.active_ms as f64)),
                ("waiting", span(w.waiting_ms as f64)),
                ("restarts", w.restarts.to_string()),
                ("takeovers", w.takeovers.to_string()),
                ("judge rounds", w.judge_rounds.to_string()),
            ] {
                Line::new().legend(name).gap(6.0).value(value).size(11.5).show(ui);
            }
        });
        if w.phases.recorded() {
            note(ui, agentbench_core::work::phase_line(&w.phases), LEGEND);
        }
        if let Some(s) = &w.slow_planning {
            note(ui, s.clone(), LEGEND);
        }
        for r in &report.rows {
            let model = if r.model.is_empty() { "unknown" } else { r.model.as_str() };
            note(
                ui,
                format!(
                    "{} {} {model}, {} in, {} out, {}, active {}",
                    &r.session_id[..r.session_id.len().min(8)],
                    r.outcome,
                    tokens(r.input_tokens),
                    tokens(r.output_tokens),
                    money(r.cost_usd),
                    span(r.active_ms as f64)
                ),
                LEGEND,
            );
        }
    }

    pub(super) fn work_modal(&mut self, ctx: &egui::Context) {
        let Some(view) = self.work_view.clone() else {
            return;
        };
        let summary = self.work_summaries.get(&view.project).cloned();
        let narrow = ctx.content_rect().width() < 720.0;
        let (mut close, mut copy) = (false, false);
        let mut next = view.clone();
        let m = egui::Modal::new(egui::Id::unique("work"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 940.0));
                modal_title(ui, "Work record");
                let Some(summary) = &summary else {
                    note(ui, "Loading.", LEGEND);
                    footer(ui, |ui| {
                        close = ui.add(Key::new("close").outline(VALUE).min_width(100.0)).clicked();
                    });
                    return;
                };
                if summary.groups.is_empty() {
                    note(ui, "No completed issues in the record yet.", LEGEND);
                } else {
                    note(ui, "Each figure is the median with the 25 to 75 percent range.", LEGEND);
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        Line::new().legend("sort").size(10.0).show(ui);
                        for (sort, name) in WorkSort::ALL {
                            let marker = if sort == view.sort {
                                if view.descending { " down" } else { " up" }
                            } else {
                                ""
                            };
                            let label = format!("{name}{marker}");
                            let key = Key::new(label).outline(if sort == view.sort { READOUT } else { VALUE });
                            if ui.add(key.id_salt(("work-sort", name))).clicked() {
                                next.descending = if sort == view.sort { !view.descending } else { sort != WorkSort::Group };
                                next.sort = sort;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    let groups = sorted_groups(summary, view.sort, view.descending);
                    egui::ScrollArea::vertical().max_height(if narrow { 360.0 } else { 420.0 }).show(ui, |ui| {
                        if narrow {
                            for g in &groups {
                                ui.add_space(4.0);
                                Line::new().value(format!("{} ({} issues)", g.key, g.count)).size(12.0).show(ui);
                                for (name, text) in [
                                    ("elapsed", group_cell(&g.elapsed_ms, span)),
                                    ("active", group_cell(&g.active_ms, span)),
                                    ("tokens in", group_cell(&g.input_tokens, token_text)),
                                    ("tokens out", group_cell(&g.output_tokens, token_text)),
                                    ("cost", group_cell(&g.cost_usd, money)),
                                    ("judge rounds", group_cell(&g.judge_rounds, count)),
                                ] {
                                    ui.horizontal_wrapped(|ui| {
                                        Line::new().legend(name).gap(6.0).value(text).size(11.0).show(ui);
                                    });
                                }
                            }
                        } else {
                            egui::Grid::new("work-table").striped(true).num_columns(8).spacing([14.0, 4.0]).show(ui, |ui| {
                                for (_, name) in WorkSort::ALL {
                                    Line::new().legend(name).size(10.0).show(ui);
                                }
                                ui.end_row();
                                for g in &groups {
                                    Line::new().value(&g.key).size(11.5).show(ui);
                                    Line::new().value(g.count.to_string()).size(11.5).show(ui);
                                    for text in [
                                        group_cell(&g.elapsed_ms, span),
                                        group_cell(&g.active_ms, span),
                                        group_cell(&g.input_tokens, token_text),
                                        group_cell(&g.output_tokens, token_text),
                                        group_cell(&g.cost_usd, money),
                                        group_cell(&g.judge_rounds, count),
                                    ] {
                                        Line::new().value(text).size(11.5).show(ui);
                                    }
                                    ui.end_row();
                                }
                            });
                        }
                    });
                }
                footer(ui, |ui| {
                    if ui.add(Key::new("close").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                    if !summary.groups.is_empty() && ui.add(Key::new("copy csv").outline(VALUE).min_width(100.0)).clicked() {
                        copy = true;
                    }
                });
            });
        if copy && let Some(s) = &summary {
            ctx.copy_text(summary_copy(s));
            self.notice = Some((true, "copied the work record as CSV".into()));
        }
        if close || m.should_close() {
            self.work_view = None;
        } else {
            self.work_view = Some(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentbench_core::work::{Spread, WorkGroup};

    fn group(key: &str, count: usize, cost: f64) -> WorkGroup {
        WorkGroup { key: key.into(), count, cost_usd: Spread { median: cost, ..Default::default() }, ..Default::default() }
    }

    #[test]
    fn groups_sort_by_the_chosen_column_in_either_direction() {
        let s = WorkSummary { by: "label".into(), groups: vec![group("b", 2, 3.0), group("a", 5, 1.0), group("c", 1, 2.0)], ..Default::default() };
        let keys = |sort, down| sorted_groups(&s, sort, down).iter().map(|g| g.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(WorkSort::Group, false), ["a", "b", "c"]);
        assert_eq!(keys(WorkSort::Cost, true), ["b", "c", "a"]);
        assert_eq!(keys(WorkSort::Count, false), ["c", "b", "a"]);
    }
}
