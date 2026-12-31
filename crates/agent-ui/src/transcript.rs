mod row_tools;
use crate::form::{field, field_then, secret};
use crate::widgets::{code_block, option_row, press, rail_block, read_link, size, spinner};
use egui::{Margin, Sense, Stroke, Ui, Vec2};
use crate::key::Key;
use egui_bench::markdown;
use egui_bench::prelude::*;
use serde_json::Value;
use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File<'a> {
    pub id: i64,
    pub name: &'a str,
    pub mime: &'a str,
    pub size: u64,
}

impl File<'_> {
    pub fn is_image(&self) -> bool {
        self.mime.split('/').next().is_some_and(|t| t.trim().eq_ignore_ascii_case("image"))
    }

    pub fn is_text(&self) -> bool {
        self.mime.starts_with("text/") || self.mime == "application/json"
    }

    pub fn is_markdown(&self) -> bool {
        self.mime == "text/markdown"
    }

    pub fn copy_plan(&self) -> CopyPlan {
        copy_plan(self.name, self.mime, self.size)
    }
}

pub const BINDER_VM_SIZE: u64 = (1 << 20) - 2 * 4096;
pub const PARCEL_BYTES_PER_CHAR: u64 = 2;
pub const CLIPBOARD_TEXT_MAX: u64 = BINDER_VM_SIZE / PARCEL_BYTES_PER_CHAR - 4096;
pub const CLIPBOARD_IMAGE_MAX: u64 = 20 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPlan {
    Text,
    Image,
    TooLarge,
    Nothing,
}

const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "log", "md", "markdown", "csv", "json", "html", "htm", "svg", "rs", "py", "js", "ts",
    "toml", "yaml", "yml", "sh", "c", "h", "cpp", "go", "java", "kt", "css", "xml", "sql", "diff",
    "patch",
];

pub fn copy_plan(name: &str, mime: &str, size: u64) -> CopyPlan {
    let mime = mime.trim().to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e.trim().to_ascii_lowercase());
    let svg = mime == "image/svg+xml" || ext.as_deref() == Some("svg");
    let image = mime.starts_with("image/") && !svg;
    let text = svg
        || mime.starts_with("text/")
        || mime == "application/json"
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || (!image
            && (mime.is_empty() || mime == "application/octet-stream")
            && ext.as_deref().is_some_and(|e| TEXT_EXTENSIONS.contains(&e)));
    if image {
        return if size > CLIPBOARD_IMAGE_MAX { CopyPlan::TooLarge } else { CopyPlan::Image };
    }
    if text {
        return if size > CLIPBOARD_TEXT_MAX { CopyPlan::TooLarge } else { CopyPlan::Text };
    }
    CopyPlan::Nothing
}

pub const TOO_LARGE_TO_COPY: &str = "Too large to copy, use Download";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Question<'a> {
    pub text: &'a str,
    pub options: &'a [String],
    pub multiple: bool,
    pub secret: bool,
}

pub use agent_call::{Check, body as tool_body, checklist, shell_command, summary as tool_summary};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen<'a> {
    pub file: File<'a>,
    pub opens: File<'a>,
    pub width: u32,
    pub height: u32,
}

