//! The composer under a chat: its text box, slash menu, attachments, speech key and status line.

use super::*;
use agent_ui::composer::{copy_pressed, nothing_selected};

#[derive(Clone)]
pub(super) struct SlashEntry {
    pub name: String,
    pub args: String,
    pub about: String,
}

impl App {
    pub(super) fn slash_menu(&mut self, ui: &mut Ui, field: egui::Rect) {
        let typed = self.draft.trim_start();
        if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
            return;
        }
        let typed = typed.trim_start_matches('/').to_string();
        let matches = self.slash_entries(&typed);
        if matches.is_empty() {
            return;
        }
        let tab = ui.memory(|m| m.has_focus(agent_ui::composer::field_id(self.drawing)))
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
        if tab {
            self.fill_slash(&matches[0]);
            return;
        }
        let height = matches.len() as f32 * 24.0 + 10.0;
        let at = egui::pos2(field.left(), field.top() - height - 4.0);
        let mut picked = None;
        egui::Area::new(ui.scope_id().with("slash-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0, ETCH))
                    .corner_radius(2)
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_width(field.width() - 16.0);
                        for c in matches {
                            let r = ui
                                .horizontal(|ui| {
                                    ui.set_min_height(20.0);
                                    Line::new()
                                        .set(format!("/{}", c.name))
                                        .size(12.0)
                                        .gap(6.0)
                                        .value(&c.args)
                                        .size(11.0)
                                        .tint(LEGEND)
                                        .gap(12.0)
                                        .note(&c.about)
                                        .size(11.0)
                                        .elided(ui);
                                })
                                .response
                                .interact(Sense::click());
                            if r.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if r.clicked() {
                                picked = Some(c.clone());
                            }
                        }
                    });
            });
        if let Some(c) = picked {
            self.fill_slash(&c);
        }
    }

    fn fill_slash(&mut self, c: &SlashEntry) {
        self.draft = format!("/{}{}", c.name, if c.args.is_empty() { "" } else { " " });
    }

    pub(super) fn slash_entries(&mut self, typed: &str) -> Vec<SlashEntry> {
        let mut all: Vec<SlashEntry> = agentbench_core::SLASH
            .iter()
            .map(|c| SlashEntry {
                name: c.name.to_string(),
                args: c.args.to_string(),
                about: c.about.to_string(),
            })
            .collect();
        if let Some(pid) = self.project
            && self.server_has(pid, agentbench_core::API_PROMPTS)
        {
            let stale = self.prompts_asked.get(&pid).is_none_or(|t| t.elapsed() > Duration::from_secs(5));
            if stale {
                self.prompts_asked.insert(pid, Instant::now());
                if let Some(c) = &mut self.client {
                    c.prompts(pid);
                }
            }
            for t in self.prompts.get(&pid).into_iter().flatten() {
                if all.iter().all(|c| c.name != t.name) {
                    all.push(SlashEntry {
                        name: t.name.clone(),
                        args: t.argument_hint.clone(),
                        about: t.description.clone(),
                    });
                }
            }
        }
        all.retain(|c| c.name.starts_with(typed));
        all
    }

    /// Files dropped on the window go to the composer when it is on screen.
    pub(super) fn take_dropped(&mut self, ctx: &egui::Context) {
        if self.tab != Tab::Chat || self.settings.is_some() {
            return;
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for f in dropped {
            let path = f.path().to_path_buf();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let tx = self.tray.sender();
            let ctx = ctx.clone();
            let owner = match self.drawing { Some(Tile::Chat(s)) => Some(s), _ => None };
            if owner.is_none() {
                self.tray.fresh_pending += 1;
            }
            #[cfg(not(target_arch = "wasm32"))]
            crate::spawn_blocking(move || match f.bytes() {
                Ok(data) => crate::attach::arrive_for(tx, ctx, owner, name, data),
                Err(e) => {
                    let _ = tx.send(crate::attach::Arrived::Failed {
                        owner,
                        name: name.clone(),
                        why: format!("{name}: {e}"),
                    });
                }
            });
            #[cfg(target_arch = "wasm32")]
            wasm_bindgen_futures::spawn_local(async move {
                match f.bytes_async().await {
                    Ok(data) => crate::attach::arrive_for(tx, ctx, owner, name, data),
                    Err(e) => {
                        let _ = tx.send(crate::attach::Arrived::Failed {
                            owner,
                            name: name.clone(),
                            why: format!("{name}: {e}"),
                        });
                    }
                }
            });
        }
    }

    pub(super) fn attachments_row(&mut self, ui: &mut Ui) {
        let fresh = matches!(self.drawing, Some(Tile::New));
        let pending: Vec<agent_ui::composer::Pending> = if fresh {
            self.tray.fresh_files.iter().map(|f| agent_ui::composer::Pending {
                name: &f.name,
                size: f.size as u64,
                preview: f.preview.as_ref(),
            }).collect()
        } else {
            let Some(Tile::Chat(session)) = self.drawing else { return };
            self.tray.files_of(session).iter().map(|f| agent_ui::composer::Pending {
                name: &f.name,
                size: f.size as u64,
                preview: f.preview.as_ref(),
            }).collect()
        };
        match agent_ui::composer::pending_row(ui, &pending) {
            Some(agent_ui::composer::Picked::Remove(i)) => {
                if fresh {
                    self.tray.fresh_files.remove(i);
                } else if let Some(Tile::Chat(session)) = self.drawing {
                    self.tray.files_for(session).remove(i);
                }
            }
            Some(agent_ui::composer::Picked::View(i)) => self.open_pending(ui.ctx(), i),
            None => {}
        }
    }

    /// Ctrl+V with a picture on the clipboard: egui only passes text pastes on, so the key is
    /// watched here and the clipboard read for an image off the UI thread.
    pub fn watch_paste(&mut self, ctx: &egui::Context, raw: &egui::RawInput) {
        if self.tab != Tab::Chat || self.settings.is_some() {
            return;
        }
        let pasted = raw.events.iter().any(|e| match e {
            egui::Event::Key { key: egui::Key::V, pressed: false, modifiers, .. } => {
                modifiers.command
            }
            egui::Event::Key { key: egui::Key::Paste, pressed: false, .. } => true,
            _ => false,
        });
        if pasted {
            let owner = match self.drawing { Some(Tile::Chat(s)) => Some(s), _ => None };
            if owner.is_none() {
                self.tray.fresh_pending += 1;
            }
            crate::attach::paste_for(self.tray.sender(), ctx.clone(), owner);
        }
    }

    fn recall_sent(&mut self, ui: &Ui, session: SessionId) {
        let id = agent_ui::composer::field_id(self.drawing);
        if !ui.memory(|m| m.has_focus(id)) {
            return;
        }
        let sent: Vec<&str> = self
            .transcripts
            .get(&session)
            .map(|t| {
                t.messages
                    .iter()
                    .rev()
                    .filter_map(|m| match &m.entry {
                        Entry::User { text, .. } if !text.trim().is_empty() => Some(text.trim()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        agent_ui::composer::recall(ui, id, &mut self.draft, &sent);
    }

    pub(super) fn composer(
        &mut self,
        ui: &mut Ui,
        ready: bool,
        busy: bool,
        hint_text: &str,
        session: Option<&Session>,
    ) -> Option<(String, Vec<agentbench_core::Upload>)> {
        // Files go to the focused tile only: the tray is shared, and it is the tile you are using.
        let top = ui.cursor().min.y;
        let session_id = session.map(|s| s.id);
        let files = self.focused && (session_id.is_some_and(|s| !self.tray.files_of(s).is_empty() || self.tray.pending_for(s) > 0) || (session.is_none() && (!self.tray.fresh_files.is_empty() || self.tray.fresh_pending > 0)));
        if files {
            self.attachments_row(ui);
            ui.add_space(4.0);
        }
        let compact = self.compact;
        let narrow = self.narrow;
        if let Some(s) = session
            && let Some((_, line)) = self.reply_target.get(&s.id).cloned()
        {
            let mut cancel = false;
            egui::Frame::NONE.fill(WELL).stroke(Stroke::new(1.0, ETCH)).corner_radius(2).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let min = if agent_ui::key::phone(ui.ctx()) { agent_ui::key::TAP } else { 0.0 };
                        let x = ui.add(Key::new("cancel").outline(VALUE).min_width(64.0_f32.max(min)));
                        x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "cancel reply"));
                        cancel = x.clicked();
                        Line::new().legend("replying to").size(10.0).tint(TRACE).elided(ui);
                    });
                    let chip = Line::new().value(&line).size(11.0).tint(VALUE).elided(ui);
                    chip.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("replying to {line}")));
                });
            });
            ui.add_space(4.0);
            if cancel {
                self.reply_target.remove(&s.id);
            }
        }
        if let Some(s) = session
            && self.rewind_to.contains_key(&s.id)
        {
            let mut cancel = false;
            egui::Frame::NONE.fill(WELL).stroke(Stroke::new(1.0, ETCH)).corner_radius(2).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let min = if agent_ui::key::phone(ui.ctx()) { agent_ui::key::TAP } else { 0.0 };
                    let x = ui.add(Key::new("cancel").outline(VALUE).min_width(64.0_f32.max(min)));
                    x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "cancel edit"));
                    cancel = x.clicked();
                    let line = Line::new().legend("send replaces from here").size(10.0).tint(TRACE).elided(ui);
                    line.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, "editing a sent message"));
                });
            });
            ui.add_space(4.0);
            if cancel {
                self.cancel_edit(s.id);
            }
        }
        // While this tile's speech is being listened to or read, the words are written into the
        // draft for it, so typing or sending now would be overwritten or cut the take short.
        let speaking = (self.voice.busy() || self.hearing)
            && self.speaking_in.is_some()
            && self.speaking_in == self.drawing;
        if !speaking && let Some(s) = session {
            self.recall_sent(ui, s.id);
        }
        let edit = ui
            .add_enabled_ui(!speaking, |ui| {
                agent_ui::composer::text_box(
                    ui,
                    self.drawing,
                    &mut self.draft,
                    hint_text,
                    if compact { 2 } else { 3 },
                )
            })
            .inner;
        if self.refocus.is_some() && self.refocus == self.drawing {
            self.refocus = None;
            edit.request_focus();
        }
        if edit.has_focus() && !speaking && copy_pressed(ui) && nothing_selected(ui, edit.id) {
            self.draft.clear();
        }
        self.slash_menu(ui, edit.rect);
        let enter = agent_ui::composer::entered(ui, &edit, &mut self.draft);
        let fire = self.auto_send_step(ui, &edit, ready && !speaking);
        let mut out = None;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sending = self.focused && (session_id.is_some_and(|s| !self.tray.files_of(s).is_empty()) || (session.is_none() && !self.tray.fresh_files.is_empty()));
                let waiting = self.focused && (session_id.is_some_and(|s| self.tray.pending_for(s) > 0) || (session.is_none() && self.tray.fresh_pending > 0));
                let can = ready && !speaking && !waiting && (!self.draft.trim().is_empty() || sending);
                let label = if busy { "steer" } else { "send" };
                let width = if compact || narrow { 64.0 } else { 100.0 };
                if (agent_ui::composer::send_key(ui, label, can, width) || ((enter || fire) && can)) && can {
                    let files = if self.focused {
                        match session_id {
                            Some(s) => self.tray.take_for(s),
                            None => self.tray.take_fresh(),
                        }
                    } else {
                        Vec::new()
                    };
                    out = Some((self.draft.trim().to_string(), files));
                    self.draft.clear();
                    self.follow = true;
                    self.jump = self.drawing;
                }
                if !compact || self.focused {
                    self.speak_key(ui);
                }
                if crate::attach::can_pick() && !compact && ui.available_width() >= 80.0 {
                    let (label, width) = if narrow { ("+", 40.0) } else { ("attach", 76.0) };
                    let key = ui.add(Key::new(label).outline(VALUE).min_width(width));
                    key.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, "attach")
                    });
                    if key.clicked() {
                        crate::attach::pick_for(self.tray.sender(), ui.ctx().clone(), session_id);
                    }
                }
                // Whatever room the keys leave holds the agent's status line.
                if let Some(session) = session {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let (lean, short) = status_form(compact, narrow);
                        status_line(ui, session, lean, short);
                    });
                }
            });
        });
        let bottom = ui.cursor().min.y;
        let height = bottom - top;
        let before = self.composer_h.insert(self.drawing, height);
        if before.is_none_or(|b| (b - height).abs() > 0.5) {
            // The transcript above gives up room by what this measured, so lay out again.
            ui.ctx().request_repaint();
        }
        out
    }

    pub(super) fn auto_send_step(&mut self, ui: &mut Ui, edit: &egui::Response, ready: bool) -> bool {
        use crate::voice::autosend::{Tick, label};
        let Some((tile, countdown)) = &self.auto else { return false };
        if self.voice.busy() {
            self.auto = None;
            return false;
        }
        if Some(*tile) != self.drawing {
            return false;
        }
        let now = self.now(ui.ctx());
        let step = countdown.tick(&self.draft, now);
        let touched = edit.clicked() || edit.changed();
        match step {
            _ if touched => self.auto = None,
            Tick::Cancel => self.auto = None,
            Tick::Fire if !ready => self.auto = None,
            Tick::Fire if self.offline.is_some() || self.client.is_none() => {
                self.auto = None;
                self.notice = Some((false, "not sent: the server is unreachable".into()));
            }
            Tick::Fire => {
                self.auto = None;
                return true;
            }
            Tick::Waiting(left) => {
                ui.label(egui::RichText::new(label(left)).color(LEGEND).size(12.0));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
        false
    }

    pub(super) fn hold_gesture(
        &mut self,
        ui: &mut Ui,
        key: &egui::Response,
        listening: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        let now = ui.input(|i| i.time);
        if !self.hold.held() {
            if !listening
                && !self.voice.busy()
                && key.is_pointer_button_down_on()
                && let Some(tile) = self.drawing
            {
                self.begin_speech(tile, wake);
                if self.voice.listening() {
                    self.hold.press();
                }
            }
        } else {
            if let Some(p) = ui.input(|i| i.pointer.interact_pos())
                && !self.voice.staged()
            {
                self.hold.drag(key.rect.expand(4.0).contains(p));
            }
            if !ui.input(|i| i.pointer.any_down()) && !self.voice.staged() {
                self.release_hold(now, wake);
            }
            ui.ctx().request_repaint();
        }
        if let Some(text) = self.hold_hint(now) {
            ui.label(egui::RichText::new(text).color(LEGEND).size(12.0));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    /// The key that speaks into the composer: press to start the microphone, press again to stop
    /// and have what was said written into the draft.
    pub(super) fn speak_key(&mut self, ui: &mut Ui) {
        if cfg!(target_arch = "wasm32") {
            return;
        }
        let ctx = ui.ctx().clone();
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let (listening, reading) = (self.voice.listening(), self.voice.reading());
        let narrow = self.narrow;
        if self.phone_keys
            && self.speech.converse
            && self.conversing.is_some()
            && self.conversing == self.session
            && !self.voice.open()
        {
            let heard = self.voice.listening();
            let label = if heard { "stop" } else { "talk" };
            let key = ui.add(if heard { Key::new(label).solid(FAULT) } else { Key::new(label).outline(VALUE) });
            key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            if key.clicked() {
                self.talk_toggle(&ctx);
            }
            return;
        }
        if self.voice.open() {
            let key = ui.add(Key::new("stop listening").solid(OK));
            key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "speak"));
            if key.on_hover_text("hands free: the microphone is open while this chat is").clicked() {
                self.barge_in();
                self.pause_hands_free();
            }
            return;
        }
        let hold_mode = self.speech.hold_to_talk;
        let label = if listening && hold_mode {
            if self.hold.off_button() {
                "release to cancel".to_string()
            } else {
                format!("recording {:.0}s", self.voice.seconds())
            }
        } else if listening {
            format!("stop {:.0}s", self.voice.seconds())
        } else if reading {
            let w = self.voice.status.clone();
            if w.is_empty() { "reading".to_string() } else { w }
        } else {
            if narrow { "mic" } else { "speak" }.to_string()
        };
        let key = if listening && hold_mode && self.hold.off_button() {
            Key::new(&label).outline(FAULT)
        } else if listening {
            Key::new(&label).solid(FAULT)
        } else {
            Key::new(&label).outline(if reading { LEGEND } else { VALUE }).enabled(!reading)
        };
        let key = ui.add(key);
        key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "speak"));
        if listening {
            // A meter beside the key, so a muted microphone shows before the words do not.
            let level = self.voice.level().sqrt().clamp(0.0, 1.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 6.0), Sense::hover());
            ui.painter().rect_filled(rect, 2.0, WELL);
            let mut on = rect;
            on.set_width(rect.width() * level);
            ui.painter().rect_filled(on, 2.0, OK);
            key.clone().on_hover_text(format!("listening on {}", self.voice.device()));
        } else if !reading {
            key.clone()
                .on_hover_text("speak instead of typing (Ctrl+M); it stops when you go quiet");
        }
        if hold_mode {
            self.hold_gesture(ui, &key, listening, wake);
        } else if key.clicked() {
            if listening {
                self.voice.finish(&self.speech_now(), wake);
            } else if let Some(tile) = self.drawing {
                self.begin_speech(tile, wake);
            }
        }
        // Escape on a listening composer throws the take away instead of reading it.
        if listening && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.voice.cancel();
            self.drop_speech();
        }
    }
}

