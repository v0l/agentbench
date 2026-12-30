use crate::placement::{Candidate, Need, Outcome};
use crate::runner::Runner;
use crate::store::Store;
use agentbench_core::nodes::NodeHost;
use agentbench_core::{Id, PressureState};
use std::collections::HashMap;

pub const NODE_CAP: &str = "autopilot_node_cap";

pub fn node_cap(store: &Store) -> u32 {
    let global = crate::autopilot::number(store, "autopilot_cap", crate::autopilot::DEFAULT_CAP);
    crate::autopilot::number(store, NODE_CAP, global)
}

pub fn combined_cap(runner: &Runner, configured: u32, primary_cap: u32) -> u32 {
    let nodes: u32 = node_hosts(runner)
        .iter()
        .filter(|h| h.online && !matches!(h.state, PressureState::Critical | PressureState::Unknown) && !h.reason.starts_with("drained") && !excluded_node(runner, h.id))
        .map(|h| h.cap)
        .sum();
    primary_cap.saturating_add(nodes).min(configured)
}

pub fn node_host_caps(runner: &Runner) -> Vec<agentbench_core::slots::HostCap> {
    let configured = node_cap(runner.store());
    node_hosts(runner)
        .into_iter()
        .map(|h| {
            let drained = h.reason.starts_with("drained") || excluded_node(runner, h.id);
            let lost = h.reason == "node lost";
            let status = if !h.online {
                "offline"
            } else if drained {
                "drained"
            } else {
                h.state.as_str()
            };
            let counts = h.online && !drained && !matches!(h.state, PressureState::Critical | PressureState::Unknown);
            let cap = if counts { h.cap } else { 0 };
            let held = matches!(h.state, PressureState::Pressure) && counts;
            agentbench_core::slots::HostCap {
                name: h.name,
                state: h.state,
                status: status.into(),
                online: h.online,
                drained,
                cap,
                configured,
                running: h.workers,
                held_back: if held { configured.saturating_sub(cap) } else { 0 },
                held_why: if lost || drained || !h.online || h.state == PressureState::Ok { String::new() } else { h.reason },
                cooldown: String::new(),
            }
        })
        .collect()
}

fn excluded_node(runner: &Runner, id: Id) -> bool {
    let store = runner.store();
    store.nodes().unwrap_or_default().iter().any(|n| n.id == id && (n.drained || crate::link::excluded(store, &n.name)))
}

pub fn refusals(runner: &Runner, primary_state: PressureState, primary_reason: &str) -> String {
    let mut parts = vec![format!("primary {}{}", primary_state.as_str(), if primary_reason.is_empty() { String::new() } else { format!(" ({primary_reason})") })];
    for h in node_hosts(runner) {
        parts.push(format!("{} {}{}", h.name, if h.online { h.state.as_str() } else { "offline" }, if h.reason.is_empty() { String::new() } else { format!(" ({})", h.reason) }));
    }
    parts.join("; ")
}

pub(crate) fn running_by_node(runner: &Runner) -> HashMap<Id, u32> {
    let store = runner.store();
    let mut out: HashMap<Id, u32> = HashMap::new();
    for w in store.workers().unwrap_or_default() {
        if !crate::autopilot::is_active(&w.state) || !runner.is_running(w.session) {
            continue;
        }
        let node = store.session(w.session).and_then(|s| store.worktree(s.worktree_id)).map(|t| t.node).unwrap_or(0);
        *out.entry(node).or_default() += 1;
    }
    out
}

pub fn node_hosts(runner: &Runner) -> Vec<NodeHost> {
    let store = runner.store();
    let running = running_by_node(runner);
    let last = last_placed(store);
    store
        .nodes()
        .unwrap_or_default()
        .into_iter()
        .filter(|n| !n.revoked)
        .map(|n| {
            let s = runner.links.state(n.id);
            let online = s.online && !s.lost;
            let (state, reason) = if !online {
                (PressureState::Unknown, if s.lost { "node lost".to_string() } else { "offline".to_string() })
            } else if !outdated_of(runner, &n, &s).is_empty() {
                (s.pressure, outdated_of(runner, &n, &s))
            } else if n.drained {
                (s.pressure, "drained, takes no new workers".to_string())
            } else {
                (s.pressure, s.reason.clone())
            };
            NodeHost {
                id: n.id,
                name: n.name,
                online,
                state,
                reason,
                mem_available: s.readings.as_ref().and_then(|r| r.mem_available),
                largest_worker: s.largest_worker,
                workers: running.get(&n.id).copied().unwrap_or(0),
                cap: if online { s.cap } else { 0 },
                last_placed: last == Some(n.id),
            }
        })
        .collect()
}

