//! Small widgets and helpers shared by the views: the hamburger, the grid key, status lamps and badges, code blocks, and the text shorteners.

use super::*;

/// The three bars that open the project list on a narrow window.
pub(super) fn hamburger(ui: &mut Ui, open: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(44.0, 44.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "projects"));
    let tint = if open {
        READOUT
    } else if resp.hovered() {
        VALUE
    } else {
        LEGEND
    };
    let p = ui.painter();
    p.rect_filled(rect, 2.0, if open { tint.gamma_multiply(0.18) } else { WELL });
    p.rect_stroke(
        rect,
        2.0,
        Stroke::new(1.0, if open || resp.hovered() { tint } else { ETCH }),
        egui::StrokeKind::Inside,
    );
    for i in -1..=1 {
        let y = rect.center().y + i as f32 * 5.0;
        p.line_segment(
            [egui::pos2(rect.left() + 9.0, y), egui::pos2(rect.right() - 9.0, y)],
            Stroke::new(1.5, tint),
        );
    }
    resp
}

/// The chat grid key: shows columns x rows and opens a board to pick a size by hovering over it.
pub(super) fn grid_picker(ui: &mut Ui, grid: Grid) -> Option<Grid> {
    let (cols, rows) = grid.dims();
    let key = ui.add(Key::new(format!("{cols} x {rows}")).outline(VALUE).min_width(64.0));
    key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "layout"));
    let mut picked = None;
    egui::Popup::from_toggle_button_response(&key).show(|ui| {
        let cell = 20.0;
        let gap = 3.0;
        let side = Grid::MAX_SIDE;
        let span = side as f32 * (cell + gap) - gap;
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(span), Sense::click());
        let over = resp.hover_pos().map(|p| {
            let at = |v: f32| (((v / (cell + gap)) as usize) + 1).min(side);
            (at(p.x - rect.left()), at(p.y - rect.top()))
        });
        let (hc, hr) = over.unwrap_or((cols, rows));
        let painter = ui.painter();
        for r in 0..side {
            for c in 0..side {
                let on = c < hc && r < hr;
                let at = rect.min + Vec2::new(c as f32 * (cell + gap), r as f32 * (cell + gap));
                let cell_rect = egui::Rect::from_min_size(at, Vec2::splat(cell));
                painter.rect_filled(
                    cell_rect,
                    2.0,
                    if on { READOUT.gamma_multiply(0.8) } else { WELL },
                );
                painter.rect_stroke(
                    cell_rect,
                    2.0,
                    Stroke::new(1.0, if on { READOUT } else { ETCH }),
                    egui::StrokeKind::Inside,
                );
            }
        }
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!("{hc} x {hr}  ({} chats)", hc * hr))
                .size(11.5)
                .color(VALUE),
        );
        if resp.clicked() {
            picked = Some(Grid::new(hc, hr));
            ui.close();
        }
    });
    picked
}

pub(super) fn session_look(s: &Session) -> (egui::Color32, String) {
    let (tint, word) = status_look(s.status);
    match &s.merging {
        Some(m) if m.phase == MergePhase::Failed => (FAULT, m.label(agentbench_core::now_ms())),
        Some(m) => (TRACE, m.label(agentbench_core::now_ms())),
        None => (tint, word.to_string()),
    }
}

pub(super) fn status_look(status: SessionStatus) -> (egui::Color32, &'static str) {
    match status {
        SessionStatus::Running => (TRACE, "working"),
        SessionStatus::Waiting => (READOUT, "needs you"),
        SessionStatus::Failed => (FAULT, "failed"),
        SessionStatus::Unavailable => (FAULT, "provider unavailable"),
        SessionStatus::Stopped => (LEGEND, "stopped"),
        SessionStatus::Idle => (OK, "idle"),
        SessionStatus::Unknown => (LEGEND, "unknown"),
    }
}

