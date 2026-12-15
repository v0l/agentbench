use egui::{Color32, Response, Ui, Vec2, Widget};
use egui_bench::key::{Key as Inner, KEY_H};

pub const PHONE_WIDTH: f32 = 720.0;
pub const TAP: f32 = 44.0;
pub const SLOP: f32 = 8.0;
pub const TAP_SHORT: f32 = 30.0;
pub const CHIP_H: f32 = 18.0;

pub fn chip_hit_pad() -> f32 {
    (TAP_SHORT - CHIP_H) / 2.0
}

pub fn phone(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < PHONE_WIDTH || ctx.content_rect().height() < 480.0
}

pub struct Key {
    inner: Inner,
    label_empty: bool,
    enabled: bool,
}

impl Key {
    pub fn new(label: impl Into<String>) -> Key {
        let label = label.into();
        Key { label_empty: label.is_empty(), enabled: true, inner: Inner::new(label) }
    }

    pub fn more() -> Key {
        Key { inner: Inner::more(), label_empty: true, enabled: true }
    }

    pub fn solid(mut self, tint: Color32) -> Key {
        self.inner = self.inner.solid(tint);
        self
    }

    pub fn outline(mut self, tint: Color32) -> Key {
        self.inner = self.inner.outline(tint);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Key {
        self.enabled = enabled;
        self.inner = self.inner.enabled(enabled);
        self
    }

    pub fn min_width(mut self, width: f32) -> Key {
        self.inner = self.inner.min_width(width);
        self
    }

    pub fn id_salt(mut self, salt: impl std::hash::Hash + std::fmt::Debug) -> Key {
        self.inner = self.inner.id_salt(salt);
        self
    }

    pub fn width(&self, ui: &Ui) -> f32 {
        self.inner.width(ui)
    }

    pub fn paint(self, ui: &mut Ui, rect: egui::Rect) -> Response {
        self.inner.paint(ui, rect)
    }
}

impl Widget for Key {
    fn ui(self, ui: &mut Ui) -> Response {
        if !phone(ui.ctx()) {
            return ui.add(self.inner);
        }
        let mut w = self.inner.width(ui).min(egui_bench::text::room(ui));
        if self.label_empty {
            w = w.max(TAP);
        }
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, TAP.max(KEY_H)), egui::Sense::hover());
        let slop = self.enabled.then(|| {
            let id = ui.next_auto_id().with("slop");
            ui.interact(slop_rect(ui, rect), id, egui::Sense::click())
        });
        let resp = self.inner.paint(ui, rect);
        match slop {
            Some(slop) => {
                let rect = resp.rect;
                resp.union(slop).with_new_rect(rect)
            }
            None => resp,
        }
    }
}

