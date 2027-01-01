use serde_json::Value;

pub const STORED_MARK: &str = "[result stored as ";

pub fn context_notice(percent: u64, has_issue: bool) -> String {
    let pct = percent.min(100);
    let place = if has_issue { "to the issue as a comment" } else { "in your reply" };
    format!(
        "{}{pct} percent of the model window: commit now, write a handover note (what is done, the exact next step, the commands) {place}, then continue with short output only (head -30 on every command, no whole file reads)",
        agentbench_core::notice::CONTEXT_AT
    )
}

pub fn context_stop_notice(percent: u64) -> String {
    let pct = percent.min(100);
    format!(
        "{at}{pct} percent of the model window: this turn is ending so a fresh session can continue from a handover. Write your final report now, starting with the handover note: what is done, the exact next step, the commands.",
        at = agentbench_core::notice::CONTEXT_AT
    )
}

pub fn context_stop_ending() -> String {
    "the turn ended cleanly: the context reached the stop share, so a fresh session continues from the handover note".to_string()
}

pub const STORED_RESULTS: &str = "A long tool result is not put in the conversation whole. You get a short reply that starts with `[result stored as rN`: rN is the handle, and the full text is kept for this session. \
Search it with result_search (handle, query) to get ranked passages with their line numbers, or read an exact slice with result_get (handle, range like 120-180). \
Do not run the same call again to see more of it.";

pub const RESULT_SEARCH: &str = "result_search";
pub const RESULT_GET: &str = "result_get";
pub const STORE: &str = "ctx_store";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Basis {
    pub bytes_per_token: f64,
    pub results_per_fill: usize,
    pub whole_result_bytes: usize,
}

pub const ROLLING_MIN: usize = 4;

pub const MEASURED: Basis = Basis { bytes_per_token: agentbench_core::CTX_BYTES_PER_TOKEN, results_per_fill: 326, whole_result_bytes: 32_945 };

pub fn exempt(name: &str) -> bool {
    matches!(name, RESULT_SEARCH | RESULT_GET | "todo_write" | "switch_model" | "ask_user" | "request_secret")
}

fn frame(handle: &str, bytes: usize, lines: usize, tool: &str) -> String {
    format!(
        "{STORED_MARK}{handle}: {bytes} bytes, {lines} lines, from {tool}. Only a part is shown below. result_search handle={handle} query=... finds passages, result_get handle={handle} range=FIRST-LAST reads exact lines.]"
    )
}

pub fn floor(tool: &str) -> usize {
    2 * frame("r000000", 0, 0, tool).len()
}

fn fill_bytes(window_tokens: u64, compact_at_pct: u64, basis: &Basis) -> f64 {
    window_tokens as f64 * compact_at_pct.min(100) as f64 / 100.0 * basis.bytes_per_token
}

pub fn limit(window_tokens: u64, compact_at_pct: u64, basis: &Basis) -> usize {
    ((fill_bytes(window_tokens, compact_at_pct, basis) / ROLLING_MIN as f64) as usize).min(basis.whole_result_bytes)
}

pub fn snapshot_budget(window_tokens: u64, compact_at_pct: u64, basis: &Basis) -> usize {
    ((fill_bytes(window_tokens, compact_at_pct, basis) / basis.results_per_fill.max(1) as f64) as usize).max(floor("bash"))
}

pub fn limit_for(window_tokens: u64, compact_at_pct: u64, basis: &Basis, tool: &str) -> usize {
    limit(window_tokens, compact_at_pct, basis).max(floor(tool))
}

pub fn chunk_bytes(limit: usize) -> usize {
    (limit / 4).max(1)
}

pub fn lines_of(text: &str) -> usize {
    text.lines().count()
}

fn clip_to(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max.min(text.len()))]
}

fn head(text: &str, max: usize) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if out.len() + line.len() + 1 > max {
            if out.is_empty() {
                out.push_str(clip_to(line, max));
            }
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn tail(text: &str, max: usize) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in text.lines().rev() {
        if size + line.len() + 1 > max {
            if kept.is_empty() {
                let start = line.ceil_char_boundary(line.len().saturating_sub(max));
                kept.push(&line[start..]);
            }
            break;
        }
        size += line.len() + 1;
        kept.push(line);
    }
    kept.reverse();
    let mut out = kept.join("\n");
    out.push('\n');
    out
}

