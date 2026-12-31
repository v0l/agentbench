use crate::store::Store;
use agentbench_core::{Entry, Said, Sent, SessionId};
use serde_json::json;

pub fn wire_user_row(text: &str, from: &[&str]) -> Entry {
    let said = Said::Typed { attachments: vec![], from: from.iter().map(|s| s.to_string()).collect() };
    Entry::Wire { messages: vec![Sent { message: json!({"role": "user", "content": text}), said, media: Vec::new() }] }
}

pub fn wire_user(store: &Store, session: SessionId, text: &str) {
    store.add_message(session, &wire_user_row(text, &[])).unwrap();
}
