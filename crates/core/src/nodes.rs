use crate::{Id, PressureReadings};
use serde::{Deserialize, Serialize};

pub const API_NODES: u32 = 24;
pub const API_NODE_PLACEMENT: u32 = 25;
pub const API_NODE_CONTROL: u32 = 26;
pub const API_NODE_SPREAD: u32 = 32;
pub const API_NODE_LOST: u32 = 27;
pub const API_NODE_FORGET: u32 = 28;
pub const API_NODE_UPDATE: u32 = 28;
pub const API_NODE_DISKS: u32 = 31;

pub const CAP_PROXY: &str = "node-proxy";
pub const CAP_UPDATE: &str = "update";

pub fn caps() -> Vec<String> {
    vec![CAP_PROXY.to_string(), CAP_UPDATE.to_string()]
}

pub const HOST_CAPS: [&str; 11] = ["gpu", "gpu_run", "cuda_tools", "android", "mac_ssh", "win_ssh", "data_disk", "core_disk", "fonts", "display_tools", "gh_auth"];

pub fn host_cap(cap: &str) -> bool {
    HOST_CAPS.contains(&cap) || cap.starts_with("ram_gb:")
}

pub fn outdated_line(name: &str, version: &str, caps: &[String]) -> String {
    if caps.iter().any(|c| c == CAP_PROXY) {
        return String::new();
    }
    let how = if caps.iter().any(|c| c == CAP_UPDATE) { "update it with `agentbench nodes update`" } else { "update it by hand, it cannot update itself" };
    format!("node {name} is on {version} without {CAP_PROXY}, {how}")
}

pub const MISSED_READINGS: u32 = 3;