const ROW_KEYS: [&str; 6] = ["id", "number", "title", "name", "state", "status"];

fn short(v: &Value, max: usize) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let s = s.replace('\n', " ");
    clip_to(&s, max).to_string()
}

fn rows(items: &[Value], max: usize) -> String {
    let mut out = String::new();
    for item in items {
        let Value::Object(o) = item else {
            out.push_str(&format!("{}\n", short(item, 120)));
            continue;
        };
        let cells: Vec<String> = ROW_KEYS
            .iter()
            .filter_map(|k| o.get(*k).filter(|v| !v.is_null()).map(|v| short(v, 100)))
            .collect();
        let line = if cells.is_empty() {
            o.keys().take(8).cloned().collect::<Vec<_>>().join(", ")
        } else {
            cells.join(" | ")
        };
        if out.len() + line.len() + 1 > max {
            out.push_str("...\n");
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn keys(map: &serde_json::Map<String, Value>, max: usize) -> String {
    let mut out = String::new();
    for (k, v) in map {
        let what = match v {
            Value::Array(a) => format!("{} items", a.len()),
            Value::Object(o) => format!("{} keys", o.len()),
            Value::String(s) => format!("text of {} bytes", s.len()),
            other => short(other, 40),
        };
        let line = match v {
            Value::String(s) if s.len() > max / 2 => {
                let edge = (max / 8).max(1);
                let head = clip_to(s, edge).replace('\n', " ");
                let from = s.ceil_char_boundary(s.len().saturating_sub(edge));
                format!("{k}: text of {} bytes, starts: {head} ... ends: {}\n", s.len(), s[from..].replace('\n', " "))
            }
            _ => format!("{k}: {what}\n"),
        };
        if out.len() + line.len() > max {
            out.push_str("...\n");
            break;
        }
        out.push_str(&line);
    }
    out
}

fn is_signal(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("error")
        || l.contains("failed")
        || l.contains("panicked")
        || l.contains("test result")
        || l.contains("warning:")
        || l.starts_with("fail")
}

fn log_lines(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for line in text.lines().filter(|l| is_signal(l)) {
        count += 1;
        if out.len() + line.len() + 1 > max {
            continue;
        }
        out.push_str(clip_to(line, 300));
        out.push('\n');
    }
    if count == 0 {
        return String::new();
    }
    format!("{count} lines with errors, failures or results:\n{out}")
}

pub fn summary(text: &str, max: usize) -> String {
    let trimmed = text.trim_start();
    if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
    {
        return match v {
            Value::Array(items) => {
                format!("a list of {} entries:\n{}", items.len(), rows(&items, max))
            }
            Value::Object(map) => {
                format!("an object with {} keys:\n{}", map.len(), keys(&map, max))
            }
            _ => String::new(),
        };
    }
    log_lines(text, max)
}

pub fn stub(tool: &str, text: &str, handle: &str, limit: usize) -> String {
    let share = limit / 8;
    let mut out = frame(handle, text.len(), lines_of(text), tool);
    out.push('\n');
    let sum = summary(text, share * 2);
    if !sum.is_empty() {
        out.push_str(&sum);
        if !sum.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("--- first lines ---\n");
    out.push_str(&head(text, share));
    out.push_str("--- last lines ---\n");
    out.push_str(&tail(text, share));
    out
}

pub fn readable(v: &Value) -> String {
    if let Some(list) = v["passages"].as_array() {
        if list.is_empty() {
            return format!("{}\nstored results: {}", v["note"].as_str().unwrap_or("nothing matched"), v["stored"]);
        }
        return list
            .iter()
            .map(|p| format!("[{} lines {}]\n{}", p["handle"].as_str().unwrap_or(""), p["lines"].as_str().unwrap_or(""), p["text"].as_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(text) = v["text"].as_str() {
        return format!("[{} {}]\n{}", v["handle"].as_str().unwrap_or(""), v["range"].as_str().unwrap_or(""), text);
    }
    v.to_string()
}

pub fn handle_of(content: &str) -> Option<&str> {
    let rest = content.strip_prefix(STORED_MARK)?;
    rest.split(':').next()
}

pub fn chunks(text: &str, max: usize) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut body = String::new();
    let mut first = 1;
    let mut line_no = 0;
    for line in text.lines() {
        line_no += 1;
        let mut rest = line;
        loop {
            let room = max.saturating_sub(body.len());
            if rest.len() < room || (rest.len() == room && room > 0) {
                body.push_str(rest);
                body.push('\n');
                break;
            }
            if !body.is_empty() {
                out.push((first, line_no - 1, std::mem::take(&mut body)));
                first = line_no;
                continue;
            }
            let cut = rest.floor_char_boundary(max.max(1)).max(rest.ceil_char_boundary(1));
            body.push_str(&rest[..cut]);
            body.push('\n');
            rest = &rest[cut..];
            out.push((first, line_no, std::mem::take(&mut body)));
            first = line_no;
            if rest.is_empty() {
                break;
            }
        }
    }
    if !body.is_empty() {
        out.push((first, line_no, body));
    }
    out
}

fn message_text(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn carried(text: &str) -> bool {
    text.starts_with(agentbench_core::SUMMARY_PREAMBLE) || text.starts_with(crate::fold::SECTION_PREAMBLE)
}

fn clip_line(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &one[..at]),
        None => one,
    }
}

const ASK_CHARS: usize = agentbench_core::ROW_TEXT_CHARS;
const DROPPED_NOTE_BYTES: usize = 40;

const DECISION_WORDS: [&str; 7] = ["decided", "decision", "root cause", "going with", "will use", "chose", "the plan"];

pub fn snapshot(messages: &[Value], budget: usize) -> String {
    let mut asks: Vec<String> = Vec::new();
    let mut notices: std::collections::BTreeMap<String, usize> = Default::default();
    for (m, t) in messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| (m, message_text(m)))
        .filter(|(_, t)| !t.is_empty() && !carried(t) && !t.starts_with(crate::native::ROLLING_CARRY_ON))
    {
        for item in agentbench_core::notice::classify_message(m, &t) {
            match item {
                agentbench_core::notice::Item::Ask(a) if !a.is_empty() => asks.push(a),
                agentbench_core::notice::Item::Ask(_) => {}
                agentbench_core::notice::Item::Notice(source) => *notices.entry(source).or_default() += 1,
            }
        }
    }
    let share = budget / 4;
    let mut ask_lines: Vec<String> = asks.iter().map(|t| format!("- {}", clip_line(t, ASK_CHARS))).collect();
    let mut dropped = 0;
    while ask_lines.join("\n").len() + DROPPED_NOTE_BYTES > share && ask_lines.len() > 2 {
        ask_lines.remove(1);
        dropped += 1;
    }
    if dropped > 0 {
        ask_lines.insert(1, format!("({dropped} earlier asks not shown)"));
    }
    let notice_line = (!notices.is_empty()).then(|| {
        let mut counted: Vec<(&String, &usize)> = notices.iter().collect();
        counted.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let parts: Vec<String> = counted.iter().map(|(k, n)| format!("{k} {n}")).collect();
        format!("Notices folded: {} ({})", notices.values().sum::<usize>(), parts.join(", "))
    });

    let open: Vec<String> = messages
        .iter()
        .rev()
        .flat_map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default())
        .find(|c| c["function"]["name"] == "todo_write")
        .and_then(|c| serde_json::from_str::<Value>(c["function"]["arguments"].as_str()?).ok())
        .and_then(|v| v["items"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|i| i["status"] != "done")
        .filter_map(|i| i["text"].as_str().map(|t| format!("- {}", clip_line(t, 160))))
        .collect();

    let mut names: std::collections::HashMap<String, (String, String)> = Default::default();
    for m in messages {
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            if let Some(id) = c["id"].as_str() {
                let args = c["function"]["arguments"].as_str().unwrap_or_default();
                names.insert(
                    id.to_string(),
                    (c["function"]["name"].as_str().unwrap_or("?").to_string(), clip_line(args, 80)),
                );
            }
        }
    }
    let handles: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| {
            let text = message_text(m);
            let handle = handle_of(&text)?.to_string();
            let (tool, args) = names.get(m["tool_call_id"].as_str()?)?.clone();
            Some(format!("- {handle}: {tool} {args}"))
        })
        .collect();

    let decisions: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| message_text(m).lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|l| {
            let low = l.to_lowercase();
            DECISION_WORDS.iter().any(|w| low.contains(w))
        })
        .map(|l| format!("- {}", clip_line(&l, 200)))
        .collect();
    let last = messages
        .iter()
        .rev()
        .filter(|m| m["role"] == "assistant")
        .map(message_text)
        .find(|t| !t.trim().is_empty())
        .map(|t| clip_line(&t, budget / 8));

    let mut out = String::new();
    let mut put = |title: &str, lines: &[String], share: usize| {
        if lines.is_empty() {
            return;
        }
        out.push_str(&format!("{title}\n"));
        let mut used = 0;
        for line in lines {
            if used + line.len() + 1 > share {
                out.push_str("- ...\n");
                break;
            }
            used += line.len() + 1;
            out.push_str(line);
            out.push('\n');
        }
    };
    put("What the user asked:", &ask_lines, share);
    put("Open items:", &open, budget / 8);
    put("Decisions so far:", &decisions.iter().rev().take(20).rev().cloned().collect::<Vec<_>>(), budget / 4);
    put("Stored results still readable with result_search and result_get:", &handles, budget / 4);
    if let Some(line) = notice_line {
        out.push_str(&line);
        out.push('\n');
    }
    if let Some(last) = last {
        out.push_str(&format!("Last said: {last}\n"));
    }
    out
}

pub fn with_snapshot(snapshot: &str, summary: &str) -> String {
    if snapshot.is_empty() {
        return summary.to_string();
    }
    format!("{snapshot}\n{summary}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issues(n: usize) -> String {
        let rows: Vec<Value> = (0..n)
            .map(|i| json!({"id": i, "title": format!("issue number {i} about the billing worker"), "state": "todo", "body_start": "x".repeat(160)}))
            .collect();
        serde_json::to_string_pretty(&rows).unwrap()
    }

    #[test]
    fn a_typical_result_arrives_whole_on_a_200k_window() {
        for size in [5_959, 9_930, 16_789, 30_046] {
            let limit = limit_for(200_000, 80, &MEASURED, "bash");
            assert!(size <= limit, "a {size} byte result is cut at {limit}");
        }
    }

    #[test]
    fn the_limit_follows_the_window_and_the_compaction_line() {
        assert_eq!(limit(1_000_000, 80, &MEASURED), MEASURED.whole_result_bytes);
        let small = limit(16_000, 80, &MEASURED);
        assert!(small < MEASURED.whole_result_bytes && small * ROLLING_MIN <= 26_880, "{small}");
        assert!(limit(8_000, 80, &MEASURED) < small);
        let a = snapshot_budget(1_000_000, 80, &MEASURED);
        let b = snapshot_budget(128_000, 80, &MEASURED);
        assert!(a > b * 7 && a < b * 9, "{a} {b}");
        assert_eq!(limit(1_000_000, 0, &MEASURED), 0);
        assert!(limit_for(1_000, 80, &MEASURED, "bash") >= floor("bash"));
    }

    #[test]
    fn an_issue_list_becomes_rows_of_id_title_state() {
        let text = issues(300);
        let out = stub("list_issues", &text, "r7", 6000);
        assert!(out.starts_with("[result stored as r7: "), "{out}");
        assert!(out.contains("a list of 300 entries"));
        assert!(out.contains("0 | issue number 0 about the billing worker | todo"));
        assert!(out.len() < 6000 / 2 + 600, "{}", out.len());
    }

    #[test]
    fn a_build_log_keeps_the_errors_and_the_result_lines() {
        let mut log = String::new();
        for i in 0..2000 {
            log.push_str(&format!("   Compiling crate{i} v0.1.0\n"));
        }
        log.push_str("error[E0599]: no method named `frob` found\n");
        for _ in 0..200 {
            log.push_str("   Compiling more v0.1.0\n");
        }
        log.push_str("test result: FAILED. 3 passed; 1 failed\n");
        let out = stub("bash", &log, "r9", 6000);
        assert!(out.contains("error[E0599]: no method named `frob` found"));
        assert!(out.contains("test result: FAILED. 3 passed; 1 failed"));
        assert!(out.len() < 6000);
    }

    #[test]
    fn json_becomes_its_keys_and_counts() {
        let v = json!({"items": [1,2,3], "meta": {"a": 1}, "note": "n".repeat(500)});
        let out = stub("get_issue", &serde_json::to_string_pretty(&v).unwrap(), "r1", 3000);
        assert!(out.contains("items: 3 items"));
        assert!(out.contains("note: text of 500 bytes"));
    }

    #[test]
    fn a_long_text_field_in_json_shows_its_head_and_tail() {
        let body = format!("START{}END", "m".repeat(20_000));
        let v = json!({"id": 7, "body": body});
        let out = stub("get_issue", &serde_json::to_string_pretty(&v).unwrap(), "r4", 6000);
        assert!(out.contains("body: text of 20008 bytes, starts: START"), "{out}");
        assert!(out.contains("ends: ") && out.contains("mmmEND"));
        assert!(out.len() < 6000);
    }

    #[test]
    fn plain_text_shows_first_and_last_lines_and_a_handle() {
        let text: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let out = stub("read_file", &text, "r2", 2000);
        assert!(out.contains("line 0\n"));
        assert!(out.contains("line 499\n"));
        assert!(!out.contains("line 250\n"));
        assert_eq!(handle_of(&out), Some("r2"));
    }

    #[test]
    fn chunks_cover_every_line_once_in_order() {
        let text: String = (1..=100).map(|i| format!("row {i} {}\n", "w".repeat(30))).collect();
        let parts = chunks(&text, 400);
        assert!(parts.len() > 5);
        let mut next = 1;
        let mut joined = String::new();
        for (a, b, body) in &parts {
            assert_eq!(*a, next);
            next = b + 1;
            joined.push_str(body);
        }
        assert_eq!(joined, text);
        assert_eq!(next, 101);
    }

    #[test]
    fn a_line_longer_than_a_chunk_is_split_and_nothing_is_lost() {
        let text = format!("{}\nshort\n", "z".repeat(1000));
        let parts = chunks(&text, 300);
        let total: usize = parts.iter().map(|p| p.2.chars().filter(|c| *c != '\n').count()).sum();
        assert_eq!(total, 1000 + 5);
    }

    #[test]
    fn the_snapshot_holds_the_asks_open_items_decisions_and_handles() {
        let call = |id: &str, name: &str, args: Value| {
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]})
        };
        let messages = vec![
            json!({"role": "system", "content": "s"}),
            json!({"role": "user", "content": "please fix the billing worker"}),
            call("c1", "todo_write", json!({"items": [{"text": "write the test", "status": "done"}, {"text": "fix the worker", "status": "pending"}]})),
            json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
            call("c2", "bash", json!({"command": "cargo test"})),
            json!({"role": "tool", "tool_call_id": "c2", "content": "[result stored as r42: 9000 bytes, 200 lines, from bash. more]"}),
            json!({"role": "assistant", "content": "I decided to keep the retry loop.\nIt is slow."}),
        ];
        let out = snapshot(&messages, 4000);
        assert!(out.contains("please fix the billing worker"));
        assert!(out.contains("fix the worker"));
        assert!(!out.contains("write the test"));
        assert!(out.contains("r42: bash"));
        assert!(out.contains("I decided to keep the retry loop."));
        assert!(out.len() <= 4000);
    }

    fn transcript_of_415() -> (Vec<Value>, Vec<String>) {
        use agentbench_core::notice::digest_entry;
        let mut messages = vec![json!({"role": "system", "content": "s"})];
        let mut asks = Vec::new();
        for i in 0..415usize {
            let text = if i % 16 == 3 {
                let a = format!("ask number {i}: please look at the deploy of the snort web and tell me what is left to do");
                asks.push(a.clone());
                a
            } else {
                let clock = format!("13:{:02}:{:02}", i % 60, i % 50);
                match i % 5 {
                    0 => digest_entry(&clock, "judge ab12cd34", "judge the worker that finished the sweep"),
                    1 => digest_entry(&clock, "check_in ab12cd34", "the worker has run for 20 minutes"),
                    2 => digest_entry(&clock, "idle", "9 projects are idle"),
                    3 => format!("<pending>\nThese items reached you earlier and are still open {i}\n</pending>"),
                    _ => agentbench_core::notice::CONTEXT_AT.to_string() + "70 percent of the model window: commit now",
                }
            };
            messages.push(json!({"role": "user", "content": text}));
            messages.push(json!({"role": "assistant", "content": "ok"}));
        }
        (messages, asks)
    }

    #[test]
    fn notices_do_not_crowd_the_users_words_out_of_the_snapshot() {
        let (messages, asks) = transcript_of_415();
        assert_eq!(asks.len(), 26);
        let out = snapshot(&messages, 40_000);
        let block: Vec<&str> = out
            .lines()
            .skip_while(|l| *l != "What the user asked:")
            .skip(1)
            .take_while(|l| l.starts_with("- ") || l.starts_with('('))
            .collect();
        assert_eq!(block.len(), asks.len(), "{out}");
        for (line, ask) in block.iter().zip(&asks) {
            assert!(line.len() >= 40 && line.contains(&ask[..40]), "{line}");
        }
        assert!(!block.iter().any(|l| l.contains("judge") || l.contains("pending") || l.contains("context at")));
        let counts = out.lines().find(|l| l.starts_with("Notices folded: ")).expect(&out);
        assert!(counts.starts_with("Notices folded: 389 (") && counts.contains("judge 78") && counts.contains("idle 78"), "{counts}");
    }

    #[test]
    fn a_notice_with_reworded_text_but_a_stored_source_is_still_a_notice() {
        use agentbench_core::notice::with_source;
        let (mut messages, asks) = transcript_of_415();
        messages.push(with_source(
            json!({"role": "user", "content": "Heads up, somebody changed this wording entirely"}),
            &["judge ab12cd34".to_string()],
        ));
        let out = snapshot(&messages, 40_000);
        assert!(!out.contains("Heads up, somebody"), "{out}");
        let counts = out.lines().find(|l| l.starts_with("Notices folded: ")).expect(&out);
        assert!(counts.starts_with("Notices folded: 390 (") && counts.contains("judge 79"), "{counts}");
        assert_eq!(asks.len(), 26);
    }

    #[test]
    fn a_small_budget_drops_the_oldest_asks_and_says_how_many() {
        let (messages, asks) = transcript_of_415();
        let out = snapshot(&messages, 4_000);
        let block: Vec<&str> = out
            .lines()
            .skip_while(|l| *l != "What the user asked:")
            .skip(1)
            .take_while(|l| l.starts_with("- ") || l.starts_with('('))
            .collect();
        assert!(block[0].contains(&asks[0][..40]), "{block:?}");
        assert!(block[1].ends_with("earlier asks not shown)"), "{block:?}");
        assert!(block.last().unwrap().contains(&asks[asks.len() - 1][..40]));
        assert!(block.iter().skip(2).all(|l| l.len() >= 40), "{block:?}");
    }

    #[test]
    fn a_transcript_of_only_the_users_words_lists_them_all() {
        let messages: Vec<Value> = (0..5).map(|i| json!({"role": "user", "content": format!("question {i} about login")})).collect();
        let out = snapshot(&messages, 4000);
        assert!(out.starts_with("What the user asked:\n- question 0 about login\n- question 1"), "{out}");
        assert!(!out.contains("Notices folded"));
    }
}
