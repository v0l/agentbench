use super::*;

const REFRESH: Duration = Duration::from_secs(15);
const LIST_MAX_H: f32 = 220.0;

#[derive(Default)]
pub(super) struct QuestionsLog {
    pub open: bool,
    asked: Option<Instant>,
    seen_cursor: Option<Id>,
    pub dirty: bool,
    pub in_flight: bool,
    pub approvals: Vec<agentbench_core::OpenApproval>,
    pub approvals_known: bool,
    approvals_cursor: Option<Id>,
}

impl QuestionsLog {
    pub(super) fn opened(open: bool) -> QuestionsLog {
        QuestionsLog { open, ..Default::default() }
    }

    pub(super) fn stale(&mut self) {
        self.asked = None;
    }

    pub(super) fn forget_in_flight(&mut self) {
        self.in_flight = false;
    }
}

pub fn touches_open_set(row: &Message) -> bool {
    row.reply.is_some()
        || row.rewound.is_some()
        || agentbench_core::shown(std::slice::from_ref(row))
            .iter()
            .any(|m| matches!(m.entry, Entry::User { .. } | Entry::Assistant { .. }))
}

pub fn quote_line(text: &str) -> String {
    let line = agentbench_core::strip_speech_tag(text).1;
    let first = line.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    agentbench_core::supervisor_log::clip_chars(first, 90).0
}

impl App {
    pub fn open_messages(&self) -> &[agentbench_core::OpenMessage] {
        self.supervisor_chat()
            .and_then(|s| self.transcripts.get(&s))
            .map_or(&[], |t| t.open.as_slice())
    }

    pub fn open_count(&self) -> usize {
        self.open_messages().len()
    }

    pub(super) fn approval_asking(&self, id: &str) -> bool {
        !self.questions.approvals_known || self.questions.approvals.iter().any(|o| o.id == id)
    }

    pub(super) fn approvals_refresh(&mut self) {
        let Some(c) = &mut self.client else { return };
        if !c.approvals_supported() || self.cursor.is_none() {
            return;
        }
        if self.questions.approvals_cursor == self.cursor {
            return;
        }
        self.questions.approvals_cursor = self.cursor;
        c.approvals();
    }

    pub(super) fn decide_approval_now(&mut self, session: SessionId, id: &str, choice: usize, reason: &str) {
        if let Some(c) = &mut self.client {
            c.decide_approval(session, id, choice, reason);
        }
        self.questions.approvals.retain(|o| o.id != id);
    }

    pub(super) fn approval_gone(&mut self, id: &str) {
        self.questions.approvals.retain(|o| o.id != id);
        self.notice = Some((false, "that approval was already decided or closed".to_string()));
    }

    pub(super) fn questions_fetch(&mut self) {
        let Some(sid) = self.supervisor_chat() else { return };
        let Some(c) = &mut self.client else { return };
        if !c.replies_supported(sid) {
            return;
        }
        let changed = self.cursor != self.questions.seen_cursor && self.questions.dirty;
        let due = self.questions.asked.is_none_or(|t| t.elapsed() >= REFRESH);
        if self.questions.in_flight && !self.questions.asked.is_none_or(|t| t.elapsed() >= c.slow_after()) {
            return;
        }
        if !(changed || due) {
            return;
        }
        if c.approvals_supported() {
            c.approvals();
            self.questions.approvals_cursor = self.cursor;
        }
        self.questions.seen_cursor = self.cursor;
        self.questions.dirty = false;
        self.questions.in_flight = true;
        self.questions.asked = Some(Instant::now());
        c.open_messages(sid);
    }

    pub(super) fn questions_supported(&self) -> bool {
        self.supervisor_chat().zip(self.client.as_ref()).is_some_and(|(s, c)| c.replies_supported(s))
    }