pub enum Item<'a> {
    You { text: &'a str, files: &'a [File<'a>], from: &'a [String], at: Option<i64>, queued: bool, spoken: bool },
    Outgoing { text: &'a str, state: Delivery<'a> },
    Said { text: &'a str },
    Speed { text: &'a str },
    Thinking { text: &'a str },
    Tool {
        name: &'a str,
        input: &'a Value,
        output: Option<&'a str>,
        error: bool,
        summary: Option<&'a str>,
        live: Option<&'a str>,
        media: &'a [Seen<'a>],
    },
    Questions { id: &'a str, questions: &'a [Question<'a>], answers: Option<&'a [String]> },
    Error { text: &'a str },
    Notice { text: &'a str },
    Warning { text: &'a str },
    File { caption: &'a str, file: File<'a> },
    Summary { title: &'a str, text: &'a str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery<'a> {
    Sending,
    Waiting,
    Sent,
    Failed(&'a str),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub quote: Option<(i64, String)>,
    pub status: Option<String>,
    pub open: bool,
    pub can_reply: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Answer(Vec<String>),
    Read,
    Save,
    Copy,
    Open,
    View(i64),
    Rewind,
    Edit,
    Reply,
    Close,
    Jump(i64),
    Retry,
    Discard,
}

pub enum Thumb {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

pub enum Body {
    Loading,
    Ready(Arc<str>),
    Failed,
}

pub trait Files {
    fn thumb(&mut self, ctx: &egui::Context, file: &File) -> Option<Thumb>;

    fn text(&mut self, ctx: &egui::Context, file: &File) -> Option<Body>;
}

pub struct NoFiles;

impl Files for NoFiles {
    fn thumb(&mut self, _: &egui::Context, _: &File) -> Option<Thumb> {
        None
    }

    fn text(&mut self, _: &egui::Context, _: &File) -> Option<Body> {
        None
    }
}

pub struct Show<'a> {
    pub markdown: &'a mut markdown::Cache,
    pub files: &'a mut dyn Files,
    pub now: i64,
    pub thinking: bool,
    pub reading: Option<i64>,
    pub read_aloud: bool,
    pub save: bool,
    pub rewind: Option<Option<&'a str>>,
    pub last_you: bool,
    pub mark: Option<Mark>,
    pub delivered: bool,
}

pub fn entry(ui: &mut Ui, show: &mut Show, id: i64, item: &Item) -> Option<Action> {
    let Some(mark) = show.mark.take() else { return item_entry(ui, show, id, item) };
    let mut action = None;
    let rect_key = ui.scope_id().with(("reply-rect", id));
    let before: Option<egui::Rect> = ui.ctx().data(|d| d.get_temp(rect_key));
    if mark.can_reply && before.is_some_and(|r| long_pressed(ui, r, rect_key)) {
        action = Some(Action::Reply);
    }
    let hovering = before.is_some_and(|r| ui.rect_contains_pointer(r));
    let start = ui.cursor().min;
    if let Some((to, line)) = mark.quote {
        let r = ui
            .horizontal(|ui| {
                ui.add_space(13.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("↩ {line}")).font(legend_font(10.0)).color(LEGEND),
                    )
                    .truncate()
                    .sense(Sense::click()),
                )
            })
            .inner
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("jump to quoted message: {line}")));
        if r.clicked() {
            action = Some(Action::Jump(to));
        }
    }
    let top = ui.cursor().min.y;
    let inner = item_entry(ui, show, id, item);
    let bottom = ui.cursor().min.y;
    let column = ui.max_rect();
    if mark.open {
        let rect = egui::Rect::from_min_max(
            egui::pos2(column.left() - 6.0, top),
            egui::pos2(column.left() - 2.0, bottom),
        );
        ui.painter().rect_filled(rect, 1.0, READOUT);
    }
    if mark.status.is_some() || mark.open {
        ui.horizontal(|ui| {
            ui.add_space(13.0);
            ui.spacing_mut().item_spacing.x = 10.0;
            if let Some(status) = &mark.status {
                Line::new().legend("replied").size(10.0).tint(TRACE).gap(6.0).note(status.clone()).size(10.0).show(ui);
            }
            if mark.open {
                Line::new().legend("open").size(10.0).tint(READOUT).show(ui);
                for (text, spoken, which) in [
                    ("reply", format!("reply to message {id}"), Action::Reply),
                    ("done", format!("mark message {id} done"), Action::Close),
                ] {
                    if legend_button(ui, id, text, spoken) {
                        action = Some(which);
                    }
                }
            }
        });
    }
    let whole = egui::Rect::from_min_max(start, egui::pos2(column.right(), ui.cursor().min.y));
    ui.ctx().data_mut(|d| d.insert_temp(rect_key, whole));
    if mark.can_reply && hovering && !mark.open && !crate::key::phone(ui.ctx()) {
        let size = Vec2::new(46.0, 16.0);
        let at = egui::pos2(whole.right() - 8.0 - size.x, top);
        if overlay_key(ui, egui::Rect::from_min_size(at, size), "reply", format!("reply to message {id}"), rect_key.with("reply")) {
            action = Some(Action::Reply);
        }
    }
    action.or(inner)
}

fn legend_button(ui: &mut Ui, id: i64, text: &str, spoken: String) -> bool {
    let shown = Line::new().legend(text).size(10.0).tint(LEGEND).show(ui);
    let hit = if crate::key::phone(ui.ctx()) {
        egui::Rect::from_center_size(
            shown.rect.center(),
            Vec2::new(shown.rect.width().max(crate::key::TAP), crate::key::TAP),
        )
    } else {
        shown.rect
    };
    let r = ui.interact(hit, ui.scope_id().with(("legend-button", id, text)), Sense::click());
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, spoken.clone()));
    r.clicked()
}

fn long_pressed(ui: &Ui, rect: egui::Rect, key: egui::Id) -> bool {
    const HOLD: f64 = 0.55;
    const SLOP: f32 = 12.0;
    let state = key.with("hold");
    let (down, touch, origin, pos, now) = ui.input(|i| {
        (
            i.pointer.primary_down(),
            i.any_touches(),
            i.pointer.press_origin(),
            i.pointer.latest_pos(),
            i.time,
        )
    });
    let held: Option<(f64, bool)> = ui.ctx().data(|d| d.get_temp(state));
    let inside = origin.is_some_and(|o| rect.contains(o));
    if !(down && touch && inside) {
        if held.is_some() {
            ui.ctx().data_mut(|d| d.remove_temp::<(f64, bool)>(state));
        }
        return false;
    }
    let moved = matches!((origin, pos), (Some(o), Some(p)) if o.distance(p) > SLOP);
    let (since, fired) = held.unwrap_or((now, false));
    if moved {
        ui.ctx().data_mut(|d| d.insert_temp(state, (since, true)));
        return false;
    }
    if !fired && now - since >= HOLD {
        ui.ctx().data_mut(|d| d.insert_temp(state, (since, true)));
        return true;
    }
    if held.is_none() {
        ui.ctx().data_mut(|d| d.insert_temp(state, (since, false)));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    false
}

fn overlay_key(ui: &mut Ui, rect: egui::Rect, text: &str, spoken: String, id: egui::Id) -> bool {
    let r = ui.interact(rect, id, Sense::click());
    let tint = if r.hovered() { READOUT } else { LEGEND };
    ui.painter().rect_filled(rect, 2.0, WELL);
    ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, if r.hovered() { READOUT } else { ETCH }), egui::StrokeKind::Inside);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, legend_font(10.0), tint);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, spoken.clone()));
    r.clicked()
}

