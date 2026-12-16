use agentbench_core::{DiskReading, Host, IoDevice, PressureReadings};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use sysinfo::System;
#[cfg(not(unix))]
use sysinfo::Disks;

/// How much memory the host says it can give now, in bytes, or none when it cannot say.
///
/// Linux reads MemAvailable, which is what the kernel says a program could start without swapping.
/// Elsewhere the same figure comes from sysinfo, which reads the platform's own facility.
pub fn mem_available() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb = meminfo(&text);
        return kb.get("MemAvailable").map(|v| v.saturating_mul(1024));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut sys = System::new();
        sys.refresh_memory();
        let available = sys.available_memory();
        (available > 0).then_some(available)
    }
}

pub fn sample() -> Host {
    let mut host = Host {
        load: System::load_average().map(|l| l.one as f32).unwrap_or_default(),
        cores: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1),
        ..Host::default()
    };
    if let Ok(mut sys) = System::new() {
        sys.refresh_memory();
        host.mem_total = sys.total_memory();
        host.mem_used = sys.total_memory().saturating_sub(sys.available_memory());
    }
    #[cfg(unix)]
    if let Some((free, total)) = crate::target_dirs::filesystem_space(Path::new("/")) {
        host.disk_total = total;
        host.disk_free = free;
    }
    #[cfg(not(unix))]
    if let Ok(disks) = Disks::new_with_refreshed_list() {
        let root = disks
            .iter()
            .find(|d| d.mount_point() == std::path::Path::new("/"))
            .or_else(|| disks.iter().max_by_key(|d| d.total_space()));
        if let Some(d) = root {
            host.disk_total = d.total_space();
            host.disk_free = d.available_space();
        }
    }
    host
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DiskCounters {
    ios: u64,
    writes: u64,
    write_ms: u64,
    weighted_ms: u64,
    sectors: u64,
    io_ms: u64,
}

type UnitCache = HashMap<((u32, u32), String, String), Option<crate::iodev::Unit>>;

pub struct Reader {
    root: PathBuf,
    cores: u32,
    live: bool,
    native: bool,
    last: HashMap<String, (i64, DiskCounters)>,
    vm: VecDeque<(i64, u64, u64)>,
    busy: HashMap<String, VecDeque<(i64, u64)>>,
    zfs: bool,
    units: std::cell::RefCell<UnitCache>,
    workers_of: Option<u32>,
    cpu_prev: Option<crate::loadread::CpuTicks>,
}

const SWAP_WINDOW_MS: i64 = 60_000;
const BUSY_WINDOW_MS: i64 = 60_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default()
}

fn vmstat_swap(text: &str) -> Option<(u64, u64)> {
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.trim().parse::<u64>().ok());
    Some((get("pswpin ")?, get("pswpout ")?))
}

