use crate::key::TAP;
use egui::{Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use egui_bench::prelude::*;

pub const ROW_H: f32 = 18.0;
const ICON: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Rewind,
    Edit,
}

pub struct Tool<'a> {
    pub glyph: Glyph,
    pub label: &'static str,
    pub tip: &'static str,
    pub salt: (&'static str, i64),
    pub why: Option<&'a str>,
    pub shown: bool,
    pub phone: bool,
}

pub fn cell_width(phone: bool) -> f32 {
    if phone { TAP } else { ROW_H }
}

pub fn hit_rect(cell: Rect, phone: bool) -> Rect {
    if phone { Rect::from_center_size(cell.center(), Vec2::splat(TAP)) } else { cell }
}

pub fn tool(ui: &mut Ui, t: Tool) -> Response {
    let usable = t.why.is_none();
    let (cell, cell_r) =
        ui.allocate_exact_size(Vec2::new(cell_width(t.phone), ROW_H), Sense::hover());
    if !t.shown {
        return cell_r;
    }
    let sense = if usable { Sense::click() } else { Sense::hover() };
    let r = ui.interact(hit_rect(cell, t.phone), ui.scope_id().with(t.salt), sense);
    let label = t.label;
    let why = t.why.map(str::to_string);
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            usable,
            match &why {
                None => label.to_string(),
                Some(why) => format!("{label}, not possible: {why}"),
            },
        )
    });
    paint(ui, &r, cell, t.glyph, usable);
    if r.hovered() && usable {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    match (t.why, t.phone) {
        (Some(why), _) => r.on_hover_text(why.to_string()),
        (None, false) => r.on_hover_text(t.tip),
        (None, true) => r,
    }
}

fn paint(ui: &Ui, r: &Response, cell: Rect, glyph: Glyph, usable: bool) {
    let p = ui.painter();
    let centre = cell.center();
    let live = usable && (r.hovered() || r.is_pointer_button_down_on());
    if live {
        p.circle_filled(centre, ROW_H / 2.0, BAND);
    }
    if r.has_focus() {
        p.circle_stroke(centre, ROW_H / 2.0, Stroke::new(1.0, READOUT));
    }
    let tint = match (usable, live) {
        (false, _) => LEGEND.gamma_multiply(0.45),
        (true, true) => VALUE,
        (true, false) => LEGEND,
    };
    let stroke = Stroke::new(1.3, tint);
    match glyph {
        Glyph::Rewind => rewind(p, centre, stroke),
        Glyph::Edit => edit(p, centre, stroke, tint),
    }
}

fn rewind(p: &egui::Painter, c: Pos2, stroke: Stroke) {
    let steps = 14;
    let (from, to) = (45f32.to_radians(), (-180f32).to_radians());
    let at = |a: f32| c + Vec2::new(a.cos(), a.sin()) * ICON;
    let points: Vec<Pos2> =
        (0..=steps).map(|i| at(from + (to - from) * i as f32 / steps as f32)).collect();
    p.add(Shape::line(points, stroke));
    let tip = at(to);
    p.line_segment([tip, tip + Vec2::new(-2.4, -2.6)], stroke);
    p.line_segment([tip, tip + Vec2::new(2.4, -2.6)], stroke);
}

fn edit(p: &egui::Painter, c: Pos2, stroke: Stroke, tint: egui::Color32) {
    let along = Vec2::new(1.0, -1.0).normalized();
    let across = Vec2::new(1.0, 1.0).normalized();
    let tip = c + Vec2::new(-4.6, 4.6);
    let base = tip + along * 3.0;
    let end = c + Vec2::new(3.6, -3.6);
    p.add(Shape::convex_polygon(
        vec![tip, base + across * 1.6, base - across * 1.6],
        tint,
        Stroke::NONE,
    ));
    p.line_segment([base, end], Stroke::new(3.0, tint));
    p.line_segment(
        [c + Vec2::new(-1.0, 5.6), c + Vec2::new(5.4, 5.6)],
        Stroke::new(stroke.width, tint.gamma_multiply(0.7)),
    );
}
