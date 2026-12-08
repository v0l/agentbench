use agentbench_core::PressureState;
use agentbench_server::admission::{
    DiskLoad, History, Limits, Measure, Readings, Whose, admission,
};

const GIB: u64 = 1 << 30;

struct Row {
    name: &'static str,
    disk: Option<(f32, f32)>,
    cpu: Option<(f32, f32)>,
    ram: Option<(f32, f32)>,
    swap_rate: f32,
    swap_space: Option<f32>,
    hold_secs: i64,
    ignored_disk: Option<f32>,
    running: u32,
    cap: u32,
    line: Option<(f32, f32, f32)>,
    foreign: bool,
    admit: bool,
    effective_cap: u32,
    measure: Option<Measure>,
}

impl Row {
    fn new(name: &'static str) -> Row {
        Row {
            name,
            disk: Some((5.0, 5.0)),
            cpu: Some((5.0, 5.0)),
            ram: Some((30.0, 30.0)),
            swap_rate: 0.0,
            swap_space: Some(0.0),
            hold_secs: 600,
            ignored_disk: None,
            running: 0,
            cap: 8,
            line: None,
            foreign: true,
            admit: true,
            effective_cap: 8,
            measure: None,
        }
    }
    fn disk(mut self, ten: f32, sixty: f32) -> Row {
        self.disk = Some((ten, sixty));
        self
    }
    fn cpu(mut self, ten: f32, sixty: f32) -> Row {
        self.cpu = Some((ten, sixty));
        self
    }
    fn ram(mut self, ten: f32, sixty: f32) -> Row {
        self.ram = Some((ten, sixty));
        self
    }
    fn hold(mut self, secs: i64) -> Row {
        self.hold_secs = secs;
        self
    }
    fn running(mut self, n: u32) -> Row {
        self.running = n;
        self
    }
    fn swap(mut self, rate: f32, space: f32) -> Row {
        self.swap_rate = rate;
        self.swap_space = Some(space);
        self
    }
    fn line(mut self, disk: f32, cpu: f32, ram: f32) -> Row {
        self.line = Some((disk, cpu, ram));
        self
    }
    fn ours(mut self) -> Row {
        self.foreign = false;
        self
    }
    fn expect(mut self, admit: bool, cap: u32, measure: Option<Measure>) -> Row {
        self.admit = admit;
        self.effective_cap = cap;
        self.measure = measure;
        self
    }
}

fn readings(row: &Row) -> Readings {
    let mut disks = vec![DiskLoad {
        device: "nvme0n1".into(),
        paths: vec!["/".into()],
        counted: true,
        busy: row.disk,
    }];
    if let Some(busy) = row.ignored_disk {
        disks.push(DiskLoad {
            device: "core".into(),
            paths: vec!["/core".into()],
            counted: false,
            busy: Some((busy, busy)),
        });
    }
    let whose = |m: Measure| {
        let w = if row.foreign {
            Whose::Others("transmission-da".into())
        } else {
            Whose::Workers("#9 build".into())
        };
        (m, w)
    };
    Readings {
        cpu: row.cpu,
        ram: row.ram,
        disks,
        swap_space_pct: row.swap_space,
        swap_rate: Some(row.swap_rate),
        mem_available: Some(25 * GIB),
        largest_worker: Some(4 * GIB),
        memory_stall: Some((0.0, 0.0)),
        owners: [
            whose(Measure::Disk),
            whose(Measure::Cpu),
            whose(Measure::Ram),
            whose(Measure::SwapSpace),
        ]
        .into_iter()
        .collect(),
    }
}

fn limits(row: &Row) -> Limits {
    let mut l = Limits::default();
    if let Some((d, c, r)) = row.line {
        (l.disk_pct, l.cpu_pct, l.ram_pct) = (d, c, r);
    }
    l
}

fn drive(row: &Row, r: &Readings, l: &Limits) -> History {
    let mut h = History::default();
    let mut t = 0;
    while t <= row.hold_secs * 1000 {
        h.observe(r, l, row.cap, t);
        t += 1000;
    }
    h
}