fn item_entry(ui: &mut Ui, show: &mut Show, id: i64, item: &Item) -> Option<Action> {
    match item {
        Item::You { text, files, from, at, queued, spoken } => {
            you(ui, show, id, text, files, from, *at, *queued, *spoken)
        }
        Item::Outgoing { text, state } => outgoing(ui, show, id, text, *state),
        Item::Said { text } => {
            let mut read = false;
            egui::Frame::NONE
                .inner_margin(Margin { left: 13, right: 8, top: 2, bottom: 2 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    markdown::show(ui, show.markdown, text, id as usize);
                    if show.read_aloud && text.trim().len() > 1 {
                        read = read_link(ui, show.reading == Some(id)).clicked();
                    }
                });
            read.then_some(Action::Read)
        }
        Item::Speed { text } => {
            ui.horizontal(|ui| {
                ui.add_space(13.0);
                Line::new().note(text.to_string()).size(10.0).wrapped(ui);
            });
            None
        }
        Item::Thinking { text } => {
            if show.thinking {
                thinking(ui, text);
            }
            None
        }
        Item::Tool { name, input, output, error, summary, live, media } => {
            tool_row(ui, id, name, input, *output, *error, *summary, *live);
            seen_media(ui, show, id, *output, media)
        }
        Item::Questions { id: qid, questions: qs, answers } => {
            questions(ui, show.markdown, qid, qs, *answers).map(Action::Answer)
        }
        Item::Error { text } => {
            fault(ui, text);
            None
        }
        Item::Notice { text } => {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                Line::new().note(text.to_string()).size(11.0).wrapped(ui);
            });
            None
        }
        Item::Warning { text } => {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                Line::new()
                    .legend("warning")
                    .tint(WARN)
                    .size(10.0)
                    .gap(6.0)
                    .note(text.to_string())
                    .tint(WARN)
                    .size(11.0)
                    .wrapped(ui);
            });
            None
        }
        Item::File { caption, file } => sent_file(ui, show, id, caption, file),
        Item::Summary { title, text } => {
            heading(ui, title);
            if !text.is_empty() {
                rail_block(ui, OK, PANEL, |ui| {
                    markdown::show(ui, show.markdown, text, id as usize);
                });
                ui.add_space(4.0);
            }
            None
        }
    }
}

pub fn thinking(ui: &mut Ui, text: &str) {
    rail_block(ui, egui::Color32::TRANSPARENT, egui::Color32::TRANSPARENT, |ui| {
        ui.add(
            egui::Label::new(egui::RichText::new(text.trim()).italics().size(12.0).color(LEGEND))
                .wrap(),
        );
    });
}

pub fn fault(ui: &mut Ui, text: &str) {
    rail_block(ui, FAULT, FAULT.gamma_multiply(0.08), |ui| {
        Line::new().legend("error").tint(FAULT).size(10.0).show(ui);
        ui.add(egui::Label::new(egui::RichText::new(text).font(mono(11.5)).color(FAULT)).wrap());
    });
}

