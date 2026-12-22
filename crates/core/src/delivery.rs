use crate::{Id, Message, SendMessage, SessionId, Upload};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

pub const API_SEND_STATE: u32 = 38;

pub const RETRY_FIRST_MS: i64 = 1_000;
pub const RETRY_MAX_MS: i64 = 30_000;
pub const KEEP_DELIVERED: usize = 20;
pub const NOT_SENT: &str = "not sent";
pub const ALREADY_READ: &str = "the agent already read this message";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendAck {
    #[serde(default)]
    pub duplicate: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_sent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendState {
    Sending,
    Waiting,
    Sent,
    Delivered,
    Failed(String),
}

impl SendState {
    pub fn label(&self) -> &'static str {
        match self {
            SendState::Sending => "sending",
            SendState::Waiting => "waiting for network",
            SendState::Sent => "sent",
            SendState::Delivered => "delivered",
            SendState::Failed(_) => "failed",
        }
    }

    pub fn refused_by_server(&self) -> bool {
        matches!(self, SendState::Failed(why) if why.starts_with(NOT_SENT))
    }

    pub fn discardable(&self) -> bool {
        !matches!(self, SendState::Delivered)
    }

    pub fn ticks(&self) -> &'static str {
        match self {
            SendState::Sending | SendState::Waiting => "",
            SendState::Sent => "✓",
            SendState::Delivered => "✓✓",
            SendState::Failed(_) => "!",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Consumed(std::collections::HashSet<(SessionId, String)>);

impl Consumed {
    pub fn note(&mut self, session: SessionId, rows: &[Message]) {
        for m in crate::shown(rows) {
            if let crate::Entry::User { text, .. } = &m.entry {
                self.0.insert((session, text.trim().to_string()));
            }
        }
    }

    pub fn retain_where(&mut self, mut keep: impl FnMut(SessionId, &str) -> bool) {
        self.0.retain(|(sid, text)| keep(*sid, text));
    }

    pub fn hide(&self, session: SessionId, queued: &mut Vec<String>) {
        queued.retain(|q| !self.0.contains(&(session, q.trim().to_string())));
    }
}

#[derive(Clone, Debug)]
pub struct Outgoing {
    pub client_id: String,
    pub session: SessionId,
    pub text: String,
    pub files: Vec<Upload>,
    pub voice: bool,
    pub reply_to: Option<Id>,
    pub state: SendState,
    pub tries: u32,
    pub created_at: i64,
    pub retry_at: Option<i64>,
}

impl Outgoing {
    pub fn body(&self) -> SendMessage {
        SendMessage {
            text: self.text.clone(),
            attachments: self.files.clone(),
            voice: self.voice,
            reply_to: self.reply_to,
            client_id: Some(self.client_id.clone()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Outbox {
    items: Vec<Outgoing>,
}

pub fn new_client_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let salt = &COUNTER as *const AtomicU64 as usize as u64;
    format!("{:x}-{:x}-{:x}", crate::now_ms(), salt & 0xffff_ffff, n)
}

pub fn retry_delay_ms(tries: u32) -> i64 {
    (RETRY_FIRST_MS << tries.min(5)).min(RETRY_MAX_MS)
}

impl Outbox {
    pub fn add(&mut self, mut out: Outgoing) -> String {
        if out.client_id.is_empty() {
            out.client_id = new_client_id();
        }
        let id = out.client_id.clone();
        self.items.push(out);
        id
    }

    pub fn queue(
        &mut self,
        session: SessionId,
        text: &str,
        files: Vec<Upload>,
        voice: bool,
        reply_to: Option<Id>,
        now: i64,
    ) -> SendMessage {
        let id = self.add(Outgoing {
            client_id: String::new(),
            session,
            text: text.to_string(),
            files,
            voice,
            reply_to,
            state: SendState::Sending,
            tries: 0,
            created_at: now,
            retry_at: None,
        });
        self.get(&id).map(Outgoing::body).unwrap_or_default()
    }

    pub fn get(&self, client_id: &str) -> Option<&Outgoing> {
        self.items.iter().find(|o| o.client_id == client_id)
    }

    fn get_mut(&mut self, client_id: &str) -> Option<&mut Outgoing> {
        self.items.iter_mut().find(|o| o.client_id == client_id)
    }

    pub fn state_of(&self, client_id: &str) -> Option<&SendState> {
        self.get(client_id).map(|o| &o.state)
    }

    pub fn accepted(&mut self, client_id: &str) {
        if let Some(o) = self.get_mut(client_id)
            && matches!(o.state, SendState::Sending | SendState::Waiting)
        {
            o.state = SendState::Sent;
            o.retry_at = None;
        }
    }

    pub fn acked(&mut self, client_id: &str, ack: &SendAck) {
        self.accepted(client_id);
        if let Some(why) = &ack.not_sent {
            self.refuse(client_id, why);
        } else if ack.delivered {
            self.delivered(client_id);
        }
    }

    fn refuse(&mut self, client_id: &str, why: &str) {
        if let Some(o) = self.get_mut(client_id)
            && o.state != SendState::Delivered
            && !o.state.refused_by_server()
        {
            log::warn!("message {client_id} of session {} is stuck: {why}", o.session);
            o.state = SendState::Failed(why.to_string());
            o.retry_at = None;
        }
    }

    pub fn delivered(&mut self, client_id: &str) {
        if let Some(o) = self.get_mut(client_id) {
            o.state = SendState::Delivered;
            o.retry_at = None;
        }
    }

    pub fn failed(&mut self, client_id: &str, error: &str, offline: bool, now: i64) {
        let Some(o) = self.get_mut(client_id) else { return };
        if matches!(o.state, SendState::Sent | SendState::Delivered) {
            return;
        }
        if offline {
            o.state = SendState::Waiting;
            o.retry_at = Some(now + retry_delay_ms(o.tries));
            o.tries += 1;
        } else {
            o.state = SendState::Failed(error.to_string());
            o.retry_at = None;
        }
    }

    pub fn discard(&mut self, client_id: &str) -> Option<Outgoing> {
        let at = self.items.iter().position(|o| o.client_id == client_id && o.state.discardable())?;
        let gone = self.items.remove(at);
        log::info!(
            "outbox entry {} of session {} discarded by the user while {}",
            gone.client_id,
            gone.session,
            gone.state.label()
        );
        Some(gone)
    }

    pub fn retry(&mut self, client_id: &str) -> Option<(SessionId, SendMessage)> {
        let o = self.get_mut(client_id)?;
        if !matches!(o.state, SendState::Failed(_) | SendState::Waiting) {
            return None;
        }
        if o.state.refused_by_server() {
            o.client_id = new_client_id();
        }
        o.state = SendState::Sending;
        o.retry_at = None;
        Some((o.session, o.body()))
    }

    pub fn due(&mut self, now: i64) -> Vec<(SessionId, SendMessage)> {
        let ready: Vec<String> = self
            .items
            .iter()
            .filter(|o| o.state == SendState::Waiting && o.retry_at.is_some_and(|t| t <= now))
            .map(|o| o.client_id.clone())
            .collect();
        ready.iter().filter_map(|id| self.retry(id)).collect()
    }

    pub fn retry_all(&mut self) {
        for o in self.items.iter_mut().filter(|o| matches!(o.state, SendState::Failed(_))) {
            if o.state.refused_by_server() {
                o.client_id = new_client_id();
            }
            o.state = SendState::Waiting;
            o.retry_at = Some(0);
        }
        self.wake();
    }

    pub fn labels(&self, session: SessionId) -> Vec<(String, String)> {
        self.pending(session)
            .map(|o| {
                let label = match &o.state {
                    SendState::Failed(why) => format!("failed: {why}"),
                    s => s.label().to_string(),
                };
                (o.text.clone(), label)
            })
            .collect()
    }

    pub fn wake(&mut self) {
        for o in self.items.iter_mut().filter(|o| o.state == SendState::Waiting) {
            o.retry_at = Some(0);
        }
    }

    pub fn next_retry(&self) -> Option<i64> {
        self.items.iter().filter(|o| o.state == SendState::Waiting).filter_map(|o| o.retry_at).min()
    }

    pub fn seen(&mut self, rows: &[Message]) {
        for row in rows {
            let crate::Entry::Notice { text } = &row.entry else { continue };
            if !text.starts_with(NOT_SENT) {
                self.items.retain(|o| {
                    o.state == SendState::Delivered || !row.client_ids.contains(&o.client_id)
                });
                continue;
            }
            let why = text.split(':').next().unwrap_or(NOT_SENT);
            for id in &row.client_ids {
                self.refuse(id, why);
            }
        }
        for row in rows.iter().filter(|r| !matches!(r.entry, crate::Entry::Notice { .. })) {
            for id in &row.client_ids {
                if let Some(o) = self.get_mut(id) {
                    log::info!(
                        "row {} of session {} merged into outbox entry {id} ({})",
                        row.id,
                        row.session_id,
                        o.state.label()
                    );
                    o.state = SendState::Delivered;
                    o.retry_at = None;
                }
            }
        }
        let delivered = self.items.iter().filter(|o| o.state == SendState::Delivered).count();
        if delivered > KEEP_DELIVERED {
            let mut drop = delivered - KEEP_DELIVERED;
            self.items.retain(|o| {
                if drop > 0 && o.state == SendState::Delivered {
                    drop -= 1;
                    return false;
                }
                true
            });
        }
    }

    pub fn pending(&self, session: SessionId) -> impl Iterator<Item = &Outgoing> {
        self.items.iter().filter(move |o| o.session == session && o.state != SendState::Delivered)
    }

    pub fn unstored<'a>(&'a self, session: SessionId, rows: &'a [Message]) -> impl Iterator<Item = &'a Outgoing> {
        self.pending(session)
            .filter(move |o| o.state.refused_by_server() || !rows.iter().any(|r| r.client_ids.contains(&o.client_id)))
    }

    pub fn echoed_texts(&self, session: SessionId, rows: &[Message]) -> Vec<String> {
        self.items
            .iter()
            .filter(|o| o.session == session)
            .filter(|o| o.state == SendState::Delivered || rows.iter().any(|r| r.client_ids.contains(&o.client_id)))
            .map(|o| o.text.clone())
            .collect()
    }

    pub fn withdraw(&mut self, session: SessionId, client_ids: &[String], texts: &[String]) {
        self.items.retain(|o| {
            if o.session != session || o.state == SendState::Delivered {
                return true;
            }
            let by_id = client_ids.contains(&o.client_id);
            let by_text = client_ids.is_empty() && o.state == SendState::Sent && texts.contains(&o.text);
            if by_id || by_text {
                let why = if by_id { "the server dropped it on stop" } else { "its text was dropped on stop" };
                log::info!("outbox entry {} of session {session} withdrawn: {why}", o.client_id);
            }
            !(by_id || by_text)
        });
    }

    pub fn has_unsettled(&self) -> bool {
        self.items.iter().any(|o| matches!(o.state, SendState::Sending | SendState::Waiting))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn save(&self) -> String {
        let kept: Vec<Stored> = self
            .items
            .iter()
            .filter(|o| o.state != SendState::Delivered)
            .map(|o| Stored {
                client_id: o.client_id.clone(),
                session: o.session,
                text: o.text.clone(),
                files: o.files.clone(),
                voice: o.voice,
                reply_to: o.reply_to,
                created_at: o.created_at,
                refused: match &o.state {
                    SendState::Failed(why) if o.state.refused_by_server() => Some(why.clone()),
                    _ => None,
                },
            })
            .collect();
        serde_json::to_string(&kept).unwrap_or_default()
    }

    pub fn load(json: &str) -> Outbox {
        let kept: Vec<Stored> = serde_json::from_str(json).unwrap_or_default();
        let items = kept
            .into_iter()
            .map(|s| Outgoing {
                client_id: s.client_id,
                session: s.session,
                text: s.text,
                files: s.files,
                voice: s.voice,
                reply_to: s.reply_to,
                retry_at: s.refused.is_none().then_some(0),
                state: s.refused.map_or(SendState::Waiting, SendState::Failed),
                tries: 0,
                created_at: s.created_at,
            })
            .collect();
        Outbox { items }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    client_id: String,
    session: SessionId,
    text: String,
    #[serde(default)]
    files: Vec<Upload>,
    #[serde(default)]
    voice: bool,
    #[serde(default)]
    reply_to: Option<Id>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    refused: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Entry;

    fn session() -> SessionId {
        SessionId::default()
    }

    fn row(client_id: Option<&str>) -> Message {
        Message {
            id: 1,
            session_id: session(),
            entry: Entry::user("squash lumina"),
            created_at: 0,
            rewound: None,
            reply: None,
            client_ids: client_id.map(str::to_string).into_iter().collect(),
        }
    }

    fn queued() -> (Outbox, String) {
        let mut o = Outbox::default();
        let body = o.queue(session(), "squash lumina", Vec::new(), false, None, 1_000);
        (o, body.client_id.unwrap())
    }

    #[test]
    fn the_withdraw_notice_row_taken_before_the_stop_reply_leaves_no_delivered_copy() {
        let (mut o, id) = queued();
        o.accepted(&id);
        let mut notice = row(Some(&id));
        notice.entry =
            Entry::Notice { text: "a queued message was taken back when the agent stopped".into() };
        o.seen(&[notice]);
        o.withdraw(session(), std::slice::from_ref(&id), &["squash lumina".to_string()]);
        assert!(o.is_empty(), "{:?}", o.state_of(&id));
        assert!(o.echoed_texts(session(), &[]).is_empty());
    }

    #[test]
    fn a_withdrawn_message_leaves_the_outbox_by_id() {
        let (mut o, id) = queued();
        o.accepted(&id);
        o.withdraw(session(), std::slice::from_ref(&id), &["squash lumina".to_string()]);
        assert!(o.is_empty());
    }

    #[test]
    fn an_older_server_names_only_the_text_and_a_sent_copy_of_it_leaves() {
        let (mut o, id) = queued();
        o.accepted(&id);
        let mut other = Outbox::default();
        other.queue(session(), "something else", Vec::new(), false, None, 1);
        o.withdraw(session(), &[], &["something else".to_string()]);
        assert_eq!(o.pending(session()).count(), 1);
        o.withdraw(session(), &[], &["squash lumina".to_string()]);
        assert!(o.is_empty());
        other.withdraw(session(), &[], &["something else".to_string()]);
        assert_eq!(other.pending(session()).count(), 1, "a message still sending is kept");
    }

    #[test]
    fn a_row_seen_twice_by_overlapping_pages_stays_one_delivered_entry() {
        let (mut o, id) = queued();
        o.accepted(&id);
        o.seen(&[row(Some(&id))]);
        o.seen(&[row(Some(&id))]);
        assert_eq!(o.state_of(&id), Some(&SendState::Delivered));
        assert_eq!(o.pending(session()).count(), 0);
        assert_eq!(o.labels(session()).len(), 0);
    }

    #[test]
    fn a_resend_after_offline_keeps_one_entry_with_one_id() {
        let (mut o, id) = queued();
        o.failed(&id, "offline", true, 2_000);
        let (_, again) = o.retry(&id).unwrap();
        assert_eq!(again.client_id.as_deref(), Some(id.as_str()));
        o.accepted(&id);
        o.seen(&[row(Some(&id))]);
        assert_eq!(o.pending(session()).count(), 0);
        assert_eq!(o.state_of(&id), Some(&SendState::Delivered));
    }

    #[test]
    fn a_resend_after_a_restart_reuses_the_stored_id_and_ends_delivered() {
        let (o, id) = queued();
        let mut back = Outbox::load(&o.save());
        let (_, body) = back.due(0).pop().unwrap();
        assert_eq!(body.client_id.as_deref(), Some(id.as_str()));
        back.seen(&[row(Some(&id))]);
        assert_eq!(back.pending(session()).count(), 0);
    }

    #[test]
    fn a_client_id_is_painted_at_most_once_for_any_order_of_events() {
        let events = 5;
        for code in 0..4usize.pow(events) {
            let mut o = Outbox::default();
            let mut stored: Vec<Message> = Vec::new();
            let id = "c-1".to_string();
            for step in 0..events {
                match (code >> (2 * step)) & 3 {
                    0 => {
                        if o.get(&id).is_none() {
                            o.add(Outgoing {
                                client_id: id.clone(),
                                session: session(),
                                text: "squash lumina".into(),
                                files: Vec::new(),
                                voice: false,
                                reply_to: None,
                                state: SendState::Sending,
                                tries: 0,
                                created_at: 0,
                                retry_at: None,
                            });
                            o.accepted(&id);
                        }
                    }
                    1 => {
                        if stored.is_empty() {
                            stored.push(row(Some(&id)));
                        }
                    }
                    2 => o.withdraw(session(), std::slice::from_ref(&id), &[]),
                    _ => {}
                }
                let painted = stored.iter().filter(|r| r.client_ids.contains(&id)).count()
                    + o.unstored(session(), &stored).filter(|x| x.client_id == id).count();
                assert!(painted <= 1, "sequence {code} step {step} paints it {painted} times");
            }
        }
    }

    #[test]
    fn a_sent_copy_is_not_listed_once_its_row_is_stored_even_before_the_outbox_sees_it() {
        let (mut o, id) = queued();
        o.accepted(&id);
        let stored = [row(Some(&id))];
        assert_eq!(o.pending(session()).count(), 1);
        assert_eq!(o.unstored(session(), &stored).count(), 0);
        assert_eq!(o.echoed_texts(session(), &stored), ["squash lumina"]);
    }

    fn every_state() -> Vec<SendState> {
        vec![SendState::Sending, SendState::Waiting, SendState::Sent, SendState::Delivered, SendState::Failed("x".into())]
    }

    #[test]
    fn every_send_state_has_a_stated_discard_rule() {
        for state in every_state() {
            let (mut o, id) = queued();
            o.get_mut(&id).unwrap().state = state.clone();
            let gone = o.discard(&id).is_some();
            let want = match state {
                SendState::Sending | SendState::Waiting | SendState::Sent | SendState::Failed(_) => true,
                SendState::Delivered => false,
            };
            assert_eq!(gone, want, "{}", state.label());
            assert_eq!(o.is_empty(), want, "{}", state.label());
        }
    }

    #[test]
    fn a_resend_the_server_already_settled_does_not_stay_sent() {
        let (mut o, id) = queued();
        o.acked(&id, &SendAck { duplicate: true, delivered: true, not_sent: None });
        assert_eq!(o.state_of(&id), Some(&SendState::Delivered));
        let (mut o, id) = queued();
        o.acked(&id, &SendAck { duplicate: true, delivered: false, not_sent: Some("not sent, gone".into()) });
        assert_eq!(o.state_of(&id), Some(&SendState::Failed("not sent, gone".into())));
    }

    fn not_sent_row(id: &str) -> Message {
        let mut notice = row(Some(id));
        notice.entry = Entry::Notice { text: "not sent, the turn ended first: squash lumina".into() };
        notice
    }

    #[test]
    fn a_sent_message_the_server_says_it_never_sent_turns_failed_and_survives_a_reload() {
        let (mut o, id) = queued();
        o.accepted(&id);
        let rows = [not_sent_row(&id)];
        o.seen(&rows);
        let failed = SendState::Failed("not sent, the turn ended first".into());
        assert_eq!(o.state_of(&id), Some(&failed));
        assert_eq!(o.unstored(session(), &rows).count(), 1, "the failed bubble stays beside the notice");
        let mut back = Outbox::load(&o.save());
        assert_eq!(back.state_of(&id), Some(&failed));
        assert!(back.due(i64::MAX).is_empty(), "it is not resent by itself");
        assert!(back.discard(&id).is_some());
        assert!(back.is_empty());
    }

    #[test]
    fn retrying_a_refused_message_sends_it_under_a_new_client_id() {
        let (mut o, id) = queued();
        o.accepted(&id);
        o.seen(&[not_sent_row(&id)]);
        let (_, body) = o.retry(&id).unwrap();
        assert_ne!(body.client_id.as_deref(), Some(id.as_str()));
        o.acked(body.client_id.as_deref().unwrap(), &SendAck { not_sent: Some("not sent, again".into()), ..Default::default() });
        o.retry_all();
        let (_, again) = o.due(i64::MAX).pop().unwrap();
        assert_ne!(again.client_id, body.client_id);
        assert_eq!(o.state_of(again.client_id.as_deref().unwrap()), Some(&SendState::Sending));
    }

    #[test]
    fn a_new_message_is_sending_and_carries_its_client_id() {
        let (o, id) = queued();
        assert_eq!(o.state_of(&id), Some(&SendState::Sending));
        assert_eq!(o.get(&id).unwrap().body().client_id.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn the_server_ack_makes_it_sent_with_one_tick() {
        let (mut o, id) = queued();
        o.accepted(&id);
        assert_eq!(o.state_of(&id), Some(&SendState::Sent));
        assert_eq!(SendState::Sent.ticks(), "✓");
    }

    #[test]
    fn the_row_with_its_client_id_makes_it_delivered_with_two_ticks() {
        let (mut o, id) = queued();
        o.accepted(&id);
        o.seen(&[row(Some("other")), row(Some(&id))]);
        assert_eq!(o.state_of(&id), Some(&SendState::Delivered));
        assert_eq!(SendState::Delivered.ticks(), "✓✓");
        assert_eq!(o.pending(session()).count(), 0);
    }

    #[test]
    fn a_row_can_deliver_a_message_whose_ack_was_lost() {
        let (mut o, id) = queued();
        o.failed(&id, "timed out", true, 2_000);
        o.seen(&[row(Some(&id))]);
        assert_eq!(o.state_of(&id), Some(&SendState::Delivered));
    }

    #[test]
    fn a_failed_request_is_never_shown_as_sent() {
        let (mut o, id) = queued();
        o.failed(&id, "the server said no", false, 2_000);
        assert_eq!(o.state_of(&id), Some(&SendState::Failed("the server said no".into())));
        o.accepted(&id);
        assert_eq!(o.state_of(&id), Some(&SendState::Failed("the server said no".into())), "a late ack does not rewrite a failure");
        assert_eq!(o.pending(session()).count(), 1, "the failed message stays on screen");
    }

    #[test]
    fn an_offline_send_waits_and_goes_again_with_the_same_client_id() {
        let (mut o, id) = queued();
        o.failed(&id, "no route", true, 2_000);
        assert_eq!(o.state_of(&id), Some(&SendState::Waiting));
        assert!(o.due(2_500).is_empty(), "not before the backoff");
        let due = o.due(3_100);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1.client_id.as_deref(), Some(id.as_str()));
        assert_eq!(o.state_of(&id), Some(&SendState::Sending));
        o.accepted(&id);
        assert_eq!(o.state_of(&id), Some(&SendState::Sent));
    }

    #[test]
    fn the_retry_delay_doubles_and_stops_at_the_cap() {
        let ms: Vec<i64> = (0..8).map(retry_delay_ms).collect();
        assert_eq!(ms, [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]);
    }

    #[test]
    fn retry_puts_a_failed_message_back_to_sending() {
        let (mut o, id) = queued();
        o.failed(&id, "boom", false, 2_000);
        let (s, body) = o.retry(&id).unwrap();
        assert_eq!(s, session());
        assert_eq!(body.client_id.as_deref(), Some(id.as_str()));
        assert_eq!(o.state_of(&id), Some(&SendState::Sending));
        assert!(o.retry(&id).is_none(), "only a failed or waiting message retries");
    }

    #[test]
    fn what_was_not_delivered_survives_a_restart_and_goes_again_with_its_id() {
        let (mut o, id) = queued();
        let delivered = o.queue(session(), "old", Vec::new(), false, None, 5).client_id.unwrap();
        o.seen(&[row(Some(&delivered))]);
        o.failed(&id, "no", false, 9);
        let back = Outbox::load(&o.save());
        assert_eq!(back.pending(session()).count(), 1, "the delivered one is not kept");
        let mut back = back;
        let due = back.due(0);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1.client_id.as_deref(), Some(id.as_str()));
        assert_eq!(due[0].1.text, "squash lumina");
    }

    #[test]
    fn waking_makes_every_waiting_message_due_at_once() {
        let (mut o, id) = queued();
        o.failed(&id, "no route", true, 2_000);
        assert!(o.due(2_001).is_empty());
        o.wake();
        assert_eq!(o.due(2_001).len(), 1);
    }

    #[test]
    fn retry_all_puts_failed_and_waiting_messages_back_in_flight() {
        let (mut o, id) = queued();
        o.failed(&id, "no", false, 1);
        o.retry_all();
        let due = o.due(0);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1.client_id.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn labels_name_each_pending_state() {
        let (mut o, id) = queued();
        assert_eq!(o.labels(session()), [("squash lumina".to_string(), "sending".to_string())]);
        o.failed(&id, "boom", false, 1);
        assert_eq!(o.labels(session())[0].1, "failed: boom");
    }

    #[test]
    fn client_ids_differ() {
        assert_ne!(new_client_id(), new_client_id());
    }
}
