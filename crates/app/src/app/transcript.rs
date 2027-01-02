//! The transcript: each message mapped onto the shared agent-ui entry widgets.

use super::*;
use agent_ui::transcript::{self as shared, Action, Check, File, Item};

pub(super) struct Fetch<'a> {
    pub(super) tray: &'a mut crate::attach::Tray,
    pub(super) client: Option<&'a crate::hub::Hub>,
    pub(super) session: SessionId,
}

fn attachment(f: &File) -> agentbench_core::Attachment {
    agentbench_core::Attachment {
        id: f.id,
        name: f.name.to_string(),
        mime: f.mime.to_string(),
        size: f.size,
    }
}

fn file(a: &agentbench_core::Attachment) -> File<'_> {
    File { id: a.id, name: &a.name, mime: &a.mime, size: a.size }
}

impl shared::Files for Fetch<'_> {
    fn thumb(&mut self, ctx: &egui::Context, f: &File) -> Option<shared::Thumb> {
        let c = self.client?;
        let session = self.session;
        let a = attachment(f);
        let thumb = self.tray.thumb(session, &a, |tx| {
            let (key, ctx) = ((session, a.id), ctx.clone());
            c.attachment(session, a.id, move |bytes| {
                let img = bytes.as_deref().and_then(crate::attach::decode);
                let _ = tx.send((key, img));
                ctx.request_repaint();
            });
        });
        Some(match thumb {
            shared::Thumb::Ready(t) => shared::Thumb::Ready(t.clone()),
            shared::Thumb::Loading => shared::Thumb::Loading,
            shared::Thumb::Failed => shared::Thumb::Failed,
        })
    }

    fn text(&mut self, ctx: &egui::Context, f: &File) -> Option<shared::Body> {
        let c = self.client?;
        let session = self.session;
        let a = attachment(f);
        let ctx = ctx.clone();
        let body = self.tray.body(session, &a, |tx| {
            let key = (session, a.id);
            c.attachment(session, a.id, move |bytes| {
                let text = bytes.map(|b| String::from_utf8_lossy(&b).into_owned());
                let _ = tx.send((key, text));
                ctx.request_repaint();
            });
        });
        Some(match body {
            shared::Body::Ready(t) => shared::Body::Ready(t.clone()),
            shared::Body::Loading => shared::Body::Loading,
            shared::Body::Failed => shared::Body::Failed,
        })
    }
}

fn question(q: &Question) -> shared::Question<'_> {
    shared::Question { text: &q.text, options: &q.options, multiple: q.multiple, secret: q.secret }
}

pub(super) fn closed_approval_line(ui: &mut Ui, title: &str) {
    let line = Line::new().legend("no longer waiting").size(10.0).tint(LEGEND).gap(8.0).note(title.to_string()).size(11.0).elided(ui);
    line.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("no longer waiting {title}")));
}

pub(super) struct ApprovalOwned {
    kind: String,
    weight: agent_ui::approval::Weight,
    approval: agentbench_core::Approval,
    decided: Option<(String, String, bool, String, String)>,
}

pub(super) fn approval_owned(a: &agentbench_core::Approval, d: Option<&agentbench_core::ApprovalDecision>) -> ApprovalOwned {
    use agentbench_core::{ApprovalKind, Risk};
    let kind = match &a.kind {
        ApprovalKind::RestartServer => "restart server".to_string(),
        ApprovalKind::RiskyAction { action } => action.label().to_string(),
        ApprovalKind::MergeBranch => "merge branch".into(),
        ApprovalKind::StartInOtherProject => "start in another project".into(),
        ApprovalKind::SetAutomation => "change automation".into(),
        _ => "approval".into(),
    };
    let weight = match a.risk {
        Risk::Severe => agent_ui::approval::Weight::Severe,
        Risk::High => agent_ui::approval::Weight::High,
        _ => agent_ui::approval::Weight::Normal,
    };
    let decided = d.map(|d| {
        let at = if d.at > 0 { format!("{} ago", agentbench_core::span(agentbench_core::now_ms() - d.at)) } else { String::new() };
        (d.choice.label.clone(), d.reason.clone(), d.choice.kind.allows(), d.by.clone(), at)
    });
    ApprovalOwned { kind, weight, approval: a.clone(), decided }
}

