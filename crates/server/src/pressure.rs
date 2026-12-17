use crate::admission::{self, DiskLoad, History, Measure, Readings, Whose};
use crate::attribution::Culprits;
use crate::store::Store;
use agentbench_core::{
    AreaReading, Contributor, HostPressure, MeasureReading, PressureArea, PressureLines, PressureReadings, PressureSettings, PressureState, SessionId,
    slots::HostCap,
};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

pub use crate::admission::{Limits, gb_text, pressure_cap};

pub const SETTING: &str = "autopilot_pressure";
pub const DEVICES: &str = "autopilot_pressure_devices";
pub const INTENTIONAL: &str = "autopilot_pressure_intentional";
pub const SAMPLE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
pub const WARM_UP: std::time::Duration = std::time::Duration::from_secs(1);

pub const PAUSE_MARK: &str = "keep working on your task, builds and tests included";
pub const RESUME_TEXT: &str = "the host pressure has eased: carry on with your task, including build and test runs";

const TEN_SECONDS: i64 = 10_000;
const SIXTY_SECONDS: i64 = 60_000;

pub fn enabled(store: &Store) -> bool {
    !matches!(store.setting(SETTING).ok().flatten().map(|v| v.trim().to_lowercase()).as_deref(), Some("off" | "0" | "false" | "no"))
}

pub fn limits(store: &Store) -> Limits {
    let d = Limits::default();
    let f = |k: &str, v: f32| crate::autopilot::number(store, &format!("{SETTING}_{k}"), v);
    let secs = |k: &str, v: i64| crate::autopilot::number(store, &format!("{SETTING}_{k}"), v / 1000) * 1000;
    let alias = f("stall_pct", 0.0);
    let disk_default = if alias > 0.0 { alias } else { d.disk_pct };
    Limits {
        disk_pct: admission::clamp_line(f("disk_pct", disk_default)),
        cpu_pct: admission::clamp_line(f("cpu_pct", d.cpu_pct)),
        ram_pct: admission::clamp_line(f("ram_pct", d.ram_pct)),
        swap_full_pct: f("swap_full_pct", d.swap_full_pct),
        resident_ms: secs("resident_secs", d.resident_ms),
        hold_ms: secs("hold_secs", d.hold_ms),
        critical_hold_ms: secs("critical_hold_secs", d.critical_hold_ms),
        cooldown_ms: secs("cooldown_secs", d.cooldown_ms),
        step_ms: secs("recover_secs", d.step_ms).max(1000),
        intentional: intentional(store),
    }
}