/// How many sessions are in each status, the ones that want attention first.
/// Statuses nobody is in are left out.
pub fn status_counts(sessions: &[Session]) -> Vec<(SessionStatus, usize)> {
    [
        SessionStatus::Waiting,
        SessionStatus::Failed,
        SessionStatus::Unavailable,
        SessionStatus::Running,
        SessionStatus::Idle,
        SessionStatus::Stopped,
        SessionStatus::Unknown,
    ]
    .into_iter()
    .map(|st| (st, sessions.iter().filter(|s| s.status == st && !in_gate(s)).count()))
    .filter(|(_, n)| *n > 0)
    .collect()
}

/// A chip per status across every project, so the whole fleet reads at a glance.
fn in_gate(s: &Session) -> bool {
    s.merging.as_ref().is_some_and(|m| m.phase != MergePhase::Failed)
}

pub(super) fn status_badge(ui: &mut Ui, sessions: &[Session]) {
    let counts = status_counts(sessions);
    let merging = sessions.iter().filter(|s| in_gate(s)).count();
    if counts.is_empty() && merging == 0 {
        chip(ui, "no agents", LEGEND, false);
        return;
    }
    if merging > 0 {
        chip(ui, &format!("{merging} merging"), TRACE, true);
    }
    // Right to left, so add them reversed to read left to right.
    for (status, n) in counts.into_iter().rev() {
        let (tint, word) = status_look(status);
        chip(ui, &format!("{n} {word}"), tint, status != SessionStatus::Stopped)
            .on_hover_text(format!("{n} agent chat{} {word}", if n == 1 { "" } else { "s" }));
    }
}

pub fn usage_labels(report: &agentbench_core::UsageReport, project: Option<agentbench_core::Id>, now: i64) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = report
        .quotas
        .iter()
        .filter(|q| !q.expired(now))
        .map(|q| (q.label(now), q.level(now) > 0 || q.exhausted_until(now).is_some()))
        .collect();
    if report.spend.total_usd > 0.0 {
        let mine = project
            .and_then(|id| report.spend.projects.iter().find(|p| p.project_id == id))
            .map_or(0.0, |p| p.total_usd);
        out.push((
            format!("${:.2} today, ${mine:.2} project", report.spend.today_usd),
            false,
        ));
    }
    out
}

struct UsageChip {
    inline: String,
    short: String,
    bare: String,
    hover: String,
    hot: bool,
    stale: bool,
}

fn usage_chips(report: &agentbench_core::UsageReport, project: Option<agentbench_core::Id>, now: i64, merge: bool) -> Vec<UsageChip> {
    let mut out: Vec<UsageChip> = Vec::new();
    let mut shared: Vec<(String, usize)> = Vec::new();
    for q in report.quotas.iter().filter(|q| !q.expired(now)) {
        let anonymous = agentbench_core::Quota { model: String::new(), ..q.clone() };
        let key = anonymous.chip_label(now);
        let full = q.label(now);
        let hot = q.level(now) > 0 || q.exhausted_until(now).is_some();
        let stale = q.stale_for(now).is_some();
        if let Some((_, at)) = shared.iter().filter(|_| merge).find(|(k, at)| *k == key && out[*at].hot == hot && out[*at].stale == stale) {
            let chip = &mut out[*at];
            chip.inline = key;
            chip.short = key_short(&chip.inline);
            chip.bare = format!("{:.0}%", q.used_pct);
            chip.hover = format!("{}\n{full}", chip.hover);
            continue;
        }
        shared.push((key, out.len()));
        out.push(UsageChip {
            inline: q.chip_label(now),
            short: full.split(", ").next().unwrap_or(&full).to_string(),
            bare: format!("{:.0}%", q.used_pct),
            hover: full,
            hot,
            stale,
        });
    }
    if let Some((text, _)) = usage_labels(report, project, now).into_iter().find(|(t, _)| t.contains(" today, ")) {
        let short = text.split(", ").next().unwrap_or(&text).replace(" today", "");
        out.push(UsageChip { inline: short.clone(), bare: short.clone(), short, hover: text, hot: false, stale: false });
    }
    out
}

