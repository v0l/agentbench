use crate::form::field;
use crate::key::Key;
use egui::{Color32, Pos2, Sense, Stroke, Ui, Vec2};
use egui_bench::prelude::*;
use std::hash::Hash;

pub const FACT_COLUMN: f32 = 120.0;
pub const STACK_BELOW: f32 = 330.0;
const LIST_OPEN_MAX: f32 = 160.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Normal,
    High,
    Severe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Allow,
    AllowSession,
    Deny,
    DenyWithReason,
}

#[derive(Clone, Copy, Debug)]
pub struct ChoiceView<'a> {
    pub label: &'a str,
    pub role: Role,
}

#[derive(Clone, Copy, Debug)]
pub struct Decided<'a> {
    pub label: &'a str,
    pub reason: &'a str,
    pub allowed: bool,
    pub by: &'a str,
    pub at: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub struct ApprovalView<'a> {
    pub kind: &'a str,
    pub weight: Weight,
    pub title: &'a str,
    pub reason: &'a str,
    pub facts: Vec<(&'a str, &'a str)>,
    pub list_label: &'a str,
    pub list: Vec<&'a str>,
    pub choices: Vec<ChoiceView<'a>>,
    pub decided: Option<Decided<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub choice: usize,
    pub reason: String,
}

#[derive(Clone, Default)]
struct State {
    list_open: bool,
    asking_why: bool,
    why: String,
}

pub fn tint(weight: Weight) -> Color32 {
    match weight {
        Weight::Normal => READOUT,
        Weight::High => WARN,
        Weight::Severe => FAULT,
    }
}

fn weight_word(weight: Weight) -> &'static str {
    match weight {
        Weight::Normal => "needs your yes",
        Weight::High => "risky",
        Weight::Severe => "hard to undo",
    }
}

fn icon(ui: &mut Ui, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    let c = rect.center();
    let pts = vec![
        Pos2::new(c.x, rect.top() + 1.0),
        Pos2::new(rect.right() - 0.5, rect.bottom() - 1.5),
        Pos2::new(rect.left() + 0.5, rect.bottom() - 1.5),
    ];
    let p = ui.painter();
    p.add(egui::Shape::convex_polygon(pts, colour.gamma_multiply(0.18), Stroke::new(1.4, colour)));
    p.line_segment(
        [Pos2::new(c.x, c.y - 3.5), Pos2::new(c.x, c.y + 1.5)],
        Stroke::new(1.6, colour),
    );
    p.circle_filled(Pos2::new(c.x, c.y + 4.2), 1.1, colour);
}

fn fact_rows(ui: &mut Ui, facts: &[(&str, &str)]) {
    let stacked = ui.available_width() < STACK_BELOW;
    for (label, value) in facts {
        if stacked {
            Line::new().legend(label).size(10.0).tint(LEGEND).show(ui);
            Line::new().value(*value).size(11.0).wrapped(ui);
        } else {
            Line::new().legend(label).hanging(
                ui,
                FACT_COLUMN,
                Line::new().value(*value).size(11.0),
            );
        }
    }
}

fn list_block(ui: &mut Ui, id: egui::Id, state: &mut State, label: &str, items: &[&str]) {
    if items.is_empty() {
        return;
    }
    let mark = if state.list_open { "v" } else { ">" };
    let head = format!("{mark}  {label}: {}", items.len());
    let r = ui.add(
        egui::Label::new(egui::RichText::new(head).font(legend_font(11.0)).color(VALUE))
            .sense(Sense::click()),
    );
    r.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Button,
            true,
            state.list_open,
            format!("{label}, {}", items.len()),
        )
    });
    if r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if r.clicked() {
        state.list_open = !state.list_open;
    }
    if !state.list_open {
        return;
    }
    let width = ui.available_width();
    egui::ScrollArea::vertical()
        .id_salt((id, "list"))
        .max_height(LIST_OPEN_MAX)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_max_width(width);
            for item in items {
                Line::new().value(*item).size(11.0).wrapped(ui);
            }
        });
}

fn escape_pressed(ui: &Ui) -> bool {
    !ui.ctx().text_edit_focused() && ui.input(|i| i.key_pressed(egui::Key::Escape))
}