pub fn intentional(store: &Store) -> Vec<String> {
    store
        .setting(INTENTIONAL)
        .ok()
        .flatten()
        .unwrap_or_default()
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

pub fn devices(store: &Store) -> Vec<String> {
    let set: Vec<String> = store
        .setting(DEVICES)
        .ok()
        .flatten()
        .unwrap_or_default()
        .split(',')
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect();
    if set.is_empty() { harness_paths(store) } else { set }
}

pub fn harness_paths(store: &Store) -> Vec<String> {
    let mut out = crate::host::default_devices();
    out.push(crate::target_dirs::root(store).display().to_string());
    out.push(crate::home().display().to_string());
    out.push(crate::data_dir().display().to_string());
    out.extend(store.worktrees(None).unwrap_or_default().into_iter().filter(|w| !w.missing && w.node == 0).map(|w| w.path));
    out.sort();
    out.dedup();
    out
}

pub const LSP_MAX: &str = "lsp_max_servers";
pub const LSP_IDLE: &str = "lsp_idle_stop_secs";
pub const LSP_MEMORY: &str = "lsp_memory_mb";

pub fn lsp_config(store: &Store) -> agent_core::pool::Config {
    use agent_core::pool::{Config, DEFAULT_IDLE, DEFAULT_MAX, DEFAULT_MEMORY_MB};
    let n = |k: &str, d: u64| crate::autopilot::number(store, k, d);
    let memory = n(LSP_MEMORY, DEFAULT_MEMORY_MB);
    Config {
        max: n(LSP_MAX, DEFAULT_MAX as u64).max(1) as usize,
        idle: std::time::Duration::from_secs(n(LSP_IDLE, DEFAULT_IDLE.as_secs()).max(1)),
        memory_mb: (memory > 0).then_some(memory),
        ..Config::default()
    }
}

pub fn largest_contributor(areas: &[AreaReading], session: SessionId) -> Option<&AreaReading> {
    areas.iter().filter(|a| a.state != PressureState::Ok).find(|a| a.top.first().is_some_and(|t| t.session_id == Some(session)))
}

pub fn advice_for(areas: &[AreaReading], session: SessionId) -> String {
    advice_for_with(areas, session, &[])
}

fn listed(intentional: &[String], c: &Contributor) -> bool {
    !c.is_session() && Limits { intentional: intentional.to_vec(), ..Limits::default() }.is_intentional(&c.name)
}

pub fn advice_for_with(areas: &[AreaReading], session: SessionId, intentional: &[String]) -> String {
    if let Some(a) = largest_contributor(areas, session) {
        let top = &a.top[0];
        return format!(
            "You are the largest contributor to the host {} pressure ({} {}): finish or reduce your own heavy run.",
            a.area.as_str(),
            top.value_text,
            a.of
        );
    }
    let worst = areas
        .iter()
        .filter(|a| a.state != PressureState::Ok)
        .max_by(|a, b| a.level.total_cmp(&b.level))
        .and_then(|a| Some((a, a.top.iter().find(|c| !listed(intentional, c))?)));
    match worst {
        Some((a, top)) => format!(
            "The host is busy on {} because of {} ({} {}), not you.",
            a.area.as_str(),
            top.long_label(),
            top.value_text,
            a.of
        ),
        None => String::new(),
    }
}

pub fn worst_contributor(areas: &[AreaReading]) -> Option<(&AreaReading, &Contributor)> {
    areas
        .iter()
        .filter(|a| a.state != PressureState::Ok)
        .max_by(|a, b| a.level.total_cmp(&b.level))
        .and_then(|a| Some((a, a.top.first()?)))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Changed { from: PressureState, to: PressureState, reason: String, cap: u32 },
}

fn push_window(w: &mut VecDeque<(i64, f32)>, now: i64, v: Option<f32>) {
    while w.front().is_some_and(|(at, _)| now - at > SIXTY_SECONDS) {
        w.pop_front();
    }
    if let Some(v) = v {
        w.push_back((now, v));
    }
}

fn average(w: &VecDeque<(i64, f32)>, now: i64, span: i64) -> Option<f32> {
    let v: Vec<f32> = w.iter().filter(|(at, _)| now - at < span).map(|(_, v)| *v).collect();
    (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
}

fn windows(w: &VecDeque<(i64, f32)>, now: i64) -> Option<(f32, f32)> {
    average(w, now, TEN_SECONDS).zip(average(w, now, SIXTY_SECONDS))
}

#[derive(Default)]
pub struct Monitor {
    enabled: bool,
    pub(crate) reason: String,
    since: i64,
    readings: PressureReadings,
    view: Readings,
    history: History,
    cpu: VecDeque<(i64, f32)>,
    ram: VecDeque<(i64, f32)>,
    resident: VecDeque<(i64, u64)>,
    culprits: Culprits,
    last_cap: Option<u32>,
    last_at: i64,
    pub(crate) notified: bool,
    pub(crate) messaged: HashSet<SessionId>,
    pub(crate) swallowed: HashMap<SessionId, i64>,
    intentional: String,
    intentional_said: bool,
    intentional_pending: bool,
}

pub type Shared = Arc<Mutex<Monitor>>;

impl Monitor {
    pub fn state(&self) -> PressureState {
        self.history.state
    }

    pub fn last_at(&self) -> i64 {
        self.last_at
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn readings(&self) -> &PressureReadings {
        &self.readings
    }

    pub fn disable(&mut self) {
        *self = Monitor::default();
    }

    pub fn largest_worker(&self) -> Option<u64> {
        self.resident.iter().map(|(_, v)| *v).max().filter(|v| *v > 0)
    }

    pub fn decision(&self, configured: u32, running: u32, now: i64, l: &Limits) -> admission::Decision {
        if !self.enabled {
            return admission::Decision { admit: running < configured, effective_cap: configured, reason: Default::default() };
        }
        let mut h = self.history.clone();
        h.now = now;
        admission::admission(&self.view, l, running, configured, &h)
    }

    pub fn effective_cap(&self, configured: u32, now: i64, l: &Limits) -> u32 {
        self.decision(configured, 0, now, l).effective_cap
    }

    pub fn cap(&self, configured: u32, l: &Limits) -> u32 {
        self.effective_cap(configured, self.last_at, l)
    }

    fn owners(&self, l: &Limits) -> BTreeMap<Measure, Whose> {
        use PressureArea::{Cpu, Io, Memory, Swap};
        let mut out = BTreeMap::new();
        for (area, measure) in [
            (Io, Measure::Disk),
            (Cpu, Measure::Cpu),
            (Memory, Measure::Ram),
            (Memory, Measure::CriticalMemory),
            (Swap, Measure::SwapSpace),
        ] {
            let Some(top) = self.culprits.get(area).and_then(|r| r.top.iter().find(|c| !listed(&l.intentional, c))) else { continue };
            let whose = if top.is_session() {
                Whose::Workers(top.long_label())
            } else if top.is_server() {
                Whose::Server
            } else {
                Whose::Others(top.name.clone())
            };
            out.insert(measure, whose);
        }
        out
    }

    fn intentional_share(&self, area: PressureArea, l: &Limits) -> f32 {
        self.culprits
            .get(area)
            .map(|r| r.top.iter().filter(|c| listed(&l.intentional, c)).map(|c| c.share).sum::<f32>())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
    }

    fn intentional_names(&self, area: PressureArea, l: &Limits) -> Vec<String> {
        self.culprits
            .get(area)
            .map(|r| r.top.iter().filter(|c| listed(&l.intentional, c)).map(|c| c.name.clone()).collect())
            .unwrap_or_default()
    }

    fn without_intentional(&self, raw: &Readings, l: &Limits) -> Readings {
        let mut v = raw.clone();
        let cpu = self.intentional_share(PressureArea::Cpu, l) * 100.0;
        v.cpu = raw.cpu.map(|(ten, sixty)| ((ten - cpu).max(0.0), (sixty - cpu).max(0.0)));
        let ram = 1.0 - self.intentional_share(PressureArea::Memory, l);
        v.ram = raw.ram.map(|(ten, sixty)| (ten * ram, sixty * ram));
        let io = 1.0 - self.intentional_share(PressureArea::Io, l);
        for d in &mut v.disks {
            d.busy = d.busy.map(|(ten, sixty)| (ten * io, sixty * io));
        }
        v
    }

    fn note_intentional(&mut self, raw: &Readings, l: &Limits) {
        let counted: Vec<Measure> = admission::hits(&self.view, l).iter().map(|h| h.measure).collect();
        let mut names: Vec<String> = Vec::new();
        for hit in admission::hits(raw, l).iter().filter(|h| !counted.contains(&h.measure)) {
            let area = match hit.measure {
                Measure::Disk => PressureArea::Io,
                Measure::Cpu => PressureArea::Cpu,
                _ => PressureArea::Memory,
            };
            for n in self.intentional_names(area, l) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        if names.is_empty() {
            self.intentional.clear();
            self.intentional_said = false;
            self.intentional_pending = false;
            return;
        }
        self.intentional = format!("load from an intentional process ({}): not acting", names.join(", "));
        if !self.intentional_said {
            self.intentional_said = true;
            self.intentional_pending = true;
        }
    }

    pub fn take_intentional_note(&mut self) -> Option<String> {
        std::mem::take(&mut self.intentional_pending).then(|| self.intentional.clone())
    }

    fn view_of(&mut self, r: &PressureReadings, now: i64) -> Readings {
        push_window(&mut self.cpu, now, r.cpu_busy10);
        let ram_used = match (r.mem_total, r.mem_available) {
            (Some(total), Some(free)) if total > 0 => Some((1.0 - free as f32 / total as f32).clamp(0.0, 1.0) * 100.0),
            _ => None,
        };
        push_window(&mut self.ram, now, ram_used);
        let disks = r
            .io_devices
            .iter()
            .map(|d| DiskLoad { device: d.device.clone(), paths: d.paths.clone(), counted: !d.ignored, busy: Some((d.busy10, d.busy60)) })
            .collect();
        let swap_space_pct = match (r.swap_used, r.swap_total) {
            (Some(used), Some(total)) if total > 0 => Some(used as f32 * 100.0 / total as f32),
            _ => None,
        };
        let swap_rate = r.swap_in_rate;
        Readings {
            cpu: windows(&self.cpu, now),
            ram: windows(&self.ram, now),
            disks,
            swap_space_pct,
            swap_rate,
            mem_available: r.mem_available,
            mem_total: r.mem_total,
            largest_worker: None,
            memory_stall: r.memory_some10.zip(r.memory_some60),
            owners: BTreeMap::new(),
        }
    }

    pub fn observe(&mut self, r: PressureReadings, l: &Limits, configured: u32, now: i64) -> Vec<Event> {
        if !self.enabled {
            self.enabled = true;
            self.since = now;
        }
        if let Some(w) = r.worker_resident {
            while self.resident.front().is_some_and(|(at, _)| now - at > l.resident_ms) {
                self.resident.pop_front();
            }
            self.resident.push_back((now, w));
        }
        let mut raw = self.view_of(&r, now);
        raw.owners = self.owners(l);
        raw.largest_worker = self.largest_worker();
        let view = self.without_intentional(&raw, l);
        let changed = self.history.observe(&view, l, now);
        self.view = view;
        self.note_intentional(&raw, l);
        self.readings = r;
        let decision = admission::admission(&self.view, l, 0, configured, &self.history);
        self.reason = decision.reason.text.clone();
        let cap = decision.effective_cap;
        let mut events = Vec::new();
        if let Some((from, to)) = changed {
            let reason = if to == PressureState::Ok { format!("calm for {} min", l.cooldown_ms / 60_000) } else { self.reason.clone() };
            events.push(Event::Changed { from, to, reason, cap });
        }
        if self.history.state == PressureState::Ok {
            self.notified = false;
        }
        self.last_cap = Some(cap);
        self.last_at = now;
        events
    }

    pub fn memory_strained(&self) -> bool {
        self.history.state == PressureState::Critical
            || (self.history.state == PressureState::Pressure && self.history.holding(Measure::Ram))
    }

    pub fn pause_notice(&self, host: &str, l: &Limits) -> Option<String> {
        if !matches!(self.history.state, PressureState::Pressure | PressureState::Critical) {
            return None;
        }
        let d = admission::admission(&self.view, l, 0, 1, &self.history);
        let kind = match d.reason.measure? {
            Measure::Disk => "io",
            Measure::Cpu => "cpu",
            _ => "memory",
        };
        let notes = if d.reason.notes.is_empty() { String::new() } else { format!(" ({})", d.reason.notes.join("; ")) };
        Some(format!(
            "{host} measures heavy {kind} load: {}{notes}. {PAUSE_MARK}. Run heavy builds and tests on {host} under `systemd-run --user --scope -p MemoryMax=<size>` and `nice -n 19` so they yield to other work. Never invent a load limit or gate your work on a number. Do not end your turn or report BLOCKED because of this",
            d.reason.text
        ))
    }

    pub fn current(&self, configured: u32, running: u32, l: &Limits) -> HostPressure {
        self.snapshot(configured, running, self.last_at, l)
    }

    pub fn host_cap(&self, configured: u32, running: u32, l: &Limits) -> HostCap {
        let d = self.decision(configured, running, self.last_at, l);
        let state = self.history.state;
        let held_back = match state {
            PressureState::Pressure => configured.saturating_sub(d.effective_cap),
            _ => 0,
        };
        let held_why = match state {
            PressureState::Ok => String::new(),
            _ => admission::held_why(&self.view, l, &self.history),
        };
        let cooldown = self
            .history
            .cooldown_left_ms(l)
            .map(|ms| format!("cooling down, {} s left", (ms + 999) / 1000))
            .unwrap_or_default();
        HostCap {
            name: "primary".into(),
            state,
            status: state.as_str().into(),
            online: true,
            drained: false,
            cap: d.effective_cap,
            configured,
            running,
            held_back,
            held_why,
            cooldown,
        }
    }

    pub fn snapshot(&self, configured: u32, running: u32, now: i64, l: &Limits) -> HostPressure {
        let d = self.decision(configured, running, now, l);
        let areas = self.areas(l, now);
        HostPressure {
            enabled: self.enabled,
            state: self.history.state,
            reason: d.reason.text.clone(),
            reason_detail: d.reason.text.clone(),
            areas,
            since: if self.history.since > 0 { self.history.since } else { self.since },
            readings: self.readings.clone(),
            effective_cap: d.effective_cap,
            configured_cap: configured,
            ignored: d.reason.notes.join("; "),
            lines: PressureLines {
                disk: l.line(Measure::Disk),
                cpu: l.line(Measure::Cpu),
                ram: l.line(Measure::Ram),
                hold_secs: (l.hold_ms / 1000) as u64,
                settings: PressureSettings {
                    disk: Measure::Disk.setting().into(),
                    cpu: Measure::Cpu.setting().into(),
                    ram: Measure::Ram.setting().into(),
                    hold: "pressure_hold_secs".into(),
                },
            },
            measures: self.measures(l),
            not_workers: self.history.foreign && self.history.state != PressureState::Ok,
            intentional: self.intentional.clone(),
            ..HostPressure::default()
        }
    }

    fn measures(&self, l: &Limits) -> Vec<MeasureReading> {
        let r = &self.view;
        let worst = r
            .disks
            .iter()
            .filter(|d| d.counted)
            .filter_map(|d| Some((d, d.busy?)))
            .max_by(|a, b| a.1.1.total_cmp(&b.1.1));
        let history = Some(self.last_at - self.since).filter(|span| *span < SIXTY_SECONDS);
        let short = |note: String| match history {
            Some(span) => {
                let part = format!("history {} s of 60", span / 1000);
                if note.is_empty() { part } else { format!("{note}, {part}") }
            }
            None => note,
        };
        let disk = match worst {
            Some((d, (ten, sixty))) => {
                MeasureReading { measure: "disk".into(), ten: Some(ten), sixty: Some(sixty), line: l.line(Measure::Disk), note: short(d.device.clone()) }
            }
            None => MeasureReading {
                measure: "disk".into(),
                ten: None,
                sixty: None,
                line: l.line(Measure::Disk),
                note: "disk not measured on this platform".into(),
            },
        };
        let pair = |name: &str, value: Option<(f32, f32)>, line: f32| MeasureReading {
            measure: name.into(),
            ten: value.map(|v| v.0),
            sixty: value.map(|v| v.1),
            line,
            note: if value.is_none() { "no reading".into() } else { short(String::new()) },
        };
        vec![disk, pair("cpu", r.cpu, l.line(Measure::Cpu)), pair("ram", r.ram, l.line(Measure::Ram))]
    }

    pub fn set_culprits(&mut self, c: Culprits) {
        self.culprits = c;
    }

    pub fn areas(&self, _l: &Limits, _now: i64) -> Vec<AreaReading> {
        let r = &self.readings;
        if !r.known {
            return Vec::new();
        }
        let v = &self.view;
        let held = |m: Measure| self.history.holding(m);
        let named = |area: PressureArea, level: f32, state: PressureState, text: String| {
            let ranked = self.culprits.get(area);
            AreaReading {
                area,
                level,
                state,
                text,
                of: ranked.map(|c| c.of.clone()).unwrap_or_default(),
                ours: ranked.map_or(0.0, |c| c.ours),
                top: ranked.map(|c| c.top.clone()).unwrap_or_default(),
            }
        };
        let flag = |on: bool| if on { PressureState::Pressure } else { PressureState::Ok };
        let mut out = Vec::new();
        if let Some((ten, _)) = v.cpu {
            out.push(named(PressureArea::Cpu, (ten / 100.0).clamp(0.0, 1.0), flag(held(Measure::Cpu)), format!("{ten:.0}% busy")));
        }
        if let Some((ten, _)) = v.ram {
            let text = r.mem_available.map(|m| format!("{} free", gb_text(m))).unwrap_or_default();
            let state = if held(Measure::CriticalMemory) { PressureState::Critical } else { flag(held(Measure::Ram)) };
            out.push(named(PressureArea::Memory, (ten / 100.0).clamp(0.0, 1.0), state, text));
        }
        let worst = v
            .disks
            .iter()
            .filter(|d| d.counted)
            .filter_map(|d| Some((d, d.busy?.0)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((d, ten)) = worst {
            out.push(named(PressureArea::Io, (ten / 100.0).clamp(0.0, 1.0), flag(held(Measure::Disk)), format!("{} {ten:.0}%", d.device)));
        }
        if let Some(pct) = v.swap_space_pct {
            out.push(named(PressureArea::Swap, (pct / 100.0).clamp(0.0, 1.0), flag(held(Measure::SwapSpace)), format!("swap {pct:.0}%")));
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use agentbench_core::IoDevice;

    const GIB: u64 = 1024 * 1024 * 1024;
    const S: i64 = 1000;

    pub(crate) fn dev(name: &str, path: &str, busy: f32, ignored: bool) -> IoDevice {
        IoDevice { device: name.into(), paths: vec![path.into()], busy10: busy, busy60: busy, ignored }
    }

    pub(crate) fn calm() -> PressureReadings {
        PressureReadings {
            known: true,
            cpu_busy10: Some(5.0),
            mem_total: Some(64 * GIB),
            mem_available: Some(40 * GIB),
            swap_used: Some(0),
            swap_total: None,
            memory_some10: Some(0.0),
            memory_some60: Some(0.0),
            io_devices: vec![dev("nvme1n1", "/mnt/data", 3.0, false)],
            ..PressureReadings::default()
        }
    }

    pub(crate) fn busy() -> PressureReadings {
        PressureReadings { io_devices: vec![dev("nvme1n1", "/mnt/data", 90.0, false)], ..calm() }
    }

    pub(crate) fn heavy() -> PressureReadings {
        PressureReadings { mem_available: Some(2 * GIB), worker_resident: Some(6 * GIB), ..calm() }
    }

    pub(crate) fn stalled(pct: f32) -> PressureReadings {
        PressureReadings {
            cpu_busy10: Some(pct),
            mem_available: Some((64.0 * (1.0 - pct / 100.0) * GIB as f32) as u64),
            io_devices: vec![dev("nvme1n1", "/mnt/data", pct, false)],
            ..calm()
        }
    }

    pub(crate) fn live_idle_host() -> PressureReadings {
        PressureReadings {
            swap_used: Some(24_800_000_000),
            swap_total: Some(49_000_000_000),
            swap_in_rate: Some(0.0),
            swap_out_rate: Some(0.0),
            memory_some10: Some(0.0),
            mem_available: Some(25_000_000_000),
            mem_total: Some(64_000_000_000),
            ..calm()
        }
    }

    pub(crate) fn nearly_full_swap() -> PressureReadings {
        PressureReadings { swap_used: Some(44_600_000_000), memory_some10: Some(3.0), memory_some60: Some(1.0), ..live_idle_host() }
    }

    fn run(m: &mut Monitor, r: &PressureReadings, from: i64, to: i64) -> Vec<Event> {
        let l = Limits::default();
        let mut out = Vec::new();
        let mut t = from;
        while t <= to {
            out.extend(m.observe(r.clone(), &l, 8, t));
            t += 10 * S;
        }
        out
    }

    fn observe_all(m: &mut Monitor, l: &Limits, rs: &[PressureReadings], from: i64) -> Vec<Event> {
        let mut out = Vec::new();
        for (i, r) in rs.iter().enumerate() {
            out.extend(m.observe(r.clone(), l, 5, from + i as i64 * 10 * S));
        }
        out
    }

    fn primary_today() -> PressureReadings {
        PressureReadings {
            cpu_busy10: Some(11.0),
            mem_total: Some(100 * GIB),
            mem_available: Some(22 * GIB),
            swap_in_rate: Some(130.0),
            swap_out_rate: Some(130.0),
            swap_used: Some(12 * GIB),
            swap_total: Some(50 * GIB),
            io_devices: vec![IoDevice { device: "nvme0n1".into(), paths: vec!["/".into()], busy10: 49.0, busy60: 31.0, ignored: false }],
            ..calm()
        }
    }

    #[test]
    fn todays_primary_reading_is_ok_at_the_full_cap() {
        let mut m = Monitor::default();
        let ev = run(&mut m, &primary_today(), 0, 600 * S);
        assert!(ev.is_empty(), "{ev:?}");
        assert_eq!(m.state(), PressureState::Ok);
        assert_eq!(m.effective_cap(8, 600 * S, &Limits::default()), 8);
        assert!(m.decision(8, 0, 600 * S, &Limits::default()).admit);
    }

    #[test]
    fn the_i9_reading_with_a_busy_nvme_and_a_calm_kernel_is_ok() {
        let r = PressureReadings {
            io_some10: Some(2.15),
            io_some60: Some(1.94),
            cpu_busy10: Some(10.0),
            mem_total: Some(64 * GIB),
            mem_available: Some(46 * GIB),
            io_devices: vec![dev("nvme0n1", "/", 60.0, false)],
            ..calm()
        };
        let mut m = Monitor::default();
        run(&mut m, &r, 0, 600 * S);
        assert_eq!(m.state(), PressureState::Ok);
        assert_eq!(m.cap(8, &Limits::default()), 8);
    }

    #[test]
    fn a_counted_disk_at_85_on_both_averages_for_the_hold_time_is_pressure() {
        let mut m = Monitor::default();
        let l = Limits::default();
        assert!(run(&mut m, &PressureReadings { io_devices: vec![dev("nvme1n1", "/mnt/data", 85.0, false)], ..calm() }, 0, 50 * S).is_empty());
        let ev = run(&mut m, &PressureReadings { io_devices: vec![dev("nvme1n1", "/mnt/data", 85.0, false)], ..calm() }, 60 * S, 60 * S);
        assert!(matches!(&ev[..], [Event::Changed { to: PressureState::Pressure, cap: 7, .. }]), "{ev:?}");
        assert_eq!(m.effective_cap(8, 60 * S, &l), 7);
        assert_eq!(m.effective_cap(1, 60 * S, &l), 1);
        assert_eq!(m.effective_cap(3, 60 * S, &l), 2);
        assert!(m.reason().starts_with("disk nvme1n1 (/mnt/data) busy 85 percent over 10 s and 85 percent over 60 s"), "{}", m.reason());
    }

    #[test]
    fn disk_at_85_on_the_ten_second_average_only_is_not_pressure() {
        let mut m = Monitor::default();
        let r = PressureReadings {
            io_devices: vec![IoDevice { device: "nvme1n1".into(), paths: vec![], busy10: 85.0, busy60: 40.0, ignored: false }],
            ..calm()
        };
        assert!(run(&mut m, &r, 0, 600 * S).is_empty());
        assert_eq!(m.state(), PressureState::Ok);
    }

    #[test]
    fn an_ignored_device_at_99_is_noted_and_never_counts() {
        let mut m = Monitor::default();
        let l = Limits::default();
        let r = PressureReadings { io_devices: vec![dev("core", "/core", 99.0, true), dev("nvme1n1", "/mnt/data", 2.0, false)], ..calm() };
        assert!(run(&mut m, &r, 0, 600 * S).is_empty());
        assert_eq!(m.state(), PressureState::Ok);
        let snap = m.snapshot(8, 0, 600 * S, &l);
        assert_eq!(snap.ignored, "ignored: /core (not used by workers), io busy on core 99 percent");
        assert_eq!(snap.line().unwrap(), snap.ignored);
    }

    #[test]
    fn ram_used_at_82_on_both_averages_is_pressure_and_at_78_is_not() {
        let at = |used: u64| PressureReadings { mem_total: Some(100 * GIB), mem_available: Some((100 - used) * GIB), ..calm() };
        let mut m = Monitor::default();
        run(&mut m, &at(82), 0, 90 * S);
        assert_eq!(m.state(), PressureState::Pressure);
        assert!(m.reason().starts_with("ram used 82 percent"), "{}", m.reason());
        let mut ok = Monitor::default();
        run(&mut ok, &at(78), 0, 600 * S);
        assert_eq!(ok.state(), PressureState::Ok);
    }

    #[test]
    fn a_thirty_second_spike_is_not_pressure() {
        let mut m = Monitor::default();
        let mut ev = run(&mut m, &calm(), 0, 100 * S);
        ev.extend(run(&mut m, &stalled(95.0), 110 * S, 130 * S));
        ev.extend(run(&mut m, &calm(), 140 * S, 400 * S));
        assert!(ev.is_empty(), "{ev:?}");
    }

    #[test]
    fn a_line_set_by_the_person_replaces_the_default() {
        let mut m = Monitor::default();
        let strict = Limits { disk_pct: 50.0, ..Limits::default() };
        let r = PressureReadings { io_devices: vec![dev("nvme1n1", "/mnt/data", 55.0, false)], ..calm() };
        observe_all(&mut m, &strict, &vec![r.clone(); 12], 0);
        assert_eq!(m.state(), PressureState::Pressure);
        let mut lax = Monitor::default();
        let never = Limits { disk_pct: 100.0, ..Limits::default() };
        let full = PressureReadings { io_devices: vec![dev("nvme1n1", "/mnt/data", 100.0, false)], ..calm() };
        observe_all(&mut lax, &never, &vec![full; 30], 0);
        assert_eq!(lax.state(), PressureState::Ok);
        let mut hold = Monitor::default();
        let quick = Limits { hold_ms: 20_000, ..Limits::default() };
        observe_all(&mut hold, &quick, &vec![busy(); 4], 0);
        assert_eq!(hold.state(), PressureState::Pressure);
    }

    #[test]
    fn memory_under_the_largest_workers_resident_set_is_critical() {
        let mut m = Monitor::default();
        run(&mut m, &PressureReadings { worker_resident: Some(6 * GIB), ..calm() }, 0, 20 * S);
        let ev = run(&mut m, &heavy(), 30 * S, 60 * S);
        assert!(matches!(&ev[..], [Event::Changed { to: PressureState::Critical, cap: 0, .. }]), "{ev:?}");
        assert_eq!(m.effective_cap(8, 60 * S, &Limits::default()), 0);
        let d = m.decision(8, 0, 60 * S, &Limits::default());
        assert!(!d.admit && d.reason.text.contains("under the largest worker's 6.0 GB"), "{}", d.reason.text);
    }

    #[test]
    fn the_largest_worker_is_remembered_after_its_build_ends() {
        let mut m = Monitor::default();
        run(&mut m, &PressureReadings { worker_resident: Some(6 * GIB), ..calm() }, 0, 20 * S);
        run(&mut m, &PressureReadings { worker_resident: Some(GIB), ..calm() }, 30 * S, 200 * S);
        assert_eq!(m.largest_worker(), Some(6 * GIB));
    }

    #[test]
    fn a_nearly_full_swap_is_critical_while_memory_stall_rises() {
        let mut m = Monitor::default();
        let l = Limits::default();
        run(&mut m, &nearly_full_swap(), 0, 20 * S);
        assert_eq!(m.state(), PressureState::Ok);
        let ev = run(&mut m, &nearly_full_swap(), 30 * S, 30 * S);
        assert!(matches!(&ev[..], [Event::Changed { to: PressureState::Critical, cap: 0, .. }]), "{ev:?}");
        assert!(m.reason().contains("swap 91 percent full while memory stall rises to 3.0 percent"), "{}", m.reason());
        assert_eq!(m.effective_cap(8, 30 * S, &l), 0);
        let mut flat = Monitor::default();
        run(&mut flat, &PressureReadings { memory_some60: Some(3.0), ..nearly_full_swap() }, 0, 300 * S);
        assert_eq!(flat.state(), PressureState::Ok);
        let mut off = Monitor::default();
        let l0 = Limits { swap_full_pct: 0.0, ..Limits::default() };
        for i in 0..30 {
            off.observe(nearly_full_swap(), &l0, 8, i * 10 * S);
        }
        assert_eq!(off.state(), PressureState::Ok);
        let mut under = Monitor::default();
        run(&mut under, &PressureReadings { swap_used: Some(41_000_000_000), ..nearly_full_swap() }, 0, 300 * S);
        assert_eq!(under.state(), PressureState::Ok);
    }

    #[test]
    fn stale_swap_pages_that_are_never_read_back_are_not_pressure() {
        let r = PressureReadings {
            swap_used: Some(45_000_000_000),
            swap_in_rate: Some(0.0),
            swap_out_rate: Some(5_000.0),
            ..live_idle_host()
        };
        let mut m = Monitor::default();
        assert!(run(&mut m, &r, 0, 600 * S).is_empty());
        assert_eq!(m.state(), PressureState::Ok);
        let reading = PressureReadings { swap_in_rate: Some(300.0), ..r };
        run(&mut m, &reading, 700 * S, 900 * S);
        assert_eq!(m.state(), PressureState::Pressure);
    }

    #[test]
    fn swap_activity_alone_with_ram_and_disk_under_the_line_is_not_pressure() {
        let r = PressureReadings { swap_in_rate: Some(90_000.0), swap_out_rate: Some(90_000.0), ..live_idle_host() };
        let mut m = Monitor::default();
        assert!(run(&mut m, &r, 0, 600 * S).is_empty());
        assert_eq!(m.cap(5, &Limits::default()), 5);
    }

    #[test]
    fn clearing_waits_five_minutes_then_the_whole_cap_is_back_at_once() {
        let mut m = Monitor::default();
        let l = Limits::default();
        run(&mut m, &busy(), 0, 60 * S);
        assert_eq!(m.state(), PressureState::Pressure);
        let cleared = 370 * S;
        run(&mut m, &calm(), 70 * S, cleared);
        assert_eq!(m.state(), PressureState::Ok);
        assert_eq!(m.effective_cap(8, cleared, &l), 8);
        assert_eq!(m.effective_cap(8, cleared + S, &l), 8);
    }

    #[test]
    fn with_no_worker_measured_a_held_measure_holds_back_exactly_one_slot() {
        let ram_over = PressureReadings { mem_total: Some(100 * GIB), mem_available: Some(10 * GIB), ..calm() };
        let mut m = Monitor::default();
        run(&mut m, &ram_over, 0, 90 * S);
        assert_eq!(m.state(), PressureState::Pressure);
        assert_eq!(m.cap(8, &Limits::default()), 7);
    }

    #[test]
    fn slots_held_back_are_the_excess_over_the_line_in_whole_workers() {
        let at = |available_gib: u64, worker_gib: u64| PressureReadings {
            mem_total: Some(200 * GIB),
            mem_available: Some(available_gib * GIB),
            worker_resident: Some(worker_gib * GIB),
            ..calm()
        };
        let mut m = Monitor::default();
        run(&mut m, &at(20, 12), 0, 90 * S);
        assert_eq!(m.state(), PressureState::Pressure);
        assert_eq!(m.cap(8, &Limits::default()), 6, "20 GB over the line with 12 GB workers holds exactly 2 back");
        let mut small = Monitor::default();
        run(&mut small, &at(38, 12), 0, 90 * S);
        assert_eq!(small.cap(8, &Limits::default()), 7, "at least one slot, never more than the excess needs");
    }

    #[test]
    fn a_brief_calm_does_not_end_the_cooldown() {
        let mut m = Monitor::default();
        run(&mut m, &busy(), 0, 60 * S);
        run(&mut m, &calm(), 70 * S, 200 * S);
        run(&mut m, &busy(), 210 * S, 220 * S);
        run(&mut m, &calm(), 230 * S, 400 * S);
        assert_eq!(m.state(), PressureState::Pressure);
    }

    #[test]
    fn unknown_readings_stay_ok_and_admit() {
        let mut m = Monitor::default();
        run(&mut m, &PressureReadings::default(), 0, 600 * S);
        assert_eq!(m.state(), PressureState::Ok);
        let d = m.decision(8, 0, 600 * S, &Limits::default());
        assert!(d.admit && d.effective_cap == 8);
        assert!(d.reason.notes.iter().any(|n| n.contains("no reading")), "{:?}", d.reason.notes);
    }

    fn foreign_disk(top: Contributor) -> Culprits {
        let mut c = Culprits::default();
        c.by.insert(PressureArea::Io, crate::attribution::Ranked { top: vec![top], ours: 0.0, of: "88MB/s total".into() });
        c
    }

    fn process(name: &str) -> Contributor {
        Contributor { kind: agentbench_core::ContributorKind::Process, name: name.into(), pid: Some(8445), share: 0.9, value_text: "7MB/s".into(), ..Default::default() }
    }

    fn session_contributor(n: u128, issue: i64, title: &str, share: f32, value: &str) -> Contributor {
        Contributor {
            kind: agentbench_core::ContributorKind::Session,
            session_id: Some(SessionId(uuid::Uuid::from_u128(n))),
            title: title.into(),
            issue: Some(issue),
            share,
            value_text: value.into(),
            ..Default::default()
        }
    }

    #[test]
    fn foreign_pressure_says_not_caused_by_workers_and_never_cuts_below_the_running_count() {
        let mut m = Monitor::default();
        m.set_culprits(foreign_disk(process("transmission-da")));
        let l = Limits::default();
        run(&mut m, &busy(), 0, 120 * S);
        assert_eq!(m.state(), PressureState::Pressure);
        let snap = m.snapshot(8, 6, 120 * S, &l);
        assert!(snap.not_workers);
        assert!(snap.reason.contains("transmission-da, not caused by workers"), "{}", snap.reason);
        assert_eq!(snap.effective_cap, 7, "the six running workers are not cut");
        assert_eq!(m.decision(8, 0, 120 * S, &l).effective_cap, 7);
        for running in 0..8 {
            let d = m.decision(8, running, 120 * S, &l);
            assert!(d.effective_cap >= running.min(8), "running {running} cap {}", d.effective_cap);
        }
    }

    #[test]
    fn our_own_sessions_above_the_line_keep_the_halved_cap() {
        let mut m = Monitor::default();
        m.set_culprits(foreign_disk(session_contributor(1, 2043, "Basalt comparison", 0.9, "80MB/s")));
        let l = Limits::default();
        run(&mut m, &busy(), 0, 120 * S);
        let d = m.decision(8, 7, 120 * S, &l);
        assert_eq!(d.effective_cap, 7);
        assert!(!d.admit);
        assert!(d.reason.text.contains("our sessions") && !d.reason.text.contains("not caused"), "{}", d.reason.text);
        assert!(!m.snapshot(8, 7, 120 * S, &l).not_workers);
    }

    #[test]
    fn io_from_the_server_itself_is_not_counted_and_says_so() {
        let server = Contributor {
            kind: agentbench_core::ContributorKind::Process,
            name: agentbench_core::areas::SERVER_PROCESS.into(),
            pid: Some(1552878),
            share: 0.9,
            value_text: "85MB/s".into(),
            ..Default::default()
        };
        let mut m = Monitor::default();
        m.set_culprits(foreign_disk(server));
        let l = Limits::default();
        run(&mut m, &busy(), 0, 120 * S);
        assert_eq!(m.state(), PressureState::Ok);
        assert_eq!(m.effective_cap(4, 120 * S, &l), 4);
        assert_eq!(m.snapshot(4, 0, 120 * S, &l).ignored, "disk load from the agentbench server, not counted against workers");
    }

    #[test]
    fn the_snapshot_carries_the_lines_and_each_measure_with_both_averages() {
        let mut m = Monitor::default();
        let l = Limits { disk_pct: 90.0, ..Limits::default() };
        run(&mut m, &primary_today(), 0, 120 * S);
        let snap = m.snapshot(8, 0, 120 * S, &l);
        assert_eq!((snap.lines.disk, snap.lines.cpu, snap.lines.ram, snap.lines.hold_secs), (90.0, 80.0, 80.0, 60));
        let disk = snap.measures.iter().find(|x| x.measure == "disk").unwrap();
        assert_eq!((disk.ten, disk.sixty, disk.line), (Some(49.0), Some(31.0), 90.0));
        let none = Monitor::default().snapshot(8, 0, 0, &l);
        assert!(none.measures.is_empty() || none.measures.iter().all(|x| x.ten.is_none()));
        let mut bare = Monitor::default();
        run(&mut bare, &PressureReadings { known: true, ..PressureReadings::default() }, 0, 20 * S);
        let snap = bare.snapshot(8, 0, 20 * S, &l);
        assert!(snap.measures.iter().any(|x| x.measure == "disk" && x.note == "disk not measured on this platform"), "{:?}", snap.measures);
        assert!(snap.ignored.contains("not measured on this platform"));
    }

    #[test]
    fn the_status_line_names_the_scaled_cap_and_the_reason() {
        let mut m = Monitor::default();
        let mut t = 0;
        while m.state() != PressureState::Critical && t < 300 * S {
            m.observe(heavy(), &Limits::default(), 8, t);
            t += 10 * S;
        }
        let snap = m.snapshot(8, 0, t, &Limits::default());
        assert_eq!(snap.state, PressureState::Critical);
        let line = snap.line().unwrap();
        assert!(line.starts_with("starts paused, 0 of 8: critical memory: 2.0 GB available, under the largest worker's 6.0 GB"), "{line}");
        let p = HostPressure { state: PressureState::Pressure, effective_cap: 2, reason: "disk nvme1n1 busy 90 percent".into(), ..snap };
        assert_eq!(p.line().unwrap(), "scaled to 2 of 8: disk nvme1n1 busy 90 percent");
    }

    #[test]
    fn a_worker_is_told_whether_it_is_the_cause() {
        let a = SessionId(uuid::Uuid::from_u128(1));
        let b = SessionId(uuid::Uuid::from_u128(2));
        let mut c = Culprits::default();
        let top = vec![session_contributor(1, 2043, "Basalt comparison", 0.34, "14G"), session_contributor(2, 2050, "Other", 0.1, "4.0G")];
        c.by.insert(PressureArea::Io, crate::attribution::Ranked { top, ours: 0.44, of: "41G used".into() });
        let mut m = Monitor::default();
        m.set_culprits(c);
        run(&mut m, &busy(), 0, 80 * S);
        let areas = m.snapshot(5, 0, 80 * S, &Limits::default()).areas;
        assert!(advice_for(&areas, a).starts_with("You are the largest contributor to the host io pressure"), "{}", advice_for(&areas, a));
        let other = advice_for(&areas, b);
        assert!(other.starts_with("The host is busy on io because of session #2043 Basalt comparison"), "{other}");
        assert!(other.ends_with("not you."));
    }

    #[test]
    fn the_pause_notice_names_the_measure_its_averages_and_whose_load_it_is() {
        let mut m = Monitor::default();
        m.set_culprits(foreign_disk(process("transmission-da")));
        run(&mut m, &busy(), 0, 80 * S);
        let text = m.pause_notice("the primary", &Limits::default()).unwrap();
        assert!(text.starts_with("the primary measures heavy io load: disk nvme1n1 (/mnt/data) busy 90 percent over 10 s and 90 percent over 60 s"), "{text}");
        assert!(text.contains("not caused by workers") && text.contains(PAUSE_MARK), "{text}");
        assert!(text.contains("transmission-da"), "{text}");
        assert_eq!(Monitor::default().pause_notice("the primary", &Limits::default()), None);
    }

    #[test]
    fn the_area_levels_are_the_hosts_own_readings() {
        let mut m = Monitor::default();
        let r = PressureReadings { cpu_busy10: Some(12.0), swap_used: Some(7 * GIB), swap_total: Some(10 * GIB), ..calm() };
        observe_all(&mut m, &Limits::default(), &[r], 0);
        let areas = m.snapshot(5, 0, 0, &Limits::default()).areas;
        let get = |a: PressureArea| areas.iter().find(|x| x.area == a).unwrap();
        assert!((get(PressureArea::Cpu).level - 0.12).abs() < 1e-6);
        assert!((get(PressureArea::Swap).level - 0.7).abs() < 1e-6);
        assert_eq!(get(PressureArea::Swap).text, "swap 70%");
        assert!(areas.iter().all(|a| a.state == PressureState::Ok));
    }

    #[test]
    fn settings_set_the_lines_clamp_on_read_and_the_old_stall_pct_is_the_disk_alias() {
        let s = Store::memory().unwrap();
        let l = limits(&s);
        assert_eq!((l.disk_pct, l.cpu_pct, l.ram_pct, l.hold_ms), (80.0, 80.0, 80.0, 60_000));
        s.set_setting("autopilot_pressure_stall_pct", "70").unwrap();
        assert_eq!(limits(&s).disk_pct, 70.0);
        s.set_setting("autopilot_pressure_disk_pct", "90").unwrap();
        s.set_setting("autopilot_pressure_cpu_pct", "0").unwrap();
        s.set_setting("autopilot_pressure_ram_pct", "250").unwrap();
        s.set_setting("autopilot_pressure_hold_secs", "30").unwrap();
        let l = limits(&s);
        assert_eq!((l.disk_pct, l.cpu_pct, l.ram_pct, l.hold_ms), (90.0, 1.0, 100.0, 30_000));
        s.set_setting("autopilot_pressure_ram_pct", "NaN").unwrap();
        assert_eq!(limits(&s).ram_pct, 80.0);
    }

    fn miner(share: f32) -> Culprits {
        let top = Contributor {
            kind: agentbench_core::ContributorKind::Process,
            name: "scruple-idle".into(),
            pid: Some(3158536),
            share,
            value_text: format!("{:.1} cores", share * 48.0),
            ..Default::default()
        };
        let mut c = Culprits::default();
        c.by.insert(PressureArea::Cpu, crate::attribution::Ranked { top: vec![top], ours: 0.0, of: "46.2 of 48 cores busy".into() });
        c
    }

    fn mined() -> PressureReadings {
        PressureReadings { cpu_busy10: Some(96.0), ..calm() }
    }

    fn with_miner() -> Limits {
        Limits { intentional: vec!["scruple".into()], ..Limits::default() }
    }

    #[test]
    fn the_load_of_an_intentional_process_is_not_pressure_and_is_said_once() {
        let l = with_miner();
        let mut m = Monitor::default();
        m.set_culprits(miner(0.69));
        let ev = observe_all(&mut m, &l, &vec![mined(); 40], 0);
        assert!(ev.is_empty(), "{ev:?}");
        assert_eq!(m.state(), PressureState::Ok);
        assert_eq!(m.effective_cap(8, 390 * S, &l), 8);
        assert_eq!(m.pause_notice("the primary", &l), None);
        let snap = m.snapshot(8, 0, 390 * S, &l);
        assert_eq!(snap.intentional, "load from an intentional process (scruple-idle): not acting");
        assert_eq!(snap.line().unwrap(), snap.intentional);
        assert_eq!(m.take_intentional_note().as_deref(), Some("load from an intentional process (scruple-idle): not acting"));
        assert_eq!(m.take_intentional_note(), None);
        observe_all(&mut m, &l, &vec![mined(); 5], 400 * S);
        assert_eq!(m.take_intentional_note(), None, "once per episode");
    }

    #[test]
    fn the_same_load_from_an_unlisted_process_is_pressure_as_before() {
        let mut m = Monitor::default();
        m.set_culprits(miner(0.69));
        let l = Limits { intentional: vec!["transmission".into()], ..Limits::default() };
        observe_all(&mut m, &l, &vec![mined(); 12], 0);
        assert_eq!(m.state(), PressureState::Pressure);
        assert!(m.reason().contains("scruple-idle, not caused by workers"), "{}", m.reason());
        assert_eq!(m.take_intentional_note(), None);
        let mut empty = Monitor::default();
        empty.set_culprits(miner(0.69));
        observe_all(&mut empty, &Limits::default(), &vec![mined(); 12], 0);
        assert_eq!(empty.state(), PressureState::Pressure);
        assert!(empty.snapshot(8, 0, 110 * S, &Limits::default()).intentional.is_empty());
    }

    #[test]
    fn real_load_beside_an_intentional_process_still_counts_and_does_not_name_it() {
        let mut m = Monitor::default();
        m.set_culprits(miner(0.1));
        let l = with_miner();
        observe_all(&mut m, &l, &vec![mined(); 12], 0);
        assert_eq!(m.state(), PressureState::Pressure);
        assert!(!m.reason().contains("scruple"), "{}", m.reason());
        assert!(m.reason().starts_with("cpu busy 86 percent"), "{}", m.reason());
        let areas = m.snapshot(8, 0, 110 * S, &l).areas;
        assert!(!advice_for_with(&areas, SessionId(uuid::Uuid::from_u128(9)), &l.intentional).contains("scruple"));
    }

    #[test]
    fn the_pressure_note_never_tells_a_worker_to_wait() {
        let mut m = Monitor::default();
        m.set_culprits(foreign_disk(process("transmission-da")));
        run(&mut m, &busy(), 0, 80 * S);
        let text = m.pause_notice("the primary", &Limits::default()).unwrap().to_lowercase();
        for banned in ["hold", "wait", "until the load", "recover"] {
            assert!(!text.contains(banned), "{banned} in {text}");
        }
        assert!(text.contains("nice -n 19") && text.contains("systemd-run --user") && text.contains("memorymax"), "{text}");
        assert!(text.contains("never invent a load limit"), "{text}");
    }

    #[test]
    fn the_intentional_list_is_a_comma_setting_read_live() {
        let s = Store::memory().unwrap();
        assert!(limits(&s).intentional.is_empty());
        s.set_setting(INTENTIONAL, " scruple , ,xmrig").unwrap();
        assert_eq!(limits(&s).intentional, vec!["scruple".to_string(), "xmrig".to_string()]);
    }

    #[test]
    fn the_watch_is_on_until_someone_turns_it_off() {
        let s = Store::memory().unwrap();
        assert!(enabled(&s));
        s.set_setting(SETTING, "off").unwrap();
        assert!(!enabled(&s));
    }
}