pub fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub fn you(
    ui: &mut Ui,
    show: &mut Show,
    id: i64,
    text: &str,
    files: &[File],
    from: &[String],
    at: Option<i64>,
    queued: bool,
    spoken: bool,
) -> Option<Action> {
    let who = if from.is_empty() { "you".to_string() } else { format!("from {}", from.join(", ")) };
    let foldable = !queued && !from.is_empty();
    let open_id = egui::Id::unique(("you-open", id));
    let mut open = !foldable || ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let when = at.map(|t| crate::widgets::ago(t, show.now)).unwrap_or_default();
    let (rewind, rewound) = match (&show.rewind, queued, from.is_empty()) {
        (Some(state), false, true) => (Some(*state), None),
        (Some(state), false, false) => (None, Some(*state)),
        _ => (None, None),
    };
    let phone = crate::key::phone(ui.ctx());
    let hover_id = egui::Id::unique(("you-hover", id));
    ui.add_space(6.0);
    let (rail, fill) = if queued {
        (LEGEND, egui::Color32::TRANSPARENT)
    } else if (foldable && !open) || rewound.is_some() {
        (ETCH, egui::Color32::TRANSPARENT)
    } else {
        (READOUT, PANEL)
    };
    let mut action = None;
    rail_block(ui, rail, fill, |ui| {
        if queued {
            Line::new()
                .legend("you")
                .size(10.0)
                .gap(8.0)
                .note("queued: the agent has not read this yet")
                .size(10.0)
                .show(ui);
        } else {
            let hovering = ui.ctx().data(|d| d.get_temp::<bool>(hover_id)).unwrap_or(false);
            let head = ui
                .allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), if phone && foldable { crate::key::TAP } else { row_tools::ROW_H }),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        if foldable {
                            let mark = if open { "▾" } else { "▸" };
                            ui.label(egui::RichText::new(mark).font(mono(11.0)).color(LEGEND));
                        }
                        let mut line = Line::new().legend(&who).size(10.0).gap(8.0).note(when.clone()).size(10.0);
                        if spoken {
                            line = line.gap(8.0).legend("spoken").size(10.0).tint(LEGEND);
                        }
                        if foldable && !open {
                            line = line.gap(8.0).value(first_line(text)).size(11.0).tint(VALUE);
                        }
                        line.elided(ui);
                        if show.delivered {
                            ui.add_space(6.0);
                            paint_mark(ui, Badge::DoubleTick, OK);
                            Line::new().legend("delivered").size(10.0).tint(OK).show(ui);
                        }
                        if let Some(state) = rewind {
                            let shown = (hovering && !phone) || (show.last_you && state.is_none());
                            let tool = |glyph, label, tip, salt| row_tools::Tool {
                                glyph,
                                label,
                                tip,
                                salt: (salt, id),
                                why: state,
                                shown,
                                phone,
                            };
                            let r = row_tools::tool(
                                ui,
                                tool(
                                    row_tools::Glyph::Rewind,
                                    "rewind to here",
                                    "go back to this message, everything after it leaves what the model sees",
                                    "rewind",
                                ),
                            );
                            if r.clicked() {
                                action = Some(Action::Rewind);
                            }
                            let er = row_tools::tool(
                                ui,
                                tool(
                                    row_tools::Glyph::Edit,
                                    "edit and resend",
                                    "put this message back in the composer; sending it rewinds to here and sends it again",
                                    "edit-resend",
                                ),
                            );
                            if er.clicked() {
                                action = Some(Action::Edit);
                            }
                        }
                    },
                )
                .response;
            let head = if foldable { head.interact(Sense::click()) } else { head };
            if foldable {
                head.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Button, true, open, who.clone())
                });
                if head.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if head.clicked() && action.is_none() {
                    open = !open;
                    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
                }
            }
        }
        if open {
            ui.add_space(2.0);
            if !text.is_empty() {
                markdown::show(ui, show.markdown, text, id as usize);
            }
            if !files.is_empty() {
                ui.add_space(4.0);
                if let Some(file) = attached(ui, show.files, files) {
                    action = Some(Action::View(file));
                }
            }
        }
        if rewind.is_some() {
            let inside = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| ui.min_rect().contains(p));
            let was = ui.ctx().data(|d| d.get_temp::<bool>(hover_id)).unwrap_or(false);
            if inside != was {
                ui.ctx().data_mut(|d| d.insert_temp(hover_id, inside));
                ui.ctx().request_repaint();
            }
        }
    });
    ui.add_space(4.0);
    action
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Badge {
    Tick,
    DoubleTick,
    Cross,
    Dots,
}