impl ApprovalOwned {
    pub(super) fn view(&self) -> agent_ui::approval::ApprovalView<'_> {
        use agent_ui::approval::{ApprovalView, ChoiceView, Decided, Role};
        use agentbench_core::ChoiceKind;
        ApprovalView {
            kind: &self.kind,
            weight: self.weight,
            title: &self.approval.title,
            reason: &self.approval.reason,
            facts: self.approval.facts.iter().map(|f| (f.label.as_str(), f.value.as_str())).collect(),
            list_label: &self.approval.list.label,
            list: self.approval.list.items.iter().map(String::as_str).collect(),
            choices: self
                .approval
                .choices
                .iter()
                .map(|c| ChoiceView {
                    label: &c.label,
                    role: match c.kind {
                        ChoiceKind::AllowOnce => Role::Allow,
                        ChoiceKind::AllowSession => Role::AllowSession,
                        ChoiceKind::DenyWithReason => Role::DenyWithReason,
                        _ => Role::Deny,
                    },
                })
                .collect(),
            decided: self.decided.as_ref().map(|(label, reason, allowed, by, at)| Decided {
                label,
                reason,
                allowed: *allowed,
                by,
                at: Some(at.as_str()).filter(|a| !a.is_empty()),
            }),
        }
    }
}

impl App {
    pub(super) fn approval_card(&mut self, ui: &mut Ui, session: SessionId, id: &str, a: &agentbench_core::Approval, decision: Option<&agentbench_core::ApprovalDecision>) {
        self.approval_card_in(ui, "approval", session, id, a, decision);
    }

    pub(super) fn approval_card_in(&mut self, ui: &mut Ui, place: &str, session: SessionId, id: &str, a: &agentbench_core::Approval, decision: Option<&agentbench_core::ApprovalDecision>) {
        if decision.is_none() && !self.approval_asking(id) {
            closed_approval_line(ui, &a.title);
            return;
        }
        let owned = approval_owned(a, decision);
        let view = owned.view();
        if let Some(p) = agent_ui::approval::approval(ui, (place.to_string(), id.to_string()), &view) {
            self.decide_approval_now(session, id, p.choice, &p.reason);
        }
    }

    pub(super) fn open_approval(&self, sid: SessionId) -> Option<Message> {
        let t = self.transcripts.get(&sid)?;
        t.rows.iter().rev().find(|m| matches!(&m.entry, Entry::Approval { id, decision: None, .. } if self.approval_asking(id))).cloned()
    }

    fn show_item(&mut self, ui: &mut Ui, session: SessionId, id: Id, item: &Item, mark: Option<shared::Mark>, delivered: bool) -> Option<Action> {
        let rewind = self.rewindable(session);
        let last_you = self.transcripts.get(&session).and_then(|t| t.last_you) == Some(id);
        let mut fetch = Fetch { tray: &mut self.tray, client: self.client.as_ref(), session };
        let reading = self.reading.filter(|_| self.reader.busy());
        let mut show = shared::Show {
            markdown: &mut self.markdown,
            files: &mut fetch,
            now: agentbench_core::now_ms(),
            thinking: self.thinking,
            reading,
            read_aloud: !cfg!(target_arch = "wasm32"),
            save: !cfg!(target_arch = "wasm32"),
            rewind,
            last_you,
            mark,
            delivered,
        };
        shared::entry(ui, &mut show, id, item)
    }

