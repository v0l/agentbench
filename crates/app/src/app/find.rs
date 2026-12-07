use super::*;
use agentbench_core::view::{self, ChatFilter, Plan};

#[derive(Default)]
pub(super) struct Search {
    pub text: String,
    pub all: bool,
    pub matches: Vec<Id>,
    pub at: usize,
    pub go: bool,
    pub focus: bool,
    key: (String, ChatFilter, usize, Id),
}

#[derive(Default)]
pub(super) struct View {
    pub filter: ChatFilter,
    pub open: HashSet<Id>,
    pub search: Option<Search>,
}

pub(super) struct Prepared {
    pub plan: Vec<Plan>,
    pub hits: HashSet<Id>,
    pub current: Option<Id>,
    pub jump: Option<Id>,
}

pub(super) fn load_filters(raw: Option<String>) -> HashMap<SessionId, View> {
    let map: HashMap<String, String> =
        raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
    map.into_iter()
        .filter_map(|(k, v)| {
            let id = k.parse().ok()?;
            Some((id, View { filter: ChatFilter::from_name(&v), ..Default::default() }))
        })
        .collect()
}

pub(super) fn save_filters(views: &HashMap<SessionId, View>) -> String {
    let map: HashMap<String, &str> = views
        .iter()
        .filter(|(_, v)| v.filter != ChatFilter::Everything)
        .map(|(k, v)| (k.to_string(), v.filter.name()))
        .collect();
    serde_json::to_string(&map).unwrap_or_default()
}

impl App {
    pub fn chat_filter(&self, sid: SessionId) -> ChatFilter {
        self.views.get(&sid).map(|v| v.filter).unwrap_or_default()
    }

    pub fn follows_chat(&self, sid: SessionId) -> bool {
        if self.drawing == Some(Tile::Chat(sid)) { self.follow } else { self.follows(sid) }
    }

    pub fn set_chat_filter(&mut self, sid: SessionId, to: ChatFilter) {
        let follow = self.follows_chat(sid);
        let v = self.views.entry(sid).or_default();
        if v.filter == to {
            return;
        }
        v.filter = to;
        let open = v.open.clone();
        if let Some(t) = self.transcripts.get_mut(&sid)
            && !follow
            && let Some((id, offset)) = t.place.top()
        {
            let id = view::drawn_as(&t.messages, to, &open, id);
            t.place.keep_on(id, offset);
        }
    }

    pub fn open_chat_search(&mut self, sid: SessionId) {
        let v = self.views.entry(sid).or_default();
        let s = v.search.get_or_insert_with(Search::default);
        s.focus = true;
    }

    pub fn search_open(&self, sid: SessionId) -> bool {
        self.views.get(&sid).is_some_and(|v| v.search.is_some())
    }

    pub fn search_state(&self, sid: SessionId) -> Option<(usize, usize)> {
        let s = self.views.get(&sid)?.search.as_ref()?;
        Some((s.at, s.matches.len()))
    }

    pub fn search_for(&mut self, sid: SessionId, text: &str) {
        let s = self.views.entry(sid).or_default().search.get_or_insert_with(Search::default);
        s.text = text.to_string();
        s.at = 0;
        s.go = true;
    }

    pub fn step_search(&mut self, sid: SessionId, forward: bool) {
        if let Some(s) = self.views.get_mut(&sid).and_then(|v| v.search.as_mut()) {
            s.at = view::step(s.at, s.matches.len(), forward);
            s.go = true;
        }
    }

    pub fn search_all(&mut self, sid: SessionId, text: &str) {
        let s = self.views.entry(sid).or_default().search.get_or_insert_with(Search::default);
        s.text = text.to_string();
        s.all = true;
        let project = self.session_by_id(sid).map(|s| s.project_id);
        if let Some(c) = &mut self.client {
            c.search(sid, text, project);
        }
    }