fn key_short(label: &str) -> String {
    label.split(" resets ").next().unwrap_or(label).to_string()
}

pub(super) fn has_usage_chips(report: Option<&agentbench_core::UsageReport>, project: Option<agentbench_core::Id>) -> bool {
    report.is_some_and(|r| !usage_chips(r, project, agentbench_core::now_ms(), true).is_empty())
}

pub(super) fn usage_badges(
    ui: &mut Ui,
    report: Option<&agentbench_core::UsageReport>,
    project: Option<agentbench_core::Id>,
    narrow: bool,
    right_to_left: bool,
) -> bool {
    let Some(report) = report else { return false };
    let now = agentbench_core::now_ms();
    let mut chips = usage_chips(report, project, now, narrow);
    if right_to_left {
        chips.reverse();
    }
    let mut tapped = false;
    for (i, c) in chips.into_iter().enumerate() {
        let text = if narrow || chip_fits(ui, &c.inline) {
            &c.inline
        } else if chip_fits(ui, &c.short) {
            &c.short
        } else {
            &c.bare
        };
        let r = chip(ui, text, if c.hot { READOUT } else { LEGEND }, c.hot);
        let tint = if c.hot { READOUT } else { LEGEND };
        if c.stale {
            ui.painter().circle_filled(r.rect.right_top() + Vec2::new(-4.0, 4.0), 2.5, tint);
        }
        let phone = narrow || ui.ctx().content_rect().width() < 720.0 || ui.ctx().content_rect().height() < 480.0;
        let tap = if phone {
            r.rect.expand2(Vec2::new(0.0, ((agent_ui::key::TAP_SHORT - r.rect.height()) / 2.0).max(0.0))).intersect(ui.ctx().content_rect())
        } else {
            r.rect
        };
        let r = ui.interact(tap, ui.scope_id().with(("usage chip", i)), Sense::click());
        let label = if c.stale { format!("{text} (stale)") } else { text.clone() };
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        tapped |= r.clicked();
        r.on_hover_text(c.hover);
    }
    tapped
}

#[cfg(unix)]
fn local_offset_secs(ms: i64) -> Option<i64> {
    let t = ms.div_euclid(1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    Some(tm.tm_gmtoff as i64)
}

#[cfg(windows)]
fn local_offset_secs(ms: i64) -> Option<i64> {
    let secs = ms.div_euclid(1000);
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_s(&mut tm, &t) } != 0 {
        return None;
    }
    let local = tm.tm_hour as i64 * 3600 + tm.tm_min as i64 * 60 + tm.tm_sec as i64;
    let drift = (local - secs.rem_euclid(86_400)).rem_euclid(86_400);
    Some(if drift > 14 * 3600 { drift - 86_400 } else { drift })
}

#[cfg(not(any(unix, windows)))]
fn local_offset_secs(_ms: i64) -> Option<i64> {
    None
}

pub(super) fn format_local_clock(ms: i64, offset_secs: i64) -> String {
    let local = ms.div_euclid(1000) + offset_secs;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let day = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    format!("{day} {:02}:{:02} local", secs / 3600, secs / 60 % 60)
}

fn local_clock(ms: i64) -> Option<String> {
    local_offset_secs(ms).map(|offset| format_local_clock(ms, offset))
}


