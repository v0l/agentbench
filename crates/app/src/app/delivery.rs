use super::*;
use agent_ui::transcript::{self as shared, Action, Delivery, Item};
use agentbench_core::{SendMessage, SendState, Upload};

const STALE_AFTER_MS: i64 = 60_000;
const PULL_TO_REFRESH: f32 = 70.0;
const OUTGOING_ID: i64 = 1 << 40;

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Cached {
    rows: HashMap<SessionId, Vec<Message>>,
}

pub(super) fn banner_text(error: Option<&str>, loaded_at: i64, now: i64, link_down: bool) -> Option<String> {
    let stamp = || agentbench_core::clock_hm(loaded_at);
    match (error, loaded_at) {
        (Some(_), 0) => Some("Reconnecting".to_string()),
        (Some(_), _) => Some(format!("Reconnecting, messages as of {}", stamp())),
        (None, at) if at > 0 && link_down && now - at > STALE_AFTER_MS => Some(format!("Loaded at {}", stamp())),
        _ => None,
    }
}

pub(super) fn backoff_ms(failures: u32) -> i64 {
    (1_000i64 << failures.saturating_sub(1).min(5)).min(30_000)
}

pub(super) fn is_pull(travelled: f32) -> bool {
    travelled >= PULL_TO_REFRESH
}

impl App {
    pub(super) fn rows_cache(&self) -> String {
        let mut cached = Cached::default();
        for sid in self.shown().into_iter().chain(self.supervisor_chat()) {
            if let Some(t) = self.transcripts.get(&sid).filter(|t| !t.rows.is_empty()) {
                let from = t.rows.len().saturating_sub(CACHED_ROWS);
                cached.rows.insert(sid, t.rows[from..].to_vec());
            }
        }
        serde_json::to_string(&cached).unwrap_or_default()
    }

    pub(super) fn seed_from_cache(&mut self, sid: SessionId) {
        let Some(boot) = self.cache_boot.as_deref() else { return };
        let Ok(mut cached) = serde_json::from_str::<Cached>(boot) else {
            self.cache_boot = None;
            return;
        };
        let Some(rows) = cached.rows.remove(&sid) else { return };
        let t = self.transcripts.entry(sid).or_default();
        if !t.rows.is_empty() || rows.is_empty() {
            return;
        }
        t.last = rows.iter().map(|m| m.id).max().unwrap_or(0);
        t.messages = agentbench_core::shown(&rows);
        t.rows = rows;
        t.cached = true;
        t.rebuilds += 1;
        self.cache_boot = serde_json::to_string(&cached).ok();
    }

    pub fn send_from_composer(
        &mut self,
        session: SessionId,
        text: &str,
        files: Vec<Upload>,
        voice: bool,
        reply_to: Option<Id>,
    ) {
        let body = self.outbox.queue(session, text, files, voice, reply_to, agentbench_core::now_ms());
        self.submit(session, &body);
    }

    fn submit(&mut self, session: SessionId, body: &SendMessage) {
        if let Some(c) = &mut self.client {
            c.submit(session, body);
        }
    }

    pub(super) fn sent_reply(&mut self, session: SessionId, client_id: &str, ack: &agentbench_core::SendAck) {
        let tracked = self.client.as_ref().is_none_or(|c| c.session_has(session, agentbench_core::API_SEND_STATE));
        self.outbox.acked(client_id, ack);
        if !tracked {
            self.outbox.delivered(client_id);
        }
        self.fetch_messages(session);
    }

    pub(super) fn send_failed(&mut self, client_id: &str, error: &str, offline: bool) {
        self.outbox.failed(client_id, error, offline, agentbench_core::now_ms());
    }

