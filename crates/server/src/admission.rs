use agentbench_core::PressureState;
use std::collections::BTreeMap;

pub const DEFAULT_LINE_PCT: f32 = 80.0;
pub const DEFAULT_SWAP_FULL_PCT: f32 = 85.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub disk_pct: f32,
    pub cpu_pct: f32,
    pub ram_pct: f32,
    pub swap_full_pct: f32,
    pub resident_ms: i64,
    pub hold_ms: i64,
    pub critical_hold_ms: i64,
    pub cooldown_ms: i64,
    pub step_ms: i64,
    pub intentional: Vec<String>,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            disk_pct: DEFAULT_LINE_PCT,
            cpu_pct: DEFAULT_LINE_PCT,
            ram_pct: DEFAULT_LINE_PCT,
            swap_full_pct: DEFAULT_SWAP_FULL_PCT,
            resident_ms: 600_000,
            hold_ms: 60_000,
            critical_hold_ms: 30_000,
            cooldown_ms: 300_000,
            step_ms: 120_000,
            intentional: Vec::new(),
        }
    }
}

pub fn clamp_line(v: f32) -> f32 {
    if v.is_nan() { DEFAULT_LINE_PCT } else { v.clamp(1.0, 100.0) }
}

impl Limits {
    pub fn is_intentional(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        !name.is_empty() && self.intentional.iter().any(|p| !p.is_empty() && name.contains(&p.to_lowercase()))
    }