pub(crate) fn paint_mark(ui: &mut Ui, kind: Badge, color: egui::Color32) {
    let h = 10.0;
    let w = match kind {
        Badge::Tick | Badge::Cross => 11.0,
        Badge::DoubleTick => 17.0,
        Badge::Dots => 14.0,
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();
    let stroke = Stroke::new(1.6, color);
    let tick = |dx: f32| {
        let o = rect.left_top() + Vec2::new(dx, 0.0);
        p.line_segment([o + Vec2::new(0.5, 5.5), o + Vec2::new(3.6, 8.8)], stroke);
        p.line_segment([o + Vec2::new(3.6, 8.8), o + Vec2::new(10.0, 1.2)], stroke);
    };
    match kind {
        Badge::Tick => tick(0.0),
        Badge::DoubleTick => {
            tick(0.0);
            tick(6.0);
        }
        Badge::Cross => {
            p.line_segment([rect.left_top() + Vec2::new(1.5, 1.5), rect.left_top() + Vec2::new(9.0, 8.5)], stroke);
            p.line_segment([rect.left_top() + Vec2::new(9.0, 1.5), rect.left_top() + Vec2::new(1.5, 8.5)], stroke);
        }
        Badge::Dots => {
            for i in 0..3 {
                p.circle_filled(rect.left_center() + Vec2::new(2.0 + 5.0 * i as f32, 3.0), 1.5, color);
            }
        }
    }
}

fn outgoing(ui: &mut Ui, show: &mut Show, id: i64, text: &str, state: Delivery) -> Option<Action> {
    let (label, tint, mark) = match state {
        Delivery::Sending => ("sending".to_string(), LEGEND, None),
        Delivery::Waiting => ("waiting for network".to_string(), WARN, Some(Badge::Dots)),
        Delivery::Sent => ("sent".to_string(), OK, Some(Badge::Tick)),
        Delivery::Failed(why) => (format!("failed: {why}"), FAULT, Some(Badge::Cross)),
    };
    let failed = matches!(state, Delivery::Failed(_));
    let mut action = None;
    ui.add_space(6.0);
    let rail = if failed { FAULT } else { LEGEND };
    rail_block(ui, rail, egui::Color32::TRANSPARENT, |ui| {
        let head = Vec2::new(ui.available_width(), row_tools::ROW_H);
        ui.allocate_ui_with_layout(head, egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true), |ui| {
            if matches!(state, Delivery::Sending) {
                ui.add(egui::Spinner::new().size(10.0));
            }
            Line::new().legend("you").size(10.0).gap(8.0).show(ui);
            if let Some(kind) = mark {
                paint_mark(ui, kind, tint);
            }
            Line::new().legend(&label).size(10.0).tint(tint).wrapped(ui);
            if !matches!(state, Delivery::Sending) {
                ui.add_space(10.0);
                if legend_button(ui, id, "discard", "discard".into()) {
                    action = Some(Action::Discard);
                }
            }
        });
        ui.add_space(2.0);
        if !text.is_empty() {
            markdown::show(ui, show.markdown, text, id as usize);
        }
        if failed || matches!(state, Delivery::Waiting) {
            ui.add_space(4.0);
            if press(ui, "retry", true, Key::new("retry").outline(VALUE)) {
                action = Some(Action::Retry);
            }
        }
    });
    ui.add_space(4.0);
    action
}

fn sent_file(ui: &mut Ui, show: &mut Show, id: i64, caption: &str, file: &File) -> Option<Action> {
    let mut action = None;
    ui.add_space(6.0);
    rail_block(ui, OK, PANEL, |ui| {
        Line::new()
            .legend("file")
            .size(10.0)
            .gap(8.0)
            .value(file.name.to_string())
            .size(11.0)
            .gap(8.0)
            .note(size(file.size))
            .size(10.0)
            .show(ui);
        if !caption.is_empty() {
            ui.add_space(2.0);
            markdown::show(ui, show.markdown, caption, id as usize);
        }
        ui.add_space(4.0);
        if file.is_image() {
            if attached(ui, show.files, std::slice::from_ref(file)).is_some() {
                action = Some(Action::Open);
            }
        } else if file.is_text() {
            text_preview(ui, show, id, file);
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if show.save {
                if press(ui, "save", true, Key::new("save").outline(VALUE)) {
                    action = Some(Action::Save);
                }
                match file.copy_plan() {
                    CopyPlan::Text | CopyPlan::Image => {
                        if press(ui, "copy", true, Key::new("copy").outline(VALUE)) {
                            action = Some(Action::Copy);
                        }
                    }
                    CopyPlan::TooLarge => {
                        Line::new().note(TOO_LARGE_TO_COPY).size(10.0).show(ui);
                    }
                    CopyPlan::Nothing => {}
                }
                if press(ui, "open", true, Key::new("open").outline(VALUE)) {
                    action = Some(Action::Open);
                }
            }
        });
    });
    ui.add_space(4.0);
    action
}

const PREVIEW_LINES: usize = 40;
const PREVIEW_CHARS: usize = 6000;

pub fn excerpt(text: &str) -> (String, usize) {
    let mut out = String::new();
    let mut lines = text.lines();
    for (shown, line) in lines.by_ref().take(PREVIEW_LINES).enumerate() {
        if out.len() + line.len() > PREVIEW_CHARS {
            let room = PREVIEW_CHARS.saturating_sub(out.len());
            out.push_str(&line[..line.floor_char_boundary(room)]);
            return (out, text.lines().count().saturating_sub(shown + 1));
        }
        out.push_str(line);
        out.push('\n');
    }
    (out.trim_end().to_string(), lines.count())
}