fn slop_rect(ui: &Ui, rect: egui::Rect) -> egui::Rect {
    let key = egui::Id::NULL.with("key slop");
    let pass = ui.ctx().cumulative_pass_nr();
    let (last, mut now, mut before): (u64, Vec<egui::Rect>, Vec<egui::Rect>) =
        ui.ctx().data(|d| d.get_temp(key)).unwrap_or_default();
    if last != pass {
        before = std::mem::take(&mut now);
    }
    let neighbours: Vec<egui::Rect> =
        now.iter().chain(before.iter()).copied().filter(|o| *o != rect).collect();
    now.push(rect);
    ui.ctx().data_mut(|d| d.insert_temp(key, (pass, now, before)));
    let mut hit = rect.expand(SLOP);
    for other in neighbours {
        let rows = other.y_range().intersects(rect.y_range());
        let columns = other.x_range().intersects(rect.x_range());
        let diagonal = !rows && !columns;
        if (rows || diagonal) && other.max.x <= rect.min.x {
            hit.min.x = hit.min.x.max((other.max.x + rect.min.x) / 2.0);
        }
        if (rows || diagonal) && other.min.x >= rect.max.x {
            hit.max.x = hit.max.x.min((other.min.x + rect.max.x) / 2.0);
        }
        if columns && other.max.y <= rect.min.y {
            hit.min.y = hit.min.y.max((other.max.y + rect.min.y) / 2.0);
        }
        if columns && other.min.y >= rect.max.y {
            hit.max.y = hit.max.y.min((other.min.y + rect.max.y) / 2.0);
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    struct Count {
        first: u32,
        second: u32,
        gap: f32,
        drawn: Vec<egui::Rect>,
    }

    fn harness(width: f32, gap: f32) -> Harness<'static, Count> {
        let state = Count { first: 0, second: 0, gap, drawn: Vec::new() };
        Harness::builder().with_size([width, 600.0]).build_ui_state(
            |ui, c: &mut Count| {
                egui_bench::theme::install(ui.ctx());
                ui.spacing_mut().item_spacing.x = c.gap;
                c.drawn.clear();
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    let a = ui.add(Key::new("one"));
                    let b = ui.add(Key::new("two"));
                    c.drawn.push(a.rect);
                    c.drawn.push(b.rect);
                    c.first += a.clicked() as u32;
                    c.second += b.clicked() as u32;
                });
            },
            state,
        )
    }

    fn tap(h: &mut Harness<'_, Count>, at: egui::Pos2) {
        h.event(egui::Event::PointerMoved(at));
        h.run_steps(1);
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(1);
        }
    }

    #[test]
    fn a_tap_8dp_outside_hits_on_phone_and_misses_on_desktop() {
        for (width, expect) in [(400.0, 1), (900.0, 0)] {
            let mut h = harness(width, 40.0);
            h.run_steps(2);
            let r = h.state().drawn[0];
            tap(&mut h, egui::pos2(r.min.x - 8.0, r.center().y));
            assert_eq!(h.state().first, expect, "width {width}");
        }
    }

    struct Grid {
        n: usize,
        gap: f32,
        shear: f32,
        drawn: Vec<egui::Rect>,
        clicks: Vec<usize>,
    }

    fn grid_harness(n: usize, gap: f32, shear: f32) -> Harness<'static, Grid> {
        let state = Grid { n, gap, shear, drawn: Vec::new(), clicks: Vec::new() };
        Harness::builder().with_size([400.0, 600.0]).build_ui_state(
            |ui, g: &mut Grid| {
                egui_bench::theme::install(ui.ctx());
                ui.spacing_mut().item_spacing = Vec2::splat(g.gap);
                ui.ctx().all_styles_mut(|s| s.interaction.interact_radius = 0.0);
                g.drawn.clear();
                ui.add_space(30.0);
                for row in 0..g.n {
                    ui.horizontal(|ui| {
                        ui.add_space(30.0 + g.shear * row as f32);
                        for col in 0..g.n {
                            let index = row * g.n + col;
                            let r = ui.add(Key::new(format!("k{index}")));
                            g.drawn.push(r.rect);
                            if r.clicked() {
                                g.clicks.push(index);
                            }
                        }
                    });
                }
            },
            state,
        )
    }

    fn tap_grid(h: &mut Harness<'_, Grid>, at: egui::Pos2) {
        h.event(egui::Event::PointerMoved(at));
        h.run_steps(1);
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(1);
        }
    }

    fn offsets(rect: egui::Rect, at: egui::Pos2) -> (f32, f32) {
        let dx = (rect.min.x - at.x).max(at.x - rect.max.x).max(0.0);
        let dy = (rect.min.y - at.y).max(at.y - rect.max.y).max(0.0);
        (dx, dy)
    }

    fn expected_key(drawn: &[egui::Rect], at: egui::Pos2) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (i, r) in drawn.iter().enumerate() {
            let (dx, dy) = offsets(*r, at);
            if dx > SLOP || dy > SLOP {
                continue;
            }
            let d = dx.hypot(dy);
            if best.is_none_or(|(_, b)| d < b) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i)
    }

    fn reachable_keys(drawn: &[egui::Rect], at: egui::Pos2) -> Vec<usize> {
        let mut keys = Vec::new();
        for (i, r) in drawn.iter().enumerate() {
            let (dx, dy) = offsets(*r, at);
            if dx <= SLOP && dy <= SLOP {
                keys.push(i);
            }
        }
        keys
    }

    fn ambiguous(drawn: &[egui::Rect], at: egui::Pos2) -> bool {
        let mut near: Vec<f32> = drawn
            .iter()
            .map(|r| offsets(*r, at))
            .filter(|(dx, dy)| *dx <= SLOP + 0.75 && *dy <= SLOP + 0.75)
            .map(|(dx, dy)| dx.hypot(dy))
            .collect();
        near.sort_by(|a, b| a.total_cmp(b));
        let tie = near.len() > 1 && (near[1] - near[0]).abs() < 0.75;
        let edge = drawn.iter().any(|r| {
            let (dx, dy) = offsets(*r, at);
            ((dx - SLOP).abs() < 0.75 && dy <= SLOP + 0.75)
                || ((dy - SLOP).abs() < 0.75 && dx <= SLOP + 0.75)
        });
        tie || edge
    }

    fn hit_rects(drawn: &[egui::Rect]) -> Vec<egui::Rect> {
        let ctx = egui::Context::default();
        let mut out = Vec::new();
        for _ in 0..2 {
            out.clear();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                for r in drawn {
                    out.push(slop_rect(ui, *r));
                }
            });
            output.textures_delta.clear();
        }
        out
    }

    #[test]
    fn grids_of_keys_never_overlap_and_every_gap_goes_to_the_nearest_key() {
        for (n, shear) in [(2, 0.0), (3, 0.0), (2, 45.0), (3, 45.0)] {
            for gap in [4.0, 12.0, 16.0] {
                let mut h = grid_harness(n, gap, shear);
                h.run_steps(3);
                let hits = hit_rects(&h.state().drawn);
                for (i, a) in hits.iter().enumerate() {
                    for b in &hits[i + 1..] {
                        let x = a.intersect(*b);
                        assert!(
                            x.width() <= 0.01 || x.height() <= 0.01,
                            "hit rects overlap: grid {n} gap {gap} shear {shear}: {a:?} {b:?}"
                        );
                    }
                }
            }
        }
        for (n, shear) in [(2, 0.0), (3, 0.0), (2, 45.0), (3, 45.0)] {
            for gap in [4.0, 12.0, 16.0] {
                let mut h = grid_harness(n, gap, shear);
                h.run_steps(3);
                let drawn = h.state().drawn.clone();
                assert_eq!(drawn.len(), n * n);
                let bounds = drawn.iter().fold(drawn[0], |a, r| a.union(*r)).expand(SLOP + 2.0);
                let mut y = bounds.min.y;
                while y < bounds.max.y {
                    let mut x = bounds.min.x;
                    while x < bounds.max.x {
                        let at = egui::pos2(x, y);
                        if !ambiguous(&drawn, at) {
                            h.state_mut().clicks.clear();
                            tap_grid(&mut h, at);
                            let want: Vec<usize> = expected_key(&drawn, at).into_iter().collect();
                            if shear == 0.0 {
                                assert_eq!(h.state().clicks, want, "grid {n} gap {gap} at {at:?}");
                            } else {
                                let reachable = reachable_keys(&drawn, at);
                                let clicks = h.state().clicks.clone();
                                assert!(clicks.len() <= 1, "grid {n} gap {gap} at {at:?}");
                                if let [only] = reachable[..] {
                                    let (dx, dy) = offsets(drawn[only], at);
                                    if dx == 0.0 && dy > 0.0 {
                                        assert_eq!(
                                            clicks,
                                            vec![only],
                                            "staggered {n} gap {gap} at {at:?}"
                                        );
                                    }
                                }
                                if let Some(c) = clicks.first() {
                                    assert!(
                                        reachable.contains(c),
                                        "staggered {n} gap {gap} at {at:?}"
                                    );
                                }
                            }
                        }
                        x += 2.5;
                    }
                    y += 2.5;
                }
            }
        }
    }

    #[test]
    fn hit_areas_of_neighbours_never_overlap_and_the_gap_goes_to_the_nearer_key() {
        for gap in [4.0, 12.0, 16.0, 20.0] {
            let mut h = harness(400.0, gap);
            h.run_steps(3);
            let (a, b) = (h.state().drawn[0], h.state().drawn[1]);
            let hits: Vec<egui::Rect> = h
                .ctx
                .interactive_rects_last_pass()
                .into_iter()
                .filter(|r| r.width() < 390.0)
                .collect();
            for (i, p) in hits.iter().enumerate() {
                for q in &hits[i + 1..] {
                    let x = p.intersect(*q);
                    if p.contains_rect(*q) || q.contains_rect(*p) {
                        continue;
                    }
                    assert!(
                        !(x.width() > 0.01 && x.height() > 0.01),
                        "gap {gap}: {p:?} overlaps {q:?}"
                    );
                }
            }
            let mid = (a.max.x + b.min.x) / 2.0;
            let y = a.center().y;
            for (x, first, second) in [(mid - 1.0, 1, 0), (mid + 1.0, 0, 1)] {
                if (x - a.max.x).abs() > 8.0 || (x - b.min.x).abs() > 8.0 {
                    continue;
                }
                let (f0, s0) = (h.state().first, h.state().second);
                tap(&mut h, egui::pos2(x, y));
                assert_eq!(
                    (h.state().first - f0, h.state().second - s0),
                    (first, second),
                    "gap {gap} x {x}"
                );
            }
        }
    }

    #[test]
    fn two_keys_4dp_apart_never_share_a_press() {
        let mut h = harness(400.0, 4.0);
        h.run_steps(2);
        let (a, b) = (h.state().drawn[0], h.state().drawn[1]);
        for x in [a.max.x + 0.5, a.max.x + 1.5, a.max.x + 2.5, a.max.x + 3.5, b.min.x + 1.0] {
            let before = h.state().first + h.state().second;
            tap(&mut h, egui::pos2(x, a.center().y));
            assert!(h.state().first + h.state().second - before <= 1, "x {x}");
        }
        assert!(h.state().first >= 1 && h.state().second >= 1);
    }
}