pub const LINK_PATH: &str = "/api/nodes/link";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Node {
    #[serde(default)]
    pub id: Id,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_seen: i64,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub api_version: u32,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub drained: bool,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub lost: bool,
    #[serde(default)]
    pub readings: Option<PressureReadings>,
    #[serde(default)]
    pub state: crate::PressureState,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub sessions: u32,
    #[serde(default)]
    pub disk_free: u64,
    #[serde(default)]
    pub disks: Vec<DiskRow>,
    #[serde(default)]
    pub gpus: Vec<String>,
    #[serde(default)]
    pub held: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub caps: Vec<String>,
    #[serde(default)]
    pub caps_missing: Vec<String>,
    #[serde(default)]
    pub outdated: String,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub cap: u32,
    #[serde(default)]
    pub last_placed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskRow {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub free: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeHost {
    #[serde(default)]
    pub id: Id,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub state: crate::PressureState,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub mem_available: Option<u64>,
    #[serde(default)]
    pub largest_worker: Option<u64>,
    #[serde(default)]
    pub workers: u32,
    #[serde(default)]
    pub cap: u32,
    #[serde(default)]
    pub last_placed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NewNodeLink {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeLinkMade {
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeForgotten {
    #[serde(default)]
    pub id: Id,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub placements_removed: u32,
    #[serde(default)]
    pub orphans_removed: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    #[serde(default)]
    pub cores: u32,
    #[serde(default)]
    pub mem_total: u64,
    #[serde(default)]
    pub disk_free: u64,
    #[serde(default)]
    pub sessions: u32,
    #[serde(default)]
    pub gpus: Vec<String>,
    #[serde(default)]
    pub held: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Wire {
    Hello {
        #[serde(default)]
        node_id: Id,
        #[serde(default)]
        token: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        version: String,
        #[serde(default)]
        api_version: u32,
        #[serde(default)]
        os: String,
        #[serde(default)]
        arch: String,
        #[serde(default)]
        capacity: Capacity,
        #[serde(default)]
        caps: Vec<String>,
    },
    Welcome {
        #[serde(default)]
        node_id: Id,
        #[serde(default)]
        secret: String,
        #[serde(default)]
        primary_version: String,
        #[serde(default)]
        drain_secs: u64,
    },
    Refused {
        #[serde(default)]
        reason: String,
    },
    Readings {
        #[serde(default)]
        readings: PressureReadings,
        #[serde(default)]
        sessions: u32,
        #[serde(default)]
        disks: Vec<DiskRow>,
        #[serde(default)]
        caps: Vec<String>,
    },
    Live {
        #[serde(default)]
        sessions: Vec<String>,
    },
    Ping {
        #[serde(default)]
        id: u64,
    },
    Pong {
        #[serde(default)]
        id: u64,
    },
    Drain {},
    Call {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        session: String,
        #[serde(default)]
        root: String,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        args: serde_json::Value,
        #[serde(default)]
        env: Vec<(String, String)>,
        #[serde(default)]
        deadline_ms: u64,
    },
    Chunk {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        kind: String,
    },
    Done {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        text: String,
        #[serde(default)]
        parts: Vec<serde_json::Value>,
        #[serde(default)]
        spans: Vec<Span>,
    },
    Cancel {
        #[serde(default)]
        id: u64,
    },
    Sync {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        version: String,
    },
    Synced {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        version: String,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        reason: String,
    },
    JobEvent {
        #[serde(default)]
        session: String,
        #[serde(default)]
        handle: String,
        #[serde(default)]
        exit: Option<i32>,
        #[serde(default)]
        running: bool,
        #[serde(default)]
        command: String,
        #[serde(default)]
        seconds: u64,
        #[serde(default)]
        dropped: usize,
        #[serde(default)]
        text: String,
    },
    Git {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        root: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        raw: bool,
    },
    Inventory {
        #[serde(default)]
        calls: Vec<CallRow>,
        #[serde(default)]
        jobs: Vec<JobRow>,
        #[serde(default)]
        worktrees: Vec<TreeRow>,
    },
    Reattach {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        seen: u64,
    },
    Proxy {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        session: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: String,
    },
    ProxyDone {
        #[serde(default)]
        id: u64,
        #[serde(default)]
        exit: i32,
        #[serde(default)]
        err: String,
    },
    Update {
        #[serde(default)]
        sha256: String,
        #[serde(default)]
        version: String,
        #[serde(default)]
        os: String,
        #[serde(default)]
        arch: String,
    },
    Updated {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        reason: String,
    },
    Bye {
        #[serde(default)]
        reason: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CallRow {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub running: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobRow {
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub running: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeRow {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub head: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    #[serde(default)]
    pub part: usize,
    #[serde(default)]
    pub len: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub head: Wire,
    pub tail: Vec<u8>,
}

impl Frame {
    pub fn new(head: Wire) -> Frame {
        Frame { head, tail: Vec::new() }
    }

    pub fn with_tail(head: Wire, tail: Vec<u8>) -> Frame {
        Frame { head, tail }
    }
}

pub const MAX_FRAME: usize = 256 * 1024 * 1024;

pub fn encode(head: &Wire, tail: &[u8]) -> Vec<u8> {
    let json = serde_json::to_vec(head).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + json.len() + tail.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(tail);
    out
}

pub fn decode(bytes: &[u8]) -> Result<Frame, String> {
    let len = bytes.get(..4).ok_or("a frame shorter than its length prefix")?;
    let len = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
    let json = bytes.get(4..4 + len).ok_or("a frame shorter than its header")?;
    let head = serde_json::from_slice(json).map_err(|e| format!("bad frame header: {e}"))?;
    Ok(Frame { head, tail: bytes[4 + len..].to_vec() })
}

pub fn version_refusal(node: &str, primary: &str) -> String {
    format!("node is {node}, primary is {primary}; update the node")
}

pub const SESSION_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/issues"),
    ("POST", "/api/issues"),
    ("GET", "/api/issues/{id}"),
    ("PATCH", "/api/issues/{id}"),
    ("GET", "/api/issues/{id}/comments"),
    ("POST", "/api/issues/{id}/comments"),
    ("GET", "/api/issues/{id}/deps"),
    ("GET", "/api/sessions"),
    ("GET", "/api/sessions/{id}"),
    ("PATCH", "/api/sessions/{id}"),
    ("GET", "/api/projects"),
    ("GET", "/api/projects/{id}/notes"),
    ("GET", "/api/projects/{id}/worktrees"),
];

pub fn route_matches(pattern: &str, path: &str) -> bool {
    let (p, q): (Vec<&str>, Vec<&str>) = (pattern.split('/').collect(), path.trim_end_matches('/').split('/').collect());
    p.len() == q.len() && p.iter().zip(&q).all(|(a, b)| *a == "{id}" && !b.is_empty() || a == b)
}

pub fn session_may(method: &str, path: &str) -> bool {
    SESSION_ROUTES.iter().any(|(m, p)| m.eq_ignore_ascii_case(method) && route_matches(p, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_reaches_the_issue_routes_and_nothing_else() {
        assert!(session_may("POST", "/api/issues"));
        assert!(session_may("PATCH", "/api/issues/12"));
        assert!(session_may("POST", "/api/issues/12/comments"));
        assert!(!session_may("DELETE", "/api/issues/12"));
        assert!(!session_may("PATCH", "/api/autopilot"));
        assert!(!session_may("PUT", "/api/settings/model"));
        assert!(!session_may("GET", "/api/nodes"));
        assert!(!session_may("POST", "/api/server/restart"));
    }

    #[test]
    fn a_session_token_reaches_the_session_model_patch_and_nothing_else_of_the_session() {
        assert!(session_may("PATCH", "/api/sessions/12"));
        assert!(!session_may("DELETE", "/api/sessions/12"));
        assert!(!session_may("PUT", "/api/sessions/12/cap"));
        assert!(!session_may("POST", "/api/sessions/12/answer"));
        assert!(!session_may("POST", "/api/sessions/12/terminal"));
        assert!(!session_may("POST", "/api/sessions/12/release"));
        assert!(!session_may("PATCH", "/api/sessions"));
    }

    #[test]
    fn a_session_from_an_older_server_reads_as_not_lost_and_a_lost_one_round_trips() {
        let old = include_str!("../tests/fixtures/api/v26/sessions.json");
        let list: Vec<crate::Session> = serde_json::from_str(old).unwrap();
        let s = list.into_iter().next().unwrap();
        assert!(!s.node_lost);
        let lost = crate::Session { node_lost: true, ..s };
        let back: crate::Session = serde_json::from_str(&serde_json::to_string(&lost).unwrap()).unwrap();
        assert!(back.node_lost);
    }

    #[test]
    fn an_unknown_frame_type_decodes_as_unknown() {
        let w: Wire = serde_json::from_str(r#"{"type":"future_thing","x":1}"#).unwrap();
        assert_eq!(w, Wire::Unknown);
    }

    #[test]
    fn a_node_without_the_proxy_capability_reads_as_outdated() {
        let old = outdated_line("i9", "0.11.0", &[]);
        assert_eq!(old, "node i9 is on 0.11.0 without node-proxy, update it by hand, it cannot update itself");
        assert!(outdated_line("i9", "0.11.0", &[CAP_UPDATE.to_string()]).contains("nodes update"));
        assert_eq!(outdated_line("i9", "0.11.0", &caps()), "");
        let hello: Wire = serde_json::from_str(r#"{"type":"hello","name":"i9"}"#).unwrap();
        assert!(matches!(hello, Wire::Hello { caps, .. } if caps.is_empty()));
    }

    #[test]
    fn the_version_line_names_both_versions() {
        let l = version_refusal("0.12.0", "0.11.0");
        assert!(l.contains("0.12.0") && l.contains("0.11.0"));
    }
}