fn text_preview(ui: &mut Ui, show: &mut Show, id: i64, file: &File) {
    let Some(body) = show.files.text(ui.ctx(), file) else { return };
    match body {
        Body::Ready(text) => {
            let (shown, more) = excerpt(&text);
            if file.is_markdown() {
                markdown::show(ui, show.markdown, &shown, id as usize);
            } else {
                ui.add(
                    egui::Label::new(egui::RichText::new(shown).font(mono(11.5)).color(VALUE))
                        .wrap(),
                );
            }
            if more > 0 {
                Line::new().note(format!("{more} more lines, save to read them")).size(10.0).show(ui);
            }
        }
        Body::Loading => {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
            spinner(ui, r.center(), 8.0, LEGEND);
        }
        Body::Failed => {}
    }
}

pub fn attached(ui: &mut Ui, fetch: &mut dyn Files, files: &[File]) -> Option<i64> {
    let files: Vec<_> = files.iter().map(|a| (*a, format!("{} {}", a.name, size(a.size)))).collect();
    shelf(ui, fetch, &files)
}

fn seen_media(ui: &mut Ui, show: &mut Show, id: i64, output: Option<&str>, media: &[Seen]) -> Option<Action> {
    if media.is_empty() {
        return None;
    }
    let files: Vec<_> = media
        .iter()
        .map(|m| {
            let o = m.opens;
            let play = ["audio/", "video/"].iter().any(|k| o.mime.starts_with(k));
            let label = agent_call::media_label(o.name, o.mime, o.size, m.width, m.height);
            (m.file, if play { format!("▶ {label}") } else { label })
        })
        .collect();
    let mut picked = None;
    ui.indent(("tool-media", id), |ui| {
        picked = shelf(ui, show.files, &files);
        for (m, (_, label)) in media.iter().zip(&files) {
            if m.file.id != m.opens.id && ui.button(label).clicked() {
                picked = Some(m.file.id);
            }
        }
        let heard = media.iter().any(|m| m.opens.mime.starts_with("audio/"));
        if let Some(words) = output.filter(|_| heard).map(|o| o.split_once("\n\n").map_or(o, |(_, said)| said)) {
            code_block(ui, words, LEGEND, ("tool-heard", id));
        }
    });
    picked.map(Action::View)
}