    pub fn search_hits(&self) -> Option<&agentbench_core::SearchResults> {
        self.found.as_ref()
    }

    pub(super) fn prepare_view(
        &mut self,
        sid: SessionId,
        messages: &[Message],
        seek: Option<Id>,
    ) -> Prepared {
        let v = self.views.entry(sid).or_default();
        let filter = v.filter;
        if let Some(id) = seek {
            view::reveal(messages, filter, &mut v.open, id);
        }
        let mut jump = None;
        let mut hits = HashSet::new();
        let mut current = None;
        if let Some(s) = &mut v.search {
            let key =
                (s.text.clone(), filter, messages.len(), messages.last().map_or(0, |m| m.id));
            if s.key != key {
                s.matches = view::find(messages, filter, &s.text);
                if s.at >= s.matches.len() {
                    s.at = 0;
                }
                s.key = key;
            }
            current = s.matches.get(s.at).copied();
            hits = s.matches.iter().copied().collect();
            if s.go {
                s.go = false;
                if let Some(id) = current {
                    view::reveal(messages, filter, &mut v.open, id);
                    jump = Some(id);
                }
            }
        }
        let plan = view::plan(messages, filter, &v.open);
        Prepared { plan, hits, current, jump }
    }

    pub(super) fn toggle_run(&mut self, sid: SessionId, first: Id) {
        let v = self.views.entry(sid).or_default();
        if !v.open.remove(&first) {
            v.open.insert(first);
        }
    }