/// The agent's status line: the server and model in use, how full the context is and how
/// much of the input the prompt cache served. Whatever the agent has not said is left out.
/// How the status line is written: `(lean, short)`. A tile leaves out the server and the cache
/// but keeps the words; only a narrow window (a phone) also writes the tags as `m` and `c`.
pub(super) fn status_form(tile: bool, narrow: bool) -> (bool, bool) {
    (tile || narrow, narrow)
}

/// How much of the status line is written. Each step is shorter than the one before it.
#[derive(Clone, Copy)]
struct Fields {
    server: bool,
    cache: bool,
    /// The word after a language server's name (`indexing`), as well as its colour.
    words: bool,
    kept: bool,
    kept_word: bool,
}

fn steps_for(lean: bool) -> [Fields; 4] {
    [
        Fields { server: !lean, cache: !lean, words: !lean, kept: true, kept_word: true },
        Fields { server: !lean, cache: false, words: !lean, kept: true, kept_word: true },
        Fields { server: false, cache: false, words: !lean, kept: true, kept_word: true },
        Fields { server: false, cache: false, words: false, kept: false, kept_word: false },
    ]
}

fn chosen_fields(lean: bool, fits: impl Fn(Fields) -> bool) -> Fields {
    let steps = steps_for(lean);
    steps.into_iter().find(|f| fits(*f)).unwrap_or(steps[steps.len() - 1])
}