    fn reply_mark(&self, session: SessionId, m: &Message) -> Option<shared::Mark> {
        if !matches!(m.entry, Entry::User { .. } | Entry::Assistant { .. }) {
            return None;
        }
        let t = self.transcripts.get(&session)?;
        let supported = self.client.as_ref().is_some_and(|c| c.replies_supported(session));
        if !supported {
            return None;
        }
        let quote = m.reply.as_ref().map(|r| {
            let line = t
                .messages
                .iter()
                .find(|x| x.id == r.to)
                .map_or_else(|| "an earlier message".to_string(), |x| super::questions::quote_line(x.entry.text()));
            (r.to, line)
        });
        let status = t.messages.iter().rev().find_map(|x| x.reply.as_ref().filter(|r| r.to == m.id)).map(|r| r.marker());
        let open = t.open.iter().any(|o| o.id == m.id);
        let can_reply = matches!(m.entry, Entry::User { .. } | Entry::Assistant { .. });
        Some(shared::Mark { quote, status, open, can_reply })
    }

    pub(super) fn entry(&mut self, ui: &mut Ui, m: &Message, session: SessionId) {
        let diagnostics;
        let one_question;
        let many: Vec<shared::Question>;
        let files: Vec<File>;
        let seen: Vec<shared::Seen>;
        let item = match &m.entry {
            Entry::User { text, attachments, from } => {
                files = attachments.iter().map(file).collect();
                let (spoken, text) = if from.is_empty() {
                    agentbench_core::strip_speech_tag(text)
                } else {
                    (false, text.as_str())
                };
                Item::You { text, files: &files, from, at: Some(m.created_at), queued: false, spoken }
            }
            Entry::Assistant { text } => Item::Said { text },
            Entry::Thinking { text } => Item::Thinking { text },
            Entry::Tool { name, input, output, error, live, media, .. } => {
                seen = media
                    .iter()
                    .map(|m| shared::Seen { file: file(&m.file), opens: file(m.opens()), width: m.width, height: m.height })
                    .collect();
                Item::Tool { name, input, output: output.as_deref(), error: *error, summary: None, live: live.as_deref(), media: &seen }
            }
            Entry::Question { id, question: q, answer } => {
                one_question = [question(q)];
                many = Vec::new();
                let _ = &many;
                let done = answer.as_ref().map(std::slice::from_ref);
                Item::Questions { id, questions: &one_question, answers: done }
            }
            Entry::Questions { id, questions, answers } => {
                many = questions.iter().map(question).collect();
                Item::Questions { id, questions: &many, answers: answers.as_deref() }
            }
            Entry::Approval { id, approval, decision, .. } => {
                match decision {
                    None if self.approval_asking(id) => {
                        Line::new().legend("waiting for you").size(10.0).tint(READOUT).gap(8.0).note(approval.title.clone()).size(11.0).elided(ui);
                    }
                    None => closed_approval_line(ui, &approval.title),
                    Some(_) => self.approval_card(ui, session, id, approval, decision.as_ref()),
                }
                return;
            }
            Entry::Error { text } => Item::Error { text },
            Entry::Notice { text } => Item::Notice { text },
            Entry::Warning { text } => Item::Warning { text },
            Entry::Diagnostics { text, .. } => {
                diagnostics = (
                    serde_json::json!({ "message": "language server" }),
                    agentbench_core::diagnostics_findings(text),
                );
                Item::Tool {
                    name: "diagnostics",
                    input: &diagnostics.0,
                    output: Some(&diagnostics.1),
                    error: false,
                    summary: None,
                    live: None,
                    media: &[],
                }
            }
            Entry::File { text, file: f } => Item::File { caption: text, file: file(f) },
            Entry::Wire { .. } | Entry::Unknown => return,
            Entry::Summary { text } if text.is_empty() => {
                Item::Summary { title: "cleared: the agent starts afresh here", text: "" }
            }
            Entry::Section { text, covers, topic } => {
                diagnostics = (
                    serde_json::Value::Null,
                    format!("folded {covers} older messages (topic: {topic}) into a summary"),
                );
                Item::Summary { title: &diagnostics.1, text }
            }
            Entry::Summary { text } => {
                Item::Summary { title: "compacted: the agent carries on from this summary", text }
            }
        };
        let mark = self.reply_mark(session, m);
        let delivered = self.delivered_row(m);
        let Some(action) = self.show_item(ui, session, m.id, &item, mark, delivered) else { return };
        match (action, &m.entry) {
            (Action::Reply, _) => self.start_reply(session, m.id),
            (Action::Close, _) => {
                if let Some(c) = &mut self.client {
                    c.close_message(session, m.id);
                }
                if let Some(t) = self.transcripts.get_mut(&session) {
                    t.open.retain(|o| o.id != m.id);
                }
            }
            (Action::Jump(to), _) => {
                let at = self.transcripts.get(&session).and_then(|t| t.messages.iter().find(|x| x.id == to).map(|x| x.created_at));
                if let Some(at) = at {
                    self.seek_transcript(session, at);
                } else {
                    self.fetch_older(session);
                }
            }
            (Action::Answer(a), Entry::Question { id, .. } | Entry::Questions { id, .. }) => {
                if let Some(c) = &mut self.client {
                    c.answer(session, id, &a);
                }
            }
            (Action::Read, Entry::Assistant { text }) => self.toggle_reading(ui.ctx(), m.id, text),
            (Action::Open, Entry::File { file, .. }) => self.open_viewer(ui.ctx(), session, file),
            (Action::View(id), Entry::User { attachments, .. }) => {
                if let Some(file) = attachments.iter().find(|f| f.id == id) {
                    self.open_viewer(ui.ctx(), session, file);
                }
            }
            (Action::View(id), Entry::Tool { media, .. }) => {
                if let Some(m) = media.iter().find(|m| m.file.id == id) {
                    self.open_viewer(ui.ctx(), session, m.opens());
                }
            }
            (Action::Save, Entry::File { file, .. }) => self.save_file(ui.ctx(), session, file),
            (Action::Copy, Entry::File { file, .. }) => self.copy_file(ui.ctx(), session, file),
            (Action::Rewind, Entry::User { .. }) => {
                self.confirm = Some(Confirm::Rewind(session, m.id));
            }
            (Action::Edit, Entry::User { text, attachments, .. }) => {
                self.reply_target.remove(&session);
                self.rewind_to.insert(session, m.id);
                self.set_draft(session, agentbench_core::notice::typed_text(text));
                self.attach_again(ui.ctx(), session, attachments);
                self.refocus = Some(Tile::Chat(session));
            }
            _ => {}
        }
    }

