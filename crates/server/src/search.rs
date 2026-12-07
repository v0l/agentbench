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
    'sessions: for session in sessions {
        let rows = store.messages(session.id, 0)?;
        let shown = agentbench_core::shown(&rows);
        out.scanned += shown.len();
        for id in view::find(&shown, ChatFilter::TextOnly, query).into_iter().rev() {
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
    Ok(out)
}
