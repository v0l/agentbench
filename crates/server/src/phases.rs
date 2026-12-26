use agentbench_core::work::{Phases, ToolSplit};
use agentbench_core::{Entry, Message};

pub const READ_TOOLS: [&str; 6] = ["read_file", "search_files", "code_find", "code_outline", "list_files", "code_diagnostics"];
pub const QUEUED_WORDS: &str = "queued on the model server";
pub const PROVIDER_WORDS: [&str; 7] = ["quota exhausted", "rate limit", "provider unreachable", "the stream broke", "retrying in", "resumes at", QUEUED_WORDS];
pub const HARNESS_WORDS: [&str; 5] = ["server restart", "the server restarted", "node lost", "under heavy", "pressure"];

pub use agentbench_core::commands::is_edit_tool;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Model,
    Edit,
    Read,
    Build,
    Shell,
    Other,
    Provider,
    Harness,
    Plain,
}

fn command_of(input: &serde_json::Value) -> &str {
    input.get("command").and_then(|c| c.as_str()).unwrap_or_default()
}

pub fn is_provider_text(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    PROVIDER_WORDS.iter().any(|w| t.contains(w))
}

pub fn queued_text(waited_ms: i64) -> String {
    let minutes = waited_ms / 60_000;
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    format!("{QUEUED_WORDS} for {minutes} {unit}")
}

