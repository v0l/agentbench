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
        let q = terms(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let found: Vec<Passage> = {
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
