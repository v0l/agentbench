use crate::store::{Result, Store, StoreError, now};
use agent_native::ctx::chunks;
use agentbench_core::{SessionId, Usage};
use rusqlite::params;
use serde_json::{Value, json};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ctx_results (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    handle TEXT NOT NULL,
    tool TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    lines INTEGER NOT NULL,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, handle)
);
CREATE VIRTUAL TABLE IF NOT EXISTS ctx_chunks USING fts5(
    body,
    session_id UNINDEXED,
    handle UNINDEXED,
    first UNINDEXED,
    last UNINDEXED,
    tokenize = "unicode61 tokenchars '_'"
);
"#;

#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub handle: String,
    pub tool: String,
    pub bytes: usize,
    pub lines: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Passage {
    pub handle: String,
    pub first: usize,
    pub last: usize,
    pub text: String,
}

fn terms(query: &str) -> String {
    let words: Vec<String> = query
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    words.join(" OR ")
}

fn all_terms(query: &str) -> String {
    terms(query).replace(" OR ", " AND ")
}

fn terms_for(query: &str) -> Vec<String> {
    let strict = all_terms(query);
    let loose = terms(query);
    if strict == loose { vec![loose] } else { vec![strict, loose] }
}

impl Store {
    pub fn ctx_keep(&self, session: SessionId, tool: &str, text: &str, chunk: usize) -> Result<Stored> {
        let started = std::time::Instant::now();
        let mut db = self.db();
        let tx = db.transaction()?;
        let n: i64 = tx.query_row("SELECT COUNT(*) FROM ctx_results WHERE session_id = ?1", params![session], |r| r.get(0))?;
        let handle = format!("r{}", n + 1);
        let lines = agent_native::ctx::lines_of(text);
        tx.execute(
            "INSERT INTO ctx_results (session_id, handle, tool, bytes, lines, text, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![session, handle, tool, text.len() as i64, lines as i64, text, now()],
        )?;
        let parts = chunks(text, chunk);
        for (first, last, body) in &parts {
            tx.execute(
                "INSERT INTO ctx_chunks (body, session_id, handle, first, last) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![body, session, handle, *first as i64, *last as i64],
            )?;
        }
        tx.commit()?;
        drop(db);
        tracing::info!(
            "ctx store session {session} handle {handle} tool {tool}: {} bytes, {lines} lines, {} chunks in {} ms",
            text.len(),
            parts.len(),
            started.elapsed().as_millis()
        );
        let _ = self.add_usage(session, &Usage { ctx_kept_bytes: text.len() as u64, ..Usage::default() });
        Ok(Stored { handle, tool: tool.into(), bytes: text.len(), lines })
    }

    pub fn ctx_note_kept(&self, session: SessionId, shown: usize, handle: &str) {
        if let Ok(r) = self.ctx_one(session, handle) {
            let saved = r.bytes.saturating_sub(shown) as u64;
            let _ = self.add_usage(session, &Usage { ctx_saved_bytes: saved, ..Usage::default() });
        }
    }

    pub fn ctx_one(&self, session: SessionId, handle: &str) -> Result<Stored> {
        let db = self.db();
        db.query_row(
            "SELECT handle, tool, bytes, lines FROM ctx_results WHERE session_id = ?1 AND handle = ?2",
            params![session, handle],
            |r| Ok(Stored { handle: r.get(0)?, tool: r.get(1)?, bytes: r.get::<_, i64>(2)? as usize, lines: r.get::<_, i64>(3)? as usize }),
        )
        .map_err(|_| StoreError(format!("no stored result {handle} in session {session}")))
    }