pub fn retry_next_at(text: &str, at_ms: i64) -> Option<i64> {
    let at = text.find("next at ")? + 8;
    let hm = text[at..].split_whitespace().next()?;
    let (h, m) = hm.split_once(':')?;
    let (h, m) = (h.parse::<u32>().ok()?, m.trim_end_matches("UTC").parse::<u32>().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    let day = at_ms.div_euclid(86_400_000);
    let next = day * 86_400_000 + (h as i64) * 3_600_000 + (m as i64) * 60_000;
    Some(if next + 60_000 <= at_ms { next + 86_400_000 } else { next.max(at_ms) })
}

pub fn provider_wait(store: &crate::store::Store, id: agentbench_core::SessionId) -> Option<(i64, i64)> {
    let rows = agentbench_core::shown(&store.messages(id, 0).unwrap_or_default());
    let last = rows.iter().rev().find(|m| !matches!(m.entry, Entry::Diagnostics { .. }))?;
    let (at, text) = match &last.entry {
        Entry::Warning { text } | Entry::Notice { text } if is_provider_text(text) && !text.starts_with(QUEUED_WORDS) => (last.created_at, text.as_str()),
        _ => return None,
    };
    let next = retry_next_at(text, at).filter(|n| *n > at).unwrap_or(at);
    Some((at, next))
}

fn kind_of(entry: &Entry) -> Kind {
    match entry {
        Entry::Assistant { .. } | Entry::Thinking { .. } => Kind::Model,
        Entry::Tool { name, input, .. } => {
            if is_edit_tool(name) {
                Kind::Edit
            } else if READ_TOOLS.iter().any(|n| name.eq_ignore_ascii_case(n)) {
                Kind::Read
            } else if name.eq_ignore_ascii_case("bash") {
                let c = command_of(input);
                if matches!(agentbench_core::commands::classify(c), agentbench_core::commands::Weight::Other) { Kind::Shell } else { Kind::Build }
            } else {
                Kind::Other
            }
        }
        Entry::Warning { text } | Entry::Notice { text } | Entry::Error { text } => {
            let t = text.to_ascii_lowercase();
            if is_provider_text(text) {
                Kind::Provider
            } else if HARNESS_WORDS.iter().any(|w| t.contains(w)) {
                Kind::Harness
            } else {
                Kind::Plain
            }
        }
        _ => Kind::Plain,
    }
}

fn is_edit_row(entry: &Entry) -> bool {
    matches!(entry, Entry::Tool { name, .. } if is_edit_tool(name))
}

fn is_user(entry: &Entry) -> bool {
    matches!(entry, Entry::User { .. })
}

pub fn turn_gaps(rows: &[Message], end: i64) -> Vec<(i64, i64)> {
    let mut gaps = Vec::new();
    for (i, m) in rows.iter().enumerate() {
        match rows.get(i + 1) {
            Some(n) if is_user(&n.entry) && i > 0 && !matches!(kind_of(&m.entry), Kind::Provider | Kind::Harness) => {
                gaps.push((m.created_at, n.created_at.max(m.created_at)));
            }
            None if i > 0 && !matches!(kind_of(&m.entry), Kind::Provider | Kind::Harness) && end > m.created_at => {
                gaps.push((m.created_at, end));
            }
            _ => {}
        }
    }
    gaps
}

pub fn phase_times(rows: &[Message], now: i64) -> Phases {
    phase_times_with(rows, now, agentbench_core::commands::Limits::default())
}

pub fn command_limits(store: &crate::store::Store) -> agentbench_core::commands::Limits {
    let saved = store.setting("model").ok().flatten().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let mut limits = agentbench_core::commands::Limits::default();
    if let Some(v) = saved {
        if let Some(n) = v.get("slow_secs").and_then(|n| n.as_u64()) {
            limits.slow_secs = n.max(1);
        }
        if let Some(n) = v.get("cycle_share_pct").and_then(|n| n.as_u64()) {
            limits.share_pct = (n as u32).clamp(1, 100);
        }
    }
    limits
}

pub fn phase_times_with(rows: &[Message], now: i64, limits: agentbench_core::commands::Limits) -> Phases {
    let mut p = Phases::default();
    if rows.is_empty() {
        return p;
    }
    let first_edit = rows.iter().find(|m| is_edit_row(&m.entry)).map(|m| m.created_at);
    p.first_edit_at = first_edit;
    let origin = rows[0].created_at;
    let mut watch = agentbench_core::commands::Watch::new(limits);
    for (i, m) in rows.iter().enumerate() {
        let gap_secs = rows.get(i + 1).map_or(0, |n| ((n.created_at - m.created_at).max(0) / 1000) as u64);
        let at = ((m.created_at - origin).max(0) / 1000) as u64;
        match &m.entry {
            Entry::Tool { name, .. } if is_edit_tool(name) => watch.edit(at),
            Entry::Tool { name, input, .. } if name.eq_ignore_ascii_case("bash") => {
                watch.run(command_of(input), gap_secs, at + gap_secs);
            }
            _ => {}
        }
    }
    p.tools = watch.split;
    for (i, m) in rows.iter().enumerate() {
        let (gap, next_is_user) = match rows.get(i + 1) {
            Some(n) => ((n.created_at - m.created_at).max(0), is_user(&n.entry)),
            None => {
                let tail = (now - m.created_at).max(0);
                match kind_of(&m.entry) {
                    Kind::Provider | Kind::Harness => (tail, false),
                    _ => (0, false),
                }
            }
        };
        let kind = kind_of(&m.entry);
        match kind {
            Kind::Provider => p.provider_wait_ms += gap,
            Kind::Harness => p.harness_wait_ms += gap,
            _ if next_is_user && i > 0 => p.review_wait_ms += gap,
            _ => {
                let planning = first_edit.is_none_or(|e| m.created_at < e);
                if planning {
                    p.planning_ms += gap;
                } else {
                    p.working_ms += gap;
                    let t: &mut ToolSplit = &mut p.tools;
                    match kind {
                        Kind::Model => t.model_ms += gap,
                        Kind::Edit => t.edit_ms += gap,
                        Kind::Read => t.read_ms += gap,
                        Kind::Build => t.build_ms += gap,
                        Kind::Shell => t.shell_ms += gap,
                        Kind::Other => t.other_ms += gap,
                        _ => t.other_ms += gap,
                    }
                }
            }
        }
    }
    p.tools.active_secs = ((p.planning_ms + p.working_ms) / 1000).max(0) as u64;
    p
}

#[cfg(test)]
#[path = "phases_tests.rs"]
mod tests;