fn rows() -> Vec<Row> {
    let m = Some;
    vec![
        Row::new("all idle"),
        Row::new("today's primary")
            .disk(49.0, 31.0)
            .cpu(11.0, 11.0)
            .ram(78.0, 78.0)
            .swap(260.0, 70.0),
        Row::new("today's i9").disk(60.0, 60.0).cpu(10.0, 10.0).ram(28.0, 28.0),
        Row::new("every measure at 79.9").disk(79.9, 79.9).cpu(79.9, 79.9).ram(79.9, 79.9),
        Row::new("disk 80 held 59 s").disk(80.0, 80.0).hold(59),
        Row::new("cpu 80 held 59 s").cpu(80.0, 80.0).hold(59),
        Row::new("ram 80 held 59 s").ram(80.0, 80.0).hold(59),
        Row::new("disk 80 held 60 s").disk(80.0, 80.0).hold(60).expect(true, 4, m(Measure::Disk)),
        Row::new("cpu 80 held 60 s").cpu(80.0, 80.0).hold(60).expect(true, 4, m(Measure::Cpu)),
        Row::new("ram 80 held 60 s").ram(80.0, 80.0).hold(60).expect(true, 4, m(Measure::Ram)),
        Row::new("85 on the 10 s average only").disk(85.0, 40.0).cpu(85.0, 40.0).ram(85.0, 40.0),
        Row::new("85 on the 60 s average only").disk(40.0, 85.0).cpu(40.0, 85.0).ram(40.0, 85.0),
        Row::new("a 30 s spike").disk(95.0, 95.0).hold(30),
        Row::new("an ignored device at 99"),
        Row::new("a counted device at 99").disk(99.0, 99.0).expect(true, 4, m(Measure::Disk)),
        Row::new("swap activity high with ram and disk under 80")
            .swap(90_000.0, 40.0)
            .ram(70.0, 70.0)
            .disk(60.0, 60.0),
        Row::new("swap space at 86 percent").swap(100.0, 86.0).expect(
            true,
            4,
            m(Measure::SwapSpace),
        ),
        Row::new("pressure with 0 running admits one").disk(90.0, 90.0).expect(
            true,
            4,
            m(Measure::Disk),
        ),
        Row::new("pressure with 3 running at the halved cap of 3")
            .disk(90.0, 90.0)
            .running(3)
            .ours()
            .expect(false, 3, m(Measure::Disk)),
        Row::new("pressure with 1 running and room").disk(90.0, 90.0).running(1).expect(
            true,
            4,
            m(Measure::Disk),
        ),
        Row::new("pressure, cap 1, 0 running").disk(90.0, 90.0).expect(true, 1, m(Measure::Disk)),
        Row::new("foreign load above the line").disk(90.0, 90.0).running(2).expect(
            true,
            4,
            m(Measure::Disk),
        ),
        Row::new("foreign load never cuts below the running count")
            .cpu(90.0, 90.0)
            .running(8)
            .expect(false, 8, m(Measure::Cpu)),
        Row::new("our own sessions above the line").cpu(90.0, 90.0).running(4).ours().expect(
            false,
            4,
            m(Measure::Cpu),
        ),
        Row::new("disk reading absent"),
        Row::new("cpu reading absent"),
        Row::new("ram reading absent"),
        Row::new("every reading absent"),
        Row::new("a windows style host with memory only"),
        Row::new("line 90 with disk at 85").disk(85.0, 85.0).line(90.0, 80.0, 80.0),
        Row::new("line 50 with disk at 55")
            .disk(55.0, 55.0)
            .line(50.0, 80.0, 80.0)
            .hold(60)
            .expect(true, 4, m(Measure::Disk)),
        Row::new("a line of 100 never blocks")
            .disk(100.0, 100.0)
            .cpu(100.0, 100.0)
            .ram(100.0, 100.0)
            .line(100.0, 100.0, 100.0),
        Row::new("a line of 1 blocks on any sustained load")
            .disk(2.0, 2.0)
            .line(1.0, 80.0, 80.0)
            .expect(true, 4, m(Measure::Disk)),
    ]
}

fn adjust(row: &mut Row) {
    match row.name {
        "an ignored device at 99" => row.ignored_disk = Some(99.0),
        "disk reading absent" => row.disk = None,
        "cpu reading absent" => row.cpu = None,
        "ram reading absent" => row.ram = None,
        "every reading absent" => (row.disk, row.cpu, row.ram) = (None, None, None),
        "a windows style host with memory only" => (row.disk, row.cpu) = (None, None),
        "pressure, cap 1, 0 running" => row.cap = 1,
        "pressure with 3 running at the halved cap of 3" => row.cap = 6,
        "foreign load never cuts below the running count" => row.cap = 8,
        _ => {}
    }
}