    fn set_draft(&mut self, session: SessionId, text: &str) {
        if self.drawing == Some(Tile::Chat(session)) {
            self.draft = text.to_string();
        } else {
            self.panes.entry(session).or_default().draft = text.to_string();
        }
    }

    fn attach_again(&mut self, ctx: &egui::Context, session: SessionId, files: &[agentbench_core::Attachment]) {
        self.tray.files_for(session).clear();
        let Some(c) = &self.client else { return };
        for file in files {
            self.tray.begin_download(session, &file.name);
            let (tx, ctx, name) = (self.tray.sender(), ctx.clone(), file.name.clone());
            c.attachment(session, file.id, move |bytes| match bytes {
                Some(data) => crate::attach::arrive_for(tx, ctx, Some(session), name, data),
                None => {
                    let _ = tx.send(crate::attach::Arrived::Failed {
                        owner: Some(session),
                        name: name.clone(),
                        why: format!("could not download {name}"),
                    });
                    ctx.request_repaint();
                }
            });
        }
    }

    pub(super) fn cancel_edit(&mut self, session: SessionId) {
        self.rewind_to.remove(&session);
        self.set_draft(session, "");
        self.tray.files_for(session).clear();
        self.tray.pending.remove(&session);
    }

    pub(super) fn resend_edit(&mut self, ctx: &egui::Context, session: SessionId, at: Id, text: String, files: Vec<agentbench_core::Upload>) {
        let Some(c) = &mut self.client else { return };
        c.rewind(session, at, Some(&text), &files);
        self.rewind_to.remove(&session);
        self.resending.insert(session, (at, text, files, ctx.clone()));
    }