    pub(super) fn questions_panel(&mut self, ui: &mut Ui, session: SessionId) {
        if !self.questions_supported() {
            return;
        }
        self.questions_fetch();
        if !self.questions.open {
            return;
        }
        if self.narrow {
            self.open_list = Some(session);
            return;
        }
        ui.add_space(4.0);
        let mut toggle = false;
        let mut action = None;
        let mut decided: Option<(SessionId, String, usize, String)> = None;
        let open_cards: Vec<(SessionId, String, agentbench_core::Approval)> = self
            .questions
            .approvals
            .iter()
            .filter_map(|o| Some((o.session_id.parse().ok()?, o.id.clone(), o.approval.clone())))
            .collect();
        let list = self.open_messages().to_vec();
        section_panel(ui, |ui| {
            ui.horizontal(|ui| {
                let hide = ui.add(Key::new("hide").outline(VALUE));
                hide.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "hide open messages"));
                toggle = hide.clicked();
                let count = if list.is_empty() { "nothing open".to_string() } else { format!("{} open", list.len()) };
                let badge = Line::new()
                    .legend("open messages")
                    .size(10.0)
                    .tint(LEGEND)
                    .gap(8.0)
                    .value(&count)
                    .size(11.0)
                    .tint(if list.is_empty() { VALUE } else { READOUT })
                    .elided(ui);
                badge.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("open messages panel, {count}")));
            });
            for (sid, aid, approval) in &open_cards {
                let owned = super::transcript::approval_owned(approval, None);
                let view = owned.view();
                if let Some(p) = agent_ui::approval::approval(ui, ("log-approval", aid.clone()), &view) {
                    decided = Some((*sid, aid.clone(), p.choice, p.reason));
                }
            }
            if list.is_empty() {
                hint(ui, "every message you sent has a reply");
                return;
            }
            egui::ScrollArea::vertical().id_salt("open_messages").max_height(LIST_MAX_H).auto_shrink([false, true]).show(ui, |ui| {
                if let Some(a) = open_rows(ui, &list) {
                    action = Some(a);
                }
            });
        });
        ui.add_space(4.0);
        if let Some((sid, aid, choice, reason)) = decided {
            self.decide_approval_now(sid, &aid, choice, &reason);
        }
        if toggle {
            self.toggle_questions();
        }
        if let Some(a) = action {
            self.open_action(session, a);
        }
    }

    pub(super) fn open_sheet(&mut self, ctx: &egui::Context) {
        let Some(session) = self.open_list else { return };
        if !self.narrow || !self.questions.open || self.supervisor_chat() != Some(session) {
            self.open_list = None;
            return;
        }
        let list = self.open_messages().to_vec();
        let width = modal_width(ctx, 380.0);
        let mut action = None;
        let m = egui::Modal::new(egui::Id::unique("open-messages-sheet")).show(ctx, |ui| {
            ui.set_width(width - 24.0);
            ui.set_max_width(width - 24.0);
            ui.label(egui::RichText::new("OPEN MESSAGES").font(legend_font(12.0)).color(LEGEND));
            ui.add_space(4.0);
            if list.is_empty() {
                hint(ui, "every message you sent has a reply");
            }
            egui::ScrollArea::vertical().id_salt("open_sheet").max_height(ctx.content_rect().height() * 0.6).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_max_width(width - 24.0);
                if let Some(a) = open_rows(ui, &list) {
                    action = Some(a);
                }
            });
            ui.add_space(6.0);
            ui.add(Key::new("close").outline(VALUE).min_width(80.0)).clicked()
        });
        let close = m.should_close() || m.inner;
        if let Some(a) = action {
            self.open_action(session, a);
            self.questions.open = false;
            self.open_list = None;
        }
        if close {
            self.questions.open = false;
            self.open_list = None;
        }
    }

    fn open_action(&mut self, session: SessionId, action: OpenAction) {
        match action {
            OpenAction::Jump(id) => {
                let at = self.transcripts.get(&session).and_then(|t| t.messages.iter().find(|m| m.id == id).map(|m| m.created_at));
                if let Some(at) = at {
                    self.seek_transcript(session, at);
                }
            }
            OpenAction::Done(id) => {
                if let Some(c) = &mut self.client {
                    c.close_message(session, id);
                }
                if let Some(t) = self.transcripts.get_mut(&session) {
                    t.open.retain(|m| m.id != id);
                }
                self.questions.stale();
            }
            OpenAction::Reply(id) => self.start_reply(session, id),
        }
    }

    pub(super) fn start_reply(&mut self, session: SessionId, id: Id) {
        let text = self
            .transcripts
            .get(&session)
            .and_then(|t| t.messages.iter().find(|m| m.id == id))
            .map(|m| quote_line(m.entry.text()))
            .unwrap_or_default();
        self.reply_target.insert(session, (id, text));
        self.refocus = Some(Tile::Chat(session));
    }

    pub(super) fn toggle_questions(&mut self) {
        self.questions.open = !self.questions.open;
        self.questions.stale();
        self.questions.seen_cursor = None;
        self.questions.dirty = true;
        self.questions_fetch();
    }

    pub(super) fn seek_transcript(&mut self, session: SessionId, at: i64) {
        self.follow = false;
        let t = self.transcripts.entry(session).or_default();
        t.seek = Some(at);
    }

    pub fn transcript_seeking(&self, session: SessionId) -> bool {
        self.transcripts.get(&session).is_some_and(|t| t.seek.is_some())
    }

    pub fn last_seek_target(&self, session: SessionId) -> Option<Id> {
        self.transcripts.get(&session).and_then(|t| t.sought)
    }

    pub fn questions_panel_open(&self) -> bool {
        self.questions.open
    }

    pub fn replies_seen(&self, session: SessionId) -> Vec<(Id, Id)> {
        self.transcripts.get(&session).map_or_else(Vec::new, |t| {
            t.messages.iter().filter_map(|m| m.reply.as_ref().map(|r| (m.id, r.to))).collect()
        })
    }

    pub fn open_message_ids(&self) -> Vec<Id> {
        self.open_messages().iter().map(|m| m.id).collect()
    }

    pub fn seek_message_for_test(&mut self, session: SessionId, id: Id) {
        let at = self.transcripts.get(&session).and_then(|t| t.messages.iter().find(|m| m.id == id).map(|m| m.created_at));
        if let Some(at) = at {
            self.seek_transcript(session, at);
        }
    }

    pub fn reply_target(&self, session: SessionId) -> Option<Id> {
        self.reply_target.get(&session).map(|(id, _)| *id)
    }
}