    pub(super) fn send_due(&mut self, ctx: &egui::Context) {
        let now = agentbench_core::now_ms();
        for (session, body) in self.outbox.due(now) {
            self.submit(session, &body);
        }
        if let Some(at) = self.outbox.next_retry() {
            ctx.request_repaint_after(Duration::from_millis((at - now).clamp(50, 1_000) as u64));
        }
        let due: Vec<SessionId> = self
            .transcripts
            .iter()
            .filter(|(_, t)| t.retry_at.is_some_and(|at| at <= Instant::now()) && !t.loading)
            .map(|(sid, _)| *sid)
            .collect();
        for sid in due {
            if let Some(t) = self.transcripts.get_mut(&sid) {
                t.retry_at = None;
            }
            self.fetch_messages(sid);
        }
        if self.transcripts.values().any(|t| t.retry_at.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    pub(super) fn load_failed(&mut self, sid: SessionId, older: bool, error: String) {
        let t = self.transcripts.entry(sid).or_default();
        if older {
            t.older_loading = false;
        } else {
            t.loading = false;
        }
        t.load_failures += 1;
        t.load_error = Some(error);
        t.retry_at = Some(Instant::now() + Duration::from_millis(backoff_ms(t.load_failures) as u64));
    }

    pub(super) fn drop_gap(&mut self, sid: SessionId, msgs: &[Message]) {
        let Some(t) = self.transcripts.get_mut(&sid) else { return };
        if t.cached && msgs.first().is_some_and(|m| m.id > t.last) {
            t.rows.clear();
            t.messages.clear();
            t.last = 0;
            t.rebuilds += 1;
        }
    }

    pub(super) fn rows_arrived(&mut self, sid: SessionId, msgs: &[Message]) {
        self.outbox.seen(msgs);
        let t = self.transcripts.entry(sid).or_default();
        t.load_error = None;
        t.load_failures = 0;
        t.retry_at = None;
        t.cached = false;
        t.loaded_at = agentbench_core::now_ms();
    }

    pub(super) fn refresh_chat(&mut self, sid: SessionId) {
        if let Some(t) = self.transcripts.get_mut(&sid) {
            t.loading = false;
            t.retry_at = None;
        }
        self.outbox.wake();
        if let Some(c) = &mut self.client {
            c.overview();
        }
        self.fetch_messages(sid);
    }

    pub(super) fn delivered_row(&self, m: &Message) -> bool {
        m.client_ids.iter().any(|c| self.outbox.state_of(c) == Some(&SendState::Delivered))
    }

    pub(super) fn load_banner(&mut self, ui: &mut Ui, sid: SessionId) {
        let Some(t) = self.transcripts.get(&sid) else { return };
        let link_down = self.offline.is_some();
        let Some(text) = banner_text(t.load_error.as_deref(), t.loaded_at, agentbench_core::now_ms(), link_down) else {
            return;
        };
        let failing = t.load_error.is_some();
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            let tint = if failing { WARN } else { LEGEND };
            Line::new().legend(&text).size(10.0).tint(tint).wrapped(ui);
            if failing || link_down {
                let key = ui.add(Key::new("refresh").outline(VALUE));
                key.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "refresh"));
                refresh = key.clicked();
            }
        });
        if refresh {
            self.refresh_chat(sid);
        }
    }

    pub(super) fn pull_to_refresh(&mut self, ui: &Ui, sid: SessionId, rect: egui::Rect, at_top: bool) {
        let (down, delta, inside) = ui.input(|i| {
            (i.pointer.any_down(), i.pointer.delta().y, i.pointer.hover_pos().is_some_and(|p| rect.contains(p)))
        });
        let Some(t) = self.transcripts.get_mut(&sid) else { return };
        if down && inside && at_top {
            t.pulled = (t.pulled + delta).max(0.0);
            return;
        }
        let pulled = std::mem::take(&mut t.pulled);
        if !down && is_pull(pulled) {
            self.refresh_chat(sid);
        }
    }

    pub(super) fn note_queued_baseline(&mut self) {
        let Some(o) = &self.overview else { return };
        self.consumed.retain_where(|sid, text| {
            o.sessions.iter().any(|s| s.id == sid && s.queued.iter().any(|q| q.trim() == text))
        });
    }

    pub(super) fn note_consumed(&mut self, session: SessionId, rows: &[Message]) {
        self.consumed.note(session, rows);
    }

    pub(super) fn outgoing_lines(&mut self, ui: &mut Ui, session: SessionId, queued: &mut Vec<String>) {
        self.consumed.hide(session, queued);
        let rows: Vec<Message> = self
            .transcripts
            .get(&session)
            .map(|t| t.rows.iter().filter(|m| !m.client_ids.is_empty()).cloned().collect())
            .unwrap_or_default();
        let echoed = self.outbox.echoed_texts(session, &rows);
        let pending: Vec<(String, String, SendState)> = self
            .outbox
            .unstored(session, &rows)
            .map(|o| (o.client_id.clone(), o.text.clone(), o.state.clone()))
            .collect();
        for text in echoed {
            if let Some(at) = queued.iter().position(|q| q.trim() == text.trim()) {
                queued.remove(at);
            }
        }
        for (n, (client_id, text, state)) in pending.into_iter().enumerate() {
            if let Some(at) = queued.iter().position(|q| q.trim() == text.trim()) {
                queued.remove(at);
            }
            let shown = match &state {
                SendState::Sending => Delivery::Sending,
                SendState::Waiting => Delivery::Waiting,
                SendState::Sent | SendState::Delivered => Delivery::Sent,
                SendState::Failed(why) => Delivery::Failed(why),
            };
            let item = Item::Outgoing { text: &text, state: shown };
            let mut fetch = super::transcript::Fetch { tray: &mut self.tray, client: self.client.as_ref(), session };
            let mut show = shared::Show {
                markdown: &mut self.markdown,
                files: &mut fetch,
                now: agentbench_core::now_ms(),
                thinking: self.thinking,
                reading: None,
                read_aloud: false,
                save: false,
                rewind: None,
                last_you: false,
                mark: None,
                delivered: false,
            };
            let id = OUTGOING_ID + n as i64;
            let action = shared::entry(ui, &mut show, id, &item);
            if action == Some(Action::Retry)
                && let Some((s, body)) = self.outbox.retry(&client_id)
            {
                self.submit(s, &body);
            }
            if action == Some(Action::Discard) {
                self.discard_outgoing(session, &client_id);
            }
        }
    }

    pub(super) fn discard_outgoing(&mut self, session: SessionId, client_id: &str) {
        if self.outbox.discard(client_id).is_some()
            && let Some(c) = &mut self.client
            && c.session_has(session, agentbench_core::API_MESSAGE_DISCARD)
        {
            c.discard_message(session, client_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_banner_says_reconnecting_with_the_time_of_the_last_load() {
        let at = 12 * 3_600_000 + 5 * 60_000;
        let text = banner_text(Some("timed out"), at, at + 5_000, true).unwrap();
        assert_eq!(text, "Reconnecting, messages as of 12:05 UTC");
        assert_eq!(banner_text(Some("x"), 0, 1, true).as_deref(), Some("Reconnecting"));
    }

    #[test]
    fn the_banner_shows_the_load_time_only_when_stale_and_the_link_is_down() {
        let at = 1_000_000;
        assert!(banner_text(None, at, at + 30_000, true).is_none());
        assert!(banner_text(None, at, at + 90_000, false).is_none());
        let text = banner_text(None, at, at + 90_000, true).unwrap();
        assert!(text.starts_with("Loaded at "), "{text}");
        assert!(banner_text(None, 0, at, true).is_none());
    }

    #[test]
    fn the_retry_backoff_doubles_to_thirty_seconds() {
        let steps: Vec<i64> = (1..=8).map(backoff_ms).collect();
        assert_eq!(steps, [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]);
    }

    #[test]
    fn a_pull_needs_to_travel_far_enough() {
        assert!(!is_pull(PULL_TO_REFRESH - 1.0));
        assert!(is_pull(PULL_TO_REFRESH));
    }
}