#[test]
fn the_table() {
    let mut failures = Vec::new();
    for mut row in rows() {
        adjust(&mut row);
        let r = readings(&row);
        let l = limits(&row);
        let h = drive(&row, &r, &l);
        let d = admission(&r, &l, row.running, row.cap, &h);
        let pressured = row.measure.is_some();
        let state_ok =
            pressured == (h.state != PressureState::Ok) || row.measure == Some(Measure::SwapSpace);
        let cap_ok = d.effective_cap == row.effective_cap;
        let admit_ok = d.admit == row.admit;
        let measure_ok = d.reason.measure == row.measure;
        if !(state_ok && cap_ok && admit_ok && measure_ok) {
            failures.push(format!(
                "{}: got admit {} cap {} measure {:?} state {:?} text {:?}; want admit {} cap {} measure {:?}",
                row.name, d.admit, d.effective_cap, d.reason.measure, h.state, d.reason.text, row.admit, row.effective_cap, row.measure
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn a_missing_reading_says_no_reading_and_is_never_pressure() {
    for field in ["cpu", "ram", "disk"] {
        let mut row = Row::new("missing");
        match field {
            "cpu" => row.cpu = None,
            "ram" => row.ram = None,
            _ => row.disk = None,
        }
        let r = readings(&row);
        let l = Limits::default();
        let h = drive(&row, &r, &l);
        let d = admission(&r, &l, 0, 8, &h);
        assert!(d.admit && d.effective_cap == 8 && h.state == PressureState::Ok, "{field}");
        assert!(
            d.reason.notes.iter().any(|n| n.contains("no reading")),
            "{field}: {:?}",
            d.reason.notes
        );
    }
}

#[test]
fn foreign_pressure_says_not_caused_by_workers_and_ours_says_ours() {
    let l = Limits::default();
    let foreign = Row::new("f").disk(90.0, 90.0);
    let r = readings(&foreign);
    let d = admission(&r, &l, 0, 8, &drive(&foreign, &r, &l));
    assert!(
        d.reason.text.contains("not caused by workers")
            && d.reason.text.contains("transmission-da"),
        "{}",
        d.reason.text
    );
    assert!(
        d.reason
            .text
            .contains("disk nvme0n1 (/) busy 90 percent over 10 s and 90 percent over 60 s"),
        "{}",
        d.reason.text
    );
    let ours = Row::new("o").disk(90.0, 90.0).ours();
    let r = readings(&ours);
    let d = admission(&r, &l, 0, 8, &drive(&ours, &r, &l));
    assert!(
        d.reason.text.contains("our sessions") && !d.reason.text.contains("not caused"),
        "{}",
        d.reason.text
    );
}

#[test]
fn critical_memory_refuses_every_start() {
    let row = Row::new("critical");
    let mut r = readings(&row);
    r.mem_available = Some(2 * GIB);
    r.largest_worker = Some(6 * GIB);
    let l = Limits::default();
    let mut h = History::default();
    let mut t = 0;
    while t <= 60_000 {
        h.observe(&r, &l, 8, t);
        t += 1000;
    }
    let d = admission(&r, &l, 0, 8, &h);
    assert!(
        !d.admit && d.effective_cap == 0 && d.reason.measure == Some(Measure::CriticalMemory),
        "{d:?}"
    );
}

#[test]
fn an_ignored_device_is_noted_and_never_counts() {
    let mut row = Row::new("ignored");
    row.ignored_disk = Some(99.0);
    let r = readings(&row);
    let l = Limits::default();
    let d = admission(&r, &l, 0, 8, &drive(&row, &r, &l));
    assert!(d.admit && d.effective_cap == 8);
    assert!(
        d.reason.notes.iter().any(|n| n.contains("ignored: /core (not used by workers)")),
        "{:?}",
        d.reason.notes
    );
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn pct(&mut self) -> f32 {
        (self.next() % 10_001) as f32 / 100.0
    }
    fn below(&mut self, line: f32) -> f32 {
        (self.pct() % line).min(line - 0.01)
    }
}

fn random(rng: &mut Lcg, under: bool) -> Row {
    let mut row = Row::new("random");
    let pair = |rng: &mut Lcg, under: bool| {
        if under {
            if rng.next().is_multiple_of(2) {
                (rng.below(80.0), rng.pct())
            } else {
                (rng.pct(), rng.below(80.0))
            }
        } else {
            (80.0 + (rng.pct() % 20.0), 80.0 + (rng.pct() % 20.0))
        }
    };
    row.disk = Some(pair(rng, under));
    row.cpu = Some(pair(rng, under));
    row.ram = Some(pair(rng, under));
    row.swap_rate = rng.pct() * 1000.0;
    row.swap_space = Some(rng.below(85.0));
    row.running = (rng.next() % 12) as u32;
    row.cap = (rng.next() % 12) as u32 + 1;
    row.foreign = rng.next().is_multiple_of(2);
    row.hold_secs = 600;
    row
}

#[test]
fn any_measure_under_its_line_on_either_average_admits_at_the_full_cap() {
    let mut rng = Lcg(2213);
    let l = Limits::default();
    for i in 0..10_000 {
        let mut row = random(&mut rng, true);
        row.running = row.running.min(row.cap.saturating_sub(1));
        if rng.next().is_multiple_of(3) {
            row.disk = None;
        }
        let r = readings(&row);
        let d = admission(&r, &l, row.running, row.cap, &drive(&row, &r, &l));
        assert!(
            d.admit && d.effective_cap == row.cap,
            "case {i}: disk {:?} cpu {:?} ram {:?} cap {} running {}: {d:?}",
            row.disk,
            row.cpu,
            row.ram,
            row.cap,
            row.running
        );
    }
}

#[test]
fn all_over_the_line_and_held_never_admits_more_than_the_effective_cap() {
    let mut rng = Lcg(80);
    let l = Limits::default();
    for i in 0..10_000 {
        let row = random(&mut rng, false);
        let r = readings(&row);
        let h = drive(&row, &r, &l);
        let d = admission(&r, &l, row.running, row.cap, &h);
        let ceiling =
            (row.cap / 2).max(1).max(if row.foreign { row.running.min(row.cap) } else { 0 });
        assert!(
            d.effective_cap <= ceiling.min(row.cap),
            "case {i}: {d:?} cap {} running {}",
            row.cap,
            row.running
        );
        assert!(!d.admit || row.running < d.effective_cap, "case {i}");
        assert!(d.effective_cap >= 1, "case {i}: one worker is always allowed");
    }
}
