use crate::store::{Result, Store};
use agentbench_core::{ChatFilter, Id, SearchHit, SearchResults, view};
use std::time::Instant;

pub const HITS_MAX: usize = 200;
const SNIPPET: usize = 120;

pub fn search(store: &Store, query: &str, project: Option<Id>) -> Result<SearchResults> {
    let started = Instant::now();
    let query = query.trim();
    let mut out = SearchResults { query: query.to_string(), ..Default::default() };
    if query.is_empty() {
        return Ok(out);
    }
    let mut sessions: Vec<_> =
        store.sessions()?.into_iter().filter(|s| project.is_none_or(|p| s.project_id == p)).collect();
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    let t_prefilter = Instant::now();
    let candidates = store.sessions_maybe_containing(&sessions.iter().map(|s| s.id).collect::<Vec<_>>(), query)?;
    let prefilter = t_prefilter.elapsed();
    let t_counts = Instant::now();
    let counts = match &candidates {
        Some(c) => {
            let skipped: Vec<_> = sessions.iter().map(|s| s.id).filter(|id| !c.contains(id)).collect();
            store.shown_counts(&skipped)?
        }
        None => Default::default(),
    };
    let count_time = t_counts.elapsed();
    let (mut load, mut fold, mut scan) = (std::time::Duration::ZERO, std::time::Duration::ZERO, std::time::Duration::ZERO);
    'sessions: for session in sessions {
        if candidates.as_ref().is_some_and(|c| !c.contains(&session.id)) {
            out.scanned += counts.get(&session.id).copied().unwrap_or(0);
            continue;
        }
        let t0 = Instant::now();
        let rows = store.messages(session.id, 0)?;
        let t1 = Instant::now();
        let shown = agentbench_core::shown(&rows);
        let t2 = Instant::now();
        out.scanned += shown.len();
        let found = view::find(&shown, ChatFilter::TextOnly, query);
        load += t1 - t0;
        fold += t2 - t1;
        scan += t2.elapsed();
        for id in found.into_iter().rev() {
            if out.hits.len() >= HITS_MAX {
                out.more = true;
                break 'sessions;
            }
            let Some(m) = shown.iter().find(|m| m.id == id) else { continue };
            let text = view::text_of(&m.entry, false)
                .into_iter()
                .find(|t| t.to_lowercase().contains(&query.to_lowercase()))
                .unwrap_or_default();
            out.hits.push(SearchHit {
                session_id: session.id,
                message_id: id,
                title: session.title.clone(),
                snippet: view::snippet(&text, query, SNIPPET),
                at: m.created_at,
            });
        }
    }
    out.ms = started.elapsed().as_millis() as u64;
    tracing::info!(
        sessions = out.scanned,
        hits = out.hits.len(),
        prefilter_ms = prefilter.as_millis() as u64,
        counts_ms = count_time.as_millis() as u64,
        load_ms = load.as_millis() as u64,
        shown_ms = fold.as_millis() as u64,
        find_ms = scan.as_millis() as u64,
        total_ms = out.ms,
        "search phases"
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentbench_core::Entry;

    fn every_shown_entry(store: &Store) -> usize {
        store
            .sessions()
            .unwrap()
            .iter()
            .map(|s| agentbench_core::shown(&store.messages(s.id, 0).unwrap()).len())
            .sum()
    }

    fn wire(role: &str, content: serde_json::Value, said: agentbench_core::Said) -> agentbench_core::Sent {
        agentbench_core::Sent { message: serde_json::json!({"role": role, "content": content}), said, media: Vec::new() }
    }

    #[test]
    fn the_scanned_count_and_hits_match_a_full_scan_of_every_session() {
        use agentbench_core::Said;
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (_, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
        let typed = || Said::Typed { attachments: Vec::new(), from: Vec::new() };
        for n in 0..6 {
            let s = store.add_session(tree.id, "echo", &format!("s{n}"), None, None).unwrap();
            store.add_message(s.id, &Entry::user(format!("plain {n}"))).unwrap();
            let mut messages = vec![
                wire("system", serde_json::json!("rules"), Said::Plain),
                wire("user", serde_json::json!(format!("typed {n} Kelvin \u{212a} and \u{130}stanbul")), typed()),
                wire("assistant", serde_json::json!([{"type": "text", "text": "  The Quokka answer  "}]), Said::Plain),
                wire("assistant", serde_json::json!("   "), Said::Plain),
                wire("user", serde_json::json!("kept word"), Said::Kept),
                wire("user", serde_json::json!("diag"), Said::Diagnostics { broken: Vec::new() }),
                wire("user", serde_json::json!("plain wire"), Said::Plain),
            ];
            messages[3].message["tool_calls"] = serde_json::json!([{"id": "c1", "function": {"name": "bash", "arguments": "{}"}}]);
            messages.push(wire("tool", serde_json::json!("ok"), Said::Plain));
            messages.last_mut().unwrap().message["tool_call_id"] = serde_json::json!("c1");
            if n % 2 == 0 {
                store.add_message(s.id, &Entry::Wire { messages }).unwrap();
            }
            let last = store.add_message(s.id, &Entry::Assistant { text: format!("tail {n}") }).unwrap();
            if n == 2 {
                store.add_message(s.id, &Entry::Assistant { text: "rewound quokka".into() }).unwrap();
                store.rewind_after(s.id, last.id, "test").unwrap();
            }
        }
        let total = every_shown_entry(&store);
        for query in ["quokka", "QUOKKA", "zzzznotthere", "kelvin \u{212a}", "k", "\u{130}stanbul", "istanbul", "tail", "caf\u{e9}"] {
            let got = search(&store, query, None).unwrap();
            assert_same_as_full_scan(&store, query);
            assert_eq!(got.scanned, total, "scanned is every shown entry of the store for {query:?}");
        }
    }

    #[test]
    fn two_stores_with_the_same_ids_keep_their_own_shown_counts() {
        let counts: Vec<usize> = [1usize, 3]
            .into_iter()
            .map(|wire_messages| {
                let store = Store::memory().unwrap();
                let dir = tempfile::tempdir().unwrap();
                let (_, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
                let s = store.add_session(tree.id, "echo", "same", None, None).unwrap();
                let messages = (0..wire_messages)
                    .map(|i| wire("user", serde_json::json!(format!("line {i}")), agentbench_core::Said::Typed { attachments: Vec::new(), from: Vec::new() }))
                    .collect();
                store.add_message(s.id, &Entry::Wire { messages }).unwrap();
                let found = search(&store, "nothing like this", None).unwrap();
                assert_eq!(found.scanned, wire_messages);
                found.scanned
            })
            .collect();
        assert_eq!(counts, vec![1, 3]);
    }

    fn assert_same_as_full_scan(store: &Store, query: &str) {
        let got = search(store, query, None).unwrap();
        let mut want = SearchResults { query: query.trim().to_string(), ..Default::default() };
        let mut sessions = store.sessions().unwrap();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        'sessions: for session in sessions {
            let shown = agentbench_core::shown(&store.messages(session.id, 0).unwrap());
            want.scanned += shown.len();
            for id in view::find(&shown, ChatFilter::TextOnly, query.trim()).into_iter().rev() {
                if want.hits.len() >= HITS_MAX {
                    want.more = true;
                    break 'sessions;
                }
                let m = shown.iter().find(|m| m.id == id).unwrap();
                let text = view::text_of(&m.entry, false)
                    .into_iter()
                    .find(|t| t.to_lowercase().contains(&query.trim().to_lowercase()))
                    .unwrap_or_default();
                want.hits.push(SearchHit {
                    session_id: session.id,
                    message_id: id,
                    title: session.title.clone(),
                    snippet: view::snippet(&text, query.trim(), SNIPPET),
                    at: m.created_at,
                });
            }
        }
        assert_eq!(got.query, want.query, "query for {query:?}");
        assert_eq!(got.hits, want.hits, "hits for {query:?}");
        assert_eq!(got.scanned, want.scanned, "scanned for {query:?}");
        assert_eq!(got.more, want.more, "more for {query:?}");
    }

    #[test]
    fn a_search_reads_only_the_sessions_that_can_match() {
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (_, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
        for n in 0..5 {
            let s = store.add_session(tree.id, "echo", &format!("s{n}"), None, None).unwrap();
            for i in 0..10 {
                store.add_message(s.id, &Entry::Assistant { text: format!("filler {n} {i}") }).unwrap();
            }
            if n == 3 {
                store.add_message(s.id, &Entry::Assistant { text: "The Rare Quokka".into() }).unwrap();
            }
        }
        let before = crate::store::rows_loaded_on_this_thread();
        let miss = search(&store, "zzzznotthere", None).unwrap();
        assert!(miss.hits.is_empty());
        assert_eq!(crate::store::rows_loaded_on_this_thread() - before, 0);
        let before = crate::store::rows_loaded_on_this_thread();
        let hit = search(&store, "quokka", None).unwrap();
        assert_eq!(hit.hits.len(), 1);
        assert_eq!(crate::store::rows_loaded_on_this_thread() - before, 11);
    }

    #[test]
    fn the_plain_scan_of_a_long_transcript_is_fast_enough_without_an_index() {
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (_, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
        let s = store.add_session(tree.id, "echo", "long", None, None).unwrap();
        let filler = "the agent read a file and thought about the billing worker for a while. ".repeat(12);
        for i in 0..20_000 {
            let entry = match i % 4 {
                0 => Entry::user(format!("ask {i} {filler}")),
                1 => Entry::Assistant { text: format!("reply {i} {filler}") },
                2 => Entry::Thinking { text: filler.clone() },
                _ => Entry::Tool {
                    call_id: format!("c{i}"),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "ls"}),
                    output: Some(filler.repeat(8)),
                    error: false, live: None, media: Vec::new()
                },
            };
            store.add_message(s.id, &entry).unwrap();
        }
        store.add_message(s.id, &Entry::Assistant { text: "the rare quokka".into() }).unwrap();
        let found = search(&store, "QUOKKA", None).unwrap();
        println!("SCAN {} messages in {} ms", found.scanned, found.ms);
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.scanned, 20_001);
    }

    #[test]
    #[ignore]
    fn the_scan_time_on_a_copy_of_a_real_store() {
        let path = std::env::var("STORE_COPY").expect("STORE_COPY");
        let store = Store::open(std::path::Path::new(&path)).unwrap();
        for word in ["approval", "zzzznotthere", "quokka", "APPROVAL", "caf\u{e9}", "rewind", "kelvin", "i", "supervisor", "worktree"] {
            assert_same_as_full_scan(&store, word);
            let found = search(&store, word, None).unwrap();
            println!("SAME {word}: {} hits, scanned {}, more {}", found.hits.len(), found.scanned, found.more);
        }
    }
}
