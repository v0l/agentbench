use super::*;
use agentbench_core::{AreaReading, HostPressure, PressureArea, PressureState};
use egui::text::LayoutJob;
use egui::{Rect, TextFormat, pos2};

pub(super) const CELL_MIN: f32 = 130.0;
const GAP: f32 = 8.0;
const LABEL_H: f32 = 13.0;
const BAR_H: f32 = 6.0;
const CULPRIT_H: f32 = 13.0;
const DOT: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Row,
    Pairs,
    Dots,
}

pub(super) fn mode_for(width: f32, cells: usize) -> Mode {
    if cells == 0 {
        Mode::Dots
    } else if width >= CELL_MIN * cells as f32 + GAP * (cells as f32 - 1.0) {
        Mode::Row
    } else if width >= CELL_MIN * 2.0 + GAP {
        Mode::Pairs
    } else {
        Mode::Dots
    }
}

pub(super) fn tint(state: PressureState) -> egui::Color32 {
    match state {
        PressureState::Critical => FAULT,
        PressureState::Pressure => WARN,
        _ => TRACE,
    }
}

fn rank(state: PressureState) -> u8 {
    match state {
        PressureState::Critical => 2,
        PressureState::Pressure => 1,
        _ => 0,
    }
}

pub(super) fn short_status(a: &agentbench_core::AutopilotState) -> String {
    if !a.enabled {
        return "paused".into();
    }
    if a.idle {
        return "idle, no eligible issues".into();
    }
    let base = format!("running {} of {}", a.workers, a.cap);
    match a.pressure.as_ref().filter(|p| p.enabled) {
        Some(p) if p.state == PressureState::Critical => format!("{base}, starts paused"),
        Some(p) if p.state == PressureState::Pressure => {
            format!("{base}, scaled to {}", p.effective_cap)
        }
        Some(p) if p.effective_cap < p.configured_cap => {
            format!("{base}, recovering to {}", p.configured_cap)
        }
        _ => base,
    }
}

fn worst(areas: &[AreaReading]) -> Option<&AreaReading> {
    areas.iter().max_by(|a, b| rank(a.state).cmp(&rank(b.state)).then(a.level.total_cmp(&b.level)))
}

fn culprit_label(a: &AreaReading) -> Option<String> {
    let top = a.top.first()?;
    Some(top.short_label())
}

fn fitted(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::default();
    job.append(text, 0.0, TextFormat { font_id: font, color, ..Default::default() });
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    ui.fonts_mut(|f| f.layout_job(job))
}

fn cell_height(with_culprit: bool) -> f32 {
    (LABEL_H + 2.0 + BAR_H + if with_culprit { 2.0 + CULPRIT_H } else { 0.0 }).max(30.0)
}

fn paint_cell(
    ui: &mut Ui,
    rect: Rect,
    a: &AreaReading,
    with_culprit: bool,
    open: bool,
) -> egui::Response {
    let id = egui::Id::unique(("pressure_cell", a.area.as_str()));
    let resp = ui.interact(rect, id, Sense::click());
    let color = tint(a.state);
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!(
                "{} {}, {:.0} percent, {}, {}",
                a.area.as_str(),
                a.state.as_str(),
                a.level * 100.0,
                a.text,
                culprit_label(a).unwrap_or_default()
            ),
        )
    });
    let p = ui.painter_at(rect);
    let label = fitted(
        ui,
        &a.area.short().to_uppercase(),
        legend_font(10.0),
        if open { READOUT } else { LEGEND },
        rect.width(),
    );
    let label_w = label.size().x;
    p.galley(pos2(rect.left(), rect.top()), label.clone(), LEGEND);
    let room = (rect.width() - label_w - 6.0).max(0.0);
    if room > 8.0 && !a.text.is_empty() {
        let text = fitted(ui, &a.text, figure(10.0), VALUE, room);
        let at =
            pos2(rect.right() - text.size().x, rect.top() + (label.size().y - text.size().y) / 2.0);
        p.galley(at, text, VALUE);
    }
    let bar_rect = Rect::from_min_size(
        pos2(rect.left(), rect.top() + LABEL_H + 2.0),
        egui::vec2(rect.width(), BAR_H),
    );
    bar(&p, bar_rect, a.level.max(0.02), color);
    if with_culprit
        && a.state != PressureState::Ok
        && let Some(who) = culprit_label(a)
    {
        let g = fitted(ui, &who, figure(10.0), color, rect.width());
        p.galley(pos2(rect.left(), bar_rect.bottom() + 2.0), g, color);
    }
    if open {
        p.rect_stroke(
            rect.expand(2.0),
            2.0,
            Stroke::new(1.0, READOUT.gamma_multiply(0.5)),
            egui::StrokeKind::Outside,
        );
    }
    resp
}

