//! A chat: the tiles, a tile's header, and the session view that holds the transcript above the composer.

use super::transcript::latest_plan;
use agent_ui::transcript::plan_panel;
use super::*;

const LATEST_ROW: f32 = 34.0;

impl App {
    pub(super) fn chat(&mut self, ui: &mut Ui) {
        if self.grid_now().slots() == 1 {
            self.focused = true;
            self.compact = false;
            let tile = self.tiles()[0];
            self.in_pane(tile, |app| app.tile(ui, tile));
            return;
        }
        let (cols, rows) = self.grid_now().dims();
        let area = ui.available_rect_before_wrap();
        let w = (area.width() - TILE_GAP * (cols - 1) as f32) / cols as f32;
        let h = (area.height() - TILE_GAP * (rows - 1) as f32) / rows as f32;
        let rects: Vec<egui::Rect> = (0..cols * rows)
            .map(|i| {
                let (col, row) = ((i % cols) as f32, (i / cols) as f32);
                egui::Rect::from_min_size(
                    area.min + Vec2::new(col * (w + TILE_GAP), row * (h + TILE_GAP)),
                    Vec2::new(w, h),
                )
            })
            .collect();
        // Pressing anywhere in a tile focuses it.
        if ui.input(|i| i.pointer.any_pressed())
            && let Some(at) = rects.iter().position(|r| ui.rect_contains_pointer(*r))
            && at != self.focus_slot()
        {
            self.focus_tile(at);
        }
        let tiles = self.tiles();
        for (i, (rect, tile)) in rects.into_iter().zip(tiles).enumerate() {
            let focused = i == self.focus_slot();
            let edge = if focused { READOUT.gamma_multiply(0.75) } else { ETCH };
            ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("tile", i, tile))
                    .max_rect(rect.shrink(8.0))
                    .layout(Layout::top_down(Align::Min)),
            );
            child.set_clip_rect(rect.shrink(1.0).intersect(ui.clip_rect()));
            self.focused = focused;
            self.compact = true;
            self.in_pane(tile, |app| app.tile(&mut child, tile));
            self.compact = false;
            self.focused = true;
        }
        ui.allocate_rect(area, Sense::hover());
    }

    /// Runs `draw` with the draft and scroll state of the chat in this tile, so each tile
    /// keeps what was typed into it.
    pub(super) fn in_pane<R>(&mut self, tile: Tile, draw: impl FnOnce(&mut Self) -> R) -> R {
        let pane = match tile {
            Tile::Chat(s) => self.panes.remove(&s).unwrap_or_default(),
            Tile::New => std::mem::take(&mut self.new_pane),
            Tile::Empty => Pane::default(),
        };
        let draft = std::mem::replace(&mut self.draft, pane.draft);
        let follow = std::mem::replace(&mut self.follow, pane.follow);
        let before = self.drawing.replace(tile);
        let out = draw(self);
        self.drawing = before;
        let pane = Pane {
            draft: std::mem::replace(&mut self.draft, draft),
            follow: std::mem::replace(&mut self.follow, follow),
        };
        match tile {
            Tile::Chat(s) => {
                self.panes.insert(s, pane);
            }
            Tile::New => self.new_pane = pane,
            Tile::Empty => {}
        }
        out
    }

    pub(super) fn tile(&mut self, ui: &mut Ui, tile: Tile) {
        match tile {
            Tile::New => self.blank_chat(ui),
            Tile::Empty => {
                ui.add_space(12.0);
                hint(ui, "click a chat in the list to fill the focused tile");
            }
            Tile::Chat(sid) => match self.session_by_id(sid).cloned() {
                Some(s) => self.session_view(ui, s),
                None => hint(ui, "loading"),
            },
        }
    }

    pub(super) fn blank_chat(&mut self, ui: &mut Ui) {
        let Some(o) = self.overview.clone() else {
            return;
        };
        let kept = self.fresh.as_ref().map(|f| f.project).filter(|_| self.compact);
        let Some(project) = kept.or(self.project).or(o
            .projects
            .iter()
            .find(|p| !p.builtin())
            .or(o.projects.first())
            .map(|p| p.id))
        else {
            section(ui, "no projects yet", "", |ui| {
                note(
                    ui,
                    "Add a git repository on the left to start chatting with an agent in it.",
                    LEGEND,
                );
            });
            return;
        };
        let fresh =
            self.fresh.get_or_insert_with(|| Fresh::new(project, PlaceChoice::Main, String::new()));
        if fresh.project != project {
            *fresh = Fresh::new(project, PlaceChoice::Main, String::new());
        }
        if fresh.agent.is_empty() {
            fresh.agent = {
                let last = o.sessions.iter().max_by_key(|s| s.updated_at).map(|s| s.agent.clone());
                last.filter(|a| o.agents.iter().any(|x| &x.name == a && x.available))
                    .or_else(|| o.agents.iter().find(|a| a.available).map(|a| a.name.clone()))
                    .unwrap_or_default()
            };
        }
        let trees: Vec<Worktree> =
            o.worktrees.iter().filter(|w| w.project_id == project && !w.missing).cloned().collect();
        let name =
            o.projects.iter().find(|p| p.id == project).map(|p| p.name.clone()).unwrap_or_default();
        if matches!(fresh.place, PlaceChoice::Existing(id) if !trees.iter().any(|w| w.id == id)) {
            fresh.place = PlaceChoice::Main;
        }
        let home = o.projects.iter().any(|p| p.id == project && p.builtin());
        let here = match fresh.place {
            PlaceChoice::New => None,
            PlaceChoice::Existing(id) => trees.iter().find(|w| w.id == id),
            PlaceChoice::Main => trees.iter().find(|w| w.main),
        }
        .map(|w| w.label())
        .unwrap_or_else(|| "a new worktree".to_string());
        ui.add_space(ui.available_height() * if self.compact { 0.06 } else { 0.18 });
        ui.vertical_centered(|ui| {
            ui.set_max_width(ui.available_width().min(640.0));
            ui.label(
                egui::RichText::new(
                    if home { "chats in ~".to_string() } else { format!("{name} on {here}") }
                        .to_uppercase(),
                )
                    .font(legend_font(15.0))
                    .color(VALUE)
                    .extra_letter_spacing(2.0),
            );
            ui.add_space(4.0);
            hint(
                ui,
                if home {
                    "Not tied to a repository. The agent starts in your home folder: parse files, run skills, odd jobs."
                } else {
                    "Ask anything. The agent works in this worktree and can read and file issues."
                },
            );
            let spaces = self.workspace_choices();
            if !spaces.is_empty() {
                ui.add_space(8.0);
                let mut slot = crate::hub::slot_of(project);
                ui.allocate_ui(Vec2::new(260.0, KEY_H), |ui| {
                    choice(ui, "fresh-workspace", &mut slot, spaces.iter().cloned());
                });
                if slot != crate::hub::slot_of(project)
                    && let Some(p) = self.first_project_of(slot)
                {
                    self.project = Some(p);
                    self.fresh = None;
                    return;
                }
            }
            ui.add_space(14.0);
            let fresh = self.fresh.as_mut().expect("fresh chat");
            let mut row = |ui: &mut Ui| {
                ui.allocate_ui(Vec2::new(180.0, KEY_H), |ui| {
                    if choice(
                        ui,
                        "fresh-agent",
                        &mut fresh.agent,
                        o.agents.iter().map(|a| {
                            let label = if a.available {
                                a.label.clone()
                            } else {
                                format!("{} (not ready)", a.label)
                            };
                            (a.name.clone(), label)
                        }),
                    ) {
                        fresh.model.clear();
                    }
                });
                let mut opts: Vec<(PlaceChoice, String)> = Vec::new();
                for w in trees.iter().filter(|_| !home) {
                    let label = if w.main { format!("{} (main)", w.label()) } else { w.label() };
                    opts.push((
                        if w.main { PlaceChoice::Main } else { PlaceChoice::Existing(w.id) },
                        label,
                    ));
                }
                if !home {
                    opts.push((PlaceChoice::New, "+ new worktree".into()));
                    ui.allocate_ui(Vec2::new(200.0, KEY_H), |ui| {
                        choice(ui, "fresh-tree", &mut fresh.place, opts);
                    });
                }
                if fresh.place == PlaceChoice::New {
                    ui.allocate_ui(Vec2::new(160.0, KEY_H), |ui| {
                        field(ui, &mut fresh.branch, "branch, e.g. fix-login");
                    });
                }
                let default = o
                    .agents
                    .iter()
                    .find(|a| a.name == fresh.agent)
                    .map(|a| a.about.clone())
                    .unwrap_or_default();
                let hint_text = match fresh.agent.as_str() {
                    "native" => format!("model, {}", short_about(&default)),
                    _ => "model, the agent's default if empty".to_string(),
                };
                let list = self.agent_models.get(&fresh.agent);
                model_input(ui, "fresh-model", &mut fresh.model, &hint_text, list);
            };
            if self.compact || self.narrow {
                ui.horizontal_wrapped(&mut row);
            } else {
                ui.horizontal(&mut row);
            }
        });
        ui.add_space(10.0);
        let agent_ready = o
            .agents
            .iter()
            .any(|a| self.fresh.as_ref().is_some_and(|f| f.agent == a.name) && a.available);
        let needs_branch = self
            .fresh
            .as_ref()
            .is_some_and(|f| f.place == PlaceChoice::New && f.branch.trim().is_empty());
        let hint_text = if !agent_ready {
            "that agent is not ready on the server"
        } else if needs_branch {
            "name the new worktree's branch first"
        } else {
            "what should it do"
        };
        let sent = self.composer(ui, agent_ready && !needs_branch, false, hint_text, None);
        if let (Some((text, attachments)), Some(f)) = (sent, self.fresh.clone()) {
            let place = match f.place {
                PlaceChoice::Main => Place::Main,
                PlaceChoice::Existing(id) => Place::Existing { worktree_id: id },
                PlaceChoice::New => Place::New { branch: f.branch.trim().to_string() },
            };
            let new = NewSession {
                parent: None,
                project_id: f.project,
                agent: f.agent.clone(),
                place,
                title: None,
                model: Some(f.model.trim().to_string()).filter(|m| !m.is_empty()),
                issue_id: None,
                prompt: Some(text).filter(|t| !t.is_empty()),
                attachments,
            };
            if let Some(c) = &mut self.client {
                c.add_session(&new);
            }
            self.awaiting.push((f.project, None, Instant::now()));
        }
    }

    /// The name of the project a chat belongs to.
    pub(super) fn project_name(&self, id: Id) -> String {
        self.overview
            .as_ref()
            .and_then(|o| o.projects.iter().find(|p| p.id == id))
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }

    pub(super) fn family_of(&self, s: &Session) -> (Option<(SessionId, String, Id)>, usize) {
        let Some(o) = &self.overview else { return (None, 0) };
        let parent = s
            .parent
            .and_then(|p| o.sessions.iter().find(|x| x.id == p))
            .map(|p| {
                let name = if o.supervisor == Some(p.id) { "supervisor".to_string() } else { p.title.clone() };
                (p.id, name, p.project_id)
            });
        let children = o.sessions.iter().filter(|x| x.parent == Some(s.id)).count();
        (parent, children)
    }

    /// A chat's header, on one row, in a window, a tile or a phone: the status, the project and
    /// worktree as chips like the status box's, and the stop and close keys. The agent, model and
    /// tokens are on hover and in the status line.
    pub(super) fn chat_header(&mut self, ui: &mut Ui, s: &Session, tree: Option<&Worktree>) {
        let supervisor = self.supervisor_chat() == Some(s.id);
        let project =
            if supervisor { "supervisor".to_string() } else { self.project_name(s.project_id) };
        let home = supervisor || self.is_home(s.project_id);
        if self.narrow {
            ui.horizontal_wrapped(|ui| {
                self.header_chips(ui, s, tree, supervisor, home, &project);
                self.header_keys(ui, s);
            });
        } else {
            let size_id = egui::Id::unique(("header_keys", s.id));
            let (keys, one_row) =
                ui.ctx().data(|d| d.get_temp::<(Vec2, bool)>(size_id)).unwrap_or((Vec2::ZERO, true));
            ui.horizontal_wrapped(|ui| {
                if one_row {
                    ui.set_row_height(keys.y);
                }
                let top = ui.cursor().top();
                self.header_chips(ui, s, tree, supervisor, home, &project);
                let fits = ui.cursor().top() == top && ui.available_size_before_wrap().x >= keys.x;
                if !fits {
                    ui.end_row();
                }
                let room = Vec2::new(ui.available_size_before_wrap().x, keys.y);
                let drawn = ui
                    .allocate_ui_with_layout(room, Layout::right_to_left(Align::Center), |ui| {
                        self.header_keys(ui, s);
                        ui.min_rect().size()
                    })
                    .inner;
                if (drawn, fits) != (keys, one_row) {
                    ui.ctx().data_mut(|d| d.insert_temp(size_id, (drawn, fits)));
                    ui.ctx().request_repaint();
                }
            });
        }
        self.header_tail(ui, s, tree, home);
    }

    fn header_keys(&mut self, ui: &mut Ui, s: &Session) {
        if !self.narrow {
            if ui
                .add(Key::new("close").outline(FAULT))
                .on_hover_text("stop it and delete this chat")
                .clicked()
            {
                self.confirm = Some(Confirm::Session(s.id, s.title.clone()));
            }
            if ui
                .add(Key::new("terminal").outline(VALUE))
                .on_hover_text(
                    "a shell the agent cannot see, and the output of commands it left running",
                )
                .clicked()
            {
                self.terminal = Some(TerminalView::new(s.id));
            }
        }
        if s.status.busy()
            && ui.add(Key::new("stop").outline(FAULT)).clicked()
            && let Some(c) = &mut self.client
        {
            c.interrupt(s.id);
        }
        self.find_keys(ui, s.id);
    }

    fn header_chips(
        &mut self,
        ui: &mut Ui,
        s: &Session,
        tree: Option<&Worktree>,
        supervisor: bool,
        home: bool,
        project: &str,
    ) {
        {
            {
                {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let (_, word) = status_look(s.status);
                    lamp(
                        ui,
                        word,
                        s.status != SessionStatus::Stopped,
                        s.status == SessionStatus::Failed,
                    );
                    let about = format!(
                        "{}\n{} {}{}{}\n{} in, {} out",
                        s.title,
                        s.agent,
                        s.model.as_deref().unwrap_or_default(),
                        if supervisor { " (pinned to the supervisor model)" } else { "" },
                        s.issue_id.map(|i| format!("\nissue #{}", crate::hub::untag(i))).unwrap_or_default(),
                        tokens(s.usage.input_tokens + s.usage.cache_read_tokens),
                        tokens(s.usage.output_tokens)
                    );
                    let talk = supervisor && self.talk_state().is_some();
                    let narrow = ui.ctx().content_rect().width() < 600.0;
                    if !(narrow && talk) {
                        header_chip(ui, project, if supervisor { TRACE } else { READOUT }, true).on_hover_text(&about);
                    }
                    if supervisor {
                        self.talk_chip(ui);
                    }
                    let model = s.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| s.agent.clone());
                    header_chip(ui, &model, TRACE, false).on_hover_text("the model this chat runs on");
                    if let Some(left) = self.voice.closing_in(&self.speech_now()) {
                        header_chip(ui, &format!("closing in {:.0}...", left.ceil()), FAULT, true)
                            .on_hover_text("quiet for a while: keep talking to keep the take open");
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    if let Some(w) = tree.filter(|_| !home) {
                        header_chip(ui, &w.label(), VALUE, false).on_hover_text(&about);
                        if let Some(base) = w.base.as_deref().filter(|b| !b.is_empty()).filter(|_| !self.narrow) {
                            header_chip(ui, &format!("from {base}"), TRACE, false)
                                .on_hover_text("the branch this worktree was created from")
                                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("from {base}")));
                        }
                        if !w.node_name.is_empty() {
                            let down = self.node_lost(&w.node_name);
                            let text = if down { format!("{} node lost", w.node_name) } else { w.node_name.clone() };
                            header_chip(ui, &text, if down { FAULT } else { TRACE }, down).widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Label, true, format!("worktree on node {text}"))
                            });
                        }
                    }
                    let family = self.family_of(s);
                    if let Some((pid, ptitle, pproject)) = family.0 {
                        let c = header_chip(ui, &format!("child of {ptitle}"), TRACE, false)
                            .interact(Sense::click())
                            .on_hover_text("open the session that started this one");
                        c.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Button,
                                true,
                                format!("parent {ptitle}"),
                            )
                        });
                        if c.clicked() {
                            self.open_session(pid, pproject);
                        }
                    }
                    if family.1 > 0 {
                        let c = header_chip(ui, &format!("{} children", family.1), VALUE, false);
                        c.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Label,
                                true,
                                format!("{} children", family.1),
                            )
                        });
                    }
                }
            }
        }
    }

    fn header_tail(&self, ui: &mut Ui, s: &Session, tree: Option<&Worktree>, home: bool) {
        if self.narrow
            && !home
            && let Some(base) = tree.and_then(|w| w.base.as_deref()).filter(|b| !b.is_empty())
        {
            let text = format!("from {base}");
            header_chip(ui, &text, TRACE, false)
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.clone()));
        }
        if !s.title.trim().is_empty() {
            Line::new().value(&s.title).size(12.5).elided(ui);
        }
    }

    fn autopilot_panel(&mut self, ui: &mut Ui) {
        let Some(a) = self.autopilot().cloned() else { return };
        let narrow_now = self.narrow;
        let bars = a.pressure.clone().filter(|p| a.enabled && p.enabled && !p.areas.is_empty()).map(|p| pressure_bars::with_disk(p, a.disk_low_free));
        let pressure_line = a.pressure.as_ref().and_then(|p| p.line()).filter(|_| a.enabled && narrow_now && bars.is_none());
        let status = match (&pressure_line, &bars) {
            (_, Some(_)) => pressure_bars::short_status(&a),
            (Some(_), _) => agentbench_core::AutopilotState { pressure: None, ..a.clone() }.status_line(),
            _ => a.status_line(),
        };
        let mut open_from_bars = None;
        let mut flip = false;
        let mut new_default = None;
        let mut new_close = None;
        let mut new_lines = None;
        let open_id = egui::Id::unique("autopilot_open");
        let open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
        let mut toggle_open = false;
        let log_count = self.questions_supported().then(|| self.open_count());
        let mut toggle_log = false;
        ui.add_space(4.0);
        section_panel(ui, |ui| {
            let narrow = self.narrow;
            let status_line = |ui: &mut Ui| {
                Line::new()
                    .legend("autopilot")
                    .size(10.0)
                    .tint(LEGEND)
                    .gap(8.0)
                    .value(&status)
                    .size(11.0)
                    .tint(if a.enabled { READOUT } else { VALUE })
                    .elided(ui);
            };
            let mut keys = |ui: &mut Ui| {
                let label = if a.enabled { "pause" } else { "resume" };
                let key = ui.add(Key::new(label).outline(if a.enabled { FAULT } else { VALUE }));
                key.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "autopilot toggle")
                });
                flip = key.clicked();
                if let Some(open_count) = log_count {
                    let text = match open_count {
                        0 => "open".to_string(),
                        n => format!("{n} open"),
                    };
                    let log = ui.add(Key::new(&text).outline(if open_count > 0 { READOUT } else { VALUE }));
                    log.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("open messages, {}", if open_count == 0 { "nothing open".to_string() } else { format!("{open_count} open") }))
                    });
                    toggle_log = log.clicked();
                }
            };
            ui.horizontal(|ui| {
                let arrow = ui.add(Key::new(if open { "v" } else { ">" }).outline(VALUE));
                arrow.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "expand supervisor panels"));
                toggle_open = arrow.clicked();
                if narrow {
                    status_line(ui);
                } else {
                    let room = (ui.available_width() - 110.0).max(60.0);
                    ui.allocate_ui(Vec2::new(room, 24.0), |ui| status_line(ui));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        keys(ui);
                    });
                }
            });
            if narrow {
                ui.horizontal(|ui| keys(ui));
                if let Some(p) = &pressure_line {
                    Line::new().legend("host").size(10.0).tint(LEGEND).gap(8.0).value(p).size(11.0).tint(FAULT).wrapped(ui);
                }
            }
            if let Some(s) = a.slots_line().filter(|_| a.enabled) {
                let tint = if a.holding_hosts().is_empty() { READOUT } else { FAULT };
                Line::new().legend("slots").size(10.0).tint(LEGEND).gap(8.0).value(&s).size(11.0).tint(tint).wrapped(ui);
            }
            if let Some(p) = &bars {
                ui.add_space(2.0);
                open_from_bars = pressure_bars::show(ui, p);
            }
            if open {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut close = a.auto_close;
                    if ui.checkbox(&mut close, "close merged sessions").changed() {
                        new_close = Some(close);
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.allocate_ui(Vec2::new(70.0, 18.0), |ui| { ui.set_width(70.0); Line::new().legend("default").size(10.0).tint(LEGEND).elided(ui); });
                    new_default = level_slider(ui, "default automation", a.default_level, false, 150.0f32.min((ui.available_width() - 100.0).max(60.0)));
                    Line::new().set(a.default_level.label()).size(11.0).show(ui);
                });
                new_lines = pressure_bars::lines_editor(ui, &a);
            }
            if open {
                for line in a.activity.iter().take(4) {
                    Line::new().note(&line.text).size(10.0).elided(ui);
                }
                ui.add_space(4.0);
            }
        });
        ui.add_space(4.0);
        if toggle_open {
            ui.ctx().data_mut(|d| d.insert_temp(open_id, !open));
        }
        if toggle_log {
            self.toggle_questions();
        }
        if let Some(sid) = open_from_bars
            && let Some(project) = self.session_by_id(sid).map(|s| s.project_id)
        {
            self.open_session(sid, project);
        }
        if let Some(on) = new_close {
            self.set_auto_close(on);
        }
        if let Some(l) = new_default {
            self.set_default_level(l);
        }
        if let Some(p) = new_lines {
            self.set_pressure_lines(p);
        }
        if flip {
            self.toggle_autopilot();
        }
    }

    fn global_note_cards(&mut self, ui: &mut Ui, session: agentbench_core::SessionId) {
        if self.supervisor_chat() != Some(session) {
            return;
        }
        let here = self.client.as_ref().map_or(0, |c| c.session_slot(session));
        if !self.client.as_ref().is_none_or(|c| c.server_has(here, agentbench_core::API_GLOBAL_NOTE)) {
            return;
        }
        let cards: Vec<(agentbench_core::Id, String, String)> = self
            .client
            .as_ref()
            .map(|c| c.proposals())
            .unwrap_or_default()
            .into_iter()
            .filter(|(slot, _)| *slot == here)
            .filter_map(|(_, p)| {
                p.changes.iter().find_map(|c| match c {
                    agentbench_core::Change::GlobalNote { topic, note } => Some((p.id, topic.clone(), note.clone())),
                    _ => None,
                })
            })
            .collect();
        let mut decide: Option<(agentbench_core::Id, bool)> = None;
        for (id, topic, note) in &cards {
            ui.add_space(4.0);
            section_panel(ui, |ui| {
                ui.label(egui::RichText::new(format!("global note: {topic}")).size(11.5).color(READOUT));
                ui.add(egui::Label::new(egui::RichText::new(note).size(10.5).color(LEGEND)).wrap());
                ui.horizontal(|ui| {
                    let accept = ui.add(Key::new("accept").outline(READOUT));
                    accept.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("accept global note {id}")));
                    if accept.clicked() {
                        decide = Some((*id, true));
                    }
                    let decline = ui.add(Key::new("decline").outline(FAULT));
                    decline.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("decline global note {id}")));
                    if decline.clicked() {
                        decide = Some((*id, false));
                    }
                });
            });
        }
        if let (Some((id, accept)), Some(c)) = (decide, &mut self.client) {
            c.card_decide(id, accept);
        }
    }

    fn outside_issue_cards(&mut self, ui: &mut Ui, session: agentbench_core::SessionId) {
        if self.supervisor_chat() != Some(session) {
            return;
        }
        let here = self.client.as_ref().map_or(0, |c| c.session_slot(session));
        let rows: Vec<_> = self.client.as_ref().map(|c| c.outside_issues()).unwrap_or_default().into_iter().filter(|(slot, _)| *slot == here).map(|(_, r)| r).collect();
        let mut decide: Option<(agentbench_core::Id, bool)> = None;
        for r in &rows {
            ui.add_space(4.0);
            section_panel(ui, |ui| {
                let head = format!("outside issue: {} #{} by @{}", r.project_name, r.number, r.author);
                ui.add(egui::Label::new(egui::RichText::new(head).size(11.5).color(READOUT)).wrap());
                ui.add(egui::Label::new(egui::RichText::new(&r.title).size(11.0)).wrap());
                ui.add(egui::Label::new(egui::RichText::new(&r.asks).size(10.5).color(LEGEND)).wrap());
                ui.hyperlink_to(&r.url, &r.url);
                ui.horizontal(|ui| {
                    let work = ui.add(Key::new("work on it").outline(READOUT));
                    work.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("work on issue {}", r.number)));
                    if work.clicked() {
                        decide = Some((r.issue, true));
                    }
                    let ignore = ui.add(Key::new("ignore").outline(FAULT));
                    ignore.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("ignore issue {}", r.number)));
                    if ignore.clicked() {
                        decide = Some((r.issue, false));
                    }
                });
            });
        }
        if let (Some((id, work)), Some(c)) = (decide, &mut self.client) {
            c.github_decide(id, work);
        }
    }

    fn add_project_cards(&mut self, ui: &mut Ui, session: agentbench_core::SessionId) {
        let supervisor = self.supervisor_chat() == Some(session);
        let here = self.client.as_ref().map_or(0, |c| c.session_slot(session));
        let cards: Vec<(agentbench_core::Id, agentbench_core::AddProject)> = self
            .client
            .as_ref()
            .map(|c| c.proposals())
            .unwrap_or_default()
            .into_iter()
            .filter(|(slot, _)| *slot == here)
            .filter_map(|(_, p)| {
                p.changes.iter().find_map(|c| match c {
                    agentbench_core::Change::AddProject { request } => Some((p.id, request.clone())),
                    _ => None,
                })
            })
            .filter(|(_, r)| supervisor || r.requester == Some(session))
            .collect();
        let mut decide: Option<(agentbench_core::Id, bool)> = None;
        for (id, r) in &cards {
            ui.add_space(4.0);
            section_panel(ui, |ui| {
                ui.label(egui::RichText::new(format!("add project: {} {}", r.mode.as_str(), r.name)).size(11.5).color(READOUT));
                ui.label(egui::RichText::new(format!("path {}", r.path)).size(10.0).color(LEGEND));
                if let Some(remote) = &r.remote {
                    ui.label(egui::RichText::new(format!("remote {remote}")).size(10.0).color(LEGEND));
                }
                if let Some(branch) = &r.branch {
                    let head = r.head.as_deref().map(|h| &h[..h.len().min(8)]).unwrap_or("");
                    ui.label(egui::RichText::new(format!("on {branch} at {head}")).size(10.0).color(LEGEND));
                }
                if let Some(free) = r.free_bytes {
                    ui.label(egui::RichText::new(format!("{:.1} GB free on that disk", free as f64 / 1e9)).size(10.0).color(LEGEND));
                }
                ui.horizontal(|ui| {
                    let accept = ui.add(Key::new("accept").outline(READOUT));
                    accept.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("accept add project {id}")));
                    if accept.clicked() {
                        decide = Some((*id, true));
                    }
                    let reject = ui.add(Key::new("reject").outline(FAULT));
                    reject.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("reject add project {id}")));
                    if reject.clicked() {
                        decide = Some((*id, false));
                    }
                });
            });
        }
        if let (Some((id, accept)), Some(c)) = (decide, &mut self.client) {
            c.card_decide(id, accept);
        }
    }

    pub(super) fn session_view(&mut self, ui: &mut Ui, s: Session) {
        let tree = self.worktree(s.worktree_id).cloned();
        let collapsed = self.narrow && !self.compact && !self.phone_status_row(ui, &s);
        if !collapsed {
            self.chat_header(ui, &s, tree.as_ref());
        }
        self.search_bar(ui, s.id);
        let panels = crate::probe::span(crate::probe::Part::Panels);
        if self.supervisor_chat() == Some(s.id) {
            self.questions_fetch();
        }
        if !collapsed && self.supervisor_chat() == Some(s.id) {
            self.autopilot_panel(ui);
            self.questions_panel(ui, s.id);
        }
        self.add_project_cards(ui, s.id);
        self.global_note_cards(ui, s.id);
        self.outside_issue_cards(ui, s.id);
        drop(panels);
        self.session_body(ui, s, tree);
    }

    fn talk_chip(&mut self, ui: &mut Ui) {
        let Some(word) = self.talk_state() else { return };
        let narrow = ui.ctx().content_rect().width() < 600.0;
        let tint = match word {
            "supervisor thinking" | "connecting" | "reconnecting" | "loading" | crate::voice::IGNORED => TRACE,
            "model speaking" => VALUE,
            "record your voice clip first" => FAULT,
            _ => OK,
        };
        let progress = (word == "loading").then(|| self.voice_progress()).flatten();
        let shown: String = match word {
            "supervisor thinking" if narrow => "thinking".into(),
            "model speaking" if narrow => "speaking".into(),
            "record your voice clip first" if narrow => "record voice clip".into(),
            crate::voice::IGNORED if narrow => "ignored noise".into(),
            "loading" if narrow => progress.as_deref().map_or("loading".into(), |p| p.replace("loading the voice model, ", "loading ")),
            "loading" => progress.unwrap_or_else(|| "loading the voice model".into()),
            w => w.into(),
        };
        let c = header_chip(ui, &shown, tint, true).on_hover_text(
            "hands free: the microphone is open while this chat is. Speak to talk over the reply; press the talk key to stop.",
        );
        c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, "hands free listening"));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }

    fn phone_status_row(&mut self, ui: &mut Ui, s: &Session) -> bool {
        let open_id = egui::Id::unique(("phone_status_open", s.id));
        let open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
        let supervisor = self.supervisor_chat() == Some(s.id);
        let paused = supervisor && self.autopilot().is_some_and(|a| !a.enabled);
        let words = match self.autopilot().filter(|_| supervisor) {
            Some(a) => format!("autopilot {}", if a.enabled { "on" } else { "paused" }),
            None => s.title.clone(),
        };
        let attention = paused || s.status == SessionStatus::Failed;
        let mut toggle = false;
        ui.horizontal(|ui| {
            let key = ui.add(Key::new(if open { "v" } else { ">" }).outline(VALUE));
            key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "status"));
            toggle = key.clicked();
            let (_, word) = status_look(s.status);
            lamp(ui, word, s.status != SessionStatus::Stopped, s.status == SessionStatus::Failed);
            if supervisor {
                self.talk_chip(ui);
            }
            self.find_keys(ui, s.id);
            let tint = if attention { WARN } else { VALUE };
            Line::new().value(&words).size(12.0).tint(tint).elided(ui);
        });
        if toggle {
            ui.ctx().data_mut(|d| d.insert_temp(open_id, !open));
        }
        open != toggle
    }

    pub(super) fn session_body(&mut self, ui: &mut Ui, s: Session, tree: Option<Worktree>) {
        ui.add_space(6.0);

        // The agent's current plan stays up top while the transcript scrolls under it.
        if let Some(plan) = self.transcripts.get(&s.id).and_then(|t| latest_plan(&t.messages)) {
            plan_panel(ui, s.id, &plan, !(self.narrow || self.compact));
        }

        // The composer, and the row of attachments above it when there are any.
        let files = self.focused && !self.tray.files.is_empty();
        let input_h = self.composer_h.get(&self.drawing).copied().unwrap_or(
            (if self.compact { 84.0 } else { 100.0 }) + if files { 40.0 } else { 0.0 }
        ) + 6.0;
        let approval_key = egui::Id::unique(("pinned-approval-h", s.id));
        let approval_h = ui.ctx().data(|d| d.get_temp::<f32>(approval_key)).unwrap_or(0.0);
        let latest_row = if self.follow { 0.0 } else { LATEST_ROW };
        let avail = (ui.available_height() - input_h - approval_h - latest_row).max(120.0);
        // Taken out while the transcript is drawn, so drawing it can borrow the app and nothing
        // is cloned; put back below.
        let (messages, mut heights) = {
            let t = self.transcripts.entry(s.id).or_default();
            (std::mem::take(&mut t.messages), std::mem::take(&mut t.heights))
        };
        // The transcript gets a rect of its own and is clipped to it: something that cannot
        // wrap (a long link, a table) widens the ui it is drawn in, and in a tile that would
        // push the composer and the tile's edge along with it.
        let rect = egui::Rect::from_min_size(
            ui.cursor().min,
            Vec2::new(ui.available_width(), avail.min(ui.available_height())),
        );
        let mut inner = ui
            .new_child(egui::UiBuilder::new().max_rect(rect).layout(Layout::top_down(Align::Min)));
        inner.set_clip_rect(rect.intersect(ui.clip_rect()));
        let jump = self.jump_asked(ui);
        if jump {
            self.follow = true;
        }
        let seek = self.transcripts.get(&s.id).and_then(|t| t.seek);
        let target = seek.and_then(|at| messages.iter().find(|m| m.created_at >= at).map(|m| m.id));
        let before_loaded = seek.is_some_and(|at| messages.first().is_some_and(|m| m.created_at > at));
        let complete = self.transcripts.get(&s.id).is_none_or(|t| t.complete);
        let seek_to = match seek {
            None => None,
            Some(_) if before_loaded && !complete => None,
            Some(_) => target.or(messages.last().map(|m| m.id)),
        };
        if seek.is_some() && seek_to.is_none() {
            self.fetch_older(s.id);
            ui.ctx().request_repaint();
        }
        if seek_to.is_some() {
            self.follow = false;
        }
        let prepared = self.prepare_view(s.id, &messages, seek_to);
        let seek_to = prepared.jump.or(seek_to);
        if seek_to.is_some() {
            self.follow = false;
        }
        self.chat_keys(ui, s.id);
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("transcript", s.id))
            .max_height(rect.height())
            .auto_shrink([false, false])
            .stick_to_bottom(self.follow);
        if let Some(to) = self.transcripts.get_mut(&s.id).and_then(|t| t.shift.take()) {
            area = area.vertical_scroll_offset(to);
        }
        let transcript_time = crate::probe::span(crate::probe::Part::Transcript);
        let last_you = messages
            .iter()
            .rev()
            .find(|m| m.rewound.is_none() && matches!(&m.entry, Entry::User { from, .. } if from.is_empty()))
            .map(|m| m.id);
        if let Some(t) = self.transcripts.get_mut(&s.id) {
            t.last_you = last_you;
        }
        let mut place = self.transcripts.get_mut(&s.id).map(|t| std::mem::take(&mut t.place)).unwrap_or_default();
        let following = self.follow;
        let scroll = area.show(&mut inner, |ui| {
            ui.set_max_width(ui.available_width());
            self.load_banner(ui, s.id);
            if messages.is_empty() {
                hint(ui, "no messages yet");
            }
            // Heights hold for one width and one look of the entries.
            let rekeyed = heights.keep_for(
                (
                    ui.available_width().to_bits(),
                    self.thinking as u32 | (self.face.size.to_bits() << 1),
                    self.fonts_loaded,
                ),
                ui.available_width(),
            );
            place.start(rekeyed && !following && seek_to.is_none(), ui.clip_rect().top());
            let visible = ui.clip_rect().expand2(Vec2::new(0.0, OVERSCAN));
            let haru = self.haru_words(s.id);
            let mut skipping = false;
            let first = messages.first().map_or(i64::MAX, |m| m.created_at);
            for (at, words) in &haru {
                if *at < first {
                    haru_line(ui, words);
                }
            }
            for (i, m) in messages.iter().enumerate() {
                match m.rewound.as_deref() {
                    Some(agentbench_core::REWOUND_HEAD) => {
                        if !self.rewound_open(s.id, m.id) {
                            let count = messages[i..]
                                .iter()
                                .take_while(|n| n.rewound.is_some())
                                .count();
                            self.rewound_line(ui, s.id, m.id, count);
                            skipping = true;
                            continue;
                        }
                        skipping = false;
                    }
                    Some(_) if skipping => continue,
                    _ => skipping = false,
                }
                let plan = &prepared.plan[i];
                if let Some(run) = &plan.head {
                    let top = ui.cursor().min.y;
                    if find::run_line(ui, run) {
                        self.toggle_run(s.id, run.first);
                        ui.ctx().request_repaint();
                    }
                    place.see(m.id, top, ui.cursor().min.y - top);
                    ui.add_space(6.0);
                }
                if !plan.show {
                    continue;
                }
                let until = messages.get(i + 1).map_or(i64::MAX, |n| n.created_at);
                let spoken: Vec<&str> = haru
                    .iter()
                    .filter(|(at, _)| *at >= m.created_at && *at < until)
                    .map(|(_, t)| t.as_str())
                    .collect();
                // Each entry gets a ui of the column's width, clipped to it, so one with
                // something that cannot wrap does not widen the entries after it.
                let column = egui::Rect::from_min_size(
                    ui.cursor().min,
                    Vec2::new(ui.available_width(), f32::INFINITY),
                );
                // An entry that was measured and is out of sight is not laid out, only
                // given the room it took.
                if let Some(h) = heights.known(m.id)
                    && spoken.is_empty()
                    && seek_to != Some(m.id)
                    && !(egui::Rect::from_min_size(column.min, Vec2::new(column.width(), h)))
                        .intersects(visible)
                {
                    ui.allocate_space(Vec2::new(column.width(), h));
                    place.see(m.id, column.min.y, h);
                    ui.add_space(6.0);
                    continue;
                }
                let mut one = ui.new_child(
                    egui::UiBuilder::new()
                        .scope_id(ui.scope_id().with(("entry", m.id)))
                        .max_rect(column)
                        .layout(Layout::top_down(Align::Min)),
                );
                one.set_clip_rect(
                    egui::Rect::from_min_max(column.min, egui::pos2(column.right(), f32::INFINITY))
                        .intersect(ui.clip_rect()),
                );
                {
                    let _t = crate::probe::span(crate::probe::Part::Entries);
                    self.entry(&mut one, m, s.id);
                }
                for words in &spoken {
                    haru_line(&mut one, words);
                }
                let used = one.min_rect();
                if prepared.hits.contains(&m.id) {
                    let tint = if prepared.current == Some(m.id) { READOUT } else { ETCH };
                    ui.painter().rect_stroke(
                        used.expand2(Vec2::new(3.0, 1.0)),
                        2,
                        Stroke::new(1.0, tint),
                        egui::StrokeKind::Outside,
                    );
                }
                let h = (used.bottom().max(column.top()) - column.top()).max(0.0);
                if heights.known(m.id).is_none_or(|k| (k - h).abs() > 0.5) {
                    place.remeasured();
                }
                heights.measured(m.id, h);
                place.see(m.id, column.min.y, h);
                if seek_to == Some(m.id) {
                    ui.scroll_to_rect(
                        egui::Rect::from_min_size(column.min, Vec2::new(column.width(), h.min(40.0))),
                        Some(Align::TOP),
                    );
                }
                ui.allocate_rect(
                    egui::Rect::from_min_max(
                        column.min,
                        egui::pos2(column.right(), column.top() + h),
                    ),
                    Sense::hover(),
                );
                ui.add_space(6.0);
            }
            let mut waiting = s.queued.clone();
            self.outgoing_lines(ui, s.id, &mut waiting);
            for (i, text) in waiting.iter().enumerate() {
                self.queued(ui, s.id, -1 - i as Id, text);
            }
            if s.deferred > 0 {
                ui.add_space(4.0);
                Line::new().note(waiting_label(s.deferred)).size(10.0).show(ui);
            }
            if jump {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
        });
        drop(transcript_time);
        if let Some(t) = self.transcripts.get_mut(&s.id) {
            // Messages that arrived while drawing cannot happen, but keep anything that did.
            let arrived = std::mem::replace(&mut t.messages, messages);
            t.messages.extend(arrived);
            t.heights = heights;
            if let Some(id) = seek_to {
                t.seek = None;
                t.sought = Some(id);
            }
        }
        ui.allocate_rect(rect, Sense::hover());
        let (shift, repaint) = place.finish(scroll.state.clamped_offset().y, self.follow);
        if repaint {
            ui.ctx().request_repaint();
        }
        let holding = place.holding();
        if let Some(t) = self.transcripts.get_mut(&s.id) {
            t.place = place;
            if shift.is_some() {
                t.shift = shift;
            }
        }
        if let Some(before) = self.transcripts.get_mut(&s.id).and_then(|t| t.anchor.take()) {
            let grew = scroll.content_size.y - before;
            if grew > 0.0
                && let Some(t) = self.transcripts.get_mut(&s.id)
            {
                t.shift = Some(scroll.state.clamped_offset().y + grew);
                ui.ctx().request_repaint();
            }
        }
        let near_top =
            scroll.state.clamped_offset().y < 200.0 && scroll.content_size.y > rect.height();
        self.pull_to_refresh(ui, s.id, rect, scroll.state.clamped_offset().y <= 1.0);
        if near_top && !self.follow {
            self.fetch_older(s.id);
        }
        let offset_now = scroll.state.clamped_offset().y;
        let view = scroll.inner_rect.height();
        let was_following = self.follow;
        let before = self.transcripts.get(&s.id).and_then(|t| t.place.last_size);
        let at_bottom =
            agent_ui::anchor::keeps_following(was_following, offset_now, view, scroll.content_size.y, before);
        if let Some(t) = self.transcripts.get_mut(&s.id) {
            t.place.last_size = Some((scroll.content_size.y, view));
            t.content_h = scroll.content_size.y;
            t.view_h = view;
            t.view_bottom = scroll.inner_rect.bottom();
            t.scroll_y = offset_now;
        }
        if at_bottom != was_following {
            crate::probe::trace_scroll(at_bottom, view, scroll.content_size.y, offset_now, s.status.busy());
        }
        self.follow = at_bottom && !holding;
        if latest_row > 0.0 {
            let strip = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(rect.width(), LATEST_ROW));
            if !at_bottom {
                self.latest_key(ui, strip);
            }
            ui.allocate_rect(strip, Sense::hover());
        }
        if self.follow != was_following {
            ui.ctx().request_repaint();
        }

        ui.add_space(6.0);
        let pinned = self.open_approval(s.id);
        let mut shown_h = 0.0;
        if let Some(Message { entry: Entry::Approval { id: aid, approval, .. }, .. }) = pinned {
            let top = ui.cursor().min.y;
            ui.push_id(("pinned-approval", s.id), |ui| self.approval_card(ui, s.id, &aid, &approval, None));
            ui.add_space(6.0);
            shown_h = ui.cursor().min.y - top;
        }
        ui.ctx().data_mut(|d| d.insert_temp(approval_key, shown_h));
        let missing = tree.as_ref().is_some_and(|w| w.missing);
        if let Some(gone) = tree.as_ref().filter(|w| w.missing) {
            let fix = format!("agentbench projects set-path {} {}", self.project_name(s.project_id), gone.path);
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Label::new(
                    egui::RichText::new(format!("this worktree is gone: {}", gone.path)).color(WARN),
                ));
                if ui
                    .add(Key::new("fix path").outline(WARN))
                    .on_hover_text("copy the command that points the project at its new folder")
                    .clicked()
                {
                    ui.ctx().copy_text(fix);
                }
            });
            ui.add_space(4.0);
        }
        let hint_text = if missing {
            "this worktree is gone, the session can only be read"
        } else if s.status == SessionStatus::Waiting {
            "answer the question above, or say something else"
        } else if s.status.busy() {
            "steer the agent while it works"
        } else {
            "tell the agent what to do next"
        };
        let composed = {
            let _t = crate::probe::span(crate::probe::Part::Composer);
            self.composer(ui, !missing, s.status.busy(), hint_text, Some(&s))
        };
        if let Some((text, files)) = composed {
            let slash = files.is_empty().then(|| agentbench_core::parse_slash(&text)).flatten();
            match slash.map(|(c, _)| c.name) {
                Some("new") => {
                    let tree = self.worktree(s.worktree_id).cloned();
                    self.new_chat(tree.as_ref());
                    if let Some(f) = &mut self.fresh {
                        f.agent = s.agent.clone();
                    }
                }
                Some("close") => self.confirm = Some(Confirm::Session(s.id, s.title.clone())),
                Some("stop") if s.status.busy() => {
                    if let Some(c) = &mut self.client {
                        c.interrupt(s.id);
                    }
                }
                _ => {
                    let talking = self.speech.converse
                        && files.is_empty()
                        && self.supervisor_chat() == Some(s.id);
                    if let Some((_, row)) = self.rewind_to.filter(|(sid, _)| *sid == s.id) {
                        if let Some(c) = &mut self.client {
                            c.rewind(s.id, row, Some(&text));
                        }
                        self.rewind_to = None;
                    } else {
                        let voice = talking || self.take_was_sent(s.id, &text);
                        let target = self.reply_target.remove(&s.id).map(|(id, _)| id);
                        self.send_from_composer(s.id, &text, files, voice, target);
                    }
                }
            }
        }
    }

    fn rewound_line(&mut self, ui: &mut Ui, session: SessionId, head: Id, count: usize) {
        let label = format!("rewound, {count} messages");
        let r = ui
            .horizontal(|ui| {
                ui.add_space(13.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("› {label}"))
                            .font(egui_bench::theme::legend_font(10.0))
                            .color(LEGEND),
                    )
                    .sense(egui::Sense::click()),
                )
            })
            .inner
            .clone();
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if r.clicked() {
            if let Some(t) = self.transcripts.get_mut(&session) {
                t.open_rewound.insert(head);
            }
            ui.ctx().request_repaint();
        }
    }

    fn jump_asked(&mut self, ui: &Ui) -> bool {
        if self.jump.is_some() && self.jump == self.drawing {
            self.jump = None;
            return true;
        }
        let composer = egui::Id::unique(("composer", self.drawing));
        let in_composer = ui.memory(|m| m.has_focus(composer));
        let typing = ui.ctx().text_edit_focused() && !(in_composer && self.draft.is_empty());
        self.focused
            && !typing
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::End))
    }

    fn latest_key(&mut self, ui: &mut Ui, strip: egui::Rect) {
        let strip = strip.shrink2(Vec2::new(8.0, 2.0));
        let mut chip =
            ui.new_child(egui::UiBuilder::new().max_rect(strip).layout(Layout::right_to_left(Align::Max)));
        let mut clicked = false;
        egui::Frame::NONE
            .fill(WELL)
            .stroke(Stroke::new(1.0, ETCH))
            .corner_radius(2)
            .inner_margin(Margin::symmetric(8, 3))
            .show(&mut chip, |ui| {
                ui.horizontal(|ui| {
                    let key = ui
                        .add(Key::new("Jump to latest").outline(VALUE).id_salt(("latest", self.drawing)));
                    key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "latest"));
                    clicked = key.clicked();
                    let words = Line::new().legend("Autoscroll paused").size(10.0).tint(LEGEND).show(ui);
                    words.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Label, true, "Autoscroll paused")
                    });
                });
            });
        if clicked {
            self.jump = self.drawing;
            ui.ctx().request_repaint();
        }
    }
}

pub(super) fn haru_line(ui: &mut Ui, words: &str) {
    ui.add_space(4.0);
    let r = ui
        .horizontal_wrapped(|ui| {
            ui.add_space(13.0);
            Line::new().legend("Haru, voice model").size(10.0).tint(LEGEND).gap(8.0).value(words).size(12.0).tint(VALUE).wrapped(ui);
        })
        .response;
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("voice model said: {words}")));
}

fn waiting_label(n: usize) -> String {
    match n {
        1 => "1 message waiting until I am idle".into(),
        n => format!("{n} messages waiting until I am idle"),
    }
}
