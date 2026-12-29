//! The project list: projects, their worktrees and chats, with the rows' menus.

use super::*;
use agentbench_core::nest::{Tally, nest};

const ICON: f32 = 24.0;

const NEST_INDENT: f32 = 14.0;

fn text_row(ui: &mut Ui, salt: impl egui::AsIdSalt, text: &str, tint: egui::Color32, indent: f32) -> egui::Response {
    let tall = if agent_ui::key::phone(ui.ctx()) { agent_ui::key::TAP } else { 0.0 };
    let galley = ui.painter().layout(text.to_string(), egui::FontId::proportional(11.0), tint, ui.available_width() - indent);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), galley.size().y.max(tall)), Sense::hover());
    let resp = ui.interact(rect, ui.scope_id().with(salt), Sense::click());
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(egui::pos2(rect.left() + indent, y), galley, tint);
    resp
}

impl App {
    pub(super) fn side(&mut self, ui: &mut Ui) {
        let Some(o) = &self.overview else {
            match &self.offline {
                Some((e, _)) => {
                    status(ui, false, e);
                    hint(ui, "retrying every few seconds");
                }
                None if self.starting.is_some() => {
                    note(ui, "starting the agentbench server", LEGEND)
                }
                None => note(ui, "connecting", LEGEND),
            }
            return;
        };
        let no_projects = o.projects.iter().all(|p| p.builtin());
        self.supervisor_switcher(ui);
        self.needs_you_panel(ui);
        let Some(o) = &self.overview else {
            return;
        };
        let existing = o.supervisor.and_then(|id| o.sessions.iter().find(|s| s.id == id).cloned());
        match existing {
            Some(s) => self.session_row(ui, &s, "supervisor", "", 0, false),
            None => {
                let key =
                    ui.add(Key::new("supervisor").outline(VALUE).min_width(ui.available_width()));
                key.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "supervisor")
                });
                if key.clicked() {
                    self.open_supervisor();
                }
            }
        }
        ui.add_space(4.0);
        if self.overview.is_none() {
            return;
        }
        field(ui, &mut self.side_filter, "filter chats");
        ui.add_space(4.0);
        let needle = self.side_filter.trim().to_lowercase();
        let room = (ui.available_height() - 40.0).max(60.0);
        egui::ScrollArea::vertical()
            .id_salt("chats")
            .max_height(room)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.chat_stack(ui, &needle);
            });
        if no_projects {
            note(ui, "Add a git repository to start chatting with an agent in it.", LEGEND);
        }
        ui.add_space(6.0);
        let add = ui.add(Key::new("add project").outline(VALUE).min_width(ui.available_width()));
        add.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, "add project")
        });
        if add.clicked() {
            self.add_project =
                Some(AddProject {
                    slot: self.project.map(crate::hub::slot_of).unwrap_or(0),
                    path: String::new(),
                    name: String::new(),
                    create: false,
                    folder: false,
                });
        }
    }

    fn supervisor_switcher(&mut self, ui: &mut Ui) {
        let names = self.workspace_choices();
        if names.is_empty() {
            return;
        }
        let mut slot = self.home_supervisor;
        ui.horizontal(|ui| {
            Line::new().legend("supervisor of").size(10.0).tint(LEGEND).elided(ui);
            ui.allocate_ui(Vec2::new(ui.available_width(), KEY_H), |ui| {
                choice(ui, "supervisor-workspace", &mut slot, names.iter().cloned());
            });
        });
        if slot != self.home_supervisor {
            self.pick_supervisor(slot);
        }
    }

    fn open_question(&self, sid: SessionId) -> Option<Message> {
        let t = self.transcripts.get(&sid)?;
        t.rows.iter().rev().find(|m| matches!(&m.entry, Entry::Question { answer: None, .. } | Entry::Questions { answers: None, .. }) || matches!(&m.entry, Entry::Approval { id, decision: None, .. } if self.approval_asking(id))).cloned()
    }

    fn needs_you_panel(&mut self, ui: &mut Ui) {
        let Some(c) = self.client.as_ref().filter(|c| c.multi() && self.view.is_none()) else {
            return;
        };
        let waiting = c.waiting();
        let proposals = c.proposals();
        if waiting.is_empty() && proposals.is_empty() {
            return;
        }
        let rows: Vec<(u32, String, SessionId, String, bool)> = waiting
            .into_iter()
            .map(|(slot, id, title, sup)| (slot, c.name(slot).to_string(), id, title, sup))
            .collect();
        let cards: Vec<(u32, String, String)> = proposals
            .into_iter()
            .map(|(slot, p)| (slot, c.name(slot).to_string(), p.summary))
            .collect();
        let questions: Vec<Option<Message>> = rows.iter().map(|r| self.open_question(r.2)).collect();
        let mut open: Option<(u32, SessionId, bool)> = None;
        let mut review: Option<u32> = None;
        section_panel(ui, |ui| {
            Line::new().legend("needs you").size(10.0).tint(READOUT).elided(ui);
            for ((slot, name, id, title, sup), question) in rows.iter().zip(&questions) {
                let label = format!("[{name}] {}", if *sup { format!("supervisor: {title}") } else { title.clone() });
                let r = text_row(ui, ("needs-you", &label), &label, VALUE, 0.0);
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("needs you {label}")));
                if r.clicked() {
                    open = Some((*slot, *id, *sup));
                }
                if let Some(m) = question {
                    ui.push_id(("needs-you-card", *id), |ui| match &m.entry {
                        Entry::Approval { id: aid, approval, .. } => self.approval_card(ui, *id, aid, approval, None),
                        _ => self.entry(ui, m, *id),
                    });
                }
            }
            for (slot, name, summary) in &cards {
                let label = format!("[{name}] proposal: {summary}");
                let r = text_row(ui, ("needs-you", &label), &label, VALUE, 0.0);
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("needs you {label}")));
                if r.clicked() {
                    review = Some(*slot);
                }
            }
        });
        ui.add_space(4.0);
        if let Some((slot, id, sup)) = open {
            self.open_waiting(slot, id, sup);
        }
        if let Some(slot) = review {
            self.open_proposals_of(slot);
        }
    }

    fn chat_stack(&mut self, ui: &mut Ui, needle: &str) {
        let Some(o) = &self.overview else {
            return;
        };
        let mut chats: Vec<(Session, String, String)> = o
            .sessions
            .iter()
            .filter(|s| Some(s.id) != o.supervisor)
            .map(|s| {
                let project =
                    o.projects.iter().find(|p| p.id == s.project_id).map(|p| p.name.clone());
                let branch = o.worktrees.iter().find(|w| w.id == s.worktree_id).map(|w| w.label());
                (s.clone(), project.unwrap_or_default(), branch.unwrap_or_default())
            })
            .filter(|(s, project, branch)| {
                needle.is_empty()
                    || s.title.to_lowercase().contains(needle)
                    || project.to_lowercase().contains(needle)
                    || branch.to_lowercase().contains(needle)
            })
            .collect();
        chats.sort_by_key(|(s, _, _)| list_key(s));
        if chats.is_empty() {
            hint(ui, if needle.is_empty() { "no chats yet" } else { "no chats match" });
            return;
        }
        let none = HashSet::new();
        let folded = if needle.is_empty() { &self.folded_families } else { &none };
        for row in nest(chats, |c| &c.0, folded) {
            let (s, project, branch) = &row.item;
            let tallied = row.kids.total() > 0;
            self.session_row(ui, s, project, branch, row.depth, tallied);
            if tallied {
                self.fold_row(ui, s, row.kids, row.open, row.depth);
            }
        }
    }

    pub(super) fn project_badge(&mut self, ui: &mut Ui, rect: egui::Rect, project: Id, name: &str) {
        if let Some(Icon::Ready(tex)) = self.project_icon(project) {
            let tex = tex.clone();
            egui::Image::new((tex.id(), rect.size())).corner_radius(4.0).paint_at(ui, rect);
            return;
        }
        let hue = name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
        let fill = egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.45, 0.55, 1.0);
        ui.painter().rect_filled(rect, 4.0, egui::Color32::from(fill));
        let letter = name.chars().find(|c| c.is_alphanumeric()).unwrap_or('~');
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            letter.to_uppercase().to_string(),
            egui::FontId::proportional(12.0),
            egui::Color32::WHITE,
        );
    }

    fn fold_row(&mut self, ui: &mut Ui, s: &Session, kids: Tally, open: bool, depth: usize) {
        let (mark, verb) = if open { ("⏷", "hide") } else { ("⏵", "show") };
        let text = format!("{mark} {}", kids.label());
        let tint = if kids.waiting > 0 { READOUT } else { LEGEND };
        let indent = 6.0 + depth as f32 * NEST_INDENT;
        let r = text_row(ui, ("fold", s.id), &text, tint, indent);
        let label = format!("{verb} children of {}: {}", s.title, kids.label());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        if r.clicked() && !self.folded_families.remove(&s.id) {
            self.folded_families.insert(s.id);
        }
    }

    pub(super) fn session_row(&mut self, ui: &mut Ui, s: &Session, project: &str, branch: &str, depth: usize, tallied: bool) {
        let on = self.session == Some(s.id);
        let node_note = match self.node_word(&s.node) {
            w if w.is_empty() => w,
            w => format!(", {w}"),
        };
        let down = self.server_down(s.project_id);
        let (tint, word) = session_look(s);
        let tint = if down { LEGEND } else { tint };
        let tint = if s.node_lost || self.node_lost(&s.node) { FAULT } else { tint };
        let (mut row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 42.0), Sense::hover());
        if depth > 0 {
            row.min.x += depth as f32 * NEST_INDENT;
            let guide = row.left() - NEST_INDENT / 2.0;
            ui.painter().vline(guide, row.y_range(), Stroke::new(1.0, LEGEND.gamma_multiply(0.5)));
        }
        let resp = ui.interact(row, ui.scope_id().with(("chat-row", s.id)), Sense::click());
        let released = if s.released { ", user controlled" } else { "" };
        let merging = s.merging.as_ref().map(|_| format!(", {word}")).unwrap_or_default();
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("chat {}{released}{}{}{merging}", s.title, self.server_note(s.project_id), node_note))
        });
        let tiled =
            self.grid_now().slots() > 1 && self.tab == Tab::Chat && self.shown().contains(&s.id);
        let waiting = s.status == SessionStatus::Waiting;
        let fill = if on {
            Some(READOUT.gamma_multiply(0.14))
        } else if waiting {
            Some(READOUT.gamma_multiply(if resp.hovered() { 0.16 } else { 0.09 }))
        } else if tiled {
            Some(LEGEND.gamma_multiply(0.10))
        } else if resp.hovered() {
            Some(LEGEND.gamma_multiply(0.06))
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(row, 3.0, fill);
        }
        if waiting {
            let rail = egui::Rect::from_min_max(row.left_top(), egui::pos2(row.left() + 3.0, row.bottom()));
            ui.painter().rect_filled(rail, 1.0, READOUT);
            let pill = needs_you_pill(ui, row);
            let id = ui.scope_id().with(("needs-you", s.id));
            ui.interact(pill, id, Sense::hover()).widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Label,
                    true,
                    format!("needs you: {}", s.title),
                )
            });
        }
        let badge = egui::Rect::from_min_size(
            egui::pos2(row.left() + 6.0, row.top() + 7.0),
            Vec2::splat(ICON),
        );
        self.project_badge(ui, badge, s.project_id, project);
        let dot = badge.right_bottom() - Vec2::splat(1.0);
        ui.painter().circle_filled(dot, 4.5, CHASSIS);
        if s.status == SessionStatus::Running {
            spinner(ui, dot, 4.0, tint);
        } else {
            ui.painter().circle_filled(dot, 3.0, tint);
        }
        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(
                    egui::pos2(row.left() + 6.0 + ICON + 8.0, row.top() + 6.0),
                    egui::pos2(row.right() - if waiting { 84.0 } else { 8.0 }, row.bottom() - 4.0),
                ))
                .layout(Layout::top_down(Align::Min)),
        );
        inner.spacing_mut().item_spacing.y = 0.0;
        Line::new()
            .value(&s.title)
            .tint(if on { READOUT } else { VALUE })
            .size(11.5)
            .elided(&mut inner);
        let place = if branch.is_empty() || branch == "main" {
            project.to_string()
        } else {
            format!("{project} / {branch}")
        };
        let when = if s.status.busy() || s.merging.is_some() { word.to_string() } else { ago(s.updated_at) };
        let model = s.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| s.agent.clone());
        let on_server = self.server_note(s.project_id);
        let memory = match self.memory_note(s.id) {
            m if m.is_empty() => m,
            m => format!("  {m}"),
        };
        let (parent, children) = self.family_of(s);
        let parent = parent.filter(|_| depth == 0);
        let children = if tallied { 0 } else { children };
        let kin = match (parent, children) {
            _ if s.released => "  user controlled".to_string(),
            (Some((_, title, _)), 0) => format!("  child of {title}"),
            (Some((_, title, _)), n) => format!("  child of {title}, {n} children"),
            (None, 0) => String::new(),
            (None, n) => format!("  {n} children"),
        };
        let down = self.server_down(s.project_id);
        let node_lost = s.node_lost || self.node_lost(&s.node);
        let mut line = Line::new();
        if !s.node.is_empty() {
            let (word, tint) = if node_lost { (format!("{} node lost", s.node), FAULT) } else { (s.node.clone(), TRACE) };
            line = line.value(word).size(10.0).tint(tint);
        }
        let line = line.note(format!("{model}  {place}  {when}{kin}{on_server}{memory}")).size(10.0);
        let r = line.elided(&mut inner);
        if down {
            r.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Label, true, "server offline")
            });
        }
        if resp.clicked() {
            self.open_session(s.id, s.project_id);
        }
        let tree = self
            .overview
            .iter()
            .flat_map(|o| &o.worktrees)
            .find(|w| w.id == s.worktree_id)
            .cloned();
        let tiles = self.grid_now().slots();
        let dims = self.grid_now().dims();
        let board: Vec<Option<(SessionId, String)>> = (0..tiles)
            .map(|i| {
                let id = self.slots[i]?;
                Some((id, self.session_by_id(id).map(|s| s.title.clone()).unwrap_or_default()))
            })
            .collect();
        resp.context_menu(|ui| {
            let width = 190.0;
            if s.status.busy() && ui.add(Key::new("stop").outline(FAULT).min_width(width)).clicked()
            {
                if let Some(c) = &mut self.client {
                    c.interrupt(s.id);
                }
                ui.close();
            }
            if let Some(w) = tree.as_ref().filter(|w| !w.missing) {
                if ui.add(Key::new("new chat here").outline(READOUT).min_width(width)).clicked() {
                    self.new_chat(Some(w));
                    ui.close();
                }
                if ui.add(Key::new("open terminal").outline(VALUE).min_width(width)).clicked() {
                    self.terminal = Some(TerminalView::new(s.id));
                    ui.close();
                }
            }
            if let Some(issue) = s.issue_id
                && ui
                    .add(Key::new(format!("open issue #{issue}")).outline(VALUE).min_width(width))
                    .clicked()
            {
                self.project = Some(s.project_id);
                self.tab = Tab::Issues;
                self.detail = Some(issue);
                ui.close();
            }
            if tiles > 1
                && let Some(at) = tile_board(ui, dims, &board, s.id)
            {
                self.open_in_tile(s.id, at);
                ui.close();
            }
            if s.released {
                let back = ui.add(Key::new("hand back to supervisor").outline(VALUE).min_width(width));
                back.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "hand back to supervisor")
                });
                if back.clicked() {
                    if let Some(c) = &mut self.client {
                        c.adopt_session(s.id);
                    }
                    ui.close();
                }
            } else if s.parent.is_some() {
                let take = ui.add(Key::new("take control").outline(VALUE).min_width(width));
                take.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, "take control")
                });
                if take.clicked() {
                    if let Some(c) = &mut self.client {
                        c.release_session(s.id);
                    }
                    ui.close();
                }
            }
            if ui.add(Key::new("rename chat").outline(VALUE).min_width(width)).clicked() {
                self.rename_chat = Some((s.id, s.title.clone()));
                ui.close();
            }
            if !self.is_home(s.project_id)
                && ui.add(Key::new("rename project").outline(VALUE).min_width(width)).clicked()
            {
                self.rename_project_from_chat(s.id);
                ui.close();
            }
            if let Some(w) = tree.as_ref()
                && ui.add(Key::new("copy worktree path").outline(VALUE).min_width(width)).clicked()
            {
                ui.ctx().copy_text(w.path.clone());
                ui.close();
            }
            if ui.add(Key::new("copy chat id").outline(VALUE).min_width(width)).clicked() {
                ui.ctx().copy_text(s.id.to_string());
                ui.close();
            }
            if ui.add(Key::new("close chat").outline(FAULT).min_width(width)).clicked() {
                self.confirm = Some(Confirm::Session(s.id, s.title.clone()));
                ui.close();
            }
        });
    }
}

