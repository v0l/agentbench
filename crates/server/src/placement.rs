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
    pub caps: Vec<String>,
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
        let why = if self.reason.is_empty() { String::new() } else { format!(": {}", self.reason) };
        match self.state {
            PressureState::Ok => {}
            PressureState::Pressure => {
                if self.running >= self.cap {
                    return Some(format!("at its pressure cap, {} of {}{why}", self.running, self.cap));
                }
            }
            state => return Some(format!("{}{why}", state.as_str())),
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
    Cap(String),
}

impl Need {
    fn word(&self) -> String {
        match self {
            Need::Gpu => crate::gpu::ANY.into(),
            Need::Mac => "mac".into(),
            Need::Windows => "windows".into(),
            Need::Node(name) => format!("node {name}"),
            Need::Cap(cap) => cap.clone(),
        }
    }
}

fn need_of(label: &str) -> Option<Need> {
    let l = label.trim();
    let lower = l.to_ascii_lowercase();
    let rest = lower.strip_prefix("needs:").map(str::trim).unwrap_or(&lower);
    if lower.starts_with("needs:")
        && let Some(cap) = agentbench_core::nodes::gpu_need(rest).filter(|c| *c != crate::gpu::ANY)
    {
        return Some(Need::Cap(cap.to_string()));
    }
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
        Need::Cap(cap) => c.caps.iter().any(|h| h == cap),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Primary,
    Node(Id),
    Pinned(String),
    Nowhere(String),
}

fn by_load(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    (a.running as u64 * b.cap as u64).cmp(&(b.running as u64 * a.cap as u64))
}

fn after_last(c: &Candidate, last: Option<Id>) -> (bool, Id) {
    let key = c.node.unwrap_or(0);
    (last.is_some_and(|l| key <= l), key)
}

fn unmet(candidates: &[Candidate], needs: &[Need]) -> Option<String> {
    let lacking: Vec<&str> = needs
        .iter()
        .filter_map(|n| match n {
            Need::Cap(cap) if !candidates.iter().any(|c| meets(c, n)) => Some(cap.as_str()),
            Need::Gpu if !candidates.iter().any(|c| meets(c, n)) => Some(crate::gpu::ANY),
            _ => None,
        })
        .fold(Vec::new(), |mut all, cap| {
            if !all.contains(&cap) {
                all.push(cap);
            }
            all
        });
    (!lacking.is_empty()).then(|| format!("needs {}: no host has it", lacking.join(", ")))
}

fn apart(candidates: &[Candidate], needs: &[Need]) -> String {
    let each: Vec<String> = candidates
        .iter()
        .map(|c| {
            let mut lacks: Vec<String> = Vec::new();
            for word in needs.iter().filter(|n| !meets(c, n)).map(Need::word) {
                if !lacks.contains(&word) {
                    lacks.push(word);
                }
            }
            format!("{} lacks {}", c.name, lacks.join(", "))
        })
        .collect();
    if each.is_empty() { "no host has what it needs".into() } else { format!("no host has what it needs ({})", each.join("; ")) }
}

pub fn caps_chip(needs: &[Need]) -> String {
    let caps: Vec<&str> = needs.iter().filter_map(|n| if let Need::Cap(c) = n { Some(c.as_str()) } else { None }).collect();
    format!("waiting for a host with {}", caps.join(", "))
}

