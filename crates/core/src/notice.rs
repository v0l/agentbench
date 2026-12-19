pub const PENDING_OPEN: &str = "<pending>";
pub const STILL_OPEN: &str = "You still have ";
pub const CONTEXT_AT: &str = "context at ";
pub const RESTART_NOTE: &str = "The server restarted at ";
pub const MEDIA_NOTE: &str = "The media from ";
pub const OUTPUT_CUT: &str = "Your reply hit the output limit and was cut off. Continue exactly where you stopped, without repeating what you already wrote.";
pub const OUTPUT_CUT_IN_CALL: &str = "Your reply hit the output limit in the middle of a tool call, so the call was not run. Do the work in smaller pieces: split it into several shorter tool calls, such as smaller files or fewer changes per call.";
pub const TODO_CONTINUE: &str = "Your todo list still has items that are not done. Do not stop with items you can do yourself: do them now, then run the tests once and end with a conclusion. If an item cannot be done by you, say why in the list and end the turn.";
pub const DIGEST_COUNT_MARK: &str = "messages for you, sent while you were busy";
pub const DIGEST_OLDER_MARK: &str = "older ones are folded in and not repeated here";
pub const USER_SOURCE: &str = "user";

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
];

pub const FIXED_NOTICES: &[(&str, &str)] = &[
    (PENDING_OPEN, "pending"),
    (STILL_OPEN, "open_items"),
    (CONTEXT_AT, "context"),
    (RESTART_NOTE, "restart"),
    (MEDIA_NOTE, "media"),
    (OUTPUT_CUT, "output_cut"),
    (OUTPUT_CUT_IN_CALL, "output_cut"),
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