fn needs_you_pill(ui: &Ui, row: egui::Rect) -> egui::Rect {
    let rect = egui::Rect::from_min_size(
        egui::pos2(row.right() - 76.0, row.top() + 6.0),
        Vec2::new(70.0, 16.0),
    );
    let p = ui.painter();
    p.rect_filled(rect, 2.0, READOUT.gamma_multiply(0.2));
    p.rect_stroke(rect, 2.0, Stroke::new(1.0, READOUT), egui::StrokeKind::Inside);
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "? NEEDS YOU",
        legend_font(9.5),
        READOUT,
    );
    rect
}

fn tile_board(
    ui: &mut Ui,
    (cols, rows): (usize, usize),
    tiles: &[Option<(SessionId, String)>],
    chat: SessionId,
) -> Option<usize> {
    let (cell, gap) = (22.0, 3.0);
    ui.add_space(2.0);
    ui.label(egui::RichText::new("open in tile").size(10.5).color(LEGEND));
    ui.add_space(2.0);
    let size = Vec2::new(cols as f32 * (cell + gap) - gap, rows as f32 * (cell + gap) - gap);
    let (row, _) = ui.allocate_exact_size(Vec2::new(190.0, size.y), Sense::hover());
    let rect = egui::Rect::from_center_size(row.center(), size);
    let mut picked = None;
    for i in 0..cols * rows {
        let at = rect.min
            + Vec2::new((i % cols) as f32 * (cell + gap), (i / cols) as f32 * (cell + gap));
        let cell_rect = egui::Rect::from_min_size(at, Vec2::splat(cell));
        let resp = ui.interact(cell_rect, ui.scope_id().with(("tile-pick", i)), Sense::click());
        let here = tiles.get(i).and_then(|t| t.as_ref()).is_some_and(|(id, _)| *id == chat);
        let taken = tiles.get(i).is_some_and(|t| t.is_some());
        let tint = if here {
            READOUT
        } else if resp.hovered() {
            VALUE
        } else if taken {
            LEGEND
        } else {
            LEGEND.gamma_multiply(0.55)
        };
        let fill = if here {
            tint.gamma_multiply(0.25)
        } else if resp.hovered() {
            tint.gamma_multiply(0.15)
        } else {
            WELL
        };
        let p = ui.painter();
        p.rect_filled(cell_rect, 2.0, fill);
        p.rect_stroke(cell_rect, 2.0, Stroke::new(1.0, tint), egui::StrokeKind::Inside);
        p.text(
            cell_rect.center(),
            egui::Align2::CENTER_CENTER,
            (i + 1).to_string(),
            egui::FontId::monospace(11.0),
            if here || resp.hovered() { tint } else { VALUE.gamma_multiply(0.8) },
        );
        let tip = match tiles.get(i).and_then(|t| t.as_ref()) {
            Some((_, title)) if !here => format!("tile {}: replaces {title}", i + 1),
            Some(_) => format!("tile {}: this chat", i + 1),
            None => format!("tile {}: empty", i + 1),
        };
        let resp = resp.on_hover_text(tip);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            picked = Some(i);
        }
    }
    ui.add_space(4.0);
    picked
}