pub fn quota_sheet_lines(report: &agentbench_core::UsageReport, project: Option<agentbench_core::Id>, now: i64) -> Vec<String> {
    let mut out = Vec::new();
    for q in report.quotas.iter().filter(|q| !q.expired(now)) {
        out.push(q.chip_label(now));
        if let Some(t) = q.exhausted_until(now).or((q.resets_at > now).then_some(q.resets_at)) {
            out.push(format!("resets {}", agentbench_core::clock_hm(t)));
            if let Some(local) = local_clock(t) {
                out.push(format!("resets {local}"));
            }
        }
        out.push(q.hint(now));
        if let Some(age) = q.stale_for(now) {
            out.push(format!("updated {} min ago", age / 60_000));
        }
    }
    if report.spend.total_usd > 0.0 {
        out.extend(usage_labels(report, project, now).into_iter().map(|(t, _)| t).filter(|t| t.contains(" today, ")));
    }
    out
}

pub(super) fn section_panel(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(CHASSIS)
        .stroke(Stroke::new(1.0, ETCH))
        .corner_radius(3)
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

pub(super) fn level_slider(
    ui: &mut Ui,
    label: &str,
    level: agentbench_core::Automation,
    inherited: bool,
    width: f32,
) -> Option<agentbench_core::Automation> {
    use agentbench_core::Automation;
    let stops = Automation::ALL.len();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, if agent_ui::key::phone(ui.ctx()) { agent_ui::key::TAP } else { 18.0 }), Sense::click_and_drag());
    let pad = 7.0;
    let x_of = |i: usize| rect.left() + pad + (rect.width() - 2.0 * pad) * i as f32 / (stops - 1) as f32;
    let mut picked = None;
    if let Some(p) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.dragged())
    {
        let nearest = (0..stops)
            .min_by(|a, b| (x_of(*a) - p.x).abs().total_cmp(&(x_of(*b) - p.x).abs()))
            .unwrap_or(0);
        picked = Some(Automation::from_rank(nearest as u8));
    }
    let rank = level.rank() as usize;
    ui.input(|i| {
        use egui::accesskit::{Action, ActionData};
        for r in i.accesskit_action_requests(resp.id, Action::SetValue) {
            if let Some(ActionData::NumericValue(v)) = r.data {
                picked = Some(Automation::from_rank(v.round().clamp(0.0, (stops - 1) as f64) as u8));
            }
        }
        if i.has_accesskit_action_request(resp.id, Action::Increment) && rank + 1 < stops {
            picked = Some(Automation::from_rank(rank as u8 + 1));
        }
        if i.has_accesskit_action_request(resp.id, Action::Decrement) && rank > 0 {
            picked = Some(Automation::from_rank(rank as u8 - 1));
        }
    });
    if resp.has_focus() {
        ui.input(|i| {
            if i.key_pressed(egui::Key::ArrowRight) && rank + 1 < stops {
                picked = Some(Automation::from_rank(rank as u8 + 1));
            }
            if i.key_pressed(egui::Key::ArrowLeft) && rank > 0 {
                picked = Some(Automation::from_rank(rank as u8 - 1));
            }
        });
    }
    let value = picked.unwrap_or(level);
    resp.widget_info(|| egui::WidgetInfo::slider(true, value.rank() as f64, label));
    ui.ctx().accesskit_node_builder(resp.id, |b| {
        use egui::accesskit::Action;
        b.set_min_numeric_value(0.0);
        b.set_max_numeric_value((stops - 1) as f64);
        b.set_numeric_value_step(1.0);
        b.set_value(value.label().to_string());
        b.add_action(Action::SetValue);
        b.add_action(Action::Increment);
        b.add_action(Action::Decrement);
    });
    let tint = if inherited { READOUT_DIM } else { READOUT };
    let p = ui.painter();
    let y = rect.center().y;
    p.line_segment([egui::pos2(x_of(0), y), egui::pos2(x_of(stops - 1), y)], Stroke::new(2.0, ETCH));
    p.line_segment([egui::pos2(x_of(0), y), egui::pos2(x_of(value.rank() as usize), y)], Stroke::new(2.0, tint));
    for i in 0..stops {
        let lit = i <= value.rank() as usize;
        p.circle_filled(egui::pos2(x_of(i), y), 2.5, if lit { tint } else { ETCH });
    }
    let handle = egui::pos2(x_of(value.rank() as usize), y);
    let edge = if resp.hovered() || resp.has_focus() { VALUE } else { tint };
    p.circle_filled(handle, 6.0, WELL);
    p.circle_stroke(handle, 6.0, Stroke::new(2.0, edge));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(value.about());
    picked.filter(|p| *p != level || inherited)
}