pub fn place(candidates: &[Candidate], needs: &[Need], last: Option<Id>) -> Outcome {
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
        return Outcome::Nowhere(unmet(candidates, needs).unwrap_or_else(|| apart(candidates, needs)));
    }
    let best = fits
        .iter()
        .filter(|c| c.refusal().is_none())
        .min_by(|a, b| by_load(a, b).then_with(|| after_last(a, last).cmp(&after_last(b, last))));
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
            caps: Vec::new(),
        }
    }

    #[test]
    fn every_gpu_need_lands_only_on_a_host_with_that_kind() {
        use crate::gpu::{Gpu, Vendor};
        let cards = [(Vendor::Nvidia, true), (Vendor::Nvidia, false), (Vendor::Amd, true), (Vendor::Intel, true), (Vendor::Apple, true), (Vendor::Other, true)];
        let kinds: [(&str, Option<(Vendor, bool)>); 8] = [
            ("needs:gpu", None),
            ("needs:render", None),
            ("needs:cuda", Some((Vendor::Nvidia, true))),
            ("needs:nvidia", Some((Vendor::Nvidia, true))),
            ("needs:gpu:amd", Some((Vendor::Amd, true))),
            ("needs:amd", Some((Vendor::Amd, true))),
            ("needs:intel", Some((Vendor::Intel, true))),
            ("needs:apple", Some((Vendor::Apple, true))),
        ];
        for mask in 0..1u32 << cards.len() {
            let gpus: Vec<Gpu> = cards.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, (vendor, driver))| Gpu { vendor: *vendor, name: "card".into(), driver: *driver }).collect();
            let mut h = host("box", Some(2), 30, 4);
            h.gpu = !gpus.is_empty();
            h.caps = crate::gpu::caps(&gpus);
            h.caps.push("gpu_run".into());
            for (label, kind) in kinds {
                let fits = match kind {
                    None => !gpus.is_empty(),
                    Some((v, d)) => gpus.iter().any(|g| g.vendor == v && g.driver == d),
                };
                let labels = vec![label.to_string()];
                let derived = crate::needs::derive("x", "", &labels, "p", None);
                let mut needs = needs_of(&labels);
                needs.extend(derived.into_iter().map(Need::Cap));
                match place(std::slice::from_ref(&h), &needs, None) {
                    Outcome::Node(2) => assert!(fits, "{label} on {gpus:?}"),
                    Outcome::Nowhere(why) => {
                        let named = agentbench_core::nodes::gpu_need(label.trim_start_matches("needs:")).unwrap();
                        assert!(!fits && why == format!("needs {named}: no host has it"), "{label} on {gpus:?}: {why}");
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
    }

    fn with_caps(mut h: Candidate, caps: &[&str]) -> Candidate {
        h.caps = caps.iter().map(|c| c.to_string()).collect();
        h
    }

    fn cap(name: &str) -> Need {
        Need::Cap(name.into())
    }

    #[test]
    fn a_node_that_reports_no_caps_gets_only_jobs_that_need_nothing() {
        let old = host("i9", Some(1), 60, 4);
        let all = [old.clone(), with_caps(host("primary", None, 30, 4), &["fonts"])];
        assert_eq!(place(&all, &[cap("fonts")], None), Outcome::Primary);
        assert_eq!(place(&all, &[cap("fonts")], Some(0)), Outcome::Primary);
        assert_eq!(place(&[old.clone(), host("primary", None, 30, 4)], &[], Some(0)), Outcome::Node(1));
        assert!(matches!(place(&[old], &[cap("gpu")], None), Outcome::Nowhere(_)));
    }

    #[test]
    fn a_cap_need_lands_only_on_a_host_that_reports_it() {
        let primary = with_caps(host("primary", None, 30, 4), &["gpu", "fonts"]);
        let i9 = with_caps(host("i9", Some(1), 60, 4), &["fonts"]);
        let all = [i9.clone(), primary.clone()];
        assert_eq!(place(&all, &[cap("gpu")], None), Outcome::Primary);
        assert_eq!(place(&all, &[cap("gpu"), cap("fonts")], None), Outcome::Primary);
        assert_eq!(place(&[i9, primary], &[cap("fonts")], Some(0)), Outcome::Node(1));
    }

    #[test]
    fn a_need_no_host_has_says_which_cap_is_missing() {
        let all = [with_caps(host("primary", None, 30, 4), &["fonts"]), host("i9", Some(1), 60, 4)];
        match place(&all, &[cap("fonts"), cap("android")], None) {
            Outcome::Nowhere(why) => assert_eq!(why, "needs android: no host has it"),
            other => panic!("{other:?}"),
        }
        assert_eq!(caps_chip(&[cap("android"), cap("gpu")]), "waiting for a host with android, gpu");
    }

    #[test]
    fn a_host_with_the_cap_that_is_busy_waits_instead_of_falling_to_one_without() {
        let mut gpu = with_caps(host("primary", None, 30, 4), &["gpu"]);
        gpu.running = 4;
        let all = [gpu, host("i9", Some(1), 60, 4)];
        assert!(matches!(place(&all, &[cap("gpu")], None), Outcome::Nowhere(w) if w.contains("at its cap")));
    }

    #[test]
    fn a_node_in_pressure_at_its_pressure_cap_is_skipped() {
        let mut busy = host("busy", Some(1), 60, 4);
        busy.state = PressureState::Pressure;
        busy.cap = 2;
        busy.running = 2;
        busy.reason = "disk nvme0n1 busy 90 percent".into();
        let calm = host("calm", Some(2), 20, 4);
        assert_eq!(place(&[host("primary", None, 10, 4), busy.clone(), calm.clone()], &[], None), Outcome::Primary);
        assert_eq!(place(&[host("primary", None, 10, 4), busy, calm], &[], Some(0)), Outcome::Node(2));
    }

    fn pressured(running: u32, cap: u32, reason: &str) -> Candidate {
        let mut p = host("primary", None, 30, 4);
        p.state = PressureState::Pressure;
        p.running = running;
        p.cap = cap;
        p.reason = reason.into();
        p
    }

    #[test]
    fn pressure_with_zero_workers_running_admits_a_start() {
        let p = pressured(0, 1, "io busy 90 percent, transmission-da, not caused by workers");
        assert_eq!(p.refusal(), None);
        assert_eq!(place(&[p], &[], None), Outcome::Primary);
    }

    #[test]
    fn pressure_with_room_under_the_pressure_cap_admits_a_start() {
        assert_eq!(pressured(1, 4, "disk busy").refusal(), None);
    }

    #[test]
    fn pressure_at_the_pressure_cap_refuses_with_the_cap_text_and_the_cause() {
        let why = pressured(3, 3, "disk nvme0n1 busy 90 percent (our sessions)").refusal().unwrap();
        assert!(why.starts_with("at its pressure cap, 3 of 3") && why.contains("our sessions"), "{why}");
    }

    #[test]
    fn the_refusal_for_foreign_pressure_says_not_caused_by_workers() {
        let why = pressured(3, 3, "disk nvme0n1 busy 90 percent (transmission-da, not caused by workers)").refusal().unwrap();
        assert!(why.contains("not caused by workers"), "{why}");
    }

    #[test]
    fn critical_refuses_every_start_even_with_nothing_running() {
        let mut p = pressured(0, 0, "critical memory: 2.0 GB available");
        p.state = PressureState::Critical;
        assert!(p.refusal().unwrap().starts_with("critical"));
        assert!(matches!(place(&[p], &[], None), Outcome::Nowhere(_)));
    }

    #[test]
    fn a_node_with_less_memory_than_its_largest_worker_is_skipped() {
        let tight = host("tight", Some(1), 5, 6);
        let roomy = host("roomy", Some(2), 12, 4);
        assert_eq!(place(&[tight, roomy], &[], None), Outcome::Node(2));
    }

    #[test]
    fn the_primary_is_chosen_when_no_node_qualifies_and_it_does() {
        let mut off = host("off", Some(1), 50, 4);
        off.online = false;
        let tight = host("tight", Some(2), 3, 6);
        assert_eq!(place(&[host("primary", None, 30, 8), off, tight], &[], None), Outcome::Primary);
    }

    #[test]
    fn nothing_is_placed_when_the_primary_does_not_qualify_either() {
        let mut p = host("primary", None, 30, 8);
        p.state = PressureState::Critical;
        match place(&[p, host("tight", Some(2), 3, 6)], &[], None) {
            Outcome::Nowhere(why) => {
                assert!(why.contains("primary: critical") && why.contains("tight: available memory is under"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }

    fn spread(hosts: &mut [Candidate], needs: &[Need], times: usize) -> Vec<Id> {
        let mut last = None;
        let mut order = Vec::new();
        for _ in 0..times {
            let at = match place(hosts, needs, last) {
                Outcome::Primary => 0,
                Outcome::Node(n) => n,
                other => panic!("{other:?}"),
            };
            hosts.iter_mut().find(|h| h.node.unwrap_or(0) == at).unwrap().running += 1;
            last = Some(at);
            order.push(at);
        }
        order
    }

    #[test]
    fn two_equal_idle_hosts_alternate_over_six_placements() {
        let mut hosts = [host("primary", None, 30, 4), host("node", Some(1), 30, 4)];
        for h in hosts.iter_mut() {
            h.cap = 6;
        }
        assert_eq!(spread(&mut hosts, &[], 6), [0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn more_free_memory_does_not_pull_every_placement() {
        let mut hosts = [host("primary", None, 10, 4), host("node", Some(1), 60, 4)];
        assert_eq!(spread(&mut hosts, &[], 4), [0, 1, 0, 1]);
    }

    #[test]
    fn the_rotation_follows_load_over_the_cap() {
        let mut small = host("primary", None, 30, 4);
        small.cap = 2;
        let mut big = host("node", Some(1), 30, 4);
        big.cap = 4;
        let mut hosts = [small, big];
        assert_eq!(spread(&mut hosts, &[], 6), [0, 1, 1, 0, 1, 1]);
    }

    #[test]
    fn a_host_at_its_cap_gets_nothing_while_the_other_takes_all() {
        let mut full = host("primary", None, 30, 4);
        full.running = 4;
        let mut hosts = [full, host("node", Some(1), 30, 4)];
        assert_eq!(spread(&mut hosts, &[], 3), [1, 1, 1]);
    }

    #[test]
    fn a_gpu_need_always_lands_on_the_gpu_host() {
        let mut gpu = host("gpu", Some(2), 30, 4);
        gpu.gpu = true;
        let mut hosts = [host("primary", None, 30, 4), host("plain", Some(1), 30, 4), gpu];
        assert_eq!(spread(&mut hosts, &[Need::Gpu], 3), [2, 2, 2]);
    }

    #[test]
    fn a_pinned_node_stays_pinned_while_others_are_idle() {
        let mut hosts = [host("primary", None, 30, 4), host("builder", Some(1), 30, 4)];
        assert_eq!(spread(&mut hosts, &[Need::Node("builder".into())], 3), [1, 1, 1]);
    }

    #[test]
    fn a_refused_host_is_skipped_and_the_rotation_goes_on_from_the_next() {
        let mut down = host("b", Some(2), 30, 4);
        down.online = false;
        let hosts = [host("primary", None, 30, 4), host("a", Some(1), 30, 4), down, host("c", Some(3), 30, 4)];
        assert_eq!(place(&hosts, &[], Some(1)), Outcome::Node(3));
        assert_eq!(place(&hosts, &[], Some(3)), Outcome::Primary);
    }

    #[test]
    fn an_unknown_last_host_starts_the_rotation_at_the_primary() {
        let hosts = [host("primary", None, 30, 4), host("a", Some(1), 30, 4)];
        assert_eq!(place(&hosts, &[], None), Outcome::Primary);
    }

    #[test]
    fn a_node_at_its_cap_is_skipped() {
        let mut full = host("full", Some(1), 60, 4);
        full.running = 4;
        assert_eq!(place(&[full, host("primary", None, 10, 4)], &[], None), Outcome::Primary);
    }

    #[test]
    fn needs_gpu_never_lands_on_a_node_without_one() {
        let plain = host("plain", Some(1), 60, 4);
        let mut gpu = host("gpu", Some(2), 10, 4);
        gpu.gpu = true;
        let needs = needs_of(&["needs:gpu".to_string()]);
        assert_eq!(place(&[plain.clone(), gpu], &needs, None), Outcome::Node(2));
        assert!(matches!(place(&[plain, host("primary", None, 30, 4)], &needs, None), Outcome::Nowhere(_)));
    }

    #[test]
    fn needs_mac_and_windows_follow_the_os() {
        let mut mac = host("mac", Some(1), 10, 0);
        mac.os = "macos".into();
        let mut win = host("win", Some(2), 10, 0);
        win.os = "windows".into();
        let all = [host("primary", None, 90, 0), mac, win];
        assert_eq!(place(&all, &needs_of(&["needs:mac".to_string()]), None), Outcome::Node(1));
        assert_eq!(place(&all, &needs_of(&["needs:windows".to_string()]), None), Outcome::Node(2));
    }

    #[test]
    fn a_pinned_node_that_is_offline_starts_nothing_elsewhere() {
        let mut off = host("builder", Some(1), 50, 4);
        off.online = false;
        let needs = needs_of(&["node:builder".to_string()]);
        match place(&[host("primary", None, 90, 0), off], &needs, None) {
            Outcome::Pinned(note) => assert!(note.contains("builder") && note.contains("offline") && note.contains("nothing was started on another host"), "{note}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_pinned_node_that_is_not_linked_is_a_clear_note() {
        let needs = needs_of(&["needs:node:ghost".to_string()]);
        assert!(matches!(place(&[host("primary", None, 90, 0)], &needs, None), Outcome::Pinned(n) if n.contains("not linked")));
    }

    #[test]
    fn a_pinned_node_at_its_pressure_cap_waits_instead_of_falling_back() {
        let mut busy = host("builder", Some(1), 50, 4);
        busy.state = PressureState::Pressure;
        busy.cap = 1;
        busy.running = 1;
        let needs = needs_of(&["node:builder".to_string()]);
        assert!(matches!(place(&[host("primary", None, 90, 0), busy], &needs, None), Outcome::Nowhere(_)));
    }

    #[test]
    fn labels_that_are_not_needs_are_ignored() {
        let labels: Vec<String> = ["bug", "model:high", "gpu", "needs:Gpu", "node:a", "node:a"].iter().map(|s| s.to_string()).collect();
        assert_eq!(needs_of(&labels), vec![Need::Gpu, Need::Node("a".into())]);
    }
}
