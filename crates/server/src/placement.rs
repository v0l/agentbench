use agentbench_core::{Id, PressureState};

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub node: Option<Id>,
    pub name: String,
    pub os: String,
    pub gpu: bool,
    pub online: bool,
    pub barred: bool,
    pub state: PressureState,
    pub reason: String,
    pub mem_available: Option<u64>,
    pub largest_worker: Option<u64>,
    pub running: u32,
    pub cap: u32,
    pub has_clone: bool,
    pub outdated: String,
}

impl Candidate {
    pub fn headroom(&self) -> u64 {
        self.mem_available.unwrap_or(0).saturating_sub(self.largest_worker.unwrap_or(0))
    }

    pub fn refusal(&self) -> Option<String> {
        if !self.online {
            return Some("offline".into());
        }
        if self.barred {
            return Some("excluded in settings".into());
        }
        if self.state != PressureState::Ok {
            let why = if self.reason.is_empty() { String::new() } else { format!(": {}", self.reason) };
            return Some(format!("{}{why}", self.state.as_str()));
        }
        if self.running >= self.cap {
            return Some(format!("at its cap, {} of {}", self.running, self.cap));
        }
        match (self.mem_available, self.node) {
            (None, Some(_)) => return Some("no readings yet".into()),
            (Some(m), _) if self.largest_worker.is_some_and(|w| m <= w) => {
                return Some("available memory is under its largest worker's resident size".to_string());
            }
            _ => {}
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Need {
    Gpu,
    Mac,
    Windows,
    Node(String),
    Proxy,
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).filter(|w| !w.is_empty())
}

pub fn needs_proxy(text: &str, commands: &[String], aliases: &[String]) -> bool {
    words(text).any(|w| commands.iter().chain(aliases).any(|n| n.eq_ignore_ascii_case(w)))
}

pub fn ssh_aliases(config: &str) -> Vec<String> {
    config
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let head = l.get(..5).filter(|h| h.eq_ignore_ascii_case("host "))?;
            Some(&l[head.len()..])
        })
        .flat_map(|names| names.split_whitespace())
        .filter(|n| !n.contains(['*', '?', '!']))
        .map(str::to_string)
        .collect()
}

fn need_of(label: &str) -> Option<Need> {
    let l = label.trim();
    let lower = l.to_ascii_lowercase();
    let rest = lower.strip_prefix("needs:").map(str::trim).unwrap_or(&lower);
    match rest {
        "gpu" if lower.starts_with("needs:") => Some(Need::Gpu),
        "mac" if lower.starts_with("needs:") => Some(Need::Mac),
        "windows" if lower.starts_with("needs:") => Some(Need::Windows),
        _ => {
            let at = if lower.starts_with("needs:") { "needs:".len() } else { 0 };
            let tail = l[at..].trim();
            let (key, value) = tail.split_once(':')?;
            (key.trim().eq_ignore_ascii_case("node") && !value.trim().is_empty()).then(|| Need::Node(value.trim().to_string()))
        }
    }
}