    pub fn ctx_list(&self, session: SessionId) -> Result<Vec<Stored>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT handle, tool, bytes, lines FROM ctx_results WHERE session_id = ?1 ORDER BY created_at, rowid")?;
        let rows = stmt.query_map(params![session], |r| {
            Ok(Stored { handle: r.get(0)?, tool: r.get(1)?, bytes: r.get::<_, i64>(2)? as usize, lines: r.get::<_, i64>(3)? as usize })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn ctx_search(&self, session: SessionId, handle: Option<&str>, query: &str, budget: usize) -> Result<Vec<Passage>> {
        let started = std::time::Instant::now();
        let q_list = terms_for(query);
        if q_list[0].is_empty() {
            return Ok(Vec::new());
        }
        let mut found: Vec<Passage> = Vec::new();
        for q in &q_list {
            found = {
                let db = self.db();
                let mut stmt = db.prepare(
                    "SELECT handle, first, last, body FROM ctx_chunks WHERE ctx_chunks MATCH ?1 AND session_id = ?2 \
                     AND (?3 IS NULL OR handle = ?3) ORDER BY bm25(ctx_chunks)",
                )?;
                let rows = stmt.query_map(params![q, session, handle], |r| {
                    Ok(Passage { handle: r.get(0)?, first: r.get::<_, i64>(1)? as usize, last: r.get::<_, i64>(2)? as usize, text: r.get(3)? })
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            if !found.is_empty() {
                break;
            }
        }
        let mut out = Vec::new();
        let mut used = 0;
        for p in found {
            if used + p.text.len() > budget && !out.is_empty() {
                break;
            }
            used += p.text.len();
            out.push(p);
        }
        tracing::info!(
            "ctx search session {session} handle {} query {query:?}: {} passages, {used} bytes in {} ms",
            handle.unwrap_or("any"),
            out.len(),
            started.elapsed().as_millis()
        );
        let _ = self.add_usage(session, &Usage { ctx_searched_bytes: used as u64, ..Usage::default() });
        Ok(out)
    }

    pub fn ctx_get(&self, session: SessionId, handle: &str, range: Option<(usize, usize)>, budget: usize) -> Result<(String, usize, usize, usize)> {
        let text: String = {
            let db = self.db();
            db.query_row(
                "SELECT text FROM ctx_results WHERE session_id = ?1 AND handle = ?2",
                params![session, handle],
                |r| r.get(0),
            )
            .map_err(|_| StoreError(format!("no stored result {handle} in session {session}")))?
        };
        let all: Vec<&str> = text.lines().collect();
        let (a, b) = range.unwrap_or((1, all.len()));
        let a = a.max(1);
        let b = b.min(all.len());
        let mut out = String::new();
        let mut last = a.saturating_sub(1);
        for (i, line) in all.iter().enumerate().take(b).skip(a - 1) {
            if out.len() + line.len() + 1 > budget && !out.is_empty() {
                break;
            }
            out.push_str(line);
            out.push('\n');
            last = i + 1;
        }
        tracing::info!("ctx get session {session} handle {handle} lines {a}-{last} of {}: {} bytes", all.len(), out.len());
        let _ = self.add_usage(session, &Usage { ctx_searched_bytes: out.len() as u64, ..Usage::default() });
        Ok((out, a, last, all.len()))
    }

    pub fn ctx_delete(&self, session: SessionId) -> Result<()> {
        let db = self.db();
        db.execute("DELETE FROM ctx_chunks WHERE session_id = ?1", params![session])?;
        db.execute("DELETE FROM ctx_results WHERE session_id = ?1", params![session])?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolRow {
    pub tool: String,
    pub results: usize,
    pub bytes: u64,
    pub largest: usize,
    pub after: u64,
    pub read_before: u64,
    pub read_after: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    pub session: String,
    pub window: u64,
    pub limit: usize,
    pub results: usize,
    pub stored: usize,
    pub requests: usize,
    pub context_before: usize,
    pub context_after: usize,
    pub read_before: u64,
    pub read_after: u64,
    pub probes: usize,
    pub found: usize,
    pub missed: Vec<String>,
    pub tools: Vec<ToolRow>,
    pub other_before: u64,
    pub other_after: u64,
    pub other_parts: Vec<(String, u64)>,
}

fn wire_messages(store: &Store, session: SessionId) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for row in store.messages(session, 0)? {
        match row.entry {
            agentbench_core::Entry::Wire { messages } => out.extend(messages.into_iter().map(|s| match &s.said {
                agentbench_core::Said::Typed { from, .. } => agentbench_core::notice::with_source(s.message.clone(), from),
                _ => s.message,
            })),
            agentbench_core::Entry::Summary { .. } => out.clear(),
            _ => {}
        }
    }
    Ok(out)
}

pub fn snapshot_text(store: &Store, session: SessionId, window: u64, compact_at: u64) -> Result<String> {
    let messages = wire_messages(store, session)?;
    let budget = agent_native::ctx::snapshot_budget(window, compact_at, &agent_native::ctx::MEASURED);
    Ok(agent_native::ctx::snapshot(&messages, budget))
}

fn content_of(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn rare_words(line: &str, text: &str, count: usize) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut words: Vec<String> = line
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.len() >= 4 && seen.insert(w.to_lowercase()))
        .map(str::to_string)
        .collect();
    let lower = text.to_lowercase();
    words.sort_by_key(|w| (lower.matches(&w.to_lowercase()).count(), std::cmp::Reverse(w.len())));
    words.truncate(count);
    words
}

fn tool_of(m: &Value, names: &std::collections::HashMap<String, String>) -> String {
    m["tool_call_id"].as_str().and_then(|i| names.get(i)).cloned().unwrap_or_else(|| "?".into())
}

fn scratch_tree(store: &Store) -> Result<agentbench_core::Worktree> {
    let path = "/ctx-replay";
    let p = store.add_project("replay", path, Some("main"), None)?;
    store.sync_worktrees(p.id, &[crate::store::SeenTree { path: path.into(), branch: Some("main".into()), head: None, main: true }], None)?;
    store.main_worktree(p.id)
}

pub fn replay(src: &Store, session: SessionId, window: u64, compact_at: u64, per_result_probes: usize) -> Result<Replay> {
    let messages = wire_messages(src, session)?;
    let scratch = Store::memory()?;
    let tree = scratch_tree(&scratch)?;
    let probe_session = scratch.add_session(tree.id, "echo", "replay", None, None)?.id;
    let basis = agent_native::ctx::MEASURED;
    let mut out = Replay { session: session.to_string(), window, ..Default::default() };
    let mut names: std::collections::HashMap<String, String> = Default::default();
    let mut owner: Vec<Option<String>> = Vec::new();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut tools: std::collections::BTreeMap<String, ToolRow> = Default::default();
    let mut requests_at: Vec<(usize, usize)> = Vec::new();
    let mut originals: Vec<(String, String)> = Vec::new();
    for m in &messages {
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            if let (Some(id), Some(n)) = (c["id"].as_str(), c["function"]["name"].as_str()) {
                names.insert(id.to_string(), n.to_string());
            }
        }
        let mut kept = m.clone();
        if m["role"] == "tool" {
            let tool = m["tool_call_id"].as_str().and_then(|i| names.get(i)).cloned().unwrap_or_else(|| "?".into());
            let text = content_of(m);
            let limit = agent_native::ctx::limit_for(window, compact_at, &basis, &tool);
            out.limit = out.limit.max(limit);
            out.results += 1;
            let row = tools.entry(tool.clone()).or_insert_with(|| ToolRow { tool: tool.clone(), ..Default::default() });
            row.results += 1;
            row.largest = row.largest.max(text.len());
            if text.len() > limit && !agent_native::ctx::exempt(&tool) {
                let stored = scratch.ctx_keep(probe_session, &tool, &text, agent_native::ctx::chunk_bytes(limit))?;
                let stub = agent_native::ctx::stub(&tool, &text, &stored.handle, limit);
                if stub.len() < text.len() {
                    kept["content"] = json!(stub);
                    out.stored += 1;
                    originals.push((stored.handle, text));
                }
            }
        }
        before.push(m.to_string().len());
        after.push(kept.to_string().len());
        owner.push((m["role"] == "tool").then(|| tool_of(m, &names)));
        if m["role"] == "assistant" {
            requests_at.push((before.len(), after.len()));
        }
    }
    out.requests = requests_at.len();
    out.context_before = before.iter().sum();
    out.context_after = after.iter().sum();
    for (n, _) in &requests_at {
        out.read_before += before[..*n].iter().sum::<usize>() as u64;
        out.read_after += after[..*n].iter().sum::<usize>() as u64;
    }
    let budget = out.limit;
    let assistants: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| m["role"] == "assistant").map(|(i, _)| i).collect();
    for (i, who) in owner.iter().enumerate() {
        let Some(who) = who else { continue };
        let later = assistants.iter().filter(|a| **a > i).count() as u64;
        if let Some(row) = tools.get_mut(who) {
            row.bytes += before[i] as u64;
            row.after += after[i] as u64;
            row.read_before += before[i] as u64 * later;
            row.read_after += after[i] as u64 * later;
        }
    }
    let tool_before: usize = owner.iter().zip(&before).filter(|(o, _)| o.is_some()).map(|(_, b)| *b).sum();
    let tool_after: usize = owner.iter().zip(&after).filter(|(o, _)| o.is_some()).map(|(_, b)| *b).sum();
    out.other_before = (out.context_before - tool_before) as u64;
    out.other_after = (out.context_after - tool_after) as u64;
    let mut parts: std::collections::BTreeMap<String, u64> = Default::default();
    for (i, m) in messages.iter().enumerate() {
        if owner[i].is_some() {
            continue;
        }
        let role = m["role"].as_str().unwrap_or("?");
        let calls = m["tool_calls"].to_string().len() as u64;
        let calls = if m["tool_calls"].is_null() { 0 } else { calls };
        let whole = before[i] as u64;
        *parts.entry(format!("{role} text")).or_default() += whole - calls;
        if calls > 0 {
            *parts.entry("assistant tool calls (arguments)".into()).or_default() += calls;
        }
    }
    out.other_parts = parts.into_iter().collect();
    for (handle, text) in &originals {
        let hidden: Vec<(usize, &str)> = text.lines().enumerate().filter(|(_, l)| l.len() >= 24).collect();
        if hidden.is_empty() {
            continue;
        }
        for k in 0..per_result_probes {
            let (_, line) = hidden[hidden.len() * (2 * k + 1) / (2 * per_result_probes)];
            let words = rare_words(line, text, 3);
            if words.is_empty() {
                continue;
            }
            out.probes += 1;
            let found = scratch.ctx_search(probe_session, Some(handle), &words.join(" "), budget)?;
            let at = line.find(words[0].as_str()).unwrap_or(0);
            let from = line.floor_char_boundary(at.saturating_sub(16));
            let to = line.ceil_char_boundary((at + words[0].len() + 16).min(line.len()));
            let around = &line[from..to];
            if found.iter().any(|p| p.text.contains(around)) {
                out.found += 1;
            } else {
                out.missed.push(format!("{handle} {words:?}"));
            }
        }
    }
    out.tools = tools.into_values().collect();
    Ok(out)
}

pub fn replay_text(r: &Replay) -> String {
    let pct = |a: usize, b: usize| 100.0 * (1.0 - a as f64 / b.max(1) as f64);
    let mut s = format!(
        "session {}\nwindow {} tokens, limit {} bytes (the measured whole result size, lowered on a window too small to hold it)\n{} tool results, {} stored, {} requests\ncontext at the end: {} bytes before, {} after ({:.1}% less)\nbytes read over all requests: {} before, {} after ({:.1}% less)\nanswers: {} of {} probes found by result_search\n",
        r.session, r.window, r.limit, r.results, r.stored, r.requests, r.context_before, r.context_after,
        pct(r.context_after, r.context_before), r.read_before, r.read_after, pct(r.read_after as usize, r.read_before as usize), r.found, r.probes
    );
    for m in r.missed.iter().take(10) {
        s.push_str(&format!("missed {m}\n"));
    }
    s.push_str("tool | results | bytes before | bytes after | read before | read after\n");
    let mut tools = r.tools.clone();
    tools.sort_by_key(|t| std::cmp::Reverse(t.read_before));
    for t in tools.iter().take(14) {
        s.push_str(&format!("{} | {} | {} | {} | {} | {}\n", t.tool, t.results, t.bytes, t.after, t.read_before, t.read_after));
    }
    s.push_str(&format!("not tool results (user, assistant text, calls): {} bytes before, {} after\n", r.other_before, r.other_after));
    for (name, bytes) in &r.other_parts {
        s.push_str(&format!("  {name}: {bytes} bytes\n"));
    }
    s
}

pub fn bytes_per_token(messages: &[Value], context_tokens: u64) -> Option<f64> {
    let bytes: usize = messages.iter().map(|m| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0)).sum();
    (context_tokens > 0 && bytes > 0).then_some(bytes as f64 / context_tokens as f64)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measure {
    pub sessions: usize,
    pub bytes_per_token: Vec<f64>,
    pub results_per_cycle: Vec<usize>,
    pub result_bytes: Vec<usize>,
}

pub fn measure(store: &Store, min_messages: usize) -> Result<Measure> {
    let mut out = Measure::default();
    for s in store.sessions()?.into_iter().filter(|s| s.agent == "native") {
        let mut live: Vec<Value> = Vec::new();
        let mut results = 0usize;
        for row in store.messages(s.id, 0)? {
            match row.entry {
                agentbench_core::Entry::Wire { messages } => {
                    for m in messages.into_iter().map(|x| x.message) {
                        if m["role"] == "tool" {
                            results += 1;
                            out.result_bytes.push(content_of(&m).len());
                        }
                        live.push(m);
                    }
                }
                agentbench_core::Entry::Summary { .. } => {
                    out.results_per_cycle.push(results);
                    results = 0;
                    live.clear();
                }
                _ => {}
            }
        }
        if live.len() >= min_messages
            && let Some(r) = bytes_per_token(&live, s.usage.context)
        {
            out.sessions += 1;
            out.bytes_per_token.push(r);
        }
    }
    out.bytes_per_token.sort_by(f64::total_cmp);
    out.results_per_cycle.sort_unstable();
    out.result_bytes.sort_unstable();
    Ok(out)
}

pub fn measure_text(m: &Measure) -> String {
    let q = |v: &[f64], p: f64| v.get(((v.len().saturating_sub(1)) as f64 * p) as usize).copied().unwrap_or(0.0);
    format!(
        "{} sessions with a recorded context\nbytes per token: min {:.2}, median {:.2}, max {:.2} (code uses {:.2})\nresults per compaction cycle, shortest first: {:?} (code uses {})\ntool result bytes as sent: p99.9 {} (code keeps up to {} whole)\n",
        m.sessions,
        q(&m.bytes_per_token, 0.0),
        q(&m.bytes_per_token, 0.5),
        q(&m.bytes_per_token, 1.0),
        agentbench_core::CTX_BYTES_PER_TOKEN,
        m.results_per_cycle,
        agent_native::ctx::MEASURED.results_per_fill,
        m.result_bytes.get(m.result_bytes.len().saturating_sub(1) * 999 / 1000).copied().unwrap_or(0),
        agent_native::ctx::MEASURED.whole_result_bytes
    )
}

pub fn passages_json(list: &[Passage]) -> Value {
    json!(list
        .iter()
        .map(|p| json!({ "handle": p.handle, "lines": format!("{}-{}", p.first, p.last), "text": p.text }))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (Store, SessionId, tempfile::TempDir) {
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (_, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
        let s = store.add_session(tree.id, "echo", "t", None, None).unwrap();
        (store, s.id, dir)
    }

    fn log() -> String {
        let mut t = String::new();
        for i in 0..400 {
            t.push_str(&format!("   Compiling crate{i} v0.1.0\n"));
        }
        t.push_str("error[E0599]: no method named frobnicate found for struct Widget\n");
        t.push_str("test result: FAILED. 3 passed; 1 failed\n");
        t
    }

    #[test]
    fn a_large_result_is_kept_whole_and_found_by_a_word_in_it() {
        let (store, id, _d) = session();
        let text = log();
        let kept = store.ctx_keep(id, "bash", &text, 800).unwrap();
        assert_eq!(kept.handle, "r1");
        assert_eq!(kept.bytes, text.len());
        let hits = store.ctx_search(id, None, "frobnicate Widget", 4000).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("E0599"));
        assert!(hits[0].first <= 401 && hits[0].last >= 401);
        let (all, a, b, total) = store.ctx_get(id, "r1", None, usize::MAX).unwrap();
        assert_eq!(all, text);
        assert_eq!((a, b, total), (1, 402, 402));
    }

    #[test]
    fn an_exact_slice_comes_back_by_line_range() {
        let (store, id, _d) = session();
        store.ctx_keep(id, "bash", &log(), 800).unwrap();
        let (out, a, b, _) = store.ctx_get(id, "r1", Some((401, 402)), usize::MAX).unwrap();
        assert_eq!((a, b), (401, 402));
        assert!(out.starts_with("error[E0599]"));
        assert!(out.ends_with("1 failed\n"));
    }

    #[test]
    fn results_are_per_session_and_go_with_the_session() {
        let (store, id, d) = session();
        let (_, tree) = crate::store::testing::project(&store, &d.path().join("x").to_string_lossy());
        let other = store.add_session(tree.id, "echo", "o", None, None).unwrap();
        store.ctx_keep(id, "bash", &log(), 800).unwrap();
        assert!(store.ctx_search(other.id, None, "frobnicate", 4000).unwrap().is_empty());
        store.delete_session(id).unwrap();
        assert!(store.ctx_one(id, "r1").is_err());
        let left: i64 = store.db().query_row("SELECT COUNT(*) FROM ctx_chunks WHERE session_id = ?1", params![id], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_replay_keeps_bytes_out_of_context_and_search_still_finds_every_probe() {
        use agentbench_core::{Entry, Said, Sent};
        let (store, id, _d) = session();
        let call = |n: &str, name: &str| json!({"role": "assistant", "content": "", "tool_calls": [{"id": n, "type": "function", "function": {"name": name, "arguments": "{}"}}]});
        let big: String = (0..3000).map(|i| format!("row {i} value_{} stamp{}\n", i * 7, i * 13)).collect();
        let mut wire = vec![json!({"role": "user", "content": "go"})];
        for k in 0..4 {
            wire.push(call(&format!("c{k}"), "bash"));
            wire.push(json!({"role": "tool", "tool_call_id": format!("c{k}"), "content": big}));
        }
        wire.push(json!({"role": "assistant", "content": "done"}));
        let sent = wire.into_iter().map(|message| Sent { message, said: Said::Plain, media: Vec::new() }).collect();
        store.add_message(id, &Entry::Wire { messages: sent }).unwrap();
        let r = replay(&store, id, 200_000, 80, 3).unwrap();
        assert_eq!(r.stored, 4);
        assert!(r.context_after * 4 < r.context_before, "{} {}", r.context_after, r.context_before);
        assert!(r.read_after < r.read_before);
        assert_eq!(r.found, r.probes, "{:?}", r.missed);
        assert!(r.probes >= 12);
    }

    #[test]
    fn the_bytes_per_token_of_a_recorded_session_sits_inside_the_observed_spread() {
        let r = crate::ctx_fixture::recorded();
        let ratio = bytes_per_token(&r.messages, crate::ctx_fixture::tokens_estimate(&r.messages)).unwrap();
        let (low, high) = (1.7, 4.2);
        assert!((low..=high).contains(&ratio), "{ratio}");
        assert!((low..=high).contains(&agentbench_core::CTX_BYTES_PER_TOKEN));
        assert!(agentbench_core::CTX_BYTES_PER_TOKEN <= ratio * 1.25, "{ratio}");
    }

    #[test]
    fn the_recorded_session_replays_with_every_probe_found() {
        use agentbench_core::{Entry, Said, Sent};
        let r = crate::ctx_fixture::recorded();
        let (store, id, _d) = session();
        let sent = r.messages.iter().map(|m| Sent { message: m.clone(), said: Said::Plain, media: Vec::new() }).collect();
        store.add_message(id, &Entry::Wire { messages: sent }).unwrap();
        let window = 16_000;
        let out = replay(&store, id, window, agentbench_core::DEFAULT_COMPACT_AT, 3).unwrap();
        assert!(out.stored >= 4 && out.context_after < out.context_before);
        assert_eq!(out.found, out.probes, "{:?}", out.missed);
        let limit = agent_native::ctx::limit_for(window, agentbench_core::DEFAULT_COMPACT_AT, &agent_native::ctx::MEASURED, "bash");
        for m in r.messages.iter().filter(|m| m["role"] == "tool") {
            let text = content_of(m);
            if text.len() > limit {
                store.ctx_keep(id, "x", &text, agent_native::ctx::chunk_bytes(limit)).unwrap();
            }
        }
        for (word, phrase) in &r.needles {
            let hits = store.ctx_search(id, None, word, limit).unwrap();
            assert!(hits.iter().any(|p| p.text.contains(phrase)), "{word}");
        }
    }

    #[test]
    fn the_counters_show_in_the_session_usage() {
        let (store, id, _d) = session();
        let text = log();
        store.ctx_keep(id, "bash", &text, 800).unwrap();
        store.ctx_note_kept(id, 1000, "r1");
        store.ctx_search(id, Some("r1"), "frobnicate", 4000).unwrap();
        let u = store.session(id).unwrap().usage;
        assert_eq!(u.ctx_kept_bytes, text.len() as u64);
        assert_eq!(u.ctx_saved_bytes, (text.len() - 1000) as u64);
        assert!(u.ctx_searched_bytes > 0);
    }
}