pub fn node_list(runner: &Runner) -> Vec<agentbench_core::nodes::Node> {
    let mut nodes = runner.store().nodes().unwrap_or_default();
    let running = running_by_node(runner);
    let last = last_placed(runner.store());
    for n in nodes.iter_mut() {
        let s = runner.links.state(n.id);
        n.running = running.get(&n.id).copied().unwrap_or(0);
        n.cap = if s.online && !s.lost { s.cap } else { 0 };
        n.last_placed = last == Some(n.id);
        n.outdated = outdated_of(runner, n, &s);
        n.caps = s.caps.clone();
        n.caps_missing = missing_caps(runner.store(), n.id);
        if s.online && !s.version.is_empty() {
            n.version = s.version.clone();
        }
        n.online = s.online;
        n.lost = s.lost;
        n.readings = s.readings;
        n.gpus = s.gpus;
        n.held = s.held;
        n.sessions = s.sessions;
        n.disk_free = s.disk_free;
        n.disks = s.disks;
        n.state = s.pressure;
        n.reason = if n.revoked {
            "revoked".into()
        } else if s.lost {
            "node lost".into()
        } else if !s.online {
            "offline".into()
        } else if !n.outdated.is_empty() {
            n.outdated.clone()
        } else if n.drained {
            "drained, takes no new workers".into()
        } else {
            s.reason
        };
    }
    nodes
}

pub fn has_nodes(store: &Store) -> bool {
    store.nodes().is_ok_and(|n| n.iter().any(|n| !n.revoked))
}

pub fn candidates(runner: &Runner, project: Id, primary_cap: u32) -> Vec<Candidate> {
    let store = runner.store();
    let running = running_by_node(runner);
    let enabled = crate::pressure::enabled(store);
    let (primary_state, primary_reason, primary_mem, primary_largest) = {
        let m = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
        let state = if enabled { m.state() } else { PressureState::Ok };
        (state, m.reason().to_string(), m.readings().mem_available, m.largest_worker())
    };
    let mut out = vec![Candidate {
        node: None,
        name: "primary".into(),
        os: std::env::consts::OS.into(),
        gpu: !crate::link::gpus().is_empty(),
        online: true,
        barred: false,
        state: primary_state,
        reason: primary_reason,
        mem_available: primary_mem,
        largest_worker: primary_largest,
        running: running.get(&0).copied().unwrap_or(0),
        cap: primary_cap,
        has_clone: true,
        caps: crate::probe::system_caps(),
    }];
    let cloned: Vec<Id> = store.worktrees(Some(project)).unwrap_or_default().into_iter().filter(|w| w.node != 0).map(|w| w.node).collect();
    let hosts = node_hosts(runner);
    for n in store.nodes().unwrap_or_default().into_iter().filter(|n| !n.revoked) {
        let s = runner.links.state(n.id);
        let cap = hosts.iter().find(|h| h.id == n.id).map(|h| h.cap).unwrap_or(0);
        out.push(Candidate {
            node: Some(n.id),
            name: n.name.clone(),
            os: if s.os.is_empty() { n.os.clone() } else { s.os.clone() },
            gpu: !s.gpus.is_empty(),
            online: s.online && !s.lost,
            barred: n.drained || crate::link::excluded(store, &n.name) || crate::nodeupdate::queued(runner, &n, &s),
            state: s.pressure,
            reason: s.reason.clone(),
            mem_available: s.readings.as_ref().and_then(|r| r.mem_available),
            largest_worker: s.largest_worker,
            running: running.get(&n.id).copied().unwrap_or(0),
            cap,
            has_clone: cloned.contains(&n.id),
            caps: without_missing(&s.caps, &missing_caps(store, n.id)),
        });
    }
    out
}

