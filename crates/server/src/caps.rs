pub fn table_for(sessions: &[agentbench_core::Session], rows: &[agent_core::cap::Usage]) -> String {
    let mut out = vec![format!("{:<38} {:>9} {:>9}", "SESSION", "NOW MB", "PEAK MB")];
    for s in sessions {
        let key: String = s.id.to_string().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let row = rows.iter().find(|r| r.session == key).cloned().unwrap_or_default();
        out.push(format!("{:<38} {:>9} {:>9}", s.id, row.current_mb, row.peak_mb));
    }
    out.join("\n")
}