pub fn needs_of<'a>(labels: impl IntoIterator<Item = &'a String>) -> Vec<Need> {
    let mut out: Vec<Need> = Vec::new();
    for n in labels.into_iter().filter_map(|l| need_of(l)) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn meets(c: &Candidate, need: &Need) -> bool {
    match need {
        Need::Gpu => c.gpu,
        Need::Mac => c.os.eq_ignore_ascii_case("macos"),
        Need::Windows => c.os.eq_ignore_ascii_case("windows"),
        Need::Node(name) => c.node.is_some() && c.name.eq_ignore_ascii_case(name),
        Need::Proxy => c.outdated.is_empty(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Primary,
    Node(Id),
    Pinned(String),
    Nowhere(String),
}

pub fn place(candidates: &[Candidate], needs: &[Need]) -> Outcome {
    if let Some(Need::Node(name)) = needs.iter().find(|n| matches!(n, Need::Node(_))) {
        let pinned = candidates.iter().find(|c| c.node.is_some() && c.name.eq_ignore_ascii_case(name));
        match pinned {
            None => return Outcome::Pinned(format!("pinned to node {name}, which is not linked; nothing was started on another host")),
            Some(c) if !c.online || c.barred => {
                let why = c.refusal().unwrap_or_default();
                return Outcome::Pinned(format!("pinned to node {name}, which is {why}; nothing was started on another host"));
            }
            Some(_) => {}
        }
    }
    let fits: Vec<&Candidate> = candidates.iter().filter(|c| needs.iter().all(|n| meets(c, n))).collect();
    if fits.is_empty() {
        if needs.contains(&Need::Proxy) {
            let old: Vec<String> = candidates.iter().filter(|c| !c.outdated.is_empty()).map(|c| c.outdated.clone()).collect();
            if !old.is_empty() {
                return Outcome::Nowhere(format!("it needs the command proxy ({})", old.join("; ")));
            }
        }
        return Outcome::Nowhere("no host has what it needs".into());
    }
    let best = fits
        .iter()
        .filter(|c| c.refusal().is_none())
        .max_by_key(|c| (c.headroom(), c.has_clone, c.node.is_none(), std::cmp::Reverse(c.node.unwrap_or(0))));
    match best {
        Some(c) => c.node.map_or(Outcome::Primary, Outcome::Node),
        None => {
            let why: Vec<String> = fits.iter().map(|c| format!("{}: {}", c.name, c.refusal().unwrap_or_default())).collect();
            Outcome::Nowhere(format!("no host can take a worker now ({})", why.join("; ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn host(name: &str, node: Option<Id>, available_gib: u64, largest_gib: u64) -> Candidate {
        Candidate {
            node,
            name: name.into(),
            os: "linux".into(),
            gpu: false,
            online: true,
            barred: false,
            state: PressureState::Ok,
            reason: String::new(),
            mem_available: Some(available_gib * GIB),
            largest_worker: (largest_gib > 0).then_some(largest_gib * GIB),
            running: 0,
            cap: 4,
            has_clone: false,
            outdated: String::new(),
        }
    }

    #[test]
    fn a_job_that_needs_the_proxy_is_not_placed_on_a_node_without_it() {
        let mut old = host("i9", Some(1), 60, 4);
        old.outdated = "node i9 is on 0.11.0 without node-proxy, update it".into();
        let needs = [Need::Proxy];
        match place(&[old.clone()], &needs) {
            Outcome::Nowhere(why) => assert!(why.contains("node i9 is on 0.11.0 without node-proxy"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(place(&[old.clone(), host("primary", None, 10, 4)], &needs), Outcome::Primary);
        assert_eq!(place(&[old], &[]), Outcome::Node(1));
    }

    #[test]
    fn the_proxy_is_needed_by_a_command_or_a_ssh_host_alias_in_the_text() {
        let commands: Vec<String> = ["gh", "ssh", "kubectl"].map(String::from).to_vec();
        let aliases = ssh_aliases("Host mac winamd\n  HostName 1.2.3.4\nHost *\n  User x\nhost spark\n");
        assert_eq!(aliases, ["mac", "winamd", "spark"]);
        assert!(needs_proxy("measure on ssh mac and winamd", &commands, &aliases));
        assert!(needs_proxy("run kubectl get pods", &commands, &aliases));
        assert!(needs_proxy("copy it to winamd:/tmp", &commands, &aliases));
        assert!(!needs_proxy("refactor the parser, no hosts involved", &commands, &aliases));
        assert!(!needs_proxy("a ghost in the shell", &commands, &aliases));
    }

    #[test]
    fn a_node_in_pressure_is_skipped() {
        let mut busy = host("busy", Some(1), 60, 4);
        busy.state = PressureState::Pressure;
        busy.reason = "io stall 22 percent".into();
        let calm = host("calm", Some(2), 20, 4);
        assert_eq!(place(&[host("primary", None, 10, 4), busy, calm], &[]), Outcome::Node(2));
    }

    #[test]
    fn a_node_with_less_memory_than_its_largest_worker_is_skipped() {
        let tight = host("tight", Some(1), 5, 6);
        let roomy = host("roomy", Some(2), 12, 4);
        assert_eq!(place(&[tight, roomy], &[]), Outcome::Node(2));
    }

    #[test]
    fn the_primary_is_chosen_when_no_node_qualifies_and_it_does() {
        let mut off = host("off", Some(1), 50, 4);
        off.online = false;
        let tight = host("tight", Some(2), 3, 6);
        assert_eq!(place(&[host("primary", None, 30, 8), off, tight], &[]), Outcome::Primary);
    }

    #[test]
    fn nothing_is_placed_when_the_primary_does_not_qualify_either() {
        let mut p = host("primary", None, 30, 8);
        p.state = PressureState::Critical;
        match place(&[p, host("tight", Some(2), 3, 6)], &[]) {
            Outcome::Nowhere(why) => {
                assert!(why.contains("primary: critical") && why.contains("tight: available memory is under"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_most_memory_beyond_the_largest_worker_wins() {
        let a = host("a", Some(1), 40, 30);
        let b = host("b", Some(2), 20, 4);
        assert_eq!(place(&[a, b], &[]), Outcome::Node(2));
    }

    #[test]
    fn a_tie_goes_to_the_node_that_already_holds_a_clone() {
        let a = host("a", Some(1), 20, 4);
        let mut b = host("b", Some(2), 20, 4);
        b.has_clone = true;
        assert_eq!(place(&[a, b], &[]), Outcome::Node(2));
    }

    #[test]
    fn a_node_at_its_cap_is_skipped() {
        let mut full = host("full", Some(1), 60, 4);
        full.running = 4;
        assert_eq!(place(&[full, host("primary", None, 10, 4)], &[]), Outcome::Primary);
    }

    #[test]
    fn needs_gpu_never_lands_on_a_node_without_one() {
        let plain = host("plain", Some(1), 60, 4);
        let mut gpu = host("gpu", Some(2), 10, 4);
        gpu.gpu = true;
        let needs = needs_of(&["needs:gpu".to_string()]);
        assert_eq!(place(&[plain.clone(), gpu], &needs), Outcome::Node(2));
        assert!(matches!(place(&[plain, host("primary", None, 30, 4)], &needs), Outcome::Nowhere(_)));
    }

    #[test]
    fn needs_mac_and_windows_follow_the_os() {
        let mut mac = host("mac", Some(1), 10, 0);
        mac.os = "macos".into();
        let mut win = host("win", Some(2), 10, 0);
        win.os = "windows".into();
        let all = [host("primary", None, 90, 0), mac, win];
        assert_eq!(place(&all, &needs_of(&["needs:mac".to_string()])), Outcome::Node(1));
        assert_eq!(place(&all, &needs_of(&["needs:windows".to_string()])), Outcome::Node(2));
    }

    #[test]
    fn a_pinned_node_that_is_offline_starts_nothing_elsewhere() {
        let mut off = host("builder", Some(1), 50, 4);
        off.online = false;
        let needs = needs_of(&["node:builder".to_string()]);
        match place(&[host("primary", None, 90, 0), off], &needs) {
            Outcome::Pinned(note) => assert!(note.contains("builder") && note.contains("offline") && note.contains("nothing was started on another host"), "{note}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_pinned_node_that_is_not_linked_is_a_clear_note() {
        let needs = needs_of(&["needs:node:ghost".to_string()]);
        assert!(matches!(place(&[host("primary", None, 90, 0)], &needs), Outcome::Pinned(n) if n.contains("not linked")));
    }

    #[test]
    fn a_pinned_node_in_pressure_waits_instead_of_falling_back() {
        let mut busy = host("builder", Some(1), 50, 4);
        busy.state = PressureState::Pressure;
        let needs = needs_of(&["node:builder".to_string()]);
        assert!(matches!(place(&[host("primary", None, 90, 0), busy], &needs), Outcome::Nowhere(_)));
    }

    #[test]
    fn labels_that_are_not_needs_are_ignored() {
        let labels: Vec<String> = ["bug", "model:high", "gpu", "needs:Gpu", "node:a", "node:a"].iter().map(|s| s.to_string()).collect();
        assert_eq!(needs_of(&labels), vec![Need::Gpu, Need::Node("a".into())]);
    }
}