pub fn outdated_of(runner: &Runner, n: &agentbench_core::nodes::Node, s: &crate::link::State) -> String {
    if !s.online {
        return String::new();
    }
    let cannot = agentbench_core::nodes::outdated_line(&n.name, &s.version, &s.caps);
    if !cannot.is_empty() {
        return cannot;
    }
    agentbench_core::nodes::stale_line(&n.name, &s.build, agentbench_core::nodes::BUILD, crate::nodeupdate::queued(runner, n, s))
}

pub fn waiting_for_host(runner: &Runner) -> Vec<agentbench_core::WaitingIssue> {
    let store = runner.store();
    let todo = store.todo_issues().unwrap_or_default();
    let needs = crate::needs::of_issues(store, &todo);
    let wanted: Vec<(Id, Vec<String>)> = todo.iter().map(|i| i.id).zip(needs).filter(|(_, c)| !c.is_empty()).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let hosts = candidates(runner, 0, 1);
    wanted
        .into_iter()
        .filter_map(|(issue_id, caps)| {
            let lacking: Vec<String> = caps.into_iter().filter(|c| !hosts.iter().any(|h| h.caps.iter().any(|x| x == c))).collect();
            (!lacking.is_empty()).then_some(agentbench_core::WaitingIssue { issue_id, caps: lacking })
        })
        .collect()
}

fn missing_cap(row: &str) -> &str {
    row.split_once(": ").map_or(row, |(cap, _)| cap)
}

fn without_missing(caps: &[String], rows: &[String]) -> Vec<String> {
    let gone = |c: &str| {
        rows.iter().map(|r| missing_cap(r)).any(|m| c == m || (m == crate::gpu::ANY && c.starts_with("gpu:")))
    };
    caps.iter().filter(|c| !gone(c)).cloned().collect()
}

pub fn missing_key(node: Id) -> String {
    format!("node_caps_missing_{node}")
}

pub fn missing_caps(store: &Store, node: Id) -> Vec<String> {
    store.setting(&missing_key(node)).ok().flatten().map(|v| v.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

pub fn record_missing(store: &Store, node: Id, cap: &str, reason: &str) {
    let mut rows: Vec<String> = missing_caps(store, node).into_iter().filter(|r| missing_cap(r) != cap).collect();
    rows.push(format!("{cap}: {}", reason.replace('\n', " ")));
    let _ = store.set_setting(&missing_key(node), &rows.join("\n"));
}

pub fn needs_for(store: &Store, issue: &agentbench_core::Issue) -> Vec<Need> {
    let project_tags = store.project(issue.project_id).map(|p| p.tags).unwrap_or_default();
    let mut needs = crate::placement::needs_of(issue.labels.iter().chain(project_tags.iter()));
    for cap in crate::needs::of_issue(store, issue) {
        let need = Need::Cap(cap);
        if !needs.contains(&need) {
            needs.push(need);
        }
    }
    needs
}

pub const LAST_PLACED: &str = "autopilot_last_placed";

pub fn last_placed(store: &Store) -> Option<Id> {
    store.setting(LAST_PLACED).ok().flatten().and_then(|v| v.trim().parse().ok())
}

pub fn record_placed(store: &Store, node: Id) {
    let _ = store.set_setting(LAST_PLACED, &node.to_string());
}

pub fn decide(store: &Store, candidates: &[Candidate], needs: &[Need]) -> Outcome {
    crate::placement::place(candidates, needs, last_placed(store))
}

pub fn choose(runner: &Runner, issue: &agentbench_core::Issue, primary_cap: u32, started_on: &HashMap<Id, u32>) -> Outcome {
    let store = runner.store();
    let needs = needs_for(store, issue);
    if !has_nodes(store) {
        return Outcome::Primary;
    }
    let mut candidates = candidates(runner, issue.project_id, primary_cap);
    candidates.retain(|c| c.node.is_none_or(|n| crate::needs::unplaceable(store, issue.id, n).is_none()));
    for c in candidates.iter_mut() {
        c.running += started_on.get(&c.node.unwrap_or(0)).copied().unwrap_or(0);
    }
    decide(store, &candidates, &needs)
}