    pub(super) fn edit_refused(&mut self, session: SessionId) {
        use base64::Engine;
        let Some((at, text, files, ctx)) = self.resending.remove(&session) else { return };
        self.rewind_to.insert(session, at);
        self.set_draft(session, &text);
        for file in files {
            if let Ok(data) = base64::engine::general_purpose::STANDARD.decode(file.data) {
                crate::attach::arrive_for(self.tray.sender(), ctx.clone(), Some(session), file.name, data);
            }
        }
    }

    fn save_file(&mut self, ctx: &egui::Context, session: SessionId, file: &agentbench_core::Attachment) {
        let Some(c) = &self.client else { return };
        let (tx, ctx) = (self.tray.sender(), ctx.clone());
        let (name, mime) = (file.name.clone(), file.mime.clone());
        let key = (session, file.id);
        c.attachment(session, file.id, move |bytes| match bytes {
            Some(data) => crate::attach::save_keyed(tx, ctx, key, name, mime, data),
            None => {
                let _ = tx.send(crate::attach::Arrived::Failed {
                    owner: Some(session),
                    name: name.clone(),
                    why: format!("could not download {name}"),
                });
                ctx.request_repaint();
            }
        });
    }

    fn copy_file(&mut self, ctx: &egui::Context, session: SessionId, file: &agentbench_core::Attachment) {
        use shared::CopyPlan;
        let Some(c) = &self.client else { return };
        let (tx, ctx) = (self.tray.sender(), ctx.clone());
        let (name, mime) = (file.name.clone(), file.mime.clone());
        let plan = shared::copy_plan(&name, &mime, file.size);
        c.attachment(session, file.id, move |bytes| {
            let told = match (bytes, plan) {
                (Some(data), CopyPlan::Text) => match String::from_utf8(data) {
                    Ok(text) => crate::attach::Arrived::CopiedText { name, text },
                    Err(_) => crate::attach::Arrived::Failed {
                        owner: None,
                        name: name.clone(),
                        why: format!("{name} is not text it can copy"),
                    },
                },
                (Some(data), CopyPlan::Image) => {
                    return crate::attach::copy_image(tx, ctx, name, mime, data);
                }
                (Some(_), _) => crate::attach::Arrived::Failed {
                    owner: None,
                    name: name.clone(),
                    why: shared::TOO_LARGE_TO_COPY.into(),
                },
                (None, _) => crate::attach::Arrived::Failed {
                    owner: Some(session),
                    name: name.clone(),
                    why: format!("could not download {name}"),
                },
            };
            let _ = tx.send(told);
            ctx.request_repaint();
        });
    }

    pub(super) fn queued(&mut self, ui: &mut Ui, session: SessionId, id: Id, text: &str) {
        let item = Item::You { text, files: &[], from: &[], at: None, queued: true, spoken: false };
        let mut fetch = Fetch { tray: &mut self.tray, client: self.client.as_ref(), session };
        let mut show = shared::Show {
            markdown: &mut self.markdown,
            files: &mut fetch,
            now: agentbench_core::now_ms(),
            thinking: self.thinking,
            reading: None,
            read_aloud: !cfg!(target_arch = "wasm32"),
            save: !cfg!(target_arch = "wasm32"),
        rewind: None,
        last_you: false,
        mark: None,
        delivered: false,
        };
        shared::entry(ui, &mut show, id, &item);
    }
}

/// The newest checklist in a transcript: the agent's current plan.
pub(super) fn latest_plan(messages: &[Message]) -> Option<Vec<(Check, String)>> {
    messages.iter().rev().find_map(|m| match &m.entry {
        Entry::Tool { name, input, .. } => shared::checklist(name, input),
        _ => None,
    })
}
