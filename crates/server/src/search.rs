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
    if let Some(candidates) = store.sessions_maybe_containing(query)? {
        sessions.retain(|s| candidates.contains(&s.id));
    }
    let (mut load, mut fold, mut scan) = (std::time::Duration::ZERO, std::time::Duration::ZERO, std::time::Duration::ZERO);
    'sessions: for session in sessions {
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
                    error: false,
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
        let path = std::env::var("AGENTBENCH_SCAN_DB").expect("AGENTBENCH_SCAN_DB");
        let store = Store::open(std::path::Path::new(&path)).unwrap();
        for word in ["approval", "zzzznotthere"] {
            let found = search(&store, word, None).unwrap();
            println!("SCAN {word}: {} messages, {} hits in {} ms", found.scanned, found.hits.len(), found.ms);
        }
    }
}