impl Reader {
    pub fn system() -> Reader {
        Reader {
            root: PathBuf::from("/"),
            cores: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1),
            live: cfg!(any(target_os = "linux", windows, target_os = "macos")),
            native: cfg!(any(windows, target_os = "macos")),
            last: HashMap::new(),
            vm: VecDeque::new(),
            busy: HashMap::new(),
            zfs: true,
            units: Default::default(),
            workers_of: Some(std::process::id()),
            cpu_prev: None,
        }
    }

    pub fn at(root: &Path, cores: u32) -> Reader {
        Reader { root: root.to_path_buf(), cores: cores.max(1), live: true, native: false, last: HashMap::new(), vm: VecDeque::new(), busy: HashMap::new(), zfs: false, units: Default::default(), workers_of: None, cpu_prev: None }
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(path.trim_start_matches('/'))).ok()
    }

    pub fn sample(&mut self, devices: &[String]) -> PressureReadings {
        self.sample_at(devices, now_ms())
    }

    pub fn warm_up(&mut self, devices: &[String], gap: std::time::Duration) {
        self.sample(devices);
        std::thread::sleep(gap);
    }

    fn swap_rates(&mut self, text: &str, now: i64) -> (Option<f32>, Option<f32>) {
        let Some((pin, pout)) = vmstat_swap(text) else { return (None, None) };
        while self.vm.front().is_some_and(|(at, _, _)| now - at > SWAP_WINDOW_MS) {
            self.vm.pop_front();
        }
        let rates = self.vm.front().filter(|(at, _, _)| now > *at).map(|(at, i, o)| {
            let secs = (now - at) as f32 / 1000.0;
            (pin.saturating_sub(*i) as f32 / secs, pout.saturating_sub(*o) as f32 / secs)
        });
        self.vm.push_back((now, pin, pout));
        (rates.map(|r| r.0), rates.map(|r| r.1))
    }

    pub fn sample_at(&mut self, devices: &[String], now: i64) -> PressureReadings {
        let mut r = PressureReadings::default();
        if !self.live {
            return r;
        }
        if self.native {
            return self.native_sample(now);
        }
        if let Some(text) = self.read("/proc/pressure/cpu") {
            let p = psi(&text);
            (r.cpu_some10, r.cpu_some60) = (p.some10, p.some60);
            r.known = true;
        }
        if let Some(text) = self.read("/proc/pressure/memory") {
            let p = psi(&text);
            (r.memory_some10, r.memory_some60, r.memory_full10, r.memory_full60) = (p.some10, p.some60, p.full10, p.full60);
            r.known = true;
        }
        if let Some(text) = self.read("/proc/pressure/io") {
            let p = psi(&text);
            (r.io_some10, r.io_some60, r.io_full10, r.io_full60) = (p.some10, p.some60, p.full10, p.full60);
            r.known = true;
        }
        if let Some(text) = self.read("/proc/meminfo") {
            let kb = meminfo(&text);
            let get = |k: &str| kb.get(k).map(|v| v * 1024);
            r.mem_available = get("MemAvailable");
            r.mem_total = get("MemTotal");
            if let (Some(total), Some(free)) = (get("SwapTotal"), get("SwapFree")) {
                r.swap_used = Some(total.saturating_sub(free));
                r.swap_total = Some(total);
            }
            r.known |= r.mem_available.is_some();
        }
        if let Some(ticks) = self.read("/proc/stat").and_then(|t| crate::loadread::linux_cpu_ticks(&t)) {
            r.cpu_busy10 = self.cpu_prev.and_then(|p| crate::loadread::busy_between(p, ticks));
            self.cpu_prev = Some(ticks);
            r.known = true;
        }
        if let Some(load) = self.read("/proc/loadavg").and_then(|t| t.split_whitespace().next()?.parse::<f32>().ok()) {
            r.load_per_core = Some(load / self.cores as f32);
            r.known = true;
        }
        if let Some(text) = self.read("/proc/vmstat") {
            (r.swap_in_rate, r.swap_out_rate) = self.swap_rates(&text, now);
        }
        let mounts = self.read("/proc/self/mountinfo").map(|t| mountinfo(&t)).unwrap_or_default();
        r.swap_device = self.read("/proc/swaps").and_then(|t| swap_device(&t, &mounts));
        if let Some(stats) = self.read("/proc/diskstats") {
            let mut wanted = devices.to_vec();
            wanted.extend(r.swap_device.clone());
            r.disks = self.disks(&stats, &mounts, &wanted, now);
            r.io_devices = self.io_devices(&stats, &mounts, &wanted, now);
        }
        if let Some(root) = self.workers_of {
            r.worker_resident = Some(agent_core::limits::largest_child(root));
        }
        r
    }

    fn native_sample(&mut self, now: i64) -> PressureReadings {
        let raw = crate::osread::native_raw();
        let mut r = raw.memory;
        if let Some(ticks) = raw.cpu {
            r.cpu_busy10 = self.cpu_prev.and_then(|p| crate::loadread::busy_between(p, ticks));
            self.cpu_prev = Some(ticks);
            r.known = true;
        }
        if let Some((pin, pout)) = raw.swap_counts {
            (r.swap_in_rate, r.swap_out_rate) = self.swap_rates(&format!("pswpin {pin}\npswpout {pout}\n"), now);
        }
        let mut seen = std::collections::HashSet::new();
        for d in raw.disks {
            seen.insert(d.name.clone());
            if let Some((busy10, busy60)) = self.busy_of(&d.name, d.busy_ms, now) {
                r.io_devices.push(IoDevice { device: d.name.clone(), paths: vec![], busy10, busy60, ignored: false });
            }
        }
        self.busy.retain(|k, _| seen.contains(k));
        if let Some(root) = self.workers_of {
            r.worker_resident = Some(agent_core::limits::largest_child(root));
        }
        r
    }

    fn pool_members(&self, pool: &str) -> Vec<String> {
        if self.zfs {
            return crate::iodev::zpool_members(pool);
        }
        self.read(&format!("zpool/{pool}")).map(|t| crate::iodev::pool_members_from_status(&t)).unwrap_or_default()
    }

    fn unit_for(&self, m: &Mount) -> Option<crate::iodev::Unit> {
        let key = (m.dev, m.source.clone(), m.fstype.clone());
        if let Some(hit) = self.units.borrow().get(&key) {
            return hit.clone();
        }
        let unit = crate::iodev::unit_of(&self.root, m.dev, &m.source, &m.fstype, &|p| self.pool_members(p));
        self.units.borrow_mut().insert(key, unit.clone());
        unit
    }

    pub fn unit_name(&self, path: &str) -> Option<String> {
        let mounts = self.read("/proc/self/mountinfo").map(|t| mountinfo(&t))?;
        let m = mount_of(&mounts, path)?;
        self.unit_for(m).map(|u| u.name)
    }

    fn busy_of(&mut self, disk: &str, io_ms: u64, now: i64) -> Option<(f32, f32)> {
        let samples = self.busy.entry(disk.to_string()).or_default();
        while samples.front().is_some_and(|(at, _)| now - at > BUSY_WINDOW_MS) {
            samples.pop_front();
        }
        let pct = |(at, ms): &(i64, u64)| (now > *at).then(|| (io_ms.saturating_sub(*ms) as f32 * 100.0 / (now - at) as f32).min(100.0));
        let out = samples.back().and_then(pct).zip(samples.front().and_then(pct));
        samples.push_back((now, io_ms));
        out
    }

    fn io_devices(&mut self, stats: &str, mounts: &[Mount], wanted: &[String], now: i64) -> Vec<IoDevice> {
        let rows = diskstats(stats);
        let mut units: Vec<(crate::iodev::Unit, Vec<String>, bool)> = Vec::new();
        let mut add = |unit: crate::iodev::Unit, point: String, matters: bool| match units.iter_mut().find(|u| u.0.name == unit.name) {
            Some(u) => {
                if matters && !u.2 {
                    u.1.clear();
                }
                if !u.1.contains(&point) && (matters || !u.2) {
                    u.1.push(point);
                }
                u.2 |= matters;
            }
            None => units.push((unit, vec![point], matters)),
        };
        for m in mounts.iter().filter(|m| crate::iodev::is_disk_mount(&m.source, &m.fstype) && !m.point.starts_with("/boot")) {
            if let Some(unit) = self.unit_for(m) {
                add(unit, m.point.clone(), false);
            }
        }
        for path in wanted {
            if !path.contains('/') {
                let members = crate::iodev::disks_named(&self.root, path);
                if !members.is_empty() {
                    add(crate::iodev::Unit { name: members.join("+"), members }, format!("swap on {path}"), true);
                }
                continue;
            }
            let Some(m) = mount_of(mounts, path) else { continue };
            if let Some(unit) = self.unit_for(m) {
                add(unit, m.point.clone(), true);
            } else if let Some(row) = find_row(&rows, mounts, path) {
                let members = crate::iodev::disks_named(&self.root, &row.name);
                if !members.is_empty() {
                    add(crate::iodev::Unit { name: members.join("+"), members }, m.point.clone(), true);
                }
            }
        }
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (unit, paths, matters) in units {
            let mut worst: Option<(f32, f32)> = None;
            for member in &unit.members {
                let Some(row) = rows.iter().find(|r| &r.name == member) else { continue };
                seen.insert(member.clone());
                if let Some((ten, sixty)) = self.busy_of(member, row.counters.io_ms, now) {
                    worst = Some(worst.map_or((ten, sixty), |w| (w.0.max(ten), w.1.max(sixty))));
                }
            }
            if let Some((busy10, busy60)) = worst {
                out.push(IoDevice { device: unit.name, paths, busy10, busy60, ignored: !matters });
            }
        }
        self.busy.retain(|k, _| seen.contains(k));
        out
    }

    fn disks(&mut self, stats: &str, mounts: &[Mount], devices: &[String], now: i64) -> Vec<DiskReading> {
        let rows = diskstats(stats);
        let mut out: Vec<DiskReading> = Vec::new();
        for path in devices {
            let Some(row) = find_row(&rows, mounts, path) else { continue };
            if out.iter().any(|d| d.device == row.name) {
                continue;
            }
            let (at, prev) = self.last.insert(row.name.clone(), (now, row.counters)).unwrap_or((now, DiskCounters::default()));
            let d = |a: u64, b: u64| a.saturating_sub(b) as f32;
            let writes = d(row.counters.writes, prev.writes);
            let ios = d(row.counters.ios, prev.ios);
            let secs = (now - at) as f32 / 1000.0;
            out.push(DiskReading {
                device: row.name.clone(),
                path: path.clone(),
                write_ms: if writes > 0.0 { d(row.counters.write_ms, prev.write_ms) / writes } else { 0.0 },
                queue_ms: if ios > 0.0 { d(row.counters.weighted_ms, prev.weighted_ms) / ios } else { 0.0 },
                bytes_rate: if secs > 0.0 { d(row.counters.sectors, prev.sectors) * 512.0 / secs } else { 0.0 },
            });
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct MemoryStatus {
    pub total_physical: u64,
    pub available_physical: u64,
    pub commit_limit: u64,
    pub commit_available: u64,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn windows_readings(m: MemoryStatus) -> PressureReadings {
    let commit_charge = m.commit_limit.saturating_sub(m.commit_available);
    let pagefile = m.commit_limit.saturating_sub(m.total_physical);
    PressureReadings {
        known: true,
        mem_available: Some(m.available_physical),
        mem_total: Some(m.total_physical),
        swap_total: Some(pagefile),
        swap_used: Some(commit_charge.saturating_sub(m.total_physical).min(pagefile)),
        ..PressureReadings::default()
    }
}

#[cfg(windows)]
fn memory_status() -> Option<MemoryStatus> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    s.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some(MemoryStatus {
        total_physical: s.ullTotalPhys,
        available_physical: s.ullAvailPhys,
        commit_limit: s.ullTotalPageFile,
        commit_available: s.ullAvailPageFile,
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn sysinfo_readings() -> PressureReadings {
    let Ok(mut system) = sysinfo::System::new() else {
        return PressureReadings::default();
    };
    system.refresh_memory();
    let cores = std::thread::available_parallelism().map(|n| n.get() as f64).unwrap_or(1.0);
    let load = sysinfo::System::load_average().map(|l| l.one).ok();
    PressureReadings {
        known: true,
        mem_available: Some(system.available_memory()),
        mem_total: Some(system.total_memory()),
        swap_total: Some(system.total_swap()),
        swap_used: Some(system.used_swap()),
        load_per_core: load.map(|l| (l / cores) as f32),
        ..PressureReadings::default()
    }
}

#[cfg(windows)]
pub(crate) fn windows_memory_readings() -> Option<PressureReadings> {
    memory_status().map(windows_readings)
}

pub fn default_devices() -> Vec<String> {
    let mut out = vec![std::env::var("TMPDIR").ok().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| std::env::temp_dir().display().to_string())];
    if let Some(parent) = std::env::var("CARGO_TARGET_DIR")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .and_then(|t| Path::new(&t).parent().map(|p| p.display().to_string()))
    {
        out.push(parent);
    }
    out
}

#[derive(Default)]
struct Psi {
    some10: Option<f32>,
    some60: Option<f32>,
    full10: Option<f32>,
    full60: Option<f32>,
}

fn psi(text: &str) -> Psi {
    let mut p = Psi::default();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let kind = words.next();
        let mut avg10 = None;
        let mut avg60 = None;
        for w in words {
            if let Some(v) = w.strip_prefix("avg10=") {
                avg10 = v.parse().ok();
            } else if let Some(v) = w.strip_prefix("avg60=") {
                avg60 = v.parse().ok();
            }
        }
        match kind {
            Some("some") => (p.some10, p.some60) = (avg10, avg60),
            Some("full") => (p.full10, p.full60) = (avg10, avg60),
            _ => {}
        }
    }
    p
}

fn meminfo(text: &str) -> HashMap<String, u64> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_string(), v.split_whitespace().next()?.parse().ok()?))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
struct Mount {
    dev: (u32, u32),
    point: String,
    source: String,
    fstype: String,
}

fn unescape(s: &str) -> String {
    s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\")
}

fn mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let (head, tail) = l.split_once(" - ")?;
            let f: Vec<&str> = head.split_whitespace().collect();
            let (maj, min) = f.get(2)?.split_once(':')?;
            Some(Mount {
                dev: (maj.parse().ok()?, min.parse().ok()?),
                point: unescape(f.get(4)?),
                source: tail.split_whitespace().nth(1).unwrap_or_default().to_string(),
                fstype: tail.split_whitespace().next().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

fn mount_of<'a>(mounts: &'a [Mount], path: &str) -> Option<&'a Mount> {
    let path = std::fs::canonicalize(path).map(|p| p.display().to_string()).unwrap_or_else(|_| path.to_string());
    mounts
        .iter()
        .filter(|m| {
            m.point == "/"
                || path == m.point
                || path.strip_prefix(&m.point).is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|m| m.point.len())
}

fn short(source: &str) -> String {
    source.rsplit('/').next().unwrap_or(source).to_string()
}

fn swap_device(text: &str, mounts: &[Mount]) -> Option<String> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let used: u64 = f.get(3)?.parse().ok()?;
            let name = unescape(f.first()?);
            let device = if f.get(1) == Some(&"partition") {
                short(&name)
            } else {
                mount_of(mounts, &name).map(|m| short(&m.source)).unwrap_or(name)
            };
            Some((used, device))
        })
        .max_by_key(|(used, _)| *used)
        .map(|(_, d)| d)
}