fn shelf(ui: &mut Ui, fetch: &mut dyn Files, files: &[(File, String)]) -> Option<i64> {
    let ctx = ui.ctx().clone();
    let mut picked = None;
    let room = ui.available_width();
    ui.horizontal_wrapped(|ui| {
        for (a, label) in files {
            if a.is_image()
                && let Some(thumb) = fetch.thumb(&ctx, a)
            {
                match thumb {
                    Thumb::Ready(tex) => {
                        let s = tex.size_vec2();
                        let h = s.y.min(160.0).min(room * s.y / s.x.max(1.0));
                        let image = egui::Image::new((tex.id(), Vec2::new(s.x * h / s.y.max(1.0), h)));
                        let r = ui
                            .add(image.sense(Sense::click()))
                            .on_hover_text(label)
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if opens(ui, &r, label) {
                            picked = Some(a.id);
                        }
                        continue;
                    }
                    Thumb::Loading => {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                        spinner(ui, r.center(), 8.0, LEGEND);
                    }
                    Thumb::Failed => {}
                }
            }
            let r = chip(ui, label, LEGEND, false)
                .interact(Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if opens(ui, &r, label) {
                picked = Some(a.id);
            }
        }
    });
    picked
}

fn opens(ui: &Ui, r: &egui::Response, label: &str) -> bool {
    ui.ctx().accesskit_node_builder(r.id, |node| {
        node.set_role(egui::accesskit::Role::Button);
        node.set_label(format!("attached {label}"));
    });
    r.clicked()
}

#[derive(Clone, Default)]
struct Slot {
    picked: Vec<usize>,
    typed: String,
}

impl Slot {
    fn reply(&self, q: &Question) -> String {
        let mut parts: Vec<&str> =
            self.picked.iter().filter_map(|&i| q.options.get(i)).map(String::as_str).collect();
        let typed = self.typed.trim();
        if !typed.is_empty() {
            parts.push(typed);
        }
        parts.join(", ")
    }
}

fn salt(id: &str, n: usize) -> usize {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (id, n).hash(&mut h);
    h.finish() as usize
}

pub fn questions(
    ui: &mut Ui,
    md: &mut markdown::Cache,
    id: &str,
    qs: &[Question],
    done: Option<&[String]>,
) -> Option<Vec<String>> {
    let rail = if done.is_some() { ETCH } else { READOUT };
    let quick = qs.len() == 1 && !qs[0].multiple && !qs[0].options.is_empty();
    let legend = if qs.len() == 1 { "question" } else { "questions" };
    let key = egui::Id::unique(("question-slots", id));
    let mut sent: Option<Vec<String>> = None;
    card(
        ui,
        Some(rail),
        |ui| {
            Line::new().legend(legend).show(ui);
        },
        |ui| {
            let mut slots = ui.ctx().data(|d| d.get_temp::<Vec<Slot>>(key)).unwrap_or_default();
            slots.resize(qs.len(), Slot::default());
            let mut enter = false;
            for (n, q) in qs.iter().enumerate() {
                if n > 0 {
                    ui.add_space(10.0);
                }
                if qs.len() > 1 {
                    Line::new().legend(&format!("{} of {}", n + 1, qs.len())).size(10.0).show(ui);
                }
                markdown::show(ui, md, q.text, salt(id, n));
                if let Some(a) = done {
                    let said = a.get(n).map(String::as_str).unwrap_or_default();
                    Line::new().legend("you said").gap(8.0).set(said).size(12.0).wrapped(ui);
                    continue;
                }
                let slot = &mut slots[n];
                for (i, o) in q.options.iter().enumerate() {
                    let on = slot.picked.contains(&i);
                    if !option_row(ui, o, q.multiple, on, (id, n, i)).clicked() {
                        continue;
                    }
                    if quick {
                        sent = Some(vec![o.clone()]);
                    } else if q.multiple {
                        if on {
                            slot.picked.retain(|p| *p != i);
                        } else {
                            slot.picked.push(i);
                            slot.picked.sort_unstable();
                        }
                    } else {
                        slot.picked = if on { vec![] } else { vec![i] };
                        slot.typed.clear();
                    }
                }
                let hint = if q.options.is_empty() { "type an answer" } else { "or type an answer" };
                let r = if q.secret {
                    secret(ui, &mut slot.typed)
                } else if quick {
                    let ready = !slot.typed.trim().is_empty();
                    let mut go = false;
                    let r = field_then(ui, &mut slot.typed, hint, 90.0, |ui| {
                        go = ui.add(Key::new("answer").solid(READOUT).enabled(ready)).clicked();
                    });
                    if go && ready {
                        sent = Some(vec![slot.typed.trim().to_string()]);
                    }
                    r
                } else {
                    field(ui, &mut slot.typed, hint)
                };
                if r.changed() && !q.multiple && !slot.typed.trim().is_empty() {
                    slot.picked.clear();
                }
                enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            }
            if done.is_none() && !quick {
                let replies: Vec<String> = qs.iter().zip(&slots).map(|(q, s)| s.reply(q)).collect();
                let ready = replies.iter().all(|r| !r.is_empty());
                ui.add_space(8.0);
                let label = if qs.len() > 1 { "send answers" } else { "answer" };
                let key = ui.add(Key::new(label).solid(READOUT).enabled(ready));
                key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ready, label));
                if (key.clicked() || enter) && ready {
                    sent = Some(replies);
                }
            } else if enter && quick {
                let t = slots[0].typed.trim();
                if !t.is_empty() {
                    sent = Some(vec![t.to_string()]);
                }
            }
            ui.ctx().data_mut(|d| {
                if sent.is_some() {
                    d.remove::<Vec<Slot>>(key);
                } else {
                    d.insert_temp(key, slots);
                }
            });
        },
    );
    sent
}

#[allow(clippy::too_many_arguments)]
pub fn tool_row(
    ui: &mut Ui,
    id: i64,
    name: &str,
    input: &Value,
    output: Option<&str>,
    error: bool,
    summary: Option<&str>,
    live: Option<&str>,
) {
    let (tint, state) = match (output, error) {
        (None, _) => (TRACE, "running"),
        (Some(_), true) => (FAULT, "failed"),
        (Some(_), false) => (LEGEND, ""),
    };
    let open_id = egui::Id::unique(("tool-open", id));
    let tail = agent_call::command_tail(name, input, output, live);
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(error && tail.is_none());
    let body = tool_body(name, input);
    let command = shell_command(input);
    let chain = agent_call::chain(name, input, output, error);
    let rail = if error {
        FAULT
    } else if output.is_none() {
        TRACE
    } else {
        ETCH
    };
    rail_block(ui, rail, egui::Color32::TRANSPARENT, |ui| {
        let head = ui
            .horizontal(|ui| {
                let mark = if output.is_none() {
                    "◌"
                } else if open {
                    "▾"
                } else {
                    "▸"
                };
                ui.label(egui::RichText::new(mark).font(mono(11.0)).color(tint));
                let mut line = Line::new().legend(name).size(10.0).tint(tint);
                if command.is_none() {
                    let text = summary.map_or_else(|| tool_summary(name, input), str::to_string);
                    line = line.gap(8.0).value(text).size(11.0).tint(VALUE);
                }
                if !state.is_empty() {
                    line = line.gap(10.0).legend(state).size(9.5).tint(tint);
                }
                line.elided(ui);
            })
            .response
            .interact(Sense::click());
        head.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, open, name.to_string())
        });
        if head.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if head.clicked() {
            open = !open;
        }
        if let Some(c) = command {
            shell_line(ui, c);
        }
        let report = chain.as_ref().map_or(output, |c| c.report);
        let commanded = agent_call::runs_commands(name);
        let report = report.map(|r| if commanded { agent_call::plain(r) } else { Cow::Borrowed(r) });
        let report = report.as_deref();
        if !open {
            if let Some(out) = report.filter(|o| !o.trim().is_empty() && (chain.is_some() || tail.is_none())) {
                let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
                let more = out.lines().count().saturating_sub(1);
                let tail = if more > 0 { format!("   +{more} lines") } else { String::new() };
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("{}{tail}", first.trim()))
                                .font(mono(10.5))
                                .color(LEGEND.gamma_multiply(0.8)),
                        )
                        .truncate(),
                    );
                });
            }
        } else {
            if let Some(b) = &body {
                ui.add_space(2.0);
                code_block(ui, b, VALUE, ("tool-in", id));
            }
            if let Some(out) = report {
                ui.add_space(4.0);
                let text = if out.trim().is_empty() { "no output" } else { out };
                code_block(ui, text, if error && chain.is_none() { FAULT } else { LEGEND }, ("tool-out", id));
            }
        }
        let tail = tail.as_ref().filter(|_| output.is_none() || !open);
        if let (None, Some(t)) = (&chain, tail) {
            tail_lines(ui, t, error);
        }
        if let Some(c) = &chain {
            shell_line(ui, c.command);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                let status = egui::RichText::new(c.status_line()).font(mono(10.5));
                ui.label(status.color(if error { FAULT } else { LEGEND }));
            });
            if let Some(t) = tail {
                tail_lines(ui, t, error);
            }
            if let Some(out) = c.output.filter(|_| open) {
                code_block(ui, &agent_call::plain(out), if error { FAULT } else { LEGEND }, ("tool-then", id));
            }
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
}