/// One choice on its own row, with a tick box for several picks or a dot for one.
pub(super) fn level_picker(
    ui: &mut Ui,
    current: Option<agentbench_core::ModelLevel>,
) -> Option<Option<agentbench_core::ModelLevel>> {
    use agentbench_core::ModelLevel;
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        let options = [
            (Some(ModelLevel::Low), "low"),
            (Some(ModelLevel::Med), "med"),
            (Some(ModelLevel::High), "high"),
            (None, "default"),
        ];
        for (level, text) in options {
            let on = current.filter(|l| *l != ModelLevel::Unknown) == level;
            let label = format!("model {text}");
            let r = ui.scope(|ui| tab_chip(ui, text, READOUT, on)).inner;
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label.clone()));
            if r.clicked() && !on {
                picked = Some(level);
            }
        }
    });
    picked
}

pub(super) fn header_chip(ui: &mut Ui, text: &str, tint: egui::Color32, lit: bool) -> egui::Response {
    let shown = cut_to_chip(ui, text, egui_bench::text::room(ui));
    let r = chip(ui, &shown, tint, lit);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("chip {text}")));
    if shown == text { r } else { r.on_hover_text(text) }
}

fn chip_width(ui: &Ui, text: &str) -> f32 {
    let job = egui_bench::text::caps(text, egui_bench::theme::legend_font(10.5), egui::Color32::WHITE, 1.4);
    ui.fonts_mut(|f| f.layout_job(job)).size().x + 14.0
}

fn cut_to_chip<'a>(ui: &Ui, text: &'a str, room: f32) -> std::borrow::Cow<'a, str> {
    if chip_width(ui, text) <= room {
        return text.into();
    }
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let cut = |at: usize| format!("{}…", text[..at].trim_end());
    let fitting = ends.partition_point(|&at| chip_width(ui, &cut(at)) <= room);
    cut(ends[fitting.saturating_sub(1)]).into()
}

pub(super) fn chip_fits(ui: &Ui, text: &str) -> bool {
    chip_width(ui, text) <= ui.available_width()
}

pub(super) fn blocked_word(sessions: &[&agentbench_core::Session]) -> Option<&'static str> {
    let verdicts = sessions.iter().filter_map(|s| s.verdict.as_deref());
    let mut word = None;
    for v in verdicts {
        match v {
            "blocked" => return Some("blocked"),
            "waiting_on_user" => word = Some("needs you"),
            _ => {}
        }
    }
    word
}

pub(super) fn tab_chip(ui: &mut Ui, text: &str, tint: egui::Color32, on: bool) -> egui::Response {
    tab_chip_as(ui, text, text, tint, on)
}

pub(super) fn tab_chip_as(ui: &mut Ui, text: &str, name: &str, tint: egui::Color32, on: bool) -> egui::Response {
    let font = egui::FontId::proportional(11.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, tint);
    let tall = if agent_ui::key::phone(ui.ctx()) { agent_ui::key::TAP } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(
        (galley.size() + Vec2::new(16.0, 8.0)).max(Vec2::new(0.0, tall)),
        Sense::hover(),
    );
    let resp = ui.interact(rect, ui.scope_id().with(("tab", text)), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, on, name.to_string())
    });
    let fill = if on {
        tint.gamma_multiply(0.18)
    } else if resp.hovered() {
        tint.gamma_multiply(0.08)
    } else {
        egui::Color32::TRANSPARENT
    };
    let edge = if on || resp.hovered() { tint } else { ETCH };
    ui.painter().rect_filled(rect, 3.0, fill);
    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, tint);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A dialog's width: what it wants, but never wider than the screen less a margin.