struct Row {
    dev: (u32, u32),
    name: String,
    counters: DiskCounters,
}

fn diskstats(text: &str) -> Vec<Row> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok());
            Some(Row {
                dev: (n(0)? as u32, n(1)? as u32),
                name: f.get(2)?.to_string(),
                counters: DiskCounters {
                    ios: n(3)? + n(7)?,
                    writes: n(7)?,
                    write_ms: n(10)?,
                    weighted_ms: n(13)?,
                    sectors: n(5)? + n(9)?,
                    io_ms: n(12).unwrap_or_default(),
                },
            })
        })
        .collect()
}

fn find_row<'a>(rows: &'a [Row], mounts: &[Mount], wanted: &str) -> Option<&'a Row> {
    if let Some(row) = rows.iter().find(|r| r.name == short(wanted) && !wanted.contains('/')) {
        return Some(row);
    }
    let m = mount_of(mounts, wanted)?;
    rows.iter().find(|r| r.dev == m.dev).or_else(|| rows.iter().find(|r| r.name == short(&m.source)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_host_reports_memory_disk_and_cores() {
        let h = super::sample();
        assert!(h.mem_total > 0 && h.mem_used <= h.mem_total);
        assert!(h.disk_total > 0 && h.disk_free <= h.disk_total);
        assert!(h.cores >= 1);
        assert!(h.mem_percent() <= 100 && h.disk_percent() <= 100);
    }

    pub(crate) fn fake_proc(dir: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    const MOUNTS: &str = "22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
        40 22 259:5 / /mnt/data rw,relatime shared:2 - ext4 /dev/nvme1n1p1 rw\n\
        41 22 0:30 / /proc rw - proc proc rw\n";

    fn desktop(dir: &Path, written: u64, write_ms: u64) {
        fake_proc(
            dir,
            &[
                ("proc/pressure/cpu", "some avg10=12.50 avg60=41.00 avg300=30.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"),
                ("proc/pressure/memory", "some avg10=3.10 avg60=2.00 avg300=1.00 total=1\nfull avg10=1.50 avg60=1.00 avg300=0.50 total=1\n"),
                ("proc/pressure/io", "some avg10=22.00 avg60=21.00 avg300=20.00 total=1\nfull avg10=21.00 avg60=19.50 avg300=18.00 total=1\n"),
                ("proc/meminfo", "MemTotal:       65000000 kB\nMemAvailable:    9375000 kB\nSwapTotal:      50331648 kB\nSwapFree:       30331648 kB\n"),
                ("proc/loadavg", "24.00 21.00 20.00 3/2000 12345\n"),
                ("proc/swaps", "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/mnt/data/swapfile                      file\t\t50331644\t20000000\t-2\n"),
                ("proc/self/mountinfo", MOUNTS),
                (
                    "proc/diskstats",
                    &format!(
                        " 259       2 nvme0n1p2 100 0 800 50 100 0 800 80 0 100 130 0 0 0 0\n 259       5 nvme1n1p1 1000 0 8000 500 {written} 0 9000 {write_ms} 3 900 {} 0 0 0 0\n",
                        write_ms + 500
                    ),
                ),
            ],
        );
    }

    #[test]
    fn the_reader_parses_pressure_memory_swap_load_and_the_swap_device() {
        let dir = tempfile::tempdir().unwrap();
        desktop(dir.path(), 1000, 15_000);
        let r = Reader::at(dir.path(), 48).sample(&["/mnt/data/cargo-target".into()]);
        assert!(r.known);
        assert_eq!((r.io_full10, r.io_some60, r.memory_full10, r.cpu_some60), (Some(21.0), Some(21.0), Some(1.5), Some(41.0)));
        assert_eq!(r.mem_available, Some(9_375_000 * 1024));
        assert_eq!(r.swap_used, Some(20_000_000 * 1024));
        assert_eq!(r.swap_total, Some(50_331_648 * 1024));
        assert_eq!(r.load_per_core, Some(0.5));
        assert_eq!(r.swap_device.as_deref(), Some("nvme1n1p1"));
        assert_eq!(r.disks.len(), 1);
        assert_eq!(r.disks[0].device, "nvme1n1p1");
        assert_eq!(r.disks[0].write_ms, 15.0);
    }

    #[test]
    fn disk_latency_is_measured_between_samples() {
        let dir = tempfile::tempdir().unwrap();
        desktop(dir.path(), 1000, 1000);
        let mut reader = Reader::at(dir.path(), 48);
        reader.sample(&["/mnt/data".into(), "/mnt/data/x".into(), "/".into()]);
        desktop(dir.path(), 1100, 2500);
        let r = reader.sample(&["/mnt/data".into(), "/".into()]);
        let data = r.disks.iter().find(|d| d.device == "nvme1n1p1").unwrap();
        assert_eq!(data.write_ms, 15.0);
        assert_eq!(r.disks.len(), 2, "{:?}", r.disks);
    }

    #[cfg(unix)]
    fn fake_sys(dir: &Path) {
        use std::os::unix::fs::symlink;
        let dev = |p: &str| std::fs::create_dir_all(dir.join("sys/devices").join(p)).unwrap();
        let link = |from: &str, to: &str| {
            std::fs::create_dir_all(dir.join(from).parent().unwrap()).unwrap();
            symlink(dir.join("sys/devices").join(to), dir.join(from)).unwrap();
        };
        for disk in ["nvme0n1", "nvme1n1", "sda", "sdb"] {
            dev(disk);
            link(&format!("sys/class/block/{disk}"), disk);
        }
        for (part, disk, num) in [("nvme0n1p2", "nvme0n1", "259:2"), ("nvme1n1p1", "nvme1n1", "259:5")] {
            dev(&format!("{disk}/{part}"));
            std::fs::write(dir.join("sys/devices").join(disk).join(part).join("partition"), "1").unwrap();
            link(&format!("sys/class/block/{part}"), &format!("{disk}/{part}"));
            link(&format!("sys/dev/block/{num}"), &format!("{disk}/{part}"));
        }
    }

    #[cfg(unix)]
    const ZFS_MOUNTS: &str = "22 1 259:2 / / rw - ext4 /dev/nvme0n1p2 rw\n\
        40 22 259:5 / /mnt/data rw - ext4 /dev/nvme1n1p1 rw\n\
        50 22 0:50 / /core rw - zfs core/media rw\n";

    #[cfg(unix)]
    fn stats(nvme0: u64, nvme1: u64, sda: u64, sdb: u64) -> String {
        let row = |maj: u32, min: u32, name: &str, ticks: u64| format!(" {maj} {min} {name} 1 0 8 5 1 0 8 5 0 {ticks} {ticks} 0 0 0 0\n");
        [row(259, 0, "nvme0n1", nvme0), row(259, 1, "nvme1n1", nvme1), row(8, 0, "sda", sda), row(8, 16, "sdb", sdb)].concat()
    }

    #[cfg(unix)]
    fn io_rig(first: &str) -> (tempfile::TempDir, Reader) {
        let dir = tempfile::tempdir().unwrap();
        fake_sys(dir.path());
        fake_proc(
            dir.path(),
            &[
                ("proc/self/mountinfo", ZFS_MOUNTS),
                ("proc/diskstats", first),
                ("zpool/core", "  pool: core\n config:\n\tNAME  STATE\n\tcore  ONLINE\n\t  raidz1-0  ONLINE\n\t    sda  ONLINE\n\t    sdb  ONLINE\n"),
            ],
        );
        let reader = Reader::at(dir.path(), 8);
        (dir, reader)
    }

    #[cfg(unix)]
    #[test]
    fn the_sys_tree_is_read_once_per_device_not_every_tick() {
        let (dir, mut reader) = io_rig(&stats(0, 0, 0, 0));
        let wanted = ["/mnt/data".to_string()];
        reader.sample_at(&wanted, 0);
        fake_proc(dir.path(), &[("proc/diskstats", &stats(0, 50, 0, 0))]);
        let first = reader.sample_at(&wanted, 5_000);
        assert!(first.io_devices.iter().any(|d| d.device == "nvme1n1"));
        std::fs::remove_dir_all(dir.path().join("sys")).unwrap();
        fake_proc(dir.path(), &[("proc/diskstats", &stats(0, 100, 0, 0))]);
        let second = reader.sample_at(&wanted, 10_000);
        assert!(second.io_devices.iter().any(|d| d.device == "nvme1n1"), "{:?}", second.io_devices);
    }

    #[cfg(unix)]
    #[test]
    fn free_space_reads_the_filesystem_without_listing_disks() {
        let dir = tempfile::tempdir().unwrap();
        let (free, total) = crate::target_dirs::filesystem_space(dir.path()).unwrap();
        assert!(total > 0 && free <= total);
        assert!(crate::target_dirs::filesystem_space(&dir.path().join("missing")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_zfs_pool_busy_alone_is_ignored_and_named_by_its_mount() {
        let (dir, mut reader) = io_rig(&stats(0, 0, 0, 0));
        let wanted = ["/mnt/data/cargo-target".to_string(), "/tmp".to_string()];
        reader.sample_at(&wanted, 0);
        fake_proc(dir.path(), &[("proc/diskstats", &stats(300, 0, 9900, 9800))]);
        let r = reader.sample_at(&wanted, 10_000);
        let core = r.io_devices.iter().find(|d| d.device == "core").expect("the pool is a unit");
        assert!(core.ignored && core.busy10 >= 98.0, "{core:?}");
        assert_eq!(core.paths, vec!["/core".to_string()]);
        let data = r.io_devices.iter().find(|d| d.device == "nvme1n1").unwrap();
        assert!(!data.ignored && data.busy10 == 0.0 && data.paths == vec!["/mnt/data".to_string()], "{data:?}");
        assert_eq!(data.paths, vec!["/mnt/data".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_worktree_on_the_pool_counts_it() {
        let (dir, mut reader) = io_rig(&stats(0, 0, 0, 0));
        let wanted = ["/mnt/data".to_string(), "/core/work/tree".to_string()];
        reader.sample_at(&wanted, 0);
        fake_proc(dir.path(), &[("proc/diskstats", &stats(0, 0, 9000, 9000))]);
        let r = reader.sample_at(&wanted, 10_000);
        assert!(r.io_devices.iter().any(|d| d.device == "core" && !d.ignored), "{:?}", r.io_devices);
    }

    #[cfg(unix)]
    #[test]
    fn a_device_that_disappears_is_dropped() {
        let (dir, mut reader) = io_rig(&stats(0, 0, 0, 0));
        let wanted = ["/mnt/data".to_string()];
        reader.sample_at(&wanted, 0);
        let only_nvme = " 259 1 nvme1n1 1 0 8 5 1 0 8 5 0 10 10 0 0 0 0\n 259 0 nvme0n1 1 0 8 5 1 0 8 5 0 10 10 0 0 0 0\n";
        fake_proc(dir.path(), &[("proc/diskstats", only_nvme)]);
        let r = reader.sample_at(&wanted, 10_000);
        assert!(r.io_devices.iter().all(|d| d.device != "core"), "{:?}", r.io_devices);
        assert!(!reader.busy.contains_key("sda"));
    }

    #[test]
    fn zpool_status_members_are_the_disks_only() {
        let text = "\tNAME  STATE\n\tcore  ONLINE\n\t  raidz1-0  ONLINE\n\t    sda  ONLINE\n\t    /dev/sdb1  ONLINE\n\t    nvme2n1p3 ONLINE\n";
        assert_eq!(crate::iodev::pool_members_from_status(text), vec!["sda", "sdb1", "nvme2n1p3"]);
    }

    #[test]
    fn a_swap_partition_is_named_by_itself() {
        let text = "Filename Type Size Used Priority\n/dev/sda2 partition 100 50 -2\n/mnt/data/swapfile file 100 10 -3\n";
        assert_eq!(swap_device(text, &mountinfo(MOUNTS)).as_deref(), Some("sda2"));
    }

    #[test]
    fn swap_rates_come_from_vmstat_deltas_over_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let mut reader = Reader::at(dir.path(), 4);
        let vm = |i: u64, o: u64| format!("pgfault 5\npswpin {i}\npswpout {o}\npswpoutx 9\n");
        fake_proc(dir.path(), &[("proc/vmstat", &vm(1000, 2000))]);
        let first = reader.sample_at(&[], 0);
        assert_eq!((first.swap_in_rate, first.swap_out_rate), (None, None));
        fake_proc(dir.path(), &[("proc/vmstat", &vm(1000, 152_000))]);
        let r = reader.sample_at(&[], 30_000);
        assert_eq!((r.swap_in_rate, r.swap_out_rate), (Some(0.0), Some(5000.0)));
    }

    #[test]
    fn the_swap_device_is_always_read_with_its_byte_rate() {
        let dir = tempfile::tempdir().unwrap();
        desktop(dir.path(), 1000, 1000);
        let mut reader = Reader::at(dir.path(), 48);
        reader.sample_at(&["/".into()], 0);
        let stats = " 259       2 nvme0n1p2 100 0 800 50 100 0 800 80 0 100 130 0 0 0 0\n 259       5 nvme1n1p1 1000 0 28000 500 1100 0 9000 2500 3 900 3000 0 0 0 0\n";
        fake_proc(dir.path(), &[("proc/diskstats", stats)]);
        let r = reader.sample_at(&["/".into()], 10_000);
        let swap = r.disks.iter().find(|d| d.device == "nvme1n1p1").expect("the swap device is read");
        assert_eq!(swap.bytes_rate, 20_000.0 * 512.0 / 10.0);
        assert_eq!(swap.write_ms, 15.0);
    }

    #[test]
    fn windows_memory_is_available_physical_and_the_commit_beyond_ram() {
        let gib = 1u64 << 30;
        let r = windows_readings(MemoryStatus {
            total_physical: 32 * gib,
            available_physical: 20 * gib,
            commit_limit: 40 * gib,
            commit_available: 3 * gib,
        });
        assert!(r.known);
        assert_eq!(r.mem_available, Some(20 * gib));
        assert_eq!(r.swap_total, Some(8 * gib));
        assert_eq!(r.swap_used, Some(5 * gib));
        assert_eq!((r.memory_some10, r.memory_full10, r.io_some10, r.cpu_some10), (None, None, None, None));
    }

    #[test]
    fn windows_commit_under_ram_is_no_swap_use() {
        let gib = 1u64 << 30;
        let r = windows_readings(MemoryStatus {
            total_physical: 32 * gib,
            available_physical: 30 * gib,
            commit_limit: 40 * gib,
            commit_available: 35 * gib,
        });
        assert_eq!(r.swap_used, Some(0));
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_reader_reads_the_host_memory() {
        let r = Reader::system().sample(&[]);
        assert!(r.known);
        assert!(r.mem_available.is_some_and(|m| m > 0));
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn sysinfo_readings_carry_memory_swap_and_load() {
        let r = sysinfo_readings();
        assert!(r.known);
        assert!(r.mem_available.is_some_and(|m| m > 0));
        assert!(r.swap_total.is_some() && r.swap_used.is_some());
        assert!(r.load_per_core.is_some());
    }

    #[test]
    fn a_missing_proc_reads_unknown_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let r = Reader::at(dir.path(), 4).sample(&default_devices());
        assert!(!r.known);
        assert_eq!(r, PressureReadings::default());
    }
}
