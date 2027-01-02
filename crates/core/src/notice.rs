pub const PENDING_OPEN: &str = "<pending>";
pub const PENDING_CLOSE: &str = "</pending>";
pub const VOICE_MARK: &str = "[voice mode] ";
pub const ATTACHED_MARK: &str = "Attached files, read them from these paths:";

pub fn typed_text(text: &str) -> &str {
    let mut text = text.trim();
    if text.starts_with(PENDING_OPEN)
        && let Some((_, rest)) = text.split_once(PENDING_CLOSE)
    {
        text = rest.trim_start();
    }
    loop {
        let mut cut = false;
        for mark in [VOICE_MARK, ATTACHED_MARK] {
            if let Some(at) = text.rfind(mark) {
                if at > 0 && text[..at].ends_with('\n') {
                    text = text[..at].trim_end();
                    cut = true;
                    break;
                }
            }
        }
        if !cut {
            break;
        }
    }
    text
}
pub const STILL_OPEN: &str = "You still have ";
pub const CONTEXT_AT: &str = "context at ";
pub const RESTART_NOTE: &str = "The server restarted at ";
pub const MEDIA_NOTE: &str = "The media from ";
pub const OUTPUT_CUT: &str = "Your reply hit the output limit and was cut off. Continue exactly where you stopped, without repeating what you already wrote.";
pub const COMPACT_PROMPT: &str = "Summarise this conversation so another agent can carry on from it without the transcript. \
Keep: what the user asked for, decisions made and why, files changed, what is done, what is left, and anything you were about to do. \
Be specific with file paths and names. Reply with the summary only, as markdown, no preamble.";
pub const SUMMARY_AS_REPLY: &str = "Your reply was a summary of the conversation, not an answer, so the turn is not finished. Carry on with the work, then reply with the result.";
pub const SUMMARY_NOT_A_REPLY: &str = "the turn ended with a summary of the conversation instead of a reply, so it is not finished";

pub fn compaction_dump(text: &str) -> bool {
    let text = text.trim();
    (text.starts_with("<analysis>") && text.contains("<summary>"))
        || (text.starts_with("<summary>") && text.ends_with("</summary>"))
        || text.starts_with(crate::SUMMARY_PREAMBLE)
}

pub const OUTPUT_CUT_IN_CALL: &str = "Your reply hit the output limit in the middle of a tool call, so the call was not run. Do the work in smaller pieces: split it into several shorter tool calls, such as smaller files or fewer changes per call.";
pub const TODO_CONTINUE: &str = "Your todo list still has items that are not done. Do not stop with items you can do yourself: do them now, then run the tests once and end with a conclusion. If an item cannot be done by you, say why in the list and end the turn.";
pub const DIGEST_COUNT_MARK: &str = "messages for you, sent while you were busy";
pub const DIGEST_OLDER_MARK: &str = "older ones are folded in and not repeated here";
pub const USER_SOURCE: &str = "user";
pub const SOURCE_KEY: &str = "agentbench_from";

pub fn source_of(message: &serde_json::Value) -> Vec<String> {
    message[SOURCE_KEY]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

pub fn typed_by_user(from: &[String]) -> bool {
    from.is_empty() || from.iter().any(|f| f.split_whitespace().next() == Some(USER_SOURCE))
}

pub fn with_source(mut message: serde_json::Value, from: &[String]) -> serde_json::Value {
    if !from.is_empty() && message.is_object() {
        message[SOURCE_KEY] = serde_json::json!(from);
    }
    message
}

pub fn for_provider(messages: &[serde_json::Value]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if let Some(o) = m.as_object_mut() {
                o.remove(SOURCE_KEY);
            }
            m
        })
        .collect()
}

pub fn classify_message(message: &serde_json::Value, text: &str) -> Vec<Item> {
    let from = source_of(message);
    let from_harness = !from.is_empty() && from.iter().all(|f| f.split_whitespace().next() != Some(USER_SOURCE));
    if from_harness {
        return from.iter().map(|f| Item::Notice(f.split_whitespace().next().unwrap_or_default().to_string())).collect();
    }
    classify(text)
}

pub const SOURCES: &[&str] = &[
    "user",
    "judge",
    "judge_issues",
    "check_in",
    "watch",
    "idle",
    "autopilot",
    "process",
    "main_dirty",
    "main_checkout",
    "add_project",
    "user_driven",
    "provider_stall",
    "watchdog",
    "question",
    "session",
    "ledger",
    "server",
    "merge",
    "branches",
];

pub const FIXED_NOTICES: &[(&str, &str)] = &[
    (PENDING_OPEN, "pending"),
    (STILL_OPEN, "open_items"),
    (CONTEXT_AT, "context"),
    (RESTART_NOTE, "restart"),
    (MEDIA_NOTE, "media"),
    (OUTPUT_CUT, "output_cut"),
    (OUTPUT_CUT_IN_CALL, "output_cut"),
    (SUMMARY_AS_REPLY, "summary_reply"),
    (TODO_CONTINUE, "todo_nudge"),
];