pub(super) fn modal_width(ctx: &egui::Context, wanted: f32) -> f32 {
    wanted.min((ctx.content_rect().width() - 24.0).max(200.0))
}

pub(super) fn ago(ms: i64) -> String {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(ms);
    agent_ui::widgets::ago(ms, now)
}

pub(super) fn tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

pub(super) fn short_about(about: &str) -> String {
    match about.split_once(" at ") {
        Some((model, _)) => format!("default {model}"),
        None => about.to_string(),
    }
}

pub(super) fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.trim_end_matches('/').rsplit('/').take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// The chat a `agentbench://open?session=…` link names, as a notification's tap carries.
pub(super) fn chat_in_link(link: &str) -> Option<SessionId> {
    let link = link.trim();
    let query = link.strip_prefix("agentbench://open?")?;
    query.split('&').find_map(|kv| kv.strip_prefix("session=")).and_then(|v| v.parse().ok())
}

/// Words a debug build takes as heard speech, from `agentbench://speak?partial=a+b&n=1`, so a
/// script can dictate on an emulator with no microphone. `final=` ends the take.
pub(super) fn speech_in_link(link: &str) -> Option<(String, bool)> {
    let query = link.trim().strip_prefix("agentbench://speak?")?;
    query.split('&').find_map(|kv| {
        let (key, value) = kv.split_once('=')?;
        let last = match key {
            "partial" => false,
            "final" => true,
            _ => return None,
        };
        Some((value.replace('+', " "), last))
    })
}


pub(super) fn server_status(ui: &mut Ui, up: bool, text: &str) {
    status(ui, up, text);
}

pub(super) fn tap_toggle(ui: &mut Ui, text: &str, on: bool) -> egui::Response {
    if !agent_ui::key::phone(ui.ctx()) {
        return toggle(ui, text, on);
    }
    let tint = if on { READOUT } else { LEGEND };
    let galley = egui_bench::text::lay(
        ui,
        egui_bench::text::caps(text, egui_bench::theme::legend_font(11.5), tint, 0.0),
        egui_bench::text::room(ui) - 26.0,
    );
    let size = (galley.size() + Vec2::new(26.0, 7.0)).max(Vec2::new(0.0, agent_ui::key::TAP));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let lit = on || resp.hovered();
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if on { tint.gamma_multiply(0.18) } else { WELL };
        p.rect_filled(rect, 2.0, fill);
        p.rect_stroke(rect, 2.0, Stroke::new(1.0, if lit { tint } else { ETCH }), egui::StrokeKind::Inside);
        let tick = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 11.0, rect.center().y),
            Vec2::splat(8.0),
        );
        p.rect_stroke(tick, 1.0, Stroke::new(1.0, if lit { tint } else { LEGEND }), egui::StrokeKind::Inside);
        if on {
            p.rect_filled(tick.shrink(2.0), 0.0, tint);
        }
        p.galley(egui::pos2(tick.right() + 6.0, rect.center().y - galley.size().y / 2.0), galley, tint);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::format_local_clock;

    #[test]
    fn local_clock_applies_the_offset_and_the_weekday() {
        let thu_2330_utc = 23 * 3_600_000 + 30 * 60_000;
        assert_eq!(format_local_clock(thu_2330_utc, 0), "Thu 23:30 local");
        assert_eq!(format_local_clock(thu_2330_utc, 3600), "Fri 00:30 local");
        assert_eq!(format_local_clock(thu_2330_utc, -5 * 3600), "Thu 18:30 local");
        assert_eq!(format_local_clock(30 * 60_000, -3600), "Wed 23:30 local");
        assert_eq!(format_local_clock(thu_2330_utc, 19_800), "Fri 05:00 local");
    }
}
