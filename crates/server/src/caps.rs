use crate::store::Store;
use std::collections::HashMap;

pub const DEFAULT_FLOOR: &str = "worker_cap_floor_mb";
const FLOORS: &str = "worker_cap_floors";

pub fn default_floor(store: &Store) -> u64 {
    store.setting(DEFAULT_FLOOR).ok().flatten().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

pub fn floors(store: &Store) -> HashMap<String, u64> {
    store
        .setting(FLOORS)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

pub fn set_floor(store: &Store, session: &str, mb: u64) -> Result<(), String> {
    let mut all = floors(store);
    if mb == 0 {
        all.remove(session);
    } else {
        all.insert(session.to_string(), mb);
    }
    store
        .set_setting(FLOORS, &serde_json::to_string(&all).map_err(|e| e.to_string())?)
        .map_err(|e| e.0)?;
    agent_core::cap::set_floors(&all);
    Ok(())
}

pub fn usage(store: &Store) -> Vec<agent_core::cap::Usage> {
    let saved = floors(store);
    let mut rows = agent_core::cap::usage();
    for (session, mb) in saved {
        let key: String = session.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        if !rows.iter().any(|r| r.session == key) {
            rows.push(agent_core::cap::Usage { session: key, floor_mb: mb, ..Default::default() });
        }
    }
    rows
}

pub fn table(store: &Store, rows: &[agent_core::cap::Usage]) -> String {
    table_for(&store.sessions().unwrap_or_default(), rows)
}

pub fn table_for(sessions: &[agentbench_core::Session], rows: &[agent_core::cap::Usage]) -> String {
    let mut out = vec![format!(
        "{:<38} {:>9} {:>9} {:>9} {:>9}",
        "SESSION", "CAP MB", "FLOOR MB", "NOW MB", "PEAK MB"
    )];
    for s in sessions {
        let key: String = s.id.to_string().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let row = rows.iter().find(|r| r.session == key).cloned().unwrap_or_default();
        let cap = row.cap_mb.map(|c| c.to_string()).unwrap_or_else(|| "-".into());
        out.push(format!(
            "{:<38} {:>9} {:>9} {:>9} {:>9}",
            s.id, cap, row.floor_mb, row.current_mb, row.peak_mb
        ));
    }
    out.join("\n")
}