pub(super) enum OpenAction {
    Jump(Id),
    Reply(Id),
    Done(Id),
}

fn open_rows(ui: &mut Ui, list: &[agentbench_core::OpenMessage]) -> Option<OpenAction> {
    let mut out = None;
    let phone = agent_ui::key::phone(ui.ctx());
    for m in list {
        let age = agentbench_core::span(agentbench_core::now_ms() - m.at);
        let row = ui.scope(|ui| {
            ui.set_width(ui.available_width());
            Line::new()
                .legend(if m.later { "later" } else { "open" })
                .size(10.0)
                .tint(READOUT)
                .gap(6.0)
                .value(quote_line(&m.text))
                .size(12.0)
                .tint(VALUE)
                .elided(ui);
            Line::new().note(format!("waiting {age}")).size(10.0).elided(ui);
        });
        let r = ui.interact(row.response.rect, ui.scope_id().with(("open-row", m.id)), Sense::click());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("open message {}: {}", m.id, quote_line(&m.text))));
        if r.hovered() {
            ui.painter().rect_stroke(row.response.rect.expand(1.0), 2.0, Stroke::new(1.0, ETCH), egui::StrokeKind::Outside);
        }
        if r.clicked() {
            out = Some(OpenAction::Jump(m.id));
        }
        ui.horizontal(|ui| {
            let min = if phone { agent_ui::key::TAP } else { 0.0 };
            let reply = ui.add(Key::new("reply").outline(VALUE).min_width(60.0_f32.max(min)));
            reply.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("reply to open message {}", m.id)));
            if reply.clicked() {
                out = Some(OpenAction::Reply(m.id));
            }
            let done = ui.add(Key::new("done").outline(VALUE).min_width(60.0_f32.max(min)));
            done.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("mark open message {} done", m.id)));
            if done.clicked() {
                out = Some(OpenAction::Done(m.id));
            }
        });
        ui.add_space(4.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(entry: Entry, reply: Option<agentbench_core::Reply>) -> Message {
        Message { id: 1, session_id: Default::default(), entry, created_at: 0, rewound: None, reply, client_ids: Vec::new() }
    }

    #[test]
    fn only_rows_that_can_alter_the_open_set_ask_for_the_open_list_again() {
        assert!(touches_open_set(&row(Entry::user("is it shipped?"), None)));
        assert!(touches_open_set(&row(Entry::Assistant { text: "yes".into() }, None)));
        let reply = agentbench_core::Reply { to: 256, ..Default::default() };
        assert!(touches_open_set(&row(Entry::Notice { text: "n".into() }, Some(reply))));
        let mut rewound = row(Entry::Notice { text: "n".into() }, None);
        rewound.rewound = Some(agentbench_core::REWOUND_OPEN.into());
        assert!(touches_open_set(&rewound));
        for quiet in [Entry::Notice { text: "n".into() }, Entry::Thinking { text: "t".into() }] {
            assert!(!touches_open_set(&row(quiet, None)));
        }
    }
}
