use crate::{AutopilotState, PressureState};
use serde::{Deserialize, Serialize};

pub const API_HOST_SLOTS: u32 = 46;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostCap {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: PressureState,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub drained: bool,
    #[serde(default)]
    pub cap: u32,
    #[serde(default)]
    pub configured: u32,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub held_back: u32,
    #[serde(default)]
    pub held_why: String,
    #[serde(default)]
    pub cooldown: String,
}

impl HostCap {
    pub fn text(&self) -> String {
        let detail = match self.status.as_str() {
            "offline" => "offline".to_string(),
            "drained" => "drained".to_string(),
            "critical" | "unknown" => join(&self.status, &self.held_why),
            _ if self.held_back > 0 => join(&format!("{} held back", self.held_back), &self.held_why),
            _ => String::new(),
        };
        let parts: Vec<&str> = [detail.as_str(), self.cooldown.as_str()].into_iter().filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            format!("{} {}", self.name, self.cap)
        } else {
            format!("{} {} ({})", self.name, self.cap, parts.join(", "))
        }
    }
}

fn join(head: &str, why: &str) -> String {
    if why.is_empty() { head.to_string() } else { format!("{head}: {why}") }
}

impl AutopilotState {
    pub fn slots_line(&self) -> Option<String> {
        if self.host_caps.is_empty() {
            return None;
        }
        let rows: Vec<String> = self.host_caps.iter().map(HostCap::text).collect();
        Some(format!("{} of {} slots: {}", self.combined_cap, self.cap, rows.join(", ")))
    }

    pub fn holding_hosts(&self) -> Vec<&HostCap> {
        self.host_caps.iter().filter(|h| h.cap < h.configured).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, status: &str, cap: u32) -> HostCap {
        let state = match status {
            "critical" => PressureState::Critical,
            "pressure" => PressureState::Pressure,
            "ok" => PressureState::Ok,
            _ => PressureState::Unknown,
        };
        HostCap { name: name.into(), state, status: status.into(), online: status != "offline", cap, configured: 5, ..Default::default() }
    }

    fn state(combined: u32, rows: Vec<HostCap>) -> AutopilotState {
        AutopilotState { cap: 10, combined_cap: combined, host_caps: rows, ..Default::default() }
    }

    #[test]
    fn an_older_server_without_rows_shows_no_slots_line() {
        assert_eq!(AutopilotState::default().slots_line(), None);
    }

    #[test]
    fn the_line_names_the_host_that_holds_and_why() {
        let primary = HostCap { held_back: 1, held_why: "memory 6 GB over its line (pressure_ram_pct 80)".into(), ..row("primary", "pressure", 4) };
        let a = state(9, vec![primary, row("i9", "ok", 5)]);
        assert_eq!(
            a.slots_line().unwrap(),
            "9 of 10 slots: primary 4 (1 held back: memory 6 GB over its line (pressure_ram_pct 80)), i9 5"
        );
        assert_eq!(a.holding_hosts().len(), 1);
    }

    #[test]
    fn all_hosts_ok_is_one_plain_line() {
        let a = state(10, vec![row("primary", "ok", 5), row("i9", "ok", 5)]);
        assert_eq!(a.slots_line().unwrap(), "10 of 10 slots: primary 5, i9 5");
    }

    #[test]
    fn a_critical_primary_and_an_ok_node_gives_the_nodes_cap() {
        let primary = HostCap { held_why: "critical memory".into(), ..row("primary", "critical", 0) };
        let a = state(5, vec![primary, row("i9", "ok", 5)]);
        assert_eq!(a.slots_line().unwrap(), "5 of 10 slots: primary 0 (critical: critical memory), i9 5");
    }

    #[test]
    fn both_hosts_critical_gives_no_slots() {
        let a = state(0, vec![row("primary", "critical", 0), row("i9", "critical", 0)]);
        assert_eq!(a.slots_line().unwrap(), "0 of 10 slots: primary 0 (critical), i9 0 (critical)");
    }

    #[test]
    fn an_offline_node_contributes_nothing_and_says_so() {
        let a = state(5, vec![row("primary", "ok", 5), row("i9", "offline", 0)]);
        assert_eq!(a.slots_line().unwrap(), "5 of 10 slots: primary 5, i9 0 (offline)");
    }

    #[test]
    fn a_drained_node_says_drained() {
        let drained = HostCap { drained: true, ..row("i9", "drained", 0) };
        let a = state(5, vec![row("primary", "ok", 5), drained]);
        assert_eq!(a.slots_line().unwrap(), "5 of 10 slots: primary 5, i9 0 (drained)");
    }

    #[test]
    fn a_cooldown_is_shown_after_the_cap() {
        let primary = HostCap { cooldown: "cooling down, 120 s left".into(), ..row("primary", "pressure", 5) };
        let a = state(10, vec![primary, row("i9", "ok", 5)]);
        assert_eq!(a.slots_line().unwrap(), "10 of 10 slots: primary 5 (cooling down, 120 s left), i9 5");
    }
}