    pub(super) fn find_keys(&mut self, ui: &mut Ui, sid: SessionId) {
        let filter = self.chat_filter(sid);
        let tint = if filter == ChatFilter::Everything { VALUE } else { READOUT };
        let key = ui.add(Key::new(filter.short()).outline(tint).min_width(40.0));
        key.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("chat view: {}", filter.label()))
        });
        if key.on_hover_text(format!("showing {}. Press t to change", filter.label())).clicked() {
            self.set_chat_filter(sid, filter.next());
        }
        let open = self.search_open(sid);
        let find = ui.add(Key::new("find").outline(if open { READOUT } else { VALUE }).min_width(40.0));
        find.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "search chat"));
        if find.on_hover_text("search this chat (Ctrl+F)").clicked() {
            self.toggle_search(sid);
        }
    }

    pub(super) fn toggle_search(&mut self, sid: SessionId) {
        let v = self.views.entry(sid).or_default();
        if v.search.is_some() {
            v.search = None;
        } else {
            v.search = Some(Search { focus: true, ..Default::default() });
        }
    }

    pub(super) fn chat_keys(&mut self, ui: &Ui, sid: SessionId) {
        if !self.focused || self.drawing != Some(Tile::Chat(sid)) && self.drawing.is_some() {
            return;
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.open_chat_search(sid);
        }
        if !ui.ctx().text_edit_focused()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::T))
        {
            let next = self.chat_filter(sid).next();
            self.set_chat_filter(sid, next);
        }
    }

    pub(super) fn search_bar(&mut self, ui: &mut Ui, sid: SessionId) {
        let Some(v) = self.views.get_mut(&sid) else { return };
        let Some(s) = v.search.as_mut() else { return };
        let (mut close, mut step, mut ask, mut go) = (false, None, false, false);
        let all_ok = self.client.as_ref().is_some_and(|c| c.search_supported(sid));
        let count = if s.text.is_empty() {
            String::new()
        } else if s.matches.is_empty() {
            "0 of 0".to_string()
        } else {
            format!("{} of {}", s.at + 1, s.matches.len())
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let phone = agent_ui::key::phone(ui.ctx());
            let keys = if phone { 44.0 * 3.0 + 12.0 } else { 150.0 };
            let counter = if phone { 54.0 } else { 70.0 };
            let width = (ui.available_width() - keys - counter - 16.0).max(60.0);
            let id = egui::Id::unique(("chat-find", sid));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut s.text)
                    .id(id)
                    .hint_text(if s.all { "search every chat" } else { "search this chat" })
                    .desired_width(width),
            );
            crate::system::ime_field(&edit, &s.text);
            edit.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "chat search"));
            if s.focus {
                edit.request_focus();
                s.focus = false;
            }
            if edit.changed() {
                s.at = 0;
                s.go = true;
            }
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter {
                let back = ui.input(|i| i.modifiers.shift);
                if s.all {
                    ask = true;
                } else {
                    step = Some(!back);
                }
                edit.request_focus();
            }
            if edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.add(egui::Label::new(egui::RichText::new(&count).font(legend_font(10.5)).color(LEGEND)))
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("search position {count}")));
            let prev = ui.add(Key::new("<").outline(VALUE).min_width(28.0));
            prev.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "previous match"));
            if prev.clicked() {
                step = Some(false);
            }
            let next = ui.add(Key::new(">").outline(VALUE).min_width(28.0));
            next.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "next match"));
            if next.clicked() {
                step = Some(true);
            }
            if all_ok {
                let scope = ui.add(Key::new("all").outline(if s.all { READOUT } else { VALUE }).min_width(28.0));
                scope.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "search all chats"));
                if scope.on_hover_text("search every chat in this project").clicked() {
                    s.all = !s.all;
                    ask = s.all;
                    go = !s.all;
                }
            }
            let x = ui.add(Key::new("x").outline(VALUE).min_width(28.0));
            x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "close search"));
            if x.clicked() {
                close = true;
            }
        });
        let (all, text) = (s.all, s.text.clone());
        if let Some(forward) = step {
            s.at = view::step(s.at, s.matches.len(), forward);
            s.go = true;
        }
        if go {
            s.go = true;
        }
        if close {
            v.search = None;
            self.found = None;
        }
        if ask && all && !text.trim().is_empty() {
            let project = self.session_by_id(sid).map(|s| s.project_id);
            if let Some(c) = &mut self.client {
                c.search(sid, &text, project);
            }
        }
        if all && self.search_open(sid) {
            self.found_list(ui, &text);
        }
    }

    fn found_list(&mut self, ui: &mut Ui, text: &str) {
        let Some(found) = self.found.clone().filter(|f| f.query == text.trim()) else {
            return;
        };
        let now = agentbench_core::now_ms();
        let mut open = None;
        section_panel(ui, |ui| {
            if found.hits.is_empty() {
                Line::new().note("nothing found in any chat").size(11.0).show(ui);
            }
            egui::ScrollArea::vertical().max_height(180.0).id_salt("found-list").show(ui, |ui| {
                for h in &found.hits {
                    let line = format!("{}  {}", h.title, h.snippet);
                    let r = ui.add(
                        egui::Label::new(
                            egui::RichText::new(&line).font(legend_font(11.0)).color(VALUE),
                        )
                        .truncate()
                        .sense(Sense::click()),
                    );
                    let when = agent_ui::widgets::ago(h.at, now);
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("open {line}, {when}"))
                    });
                    if r.on_hover_text(when).clicked() {
                        open = Some((h.session_id, h.at));
                    }
                }
            });
        });
        if let Some((sid, at)) = open {
            let project = self.session_by_id(sid).map(|s| s.project_id);
            if let Some(p) = project {
                self.open_session(sid, p);
                self.seek_transcript(sid, at);
            }
        }
    }
}

pub(super) fn run_line(ui: &mut Ui, run: &view::Run) -> bool {
    let label = run.label();
    let r = ui
        .horizontal(|ui| {
            ui.add_space(13.0);
            let r = ui.add(
                egui::Label::new(egui::RichText::new(&label).font(legend_font(10.0)).color(LEGEND))
                    .sense(Sense::click()),
            );
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.clone()));
            r.on_hover_cursor(egui::CursorIcon::PointingHand)
        })
        .inner;
    r.clicked()
}