fn paint_dots(ui: &mut Ui, areas: &[AreaReading]) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, LABEL_H + 2.0), Sense::click());
    let p = ui.painter_at(rect);
    let y = rect.center().y;
    let mut x = rect.left();
    for a in areas {
        p.circle_filled(pos2(x + DOT, y), DOT, tint(a.state));
        x += DOT * 2.0 + 4.0;
    }
    let worst = worst(areas);
    let text = worst
        .map(|a| match (a.state, culprit_label(a)) {
            (PressureState::Ok, _) | (_, None) => format!("{} {}", a.area.short(), a.text),
            (_, Some(who)) => format!("{} {who}", a.area.short()),
        })
        .unwrap_or_default();
    let color = worst.map_or(LEGEND, |a| tint(a.state));
    let g = fitted(ui, &text, figure(10.0), color, (rect.right() - x - 4.0).max(0.0));
    p.galley(pos2(x + 4.0, y - g.size().y / 2.0), g, color);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, "host pressure"));
}

fn contributor_rows(ui: &mut Ui, a: &AreaReading, open: &mut Option<agentbench_core::SessionId>) {
    let of = if a.of.is_empty() {
        a.area.as_str().to_string()
    } else {
        format!("{}, {}", a.area.as_str(), a.of)
    };
    let ours = if a.top.iter().any(|t| !t.is_session()) {
        format!(", our sessions {:.0}%", a.ours * 100.0)
    } else {
        String::new()
    };
    Line::new()
        .legend("top")
        .size(10.0)
        .tint(LEGEND)
        .gap(8.0)
        .note(format!("{of}{ours}"))
        .size(10.5)
        .elided(ui);
    if a.top.is_empty() {
        Line::new().note("no one named: the readings are too new").size(10.5).elided(ui);
    }
    for t in &a.top {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if let Some(sid) = t.session_id.filter(|_| t.is_session()) {
                let key = ui.add(Key::new("open").outline(VALUE));
                key.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        format!("open session {}", t.long_label()),
                    )
                });
                if key.clicked() {
                    *open = Some(sid);
                }
            }
            let place =
                if t.project.is_empty() { String::new() } else { format!(" {}", t.project) };
            let row = Line::new()
                .measured(format!("{:.0}%", t.share * 100.0))
                .size(11.0)
                .gap(6.0)
                .value(t.long_label())
                .size(11.0)
                .note(&place)
                .size(10.5)
                .gap(6.0)
                .note(&t.value_text)
                .size(10.5)
                .elided(ui);
            row.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Label,
                    true,
                    format!("{:.0}% {}{place} {}", t.share * 100.0, t.long_label(), t.value_text),
                )
            });
        });
        if !t.detail.is_empty() {
            Line::new().note(&t.detail).size(10.0).elided(ui);
        }
    }
}

pub(super) fn show(ui: &mut Ui, p: &HostPressure) -> Option<agentbench_core::SessionId> {
    let areas = &p.areas;
    if areas.is_empty() {
        return None;
    }
    let width = ui.available_width();
    let mode = mode_for(width, areas.len());
    let expanded_id = egui::Id::unique("pressure_expanded");
    let expanded: Option<String> = ui.ctx().data(|d| d.get_temp(expanded_id));
    let mut toggled: Option<String> = None;
    match mode {
        Mode::Dots => {
            ui.add_space(2.0);
            paint_dots(ui, areas);
        }
        Mode::Row | Mode::Pairs => {
            let per_row = if mode == Mode::Row { areas.len() } else { 2 };
            let with_culprit =
                areas.iter().any(|a| a.state != PressureState::Ok && !a.top.is_empty());
            let h = cell_height(with_culprit);
            let rows = areas.len().div_ceil(per_row);
            let cell_w = (width - GAP * (per_row as f32 - 1.0)) / per_row as f32;
            let row_gap = 6.0;
            let (block, _) = ui.allocate_exact_size(
                egui::vec2(width, rows as f32 * h + (rows as f32 - 1.0) * row_gap),
                Sense::hover(),
            );
            for (i, a) in areas.iter().enumerate() {
                let (row, col) = (i / per_row, i % per_row);
                let min = pos2(
                    block.left() + col as f32 * (cell_w + GAP),
                    block.top() + row as f32 * (h + row_gap),
                );
                let rect = Rect::from_min_size(min, egui::vec2(cell_w, h));
                let open = expanded.as_deref() == Some(a.area.as_str());
                let resp = paint_cell(ui, rect, a, with_culprit, open);
                if resp.clicked() {
                    toggled = Some(a.area.as_str().to_string());
                }
                if !a.of.is_empty() {
                    resp.on_hover_text(format!("{}: {}", a.area.as_str(), a.of));
                }
            }
        }
    }
    let mut open_session = None;
    let shown = expanded.as_deref().and_then(|e| areas.iter().find(|a| a.area.as_str() == e));
    if let Some(a) = shown {
        ui.add_space(4.0);
        contributor_rows(ui, a, &mut open_session);
    }
    if !p.ignored.is_empty() {
        ui.add_space(2.0);
        Line::new()
            .legend("ignored")
            .size(10.0)
            .tint(LEGEND)
            .gap(8.0)
            .note(&p.ignored)
            .size(10.5)
            .elided(ui)
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, p.ignored.clone()));
    }
    if let Some(t) = toggled {
        let next = if expanded.as_deref() == Some(t.as_str()) { None } else { Some(t) };
        ui.ctx().data_mut(|d| match next {
            Some(v) => {
                d.insert_temp(expanded_id, v);
            }
            None => {
                d.remove::<String>(expanded_id);
            }
        });
    }
    open_session
}