/// `lean` leaves out the server and the cache, for a tile or a small window; `short` also writes
/// the tags as `m` and `c`, for a phone, which has no room for the words. Whatever is left is
/// written in the richest form that fits: the cache goes first, then the server, then the words
/// after the language servers, so the model, the context and the servers are always there.
pub(super) fn status_line(ui: &mut Ui, s: &Session, lean: bool, short: bool) {
    let room = ui.available_width();
    let chosen = chosen_fields(lean, |f| build(s, f, short).0.0.measure(ui).x <= room);
    let (line, tip) = build(s, chosen, short);
    if let Some(line) = line.into_option() {
        let r = ui.scope(|ui| line.elided(ui)).inner;
        if short {
            let tap = r.rect.expand2(Vec2::new(0.0, ((agent_ui::key::TAP - r.rect.height()) / 2.0).max(0.0)));
            let r = ui.interact(tap, ui.scope_id().with("full status"), Sense::click());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "full status"));
            egui::Popup::from_toggle_button_response(&r).show(|ui| {
                ui.set_max_width(ui.ctx().content_rect().width() - 40.0);
                ui.label(&tip);
            });
        } else {
            r.on_hover_text(tip);
        }
    }
}

/// The status line written with `f`, and its hover text, which always has everything.
fn build(s: &Session, f: Fields, short: bool) -> (Built, String) {
    let u = &s.usage;
    let model = if !u.model.is_empty() { Some(u.model.as_str()) } else { s.model.as_deref() };
    let mut line = Line::new();
    let mut any = false;
    if !u.host.is_empty() && f.server {
        line = line.legend("server").gap(6.0).value(&u.host).size(11.0);
        any = true;
    }
    if let Some(m) = model {
        line = if any { line.gap(14.0) } else { line };
        let tag = if short { "m" } else { "model" };
        line = line.legend(tag).gap(if short { 4.0 } else { 6.0 }).set(m).size(11.0);
        any = true;
    }
    let effort = s.effort.as_deref().filter(|e| !e.is_empty()).unwrap_or(&u.effort);
    if !effort.is_empty() {
        line = if any { line.gap(if short { 10.0 } else { 14.0 }) } else { line };
        let tag = if short { "t" } else { "thinking" };
        line = line.legend(tag).gap(if short { 4.0 } else { 6.0 }).value(effort).size(11.0);
        any = true;
    }
    if u.max_tokens > 0 {
        line = if any { line.gap(if short { 10.0 } else { 14.0 }) } else { line };
        let tag = if short { "o" } else { "max out" };
        line = line.legend(tag).gap(if short { 4.0 } else { 6.0 }).value(tokens(u.max_tokens)).size(11.0);
        any = true;
    }
    let fill = u.fill();
    if u.context > 0 {
        let tint = match fill {
            Some(f) if f >= 0.8 => FAULT,
            Some(f) if f >= 0.6 => WARN,
            _ => TRACE,
        };
        let size = match u.window {
            0 => tokens(u.context),
            w => format!("{} / {}", tokens(u.context), tokens(w)),
        };
        line = if any { line.gap(if short { 10.0 } else { 14.0 }) } else { line };
        if short {
            // Short: the percent when the window is known, else the token count.
            let short = fill.map_or_else(|| tokens(u.context), |f| format!("{:.0}%", f * 100.0));
            line = line.legend("c").gap(4.0).measured(short).tint(tint).size(11.0);
        } else {
            line = line.legend("context").gap(6.0).measured(size).tint(tint).size(11.0);
            if let Some(f) = fill {
                line = line.gap(6.0).measured(format!("{:.0}%", f * 100.0)).tint(tint).size(11.0);
            }
        }
        any = true;
    }
    if u.ctx_saved_bytes > 0 && f.kept {
        line = if any { line.gap(if short { 10.0 } else { 14.0 }) } else { line };
        let saved = tokens((u.ctx_saved_bytes as f64 / agentbench_core::CTX_BYTES_PER_TOKEN) as u64);
        line = line.legend(if short || !f.kept_word { "k" } else { "kept out" }).gap(if short { 4.0 } else { 6.0 }).measured(saved).size(11.0);
        any = true;
    }
    let langs = lsp_summary(&u.lsp);
    if !langs.is_empty() {
        line = if any { line.gap(if short { 10.0 } else { 14.0 }) } else { line };
        line = line.legend(if short { "l" } else { "lsp" });
        for (i, (name, health, _)) in langs.iter().enumerate() {
            let first = if short { 4.0 } else { 6.0 };
            line = line.gap(if i == 0 { first } else { 8.0 });
            let (tint, word) = lsp_look(*health);
            line = line.value(name).tint(tint).size(11.0);
            if f.words && !word.is_empty() {
                line = line.gap(3.0).note(word).size(11.0);
            }
        }
        any = true;
    }
    if let Some(hit) = u.cache_hit().filter(|_| f.cache) {
        line = if any { line.gap(14.0) } else { line };
        line = line.legend("cache").gap(6.0).measured(format!("{:.0}%", hit * 100.0)).size(11.0);
        any = true;
    }
    let tip = format!(
        "{}{}{}{}{}",
        if u.host.is_empty() { String::new() } else { format!("server {}\n", u.host) },
        model.map(|m| format!("model {m}\n")).unwrap_or_default(),
        if effort.is_empty() { String::new() } else { format!("thinking {effort}\n") },
        match (u.context, u.window) {
            (0, _) => "context not reported yet".to_string(),
            (c, 0) => format!("{c} tokens of context; the window is not known"),
            (c, w) => format!("{c} of {w} tokens of context"),
        },
        langs.iter().map(|(_, _, tip)| format!("\n{tip}")).collect::<String>(),
    );
    let tip = if u.ctx_kept_bytes > 0 {
        format!(
            "{tip}\nkept out of context: {} bytes stored, {} saved, {} read back, {} resumed",
            u.ctx_kept_bytes, u.ctx_saved_bytes, u.ctx_searched_bytes, u.ctx_resumed_bytes
        )
    } else {
        tip
    };
    (Built(line, any), tip)
}