fn tail_lines(ui: &mut Ui, tail: &agent_call::Tail, error: bool) {
    let tint = if error { FAULT } else { LEGEND };
    let lines = tail.lines.lines().map(|l| (l, tint));
    let status = tail.status.as_deref().map(|s| (s, tint.gamma_multiply(0.8)));
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (text, tint) in lines.chain(status) {
                ui.add(egui::Label::new(egui::RichText::new(text).font(mono(10.5)).color(tint)).truncate());
            }
        });
    });
}

fn shell_line(ui: &mut Ui, command: &str) {
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        let text = egui::RichText::new(format!("$ {command}")).font(mono(11.0)).color(VALUE);
        ui.add(egui::Label::new(text).wrap());
    });
}

pub fn pretty(text: &str) -> String {
    let t = text.trim_start();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return text.to_string();
    }
    match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() || v.is_array() => {
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| text.to_string())
        }
        _ => text.to_string(),
    }
}

pub fn plan_panel(
    ui: &mut Ui,
    salt: impl Hash + std::fmt::Debug + Copy,
    plan: &[(Check, String)],
    open_by_default: bool,
) {
    let done = plan.iter().filter(|(c, _)| *c == Check::Done).count();
    let open_id = egui::Id::unique(("plan-open", salt));
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(open_by_default);
    let doing = plan.iter().find(|(c, _)| *c == Check::Doing).map(|(_, t)| t.as_str());
    rail_block(ui, ETCH, egui::Color32::TRANSPARENT, |ui| {
        let head = ui
            .horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if open { "▾" } else { "▸" }).font(mono(11.0)).color(LEGEND),
                );
                let mut line = Line::new()
                    .legend("plan")
                    .size(10.0)
                    .tint(LEGEND)
                    .gap(8.0)
                    .value(format!("{done} of {} done", plan.len()))
                    .size(11.0)
                    .tint(VALUE);
                if let (false, Some(t)) = (open, doing) {
                    line = line.gap(10.0).value(t).size(11.0).tint(READOUT);
                }
                line.elided(ui);
            })
            .response
            .interact(Sense::click());
        head.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, open, "plan")
        });
        if head.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if head.clicked() {
            open = !open;
        }
        if open {
            egui::ScrollArea::vertical()
                .id_salt(("plan-scroll", salt))
                .max_height(150.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (status, text) in plan {
                        let (mark, tint) = match status {
                            Check::Done => ("[x]", LEGEND),
                            Check::Doing => ("[~]", READOUT),
                            Check::Todo => ("[ ]", VALUE),
                        };
                        ui.horizontal_top(|ui| {
                            ui.add_space(16.0);
                            ui.label(egui::RichText::new(mark).font(mono(11.0)).color(tint));
                            let mut t = egui::RichText::new(text).font(mono(11.0)).color(tint);
                            if *status == Check::Done {
                                t = t.strikethrough();
                            }
                            ui.add(egui::Label::new(t).wrap());
                        });
                    }
                });
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
    ui.add_space(6.0);
}

#[cfg(test)]
mod tests;