pub(super) fn with_disk(mut p: HostPressure, disk_low_free: u64) -> HostPressure {
    if disk_low_free > 0 && !p.areas.iter().any(|a| a.area == PressureArea::Disk) {
        p.areas.push(AreaReading {
            area: PressureArea::Disk,
            level: 1.0,
            state: PressureState::Pressure,
            text: format!("{} free", agentbench_core::disk::gb_text(disk_low_free)),
            ..Default::default()
        });
    }
    p
}

const DEFAULT_LINE: f32 = 80.0;
const DEFAULT_HOLD: f32 = 60.0;

fn measure_now(a: &agentbench_core::AutopilotState, name: &str) -> String {
    let ten = a.pressure.as_ref().and_then(|p| p.measures.iter().find(|m| m.measure == name)).and_then(|m| m.ten);
    ten.map_or("no reading".to_string(), |v| format!("{v:.0} now"))
}

fn patch_for(name: &str, value: f32) -> agentbench_core::AutopilotPatch {
    let mut p = agentbench_core::AutopilotPatch::default();
    match name {
        "disk" => p.pressure_disk_pct = Some(value),
        "cpu" => p.pressure_cpu_pct = Some(value),
        "ram" => p.pressure_ram_pct = Some(value),
        _ => p.pressure_hold_secs = Some(value as u64),
    }
    p
}

fn line_row(ui: &mut Ui, name: &str, text: &str, saved: f32, default: f32, hold: bool) -> Option<agentbench_core::AutopilotPatch> {
    let id = ui.scope_id().with(("pressure_line_draft", name));
    let mut draft: f32 = ui.ctx().data(|d| d.get_temp(id)).unwrap_or(saved);
    let mut patch = None;
    let narrow = ui.available_width() < 360.0;
    let say = |ui: &mut Ui| {
        Line::new().note(text).size(10.5).elided(ui).widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    };
    let mut edit = |ui: &mut Ui| {
        let drag = if hold {
            egui::DragValue::new(&mut draft).range(1.0..=3600.0).fixed_decimals(0).suffix(" s")
        } else {
            egui::DragValue::new(&mut draft).range(1.0..=100.0).speed(0.5).fixed_decimals(0).suffix("%")
        };
        let r = ui.add(drag);
        let label = if hold { "pressure hold seconds".to_string() } else { format!("{name} pressure line") };
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, label.clone()));
        if r.changed() {
            ui.ctx().data_mut(|d| d.insert_temp(id, draft));
        }
        if r.drag_stopped() || r.lost_focus() {
            ui.ctx().data_mut(|d| d.remove::<f32>(id));
            if (draft - saved).abs() > f32::EPSILON {
                patch = Some(patch_for(name, draft));
            }
        }
        if (saved - default).abs() > f32::EPSILON {
            let key = ui.add(Key::new("reset").outline(VALUE));
            key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("reset {name} pressure")));
            if key.clicked() {
                ui.ctx().data_mut(|d| d.remove::<f32>(id));
                patch = Some(patch_for(name, default));
            }
        }
    };
    if narrow {
        say(ui);
        ui.horizontal(|ui| edit(ui));
    } else {
        ui.horizontal(|ui| {
            ui.allocate_ui(Vec2::new(200.0, 18.0), |ui| {
                ui.set_width(200.0);
                say(ui);
            });
            edit(ui);
        });
    }
    patch
}

pub(super) fn lines_editor(ui: &mut Ui, a: &agentbench_core::AutopilotState) -> Option<agentbench_core::AutopilotPatch> {
    if a.pressure_disk_pct <= 0.0 {
        return None;
    }
    let mut patch = None;
    for (name, saved) in [("disk", a.pressure_disk_pct), ("cpu", a.pressure_cpu_pct), ("ram", a.pressure_ram_pct)] {
        let text = format!("{name} {}, line {saved:.0}", measure_now(a, name));
        patch = line_row(ui, name, &text, saved, DEFAULT_LINE, false).or(patch);
    }
    let hold = a.pressure_hold_secs as f32;
    let text = format!("hold {hold:.0} s over the line");
    line_row(ui, "hold", &text, hold, DEFAULT_HOLD, true).or(patch)
}
