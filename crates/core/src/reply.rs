use crate::{Entry, Id, Message};
use serde::{Deserialize, Serialize};

pub const API_REPLY: u32 = 35;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    #[default]
    Answered,
    Logged,
    Declined,
    Later,
    #[serde(other)]
    Unknown,
}

impl ReplyStatus {
    pub fn parse(text: &str) -> Option<ReplyStatus> {
        match text.trim().to_ascii_lowercase().as_str() {
            "answered" => Some(ReplyStatus::Answered),
            "logged" => Some(ReplyStatus::Logged),
            "declined" => Some(ReplyStatus::Declined),
            "later" => Some(ReplyStatus::Later),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReplyStatus::Answered => "answered",
            ReplyStatus::Logged => "logged",
            ReplyStatus::Declined => "declined",
            ReplyStatus::Later => "later",
            ReplyStatus::Unknown => "replied",
        }
    }

    pub fn closes(self) -> bool {
        self != ReplyStatus::Later
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub to: Id,
    #[serde(default)]
    pub status: ReplyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<i64>,
}

impl Reply {
    pub fn marker(&self) -> String {
        match (self.status, self.issue) {
            (ReplyStatus::Logged, Some(n)) => format!("logged #{n}"),
            (status, _) => status.label().to_string(),
        }
    }
}

pub fn asks_something(entry: &Entry) -> bool {
    matches!(entry, Entry::User { from, .. } if from.is_empty())
}

pub fn replies_to(rows: &[Message], id: Id) -> Vec<&Message> {
    rows.iter().filter(|m| m.reply.as_ref().is_some_and(|r| r.to == id)).collect()
}

pub fn latest_status(rows: &[Message], id: Id) -> Option<Reply> {
    replies_to(rows, id).last().and_then(|m| m.reply.clone())
}

pub fn open_messages(rows: &[Message]) -> Vec<Id> {
    rows.iter()
        .filter(|m| m.rewound.is_none() && m.reply.is_none() && asks_something(&m.entry))
        .filter(|m| latest_status(rows, m.id).is_none_or(|r| !r.status.closes()))
        .map(|m| m.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionId;

    fn row(id: Id, entry: Entry, reply: Option<Reply>) -> Message {
        Message { id, session_id: SessionId::default(), entry, created_at: id, rewound: None, reply }
    }

    fn reply(to: Id, status: ReplyStatus) -> Option<Reply> {
        Some(Reply { to, status, issue: None, due: None })
    }

    #[test]
    fn the_open_set_is_exactly_the_unreplied_user_messages() {
        let rows = vec![
            row(1, Entry::user("a"), None),
            row(2, Entry::user("b"), None),
            row(3, Entry::Assistant { text: "ok".into() }, reply(1, ReplyStatus::Answered)),
            row(4, Entry::Notice { text: "n".into() }, None),
        ];
        assert_eq!(open_messages(&rows), vec![2]);
    }

    #[test]
    fn later_keeps_a_message_open_and_a_reply_to_a_reply_is_not_open() {
        let mut rows = vec![
            row(1, Entry::user("a"), None),
            row(2, Entry::Assistant { text: "soon".into() }, reply(1, ReplyStatus::Later)),
        ];
        assert_eq!(open_messages(&rows), vec![1]);
        rows.push(row(3, Entry::user("thanks"), reply(2, ReplyStatus::Answered)));
        assert_eq!(open_messages(&rows), vec![1]);
        rows.push(row(4, Entry::Assistant { text: "done".into() }, reply(1, ReplyStatus::Logged)));
        assert!(open_messages(&rows).is_empty());
    }

    #[test]
    fn an_unknown_status_decodes_and_closes() {
        let r: Reply = serde_json::from_str(r#"{"to":3,"status":"parked"}"#).unwrap();
        assert_eq!(r.status, ReplyStatus::Unknown);
        assert!(r.status.closes());
    }
}
