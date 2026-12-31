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

const ACKNOWLEDGEMENTS: &[&str] = &[
    "ok", "okay", "k", "kk", "thanks", "thank you", "thx", "ty", "cheers", "great", "nice", "cool", "good",
    "perfect", "yes", "yep", "yeah", "no", "nope", "got it", "lgtm", "done", "sounds good", "will do",
];

pub fn is_acknowledgement(text: &str) -> bool {
    let plain: String = text
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    plain.is_empty() || ACKNOWLEDGEMENTS.contains(&plain.as_str())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenMessage {
    pub id: Id,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub later: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageClosed {
    pub closed: Id,
}

pub fn asks_something(entry: &Entry) -> bool {
    matches!(entry, Entry::User { text, attachments, from } if from.is_empty() && (!attachments.is_empty() || !is_acknowledgement(text)))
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
        .filter(|m| match latest_status(rows, m.id) {
            Some(r) => !r.status.closes(),
            None => !said_after(rows, m.id),
        })
        .map(|m| m.id)
        .collect()
}

fn said_after(rows: &[Message], id: Id) -> bool {
    rows.iter().any(|m| {
        m.id > id && m.reply.is_none() && matches!(&m.entry, Entry::Assistant { text } if !text.trim().is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionId;

    fn row(id: Id, entry: Entry, reply: Option<Reply>) -> Message {
        Message { id, session_id: SessionId::default(), entry, created_at: id, rewound: None, reply, client_ids: Vec::new() }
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
    fn a_bare_thanks_or_ok_is_not_open_but_a_real_question_is() {
        for said in ["ok", "Thanks!", "  thank you. ", "got it", "👍", ""] {
            assert!(!asks_something(&Entry::user(said)), "{said}");
        }
        for said in ["ok but why is it red", "is it shipped?", "file an issue"] {
            assert!(asks_something(&Entry::user(said)), "{said}");
        }
        let rows = vec![row(1, Entry::user("ok"), None), row(2, Entry::user("ship it?"), None)];
        assert_eq!(open_messages(&rows), vec![2]);
    }

    #[test]
    fn a_plain_assistant_text_after_a_message_closes_it_unless_it_was_put_off() {
        let rows = vec![
            row(1, Entry::user("is it shipped?"), None),
            row(2, Entry::Assistant { text: "yes".into() }, None),
            row(3, Entry::user("and the app?"), None),
            row(4, Entry::Tool { call_id: String::new(), name: "x".into(), input: serde_json::Value::Null, output: None, error: false, live: None, media: Vec::new() }, None),
        ];
        assert_eq!(open_messages(&rows), vec![3]);
        let mut later = rows.clone();
        later.push(row(5, Entry::Assistant { text: "checking".into() }, reply(3, ReplyStatus::Later)));
        later.push(row(6, Entry::Assistant { text: "more words".into() }, None));
        assert_eq!(open_messages(&later), vec![3], "later keeps it open whatever follows");
    }

    #[test]
    fn an_unknown_status_decodes_and_closes() {
        let r: Reply = serde_json::from_str(r#"{"to":3,"status":"parked"}"#).unwrap();
        assert_eq!(r.status, ReplyStatus::Unknown);
        assert!(r.status.closes());
    }
}