pub fn digest_entry(clock: &str, label: &str, text: &str) -> String {
    format!("[{clock} UTC] {label}: {text}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Ask(String),
    Notice(String),
}

fn entry_source(line: &str) -> Option<&str> {
    let rest = match line.split_once(". ") {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => line,
    };
    let shape = b"[dd:dd:dd UTC] ";
    let b = rest.as_bytes();
    if b.len() < shape.len() {
        return None;
    }
    let clock = shape.iter().zip(b).all(|(s, c)| if *s == b'd' { c.is_ascii_digit() } else { s == c });
    if !clock {
        return None;
    }
    let label = &rest[shape.len()..];
    let end = label.find([' ', ':'])?;
    let source = &label[..end];
    let valid = !source.is_empty() && source.bytes().all(|c| c.is_ascii_lowercase() || c == b'_');
    (valid && label.contains(": ")).then_some(source)
}

fn entry_text(line: &str) -> &str {
    let at = line.find(" UTC] ").map(|i| i + 6).unwrap_or(0);
    let label = &line[at..];
    label.split_once(": ").map(|(_, t)| t).unwrap_or(label)
}

fn digest_chatter(line: &str) -> bool {
    let l = line.trim();
    (l.contains(DIGEST_COUNT_MARK) && l.starts_with(|c: char| c.is_ascii_digit()))
        || (l.starts_with('(') && l.contains(DIGEST_OLDER_MARK))
}

pub fn classify(text: &str) -> Vec<Item> {
    let text = text.trim();
    if let Some((_, kind)) = FIXED_NOTICES.iter().find(|(p, _)| text.starts_with(p)) {
        return vec![Item::Notice((*kind).to_string())];
    }
    let first = text.lines().next().unwrap_or_default();
    if entry_source(first).is_none() && !digest_chatter(first) {
        return vec![Item::Ask(text.to_string())];
    }
    let mut out: Vec<Item> = Vec::new();
    let mut current: Option<(String, String)> = None;
    let flush = |current: &mut Option<(String, String)>, out: &mut Vec<Item>| {
        if let Some((source, body)) = current.take() {
            out.push(if source == USER_SOURCE { Item::Ask(body.trim().to_string()) } else { Item::Notice(source) });
        }
    };
    for line in text.lines() {
        if let Some(source) = entry_source(line) {
            flush(&mut current, &mut out);
            current = Some((source.to_string(), entry_text(line).to_string()));
        } else if digest_chatter(line) {
            flush(&mut current, &mut out);
        } else if let Some((_, body)) = current.as_mut() {
            body.push('\n');
            body.push_str(line);
        }
    }
    flush(&mut current, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_keeps_the_users_words_when_a_mark_appears_only_in_a_suffix() {
        let voice = format!("do it\n\n{}The user is talking to you", VOICE_MARK);
        assert_eq!(typed_text(&voice), "do it");
        let attached = format!("look at these\n\n{}\n- a.png (image/png): /tmp/a.png", ATTACHED_MARK);
        assert_eq!(typed_text(&attached), "look at these");
        assert_eq!(typed_text("keep [voice mode] in the middle"), "keep [voice mode] in the middle");
        assert_eq!(typed_text("[voice mode] only"), "[voice mode] only");
    }

    #[test]
    fn a_digest_splits_into_the_users_words_and_notices_by_source() {
        let text = format!(
            "3 messages for you, sent while you were busy, numbered:\n\n1. {}\n\n2. {}\n\n3. {}\nsecond line",
            digest_entry("12:30:05", "user", "fix it"),
            digest_entry("12:31:00", "judge ab12cd34", "judge the worker"),
            digest_entry("12:32:00", "check_in ab12cd34", "are you stuck"),
        );
        assert_eq!(
            classify(&text),
            vec![Item::Ask("fix it".into()), Item::Notice("judge".into()), Item::Notice("check_in".into())]
        );
    }

    #[test]
    fn a_stored_source_decides_before_the_text_does() {
        let reworded = with_source(serde_json::json!({"role": "user", "content": "please look at this"}), &["judge ab12".to_string()]);
        assert_eq!(classify_message(&reworded, "please look at this"), vec![Item::Notice("judge".into())]);
        let mixed = with_source(serde_json::json!({"role": "user"}), &["user".to_string(), "idle".to_string()]);
        let text = format!("1. {}", digest_entry("12:30:05", "user", "fix it"));
        assert_eq!(classify_message(&mixed, &text), vec![Item::Ask("fix it".into())]);
        let bare = serde_json::json!({"role": "user", "content": "x"});
        assert_eq!(classify_message(&bare, "i want this"), vec![Item::Ask("i want this".into())]);
    }

    #[test]
    fn the_provider_copy_has_no_source_key() {
        let m = with_source(serde_json::json!({"role": "user", "content": "x"}), &["idle".to_string()]);
        assert_eq!(for_provider(&[m]), vec![serde_json::json!({"role": "user", "content": "x"})]);
    }

    #[test]
    fn plain_words_and_fixed_notices_are_told_apart() {
        assert_eq!(classify("i want a new thing"), vec![Item::Ask("i want a new thing".into())]);
        assert_eq!(classify("<pending>\nThese items"), vec![Item::Notice("pending".into())]);
        assert_eq!(classify("context at 70 percent of x"), vec![Item::Notice("context".into())]);
    }

    #[test]
    fn every_digest_source_in_the_code_is_listed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../server/src");
        let mut found: Vec<String> = Vec::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    for part in src.split("Origin::new(\"").skip(1) {
                        found.push(part.split('"').next().unwrap().to_string());
                    }
                    for part in src.split("const SOURCE: &str = \"").skip(1) {
                        found.push(part.split('"').next().unwrap().to_string());
                    }
                }
            }
        }
        assert!(found.len() > 10);
        for s in found {
            assert!(SOURCES.contains(&s.as_str()), "source {s} is not classified in notice::SOURCES");
            let line = digest_entry("01:02:03", &format!("{s} x"), "text");
            let want = if s == USER_SOURCE { Item::Ask("text".into()) } else { Item::Notice(s.clone()) };
            assert_eq!(classify(&line), vec![want]);
        }
    }
}