/// A status line, and whether it has anything in it.
struct Built(Line, bool);

impl Built {
    fn into_option(self) -> Option<Line> {
        self.1.then_some(self.0)
    }
}

/// The language servers as the status line lists them: one entry for each language, however many
/// folders it runs in, with its worst state and what to say on hover.
pub(super) fn lsp_summary(all: &[Lsp]) -> Vec<(String, LspHealth, String)> {
    let rank = |h: LspHealth| match h {
        LspHealth::Failed => 5,
        LspHealth::Missing => 4,
        LspHealth::Indexing => 3,
        LspHealth::Starting => 2,
        LspHealth::Idle => 1,
        LspHealth::Ready => 0,
    };
    let mut out: Vec<(String, LspHealth, String)> = Vec::new();
    for l in all {
        let (_, word) = lsp_look(l.health);
        let place =
            if l.dir.is_empty() || l.dir == "." { String::new() } else { format!(" in {}", l.dir) };
        let word = match l.health {
            LspHealth::Ready => "ready".to_string(),
            LspHealth::Idle => "not started yet".to_string(),
            _ if l.detail.is_empty() => word.trim().to_string(),
            _ => format!("{}: {}", word.trim(), l.detail),
        };
        let line = format!("lsp {}{place}: {word}", l.name);
        match out.iter_mut().find(|(n, _, _)| *n == l.name) {
            Some((_, h, tip)) => {
                if rank(l.health) > rank(*h) {
                    *h = l.health;
                }
                tip.push('\n');
                tip.push_str(&line);
            }
            None => out.push((l.name.clone(), l.health, line)),
        }
    }
    out
}

/// The colour a language server is drawn in, and the word after its name when there is room.
pub(super) fn lsp_look(h: LspHealth) -> (egui::Color32, &'static str) {
    match h {
        LspHealth::Ready => (OK, ""),
        LspHealth::Starting => (WARN, "starting"),
        LspHealth::Indexing => (WARN, "indexing"),
        LspHealth::Idle => (VALUE, ""),
        LspHealth::Missing => (LEGEND, "missing"),
        LspHealth::Failed => (FAULT, "failed"),
    }
}