pub fn approval(ui: &mut Ui, id: impl Hash + std::fmt::Debug, view: &ApprovalView) -> Option<Pick> {
    let key = egui::Id::unique(("approval", &id));
    let mut state = ui.ctx().data(|d| d.get_temp::<State>(key)).unwrap_or_default();
    let decided = view.decided.is_some();
    let colour = if decided { ETCH } else { tint(view.weight) };
    let mut picked: Option<Pick> = None;
    card(
        ui,
        Some(colour),
        |ui| {
            icon(ui, if decided { LEGEND } else { colour });
            if decided {
                Line::new().legend(view.kind).elided(ui);
            } else {
                let word = Line::new().legend(weight_word(view.weight)).size(10.0).tint(colour);
                let reserve = word.measure(ui).x + 12.0;
                let room = (ui.available_width() - reserve).max(40.0);
                ui.allocate_ui(Vec2::new(room, 18.0), |ui| {
                    Line::new().legend(view.kind).elided(ui);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    word.show(ui);
                });
            }
        },
        |ui| {
            Line::new().value(view.title).size(12.5).wrapped(ui);
            let compact = state.asking_why && view.decided.is_none();
            if !view.reason.is_empty() && !compact {
                ui.horizontal_top(|ui| {
                    Line::new().legend("agent says").size(10.0).tint(LEGEND).show(ui);
                });
                rail_block(ui, ETCH, egui::Color32::TRANSPARENT, |ui| {
                    Line::new().note(view.reason).wrapped(ui);
                });
            }
            ui.add_space(2.0);
            if !compact {
                fact_rows(ui, &view.facts);
                list_block(ui, key, &mut state, view.list_label, &view.list);
            }
            ui.add_space(6.0);
            if let Some(d) = view.decided {
                let tint = if d.allowed { OK } else { FAULT };
                let mut line =
                    Line::new().legend(if d.allowed { "allowed" } else { "denied" }).tint(tint);
                line = line.gap(8.0).value(d.label).size(11.0);
                if !d.by.is_empty() {
                    line = line.gap(8.0).note(format!("by {}", d.by)).size(10.5);
                }
                if let Some(at) = d.at {
                    line = line.gap(6.0).note(at).size(10.5);
                }
                line.wrapped(ui);
                if !d.reason.is_empty() {
                    Line::new()
                        .legend("you told it")
                        .gap(8.0)
                        .note(d.reason)
                        .size(11.0)
                        .wrapped(ui);
                }
                return;
            }
            if state.asking_why {
                let deny = view.choices.iter().position(|c| c.role == Role::DenyWithReason);
                note(ui, "Say why, the agent reads it.", LEGEND);
                let r = field(ui, &mut state.why, "why not");
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal_wrapped(|ui| {
                    let ready = !state.why.trim().is_empty();
                    let send = ui.add(Key::new("send denial").solid(FAULT).enabled(ready));
                    let back = ui.add(Key::new("back").outline(VALUE));
                    if (send.clicked() || enter)
                        && ready
                        && let Some(i) = deny
                    {
                        picked = Some(Pick { choice: i, reason: state.why.trim().to_string() });
                    }
                    if back.clicked() {
                        state.asking_why = false;
                    }
                });
                return;
            }
            ui.horizontal_wrapped(|ui| {
                for (i, c) in view.choices.iter().enumerate() {
                    let k = Key::new(c.label).id_salt((&id, i));
                    let k = match c.role {
                        Role::Allow => k.solid(colour),
                        Role::AllowSession => k.outline(colour),
                        Role::Deny => k.outline(VALUE),
                        Role::DenyWithReason => k.outline(LEGEND),
                    };
                    let r = ui.add(k);
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, c.label));
                    if !r.clicked() {
                        continue;
                    }
                    if c.role == Role::DenyWithReason {
                        state.asking_why = true;
                    } else {
                        picked = Some(Pick { choice: i, reason: String::new() });
                    }
                }
            });
            if escape_pressed(ui)
                && let Some(i) = view.choices.iter().position(|c| c.role == Role::Deny)
            {
                picked = Some(Pick { choice: i, reason: String::new() });
            }
        },
    );
    ui.ctx().data_mut(|d| {
        if picked.is_some() {
            d.remove::<State>(key);
        } else {
            d.insert_temp(key, state);
        }
    });
    picked
}

#[cfg(test)]
mod tests;