    pub fn line(&self, m: Measure) -> f32 {
        clamp_line(match m {
            Measure::Disk => self.disk_pct,
            Measure::Cpu => self.cpu_pct,
            Measure::Ram => self.ram_pct,
            Measure::SwapSpace => self.swap_full_pct,
            Measure::CriticalMemory => 100.0,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Measure {
    Disk,
    Cpu,
    Ram,
    SwapSpace,
    CriticalMemory,
}

impl Measure {
    pub fn setting(self) -> &'static str {
        match self {
            Measure::Disk => "pressure_disk_pct",
            Measure::Cpu => "pressure_cpu_pct",
            Measure::Ram => "pressure_ram_pct",
            Measure::SwapSpace | Measure::CriticalMemory => "pressure_swap_full_pct",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Measure::Disk => "disk",
            Measure::Cpu => "cpu",
            Measure::Ram => "ram",
            Measure::SwapSpace => "swap space",
            Measure::CriticalMemory => "critical memory",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Whose {
    Workers(String),
    Server,
    Others(String),
    Unknown,
}

impl Whose {
    pub fn text(&self) -> String {
        match self {
            Whose::Workers(who) => format!("our sessions: {who}"),
            Whose::Server => "the agentbench server, not caused by workers".into(),
            Whose::Others(who) => format!("{who}, not caused by workers"),
            Whose::Unknown => "cause unknown".into(),
        }
    }

    pub fn foreign(&self) -> bool {
        matches!(self, Whose::Others(_) | Whose::Server)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiskLoad {
    pub device: String,
    pub paths: Vec<String>,
    pub counted: bool,
    pub busy: Option<(f32, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Readings {
    pub cpu: Option<(f32, f32)>,
    pub ram: Option<(f32, f32)>,
    pub disks: Vec<DiskLoad>,
    pub swap_space_pct: Option<f32>,
    pub swap_rate: Option<f32>,
    pub mem_available: Option<u64>,
    pub mem_total: Option<u64>,
    pub largest_worker: Option<u64>,
    pub memory_stall: Option<(f32, f32)>,
    pub owners: BTreeMap<Measure, Whose>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub measure: Measure,
    pub detail: String,
    pub ten: f32,
    pub sixty: f32,
}

fn over(pair: Option<(f32, f32)>, line: f32) -> Option<(f32, f32)> {
    pair.filter(|(ten, sixty)| line < 100.0 && *ten >= line && *sixty >= line)
}

fn server_owned(r: &Readings, m: Measure) -> bool {
    matches!(r.owners.get(&m), Some(Whose::Server))
}

pub fn hits(r: &Readings, l: &Limits) -> Vec<Hit> {
    let mut out = Vec::new();
    let disk_line = l.line(Measure::Disk);
    if !server_owned(r, Measure::Disk) {
        let worst = r
            .disks
            .iter()
            .filter(|d| d.counted)
            .filter_map(|d| Some((d, over(d.busy, disk_line)?)))
            .max_by(|a, b| a.1.1.total_cmp(&b.1.1));
        if let Some((d, (ten, sixty))) = worst {
            let place = if d.paths.is_empty() {
                String::new()
            } else {
                format!(" ({})", d.paths.join(", "))
            };
            out.push(Hit {
                measure: Measure::Disk,
                detail: format!("{}{place} busy", d.device),
                ten,
                sixty,
            });
        }
    }
    if let Some((ten, sixty)) = over(r.cpu, l.line(Measure::Cpu)) {
        out.push(Hit { measure: Measure::Cpu, detail: "busy".into(), ten, sixty });
    }
    if let Some((ten, sixty)) = over(r.ram, l.line(Measure::Ram)) {
        out.push(Hit { measure: Measure::Ram, detail: "used".into(), ten, sixty });
    }
    let swapping = r.swap_rate.is_some_and(|rate| rate > 0.0);
    if let Some(pct) = r
        .swap_space_pct
        .filter(|p| swapping && l.swap_full_pct > 0.0 && *p > l.line(Measure::SwapSpace))
    {
        out.push(Hit { measure: Measure::SwapSpace, detail: "used".into(), ten: pct, sixty: pct });
    }
    out
}

pub fn critical_hits(r: &Readings, l: &Limits) -> Vec<Hit> {
    let mut out = Vec::new();
    if let (Some(m), Some(w)) = (r.mem_available, r.largest_worker)
        && m < w
    {
        out.push(Hit {
            measure: Measure::CriticalMemory,
            detail: format!("{} available, under the largest worker's {}", gb_text(m), gb_text(w)),
            ten: 100.0,
            sixty: 100.0,
        });
    }
    if let (Some(pct), Some((ten, sixty))) = (r.swap_space_pct, r.memory_stall)
        && l.swap_full_pct > 0.0
        && pct > l.line(Measure::SwapSpace)
        && ten > sixty
    {
        out.push(Hit {
            measure: Measure::CriticalMemory,
            detail: format!(
                "swap {pct:.0} percent full while memory stall rises to {ten:.1} percent"
            ),
            ten: 100.0,
            sixty: 100.0,
        });
    }
    out
}

pub fn gb_text(bytes: u64) -> String {
    let g = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if g >= 10.0 { format!("{g:.0} GB") } else { format!("{g:.1} GB") }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub state: PressureState,
    pub since: i64,
    pub foreign: bool,
    held: BTreeMap<Measure, i64>,
    calm_since: Option<i64>,
    critical_quiet_since: Option<i64>,
    pub now: i64,
}

impl History {
    pub fn held_ms(&self, m: Measure) -> Option<i64> {
        self.held.get(&m).map(|at| (self.now - at).max(0))
    }

    pub fn holding(&self, m: Measure) -> bool {
        self.held.contains_key(&m)
    }

    pub fn cooldown_left_ms(&self, l: &Limits) -> Option<i64> {
        if self.state == PressureState::Ok {
            return None;
        }
        self.calm_since.map(|at| (l.cooldown_ms - (self.now - at)).max(0))
    }

    pub fn observe(
        &mut self,
        r: &Readings,
        l: &Limits,
        now: i64,
    ) -> Option<(PressureState, PressureState)> {
        self.now = now;
        let p = hits(r, l);
        let c = critical_hits(r, l);
        let keys: Vec<Measure> = p.iter().chain(&c).map(|h| h.measure).collect();
        self.held.retain(|k, _| keys.contains(k));
        for k in keys {
            self.held.entry(k).or_insert(now);
        }
        self.calm_since =
            if p.is_empty() && c.is_empty() { self.calm_since.or(Some(now)) } else { None };
        self.critical_quiet_since =
            if c.is_empty() { self.critical_quiet_since.or(Some(now)) } else { None };
        let sustained = |hits: &[Hit], hold: i64| -> Vec<Measure> {
            hits.iter()
                .map(|h| h.measure)
                .filter(|m| self.held.get(m).is_some_and(|at| *at < now && now - at >= hold))
                .collect()
        };
        let p_held = sustained(&p, l.hold_ms);
        let c_held = sustained(&c, l.critical_hold_ms);
        if !p.is_empty() {
            let held_hits: Vec<&Hit> = p.iter().filter(|h| p_held.contains(&h.measure)).collect();
            let shown = if held_hits.is_empty() { p.iter().collect() } else { held_hits };
            self.foreign =
                shown.iter().all(|h| r.owners.get(&h.measure).is_some_and(Whose::foreign));
        }
        let to = if !c_held.is_empty() && self.state != PressureState::Critical {
            Some(PressureState::Critical)
        } else if (!p_held.is_empty() && self.state == PressureState::Ok)
            || (self.state == PressureState::Critical
                && self.critical_quiet_since.is_some_and(|at| now - at >= l.hold_ms))
        {
            Some(PressureState::Pressure)
        } else if self.state == PressureState::Pressure
            && self.calm_since.is_some_and(|at| now - at >= l.cooldown_ms)
        {
            Some(PressureState::Ok)
        } else {
            None
        };
        let from = self.state;
        to.map(|to| {
            self.state = to;
            self.since = now;
            (from, to)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reason {
    pub measure: Option<Measure>,
    pub ten: Option<f32>,
    pub sixty: Option<f32>,
    pub held_ms: i64,
    pub whose: Option<Whose>,
    pub notes: Vec<String>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    pub admit: bool,
    pub effective_cap: u32,
    pub reason: Reason,
}

pub fn ram_excess_bytes(r: &Readings, l: &Limits) -> Option<u64> {
    let total = r.mem_total?;
    let (ten, sixty) = over(r.ram, l.line(Measure::Ram))?;
    let pct = ten.min(sixty) - l.line(Measure::Ram);
    Some((total as f64 * f64::from(pct.max(0.0)) / 100.0) as u64)
}

pub fn held_back(r: &Readings, l: &Limits, configured: u32) -> u32 {
    let by_memory = match (ram_excess_bytes(r, l), r.largest_worker) {
        (Some(excess), Some(worker)) if worker > 0 => excess.div_ceil(worker).min(u64::from(u32::MAX)) as u32,
        _ => 0,
    };
    by_memory.max(1).min(configured.saturating_sub(1))
}

pub fn held_why(r: &Readings, l: &Limits, h: &History) -> String {
    let hits = hits(r, l);
    let critical = critical_hits(r, l);
    let hit = match h.state {
        PressureState::Critical => critical.first().or(hits.first()),
        _ => hits.iter().max_by(|a, b| a.sixty.total_cmp(&b.sixty)).or(critical.first()),
    };
    let Some(hit) = hit else { return String::new() };
    let setting = hit.measure.setting();
    match hit.measure {
        Measure::Ram => match ram_excess_bytes(r, l) {
            Some(bytes) => format!("memory {} over its line ({setting} {:.0})", gb_text(bytes), l.line(Measure::Ram)),
            None => format!("memory over its line ({setting} {:.0})", l.line(Measure::Ram)),
        },
        Measure::Disk | Measure::Cpu => format!(
            "{} {:.0} percent busy over 60 s, line {:.0} ({setting})",
            hit.measure.label(),
            hit.sixty,
            l.line(hit.measure)
        ),
        Measure::SwapSpace => format!("swap space {:.0} percent full ({setting} {:.0})", hit.ten, l.line(Measure::SwapSpace)),
        Measure::CriticalMemory => format!("{} ({setting} {:.0})", hit.detail, l.line(Measure::SwapSpace)),
    }
}

pub fn pressure_cap(r: &Readings, l: &Limits, configured: u32) -> u32 {
    configured - held_back(r, l, configured)
}

fn notes_for(r: &Readings, l: &Limits) -> Vec<String> {
    let mut notes = Vec::new();
    let line = l.line(Measure::Disk);
    for d in r.disks.iter().filter(|d| !d.counted) {
        if over(d.busy, line).is_some() {
            let place = d.paths.first().cloned().unwrap_or_default();
            let ten = d.busy.map_or(0.0, |b| b.0);
            notes.push(format!(
                "ignored: {place} (not used by workers), io busy on {} {ten:.0} percent",
                d.device
            ));
        }
    }
    if server_owned(r, Measure::Disk) {
        notes.push("disk load from the agentbench server, not counted against workers".into());
    }
    if r.cpu.is_none() {
        notes.push("cpu: no reading".into());
    }
    if r.ram.is_none() {
        notes.push("ram: no reading".into());
    }
    if !r.disks.iter().any(|d| d.counted && d.busy.is_some()) {
        notes.push("disk: no reading, not measured on this platform".into());
    }
    notes
}

fn whose_of(r: &Readings, m: Measure) -> Whose {
    r.owners.get(&m).cloned().unwrap_or(Whose::Unknown)
}

fn reason_of(r: &Readings, l: &Limits, h: &History) -> Reason {
    let notes = notes_for(r, l);
    let critical = critical_hits(r, l);
    let pressure = hits(r, l);
    let shown = match h.state {
        PressureState::Critical => critical.first().or(pressure.first()),
        PressureState::Pressure => {
            pressure.iter().max_by(|a, b| a.sixty.total_cmp(&b.sixty)).or(critical.first())
        }
        _ => None,
    };
    let Some(hit) = shown else {
        let text = match h.state {
            PressureState::Pressure | PressureState::Critical => {
                "load eased below its lines, cooling down".to_string()
            }
            _ => "no measure at or above its line".to_string(),
        };
        return Reason { notes, text, ..Reason::default() };
    };
    let held_ms = h.held_ms(hit.measure).unwrap_or(0);
    let whose = whose_of(r, hit.measure);
    let text = if hit.measure == Measure::CriticalMemory {
        format!(
            "{}: {}, held {} s ({})",
            hit.measure.label(),
            hit.detail,
            held_ms / 1000,
            whose.text()
        )
    } else if hit.measure == Measure::SwapSpace {
        format!(
            "swap space {:.0} percent full, held {} s ({})",
            hit.ten,
            held_ms / 1000,
            whose.text()
        )
    } else {
        format!(
            "{} {} {:.0} percent over 10 s and {:.0} percent over 60 s, held {} s ({})",
            hit.measure.label(),
            hit.detail,
            hit.ten,
            hit.sixty,
            held_ms / 1000,
            whose.text()
        )
    };
    Reason {
        measure: Some(hit.measure),
        ten: Some(hit.ten),
        sixty: Some(hit.sixty),
        held_ms,
        whose: Some(whose),
        notes,
        text,
    }
}

pub fn admission(
    r: &Readings,
    l: &Limits,
    running: u32,
    configured_cap: u32,
    h: &History,
) -> Decision {
    let reason = reason_of(r, l, h);
    let effective_cap = match h.state {
        PressureState::Critical => 0,
        PressureState::Pressure => {
            let base = pressure_cap(r, l, configured_cap);
            let cap = if h.foreign { base.max(running.min(configured_cap)) } else { base };
            if configured_cap == 0 { 0 } else { cap.max(1) }
        }
        _ => configured_cap,
    };
    Decision { admit: running < effective_cap, effective_cap, reason }
}
