use crate::{Entry, Id, Message, SessionId};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const API_SEARCH: u32 = 34;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatFilter {
    #[default]
    Everything,
    TextAndTools,
    TextOnly,
}

impl ChatFilter {
    pub fn next(self) -> ChatFilter {
        match self {
            ChatFilter::Everything => ChatFilter::TextAndTools,
            ChatFilter::TextAndTools => ChatFilter::TextOnly,
            ChatFilter::TextOnly => ChatFilter::Everything,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ChatFilter::Everything => "everything",
            ChatFilter::TextAndTools => "text and tools",
            ChatFilter::TextOnly => "text only",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            ChatFilter::Everything => "all",
            ChatFilter::TextAndTools => "no think",
            ChatFilter::TextOnly => "text",
        }
    }

    pub fn from_name(name: &str) -> ChatFilter {
        match name {
            "text_and_tools" => ChatFilter::TextAndTools,
            "text_only" => ChatFilter::TextOnly,
            _ => ChatFilter::Everything,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ChatFilter::Everything => "everything",
            ChatFilter::TextAndTools => "text_and_tools",
            ChatFilter::TextOnly => "text_only",
        }
    }

    pub fn hides(self, entry: &Entry) -> bool {
        match entry {
            Entry::Thinking { .. } => self != ChatFilter::Everything,
            Entry::Tool { .. } => self == ChatFilter::TextOnly,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub first: Id,
    pub tools: usize,
    pub thinking: usize,
    pub open: bool,
}

impl Run {
    pub fn label(&self) -> String {
        let (verb, shown) = if self.open { ("hide", "") } else { ("", " hidden") };
        let what = match (self.tools, self.thinking) {
            (0, _) => "thinking".to_string(),
            (1, _) => "1 tool call".to_string(),
            (n, _) => format!("{n} tool calls"),
        };
        if verb.is_empty() { format!("{what}{shown}") } else { format!("{verb} {what}") }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub head: Option<Run>,
    pub show: bool,
}

pub fn plan(messages: &[Message], filter: ChatFilter, open: &HashSet<Id>) -> Vec<Plan> {
    let mut out = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        if !filter.hides(&messages[i].entry) {
            out.push(Plan { head: None, show: true });
            i += 1;
            continue;
        }
        let mut end = i;
        while end < messages.len() && filter.hides(&messages[end].entry) {
            end += 1;
        }
        let first = messages[i].id;
        let run = &messages[i..end];
        let tools = run.iter().filter(|m| matches!(m.entry, Entry::Tool { .. })).count();
        let thinking = run.len() - tools;
        let open = open.contains(&first);
        for (n, _) in run.iter().enumerate() {
            let head = (n == 0).then_some(Run { first, tools, thinking, open });
            out.push(Plan { head, show: open });
        }
        i = end;
    }
    out
}

pub fn run_containing(messages: &[Message], filter: ChatFilter, id: Id) -> Option<Id> {
    let at = messages.iter().position(|m| m.id == id)?;
    if !filter.hides(&messages[at].entry) {
        return None;
    }
    let mut start = at;
    while start > 0 && filter.hides(&messages[start - 1].entry) {
        start -= 1;
    }
    Some(messages[start].id)
}

pub fn drawn_as(messages: &[Message], filter: ChatFilter, open: &HashSet<Id>, id: Id) -> Id {
    match run_containing(messages, filter, id) {
        Some(first) if !open.contains(&first) => first,
        _ => id,
    }
}

fn contains(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

pub fn text_of(entry: &Entry, deep: bool) -> Vec<String> {
    match entry {
        Entry::User { text, .. } | Entry::Assistant { text } | Entry::Summary { text } => {
            vec![text.clone()]
        }
        Entry::Section { text, .. } => vec![text.clone()],
        Entry::File { text, file } => vec![text.clone(), file.name.clone()],
        Entry::Question { question, answer, .. } => {
            let mut v = vec![question.text.clone()];
            v.extend(answer.clone());
            v
        }
        Entry::Questions { questions, answers, .. } => {
            let mut v: Vec<String> = questions.iter().map(|q| q.text.clone()).collect();
            v.extend(answers.clone().unwrap_or_default());
            v
        }
        Entry::Approval { approval, .. } => vec![approval.title.clone(), approval.reason.clone()],
        Entry::Tool { name, input, output, .. } => {
            let mut v = vec![name.clone()];
            if deep {
                v.push(input.to_string());
                v.extend(output.clone());
            }
            v
        }
        _ => Vec::new(),
    }
}

pub fn entry_matches(entry: &Entry, needle: &str, deep: bool) -> bool {
    let needle = needle.to_lowercase();
    !needle.is_empty() && text_of(entry, deep).iter().any(|t| contains(t, &needle))
}

pub fn find(messages: &[Message], filter: ChatFilter, query: &str) -> Vec<Id> {
    let deep = filter == ChatFilter::Everything;
    messages
        .iter()
        .filter(|m| m.rewound.is_none() && entry_matches(&m.entry, query, deep))
        .map(|m| m.id)
        .collect()
}

pub fn search_path(query: &str, project: Option<Id>) -> String {
    let mut path = format!("/api/search?q={}", crate::supervisor_log::encode(query));
    if let Some(p) = project {
        path.push_str(&format!("&project={p}"));
    }
    path
}

pub fn reveal(messages: &[Message], filter: ChatFilter, open: &mut HashSet<Id>, id: Id) -> bool {
    match run_containing(messages, filter, id) {
        Some(first) => open.insert(first),
        None => false,
    }
}

pub fn step(at: usize, len: usize, forward: bool) -> usize {
    match (len, forward) {
        (0, _) => 0,
        (_, true) => (at + 1) % len,
        (_, false) => (at + len - 1) % len,
    }
}

pub fn snippet(text: &str, query: &str, width: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let lower: Vec<char> = flat.to_lowercase().chars().collect();
    let hit = if needle.is_empty() || lower.len() != chars.len() {
        None
    } else {
        (0..lower.len().saturating_sub(needle.len() - 1)).find(|&i| lower[i..i + needle.len()] == needle[..])
    };
    let at = hit.unwrap_or(0);
    let start = at.saturating_sub(width / 3);
    let end = (start + width).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if start > 0 {
        out.insert(0, '\u{2026}');
    }
    if end < chars.len() {
        out.push('\u{2026}');
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: SessionId,
    pub message_id: Id,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub hits: Vec<SearchHit>,
    #[serde(default)]
    pub scanned: usize,
    #[serde(default)]
    pub ms: u64,
    #[serde(default)]
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: Id, entry: Entry) -> Message {
        Message { id, session_id: SessionId::default(), entry, created_at: id, rewound: None, reply: None, client_ids: Vec::new() }
    }

    fn tool(name: &str, output: &str) -> Entry {
        Entry::Tool {
            call_id: String::new(),
            name: name.into(),
            input: serde_json::json!({"cmd": "ls"}),
            output: Some(output.into()),
            error: false, live: None, media: Vec::new()
        }
    }

    fn sample() -> Vec<Message> {
        vec![
            msg(1, Entry::user("hello")),
            msg(2, Entry::Thinking { text: "hmm".into() }),
            msg(3, tool("bash", "x")),
            msg(4, tool("read", "y")),
            msg(5, Entry::Assistant { text: "done".into() }),
            msg(6, Entry::Thinking { text: "again".into() }),
            msg(7, Entry::Assistant { text: "bye".into() }),
        ]
    }

    fn shown(filter: ChatFilter, open: &HashSet<Id>) -> Vec<Id> {
        let m = sample();
        plan(&m, filter, open).iter().zip(&m).filter(|(p, _)| p.show).map(|(_, m)| m.id).collect()
    }

    #[test]
    fn the_filter_hides_exactly_tool_and_thinking_in_each_state() {
        let none = HashSet::new();
        assert_eq!(shown(ChatFilter::Everything, &none), vec![1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(shown(ChatFilter::TextAndTools, &none), vec![1, 3, 4, 5, 7]);
        assert_eq!(shown(ChatFilter::TextOnly, &none), vec![1, 5, 7]);
    }

    #[test]
    fn the_filter_keeps_every_other_kind_of_entry() {
        for e in [
            Entry::user("a"),
            Entry::Assistant { text: "a".into() },
            Entry::Summary { text: "a".into() },
            Entry::Section { text: "a".into(), covers: 3, topic: String::new() },
            Entry::Question { id: "q".into(), question: Default::default(), answer: None },
            Entry::Approval { id: "a".into(), approval: Default::default(), decision: None, at: 0 },
            Entry::Error { text: "a".into() },
        ] {
            for f in [ChatFilter::Everything, ChatFilter::TextAndTools, ChatFilter::TextOnly] {
                assert!(!f.hides(&e), "{f:?} hides {e:?}");
            }
        }
    }

    #[test]
    fn a_hidden_run_shows_its_count_and_expands() {
        let m = sample();
        let mut open = HashSet::new();
        let p = plan(&m, ChatFilter::TextOnly, &open);
        let head = p[1].head.clone().unwrap();
        assert_eq!((head.first, head.tools, head.thinking), (2, 2, 1));
        assert_eq!(head.label(), "2 tool calls hidden");
        assert!(p[2].head.is_none() && !p[2].show);
        assert_eq!(p[5].head.as_ref().unwrap().label(), "thinking hidden");
        open.insert(2);
        let p = plan(&m, ChatFilter::TextOnly, &open);
        assert!(p[1].show && p[2].show && p[3].show && !p[5].show);
        assert_eq!(p[1].head.as_ref().unwrap().label(), "hide 2 tool calls");
    }

    #[test]
    fn the_anchor_message_maps_to_the_run_that_hides_it() {
        let m = sample();
        let none = HashSet::new();
        assert_eq!(drawn_as(&m, ChatFilter::TextOnly, &none, 4), 2);
        assert_eq!(drawn_as(&m, ChatFilter::TextOnly, &none, 5), 5);
        assert_eq!(drawn_as(&m, ChatFilter::Everything, &none, 4), 4);
        assert_eq!(drawn_as(&m, ChatFilter::TextOnly, &HashSet::from([2]), 4), 4);
    }

    #[test]
    fn search_is_case_insensitive_and_skips_tool_output_unless_everything() {
        let mut m = sample();
        m.push(msg(8, tool("bash", "Needle in the haystack")));
        m.push(msg(9, Entry::Assistant { text: "A NEEDLE here".into() }));
        assert_eq!(find(&m, ChatFilter::Everything, "needle"), vec![8, 9]);
        assert_eq!(find(&m, ChatFilter::TextOnly, "needle"), vec![9]);
        assert_eq!(find(&m, ChatFilter::TextOnly, "BASH"), vec![3, 8]);
        assert!(find(&m, ChatFilter::Everything, "").is_empty());
    }

    #[test]
    fn search_covers_questions_and_approvals() {
        let approval = crate::Approval { title: "Restart the server".into(), ..Default::default() };
        let m = vec![
            msg(1, Entry::Question { id: "q".into(), question: crate::Question { text: "Which port?".into(), ..Default::default() }, answer: None }),
            msg(2, Entry::Approval { id: "a".into(), approval: Box::new(approval), decision: None, at: 0 }),
        ];
        assert_eq!(find(&m, ChatFilter::TextOnly, "port"), vec![1]);
        assert_eq!(find(&m, ChatFilter::TextOnly, "restart"), vec![2]);
    }

    #[test]
    fn a_snippet_centres_on_the_match_and_stays_short() {
        let text = format!("{} needle {}", "word ".repeat(40), "tail ".repeat(40));
        let s = snippet(&text, "NEEDLE", 60);
        assert!(s.contains("needle") && s.chars().count() <= 62, "{s}");
        assert!(s.starts_with('\u{2026}') && s.ends_with('\u{2026}'));
        assert_eq!(snippet("short one", "zzz", 60), "short one");
    }

    #[test]
    fn stepping_wraps_in_both_directions() {
        assert_eq!(step(0, 3, true), 1);
        assert_eq!(step(2, 3, true), 0);
        assert_eq!(step(0, 3, false), 2);
        assert_eq!(step(0, 0, true), 0);
    }

    #[test]
    fn a_long_transcript_is_searched_in_order_and_a_hidden_match_is_revealed() {
        let mut m: Vec<Message> = Vec::new();
        for i in 0..6000 {
            let id = i * 4 + 1;
            m.push(msg(id, Entry::user(format!("ask {i}"))));
            m.push(msg(id + 1, Entry::Thinking { text: "hmm".into() }));
            m.push(msg(id + 2, tool(if i % 1000 == 7 { "needletool" } else { "bash" }, "out")));
            m.push(msg(id + 3, Entry::Assistant { text: if i % 1500 == 3 { format!("the NEEDLE {i}") } else { "ok".into() } }));
        }
        let found = find(&m, ChatFilter::TextOnly, "needle");
        let want: Vec<Id> = [3, 1503, 3003, 4503, 7, 1007, 2007, 3007, 4007, 5007].iter().map(|i| i * 4 + if [3, 1503, 3003, 4503].contains(i) { 4 } else { 3 }).collect();
        let mut sorted = want.clone();
        sorted.sort();
        assert_eq!(found, sorted);
        let hidden = *found.iter().find(|id| (*id - 1) % 4 == 2).unwrap();
        let mut open = HashSet::new();
        assert!(reveal(&m, ChatFilter::TextOnly, &mut open, hidden));
        let first = run_containing(&m, ChatFilter::TextOnly, hidden).unwrap();
        assert!(open.contains(&first));
        assert_eq!(drawn_as(&m, ChatFilter::TextOnly, &open, hidden), hidden);
        let mut at = 0;
        let mut walked = Vec::new();
        for _ in 0..found.len() {
            walked.push(found[at]);
            at = step(at, found.len(), true);
        }
        assert_eq!(walked, found);
        assert_eq!(at, 0);
    }

    #[test]
    fn the_search_path_encodes_the_query() {
        assert_eq!(search_path("a b&c", Some(4)), "/api/search?q=a%20b%26c&project=4");
        assert_eq!(search_path("x", None), "/api/search?q=x");
    }

    #[test]
    fn a_filter_name_round_trips() {
        for f in [ChatFilter::Everything, ChatFilter::TextAndTools, ChatFilter::TextOnly] {
            assert_eq!(ChatFilter::from_name(f.name()), f);
        }
        assert_eq!(ChatFilter::from_name("junk"), ChatFilter::Everything);
    }
}
