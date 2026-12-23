use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

const DEFAULT_ROOT_SLICE: &str = "agentbench-workers";
pub const ROOT_SLICE_ENV: &str = "AGENTBENCH_WORKERS_SLICE";
pub const TEST_ROOT_PREFIX: &str = "abtest";

pub fn root_slice_from(env: Option<&str>) -> String {
    let clean: String =
        env.unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if clean.is_empty() { DEFAULT_ROOT_SLICE.to_string() } else { clean }
}

pub fn root_slice() -> &'static str {
    static ROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let env = std::env::var(ROOT_SLICE_ENV).ok();
        #[cfg(any(test, feature = "testing"))]
        if env.is_none() {
            #[cfg(target_os = "linux")]
            unsafe {
                libc::atexit(stop_test_root)
            };
            return test_root();
        }
        root_slice_from(env.as_deref())
    })
}

#[cfg(any(test, feature = "testing"))]
fn test_root() -> String {
    format!("{TEST_ROOT_PREFIX}{}", std::process::id())
}

#[cfg(all(target_os = "linux", any(test, feature = "testing")))]
extern "C" fn stop_test_root() {
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "stop", &format!("{}.slice", test_root())])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
pub const NOISE_MB: u64 = 256;
const MB: u64 = 1 << 20;

static CEILING_MB: RwLock<Option<u64>> = RwLock::new(None);
static DEFAULT_FLOOR_MB: RwLock<u64> = RwLock::new(0);
static TOTAL_MB: RwLock<Option<u64>> = RwLock::new(None);

pub fn total_mb() -> Option<u64> {
    *TOTAL_MB.read().unwrap_or_else(|e| e.into_inner())
}

pub fn set_total_mb(mb: Option<u64>) {
    *TOTAL_MB.write().unwrap_or_else(|e| e.into_inner()) = mb;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub applied_mb: Option<u64>,
    pub peak_bytes: u64,
    pub current_bytes: u64,
    applied_floor_mb: u64,
    held: bool,
    under_floor: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub session: String,
    pub cap_mb: Option<u64>,
    pub floor_mb: u64,
    pub current_mb: u64,
    pub peak_mb: u64,
}

#[derive(Debug, PartialEq)]
pub struct Decision {
    pub mb: u64,
    pub held_for_use: bool,
    pub under_floor: bool,
}

fn slices() -> &'static Mutex<HashMap<String, Slice>> {
    static SLICES: std::sync::OnceLock<Mutex<HashMap<String, Slice>>> = std::sync::OnceLock::new();
    SLICES.get_or_init(Default::default)
}

fn floors() -> &'static Mutex<HashMap<String, u64>> {
    static FLOORS: std::sync::OnceLock<Mutex<HashMap<String, u64>>> = std::sync::OnceLock::new();
    FLOORS.get_or_init(Default::default)
}

pub fn ceiling_mb() -> Option<u64> {
    *CEILING_MB.read().unwrap_or_else(|e| e.into_inner())
}

pub fn set_ceiling_mb(mb: Option<u64>) {
    *CEILING_MB.write().unwrap_or_else(|e| e.into_inner()) = mb;
}

pub fn default_floor_mb() -> u64 {
    *DEFAULT_FLOOR_MB.read().unwrap_or_else(|e| e.into_inner())
}

pub fn set_default_floor_mb(mb: u64) {
    *DEFAULT_FLOOR_MB.write().unwrap_or_else(|e| e.into_inner()) = mb;
}

pub fn set_floors(by_session: &HashMap<String, u64>) {
    let mut now = floors().lock().unwrap_or_else(|e| e.into_inner());
    *now = by_session.iter().map(|(s, mb)| (slice_name(s), *mb)).collect();
}

pub fn floor_mb(session: &str) -> u64 {
    let own = floors()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&slice_name(session))
        .copied()
        .unwrap_or(0);
    own.max(default_floor_mb())
}

pub fn effective_mb(asked: Option<u64>) -> Option<u64> {
    if asked.is_some() {
        return asked;
    }
    let ceiling = ceiling_mb()?;
    Some(total_mb().unwrap_or(ceiling))
}

pub fn decide(ceiling_mb: u64, floor_mb: u64, current_bytes: u64) -> Decision {
    let want = ceiling_mb.max(floor_mb);
    let in_use = current_bytes.div_ceil(MB);
    Decision {
        mb: want.max(in_use),
        held_for_use: in_use > want,
        under_floor: ceiling_mb < floor_mb,
    }
}

fn changed_enough(applied: Option<u64>, mb: u64) -> bool {
    applied.is_none_or(|a| a.abs_diff(mb) > NOISE_MB)
}

pub fn reconcile(
    all: &mut HashMap<String, Slice>,
    floors: &HashMap<String, u64>,
    ceiling_mb: u64,
    default_floor_mb: u64,
    read: &dyn Fn(&str) -> Option<(u64, u64)>,
    set: &mut dyn FnMut(&str, u64),
) -> Vec<String> {
    let root = format!("{}.slice", root_slice());
    all.entry(root.clone()).or_default();
    let child_floor = all
        .keys()
        .filter(|n| **n != root)
        .map(|n| floors.get(n).copied().unwrap_or(0))
        .max()
        .unwrap_or(0);
    let mut notes = Vec::new();
    let mut gone = Vec::new();
    for (name, s) in all.iter_mut() {
        let floor =
            if *name == root { child_floor } else { floors.get(name).copied().unwrap_or(0) }
                .max(default_floor_mb);
        let usage = read(name);
        if usage.is_none() && s.applied_mb.is_some() && *name != root {
            gone.push(name.clone());
            continue;
        }
        let (current, peak) = usage.unwrap_or((0, 0));
        s.current_bytes = current;
        s.peak_bytes = s.peak_bytes.max(peak).max(current);
        let d = decide(ceiling_mb, floor, current);
        if d.held_for_use && !s.held {
            notes.push(format!("{name} is held at {} MB, its current use, above the host ceiling of {ceiling_mb} MB", d.mb));
        }
        if d.under_floor && !s.under_floor {
            notes.push(format!("{name} is held at its floor of {floor} MB, above the host ceiling of {ceiling_mb} MB"));
        }
        s.held = d.held_for_use;
        s.under_floor = d.under_floor;
        if changed_enough(s.applied_mb, d.mb) || s.applied_floor_mb != floor {
            set(name, d.mb);
            s.applied_mb = Some(d.mb);
            s.applied_floor_mb = floor;
        }
    }
    for name in gone {
        all.remove(&name);
    }
    notes
}

pub fn ceiling_for(mem_total: u64, desktop: u64) -> u64 {
    mem_total.saturating_sub(desktop)
}

pub(crate) fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

pub fn desktop_resident(meminfo: &str, own_cgroup_current: Option<u64>) -> Option<u64> {
    let total = meminfo_bytes(meminfo, "MemTotal")?;
    let available = meminfo_bytes(meminfo, "MemAvailable")?;
    Some(total.saturating_sub(available).saturating_sub(own_cgroup_current.unwrap_or(0)))
}

#[cfg(target_os = "linux")]
fn manager_path() -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    let at = path.find("/user@")?;
    let end = path[at..].find(".service")?;
    Some(path[..at + end + 8].to_string())
}

#[cfg(target_os = "linux")]
fn own_cgroup_current() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    let current = |p: String| -> Option<u64> {
        std::fs::read_to_string(format!("/sys/fs/cgroup{p}/memory.current"))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let own = current(path.to_string())?;
    let workers =
        manager_path().and_then(|m| current(format!("{m}/{}.slice", root_slice()))).unwrap_or(0);
    Some(own + workers)
}

#[cfg(not(target_os = "linux"))]
fn own_cgroup_current() -> Option<u64> {
    None
}

pub fn host_desktop_and_total() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let total = meminfo_bytes(&text, "MemTotal")?;
    Some((desktop_resident(&text, own_cgroup_current())?, total))
}

pub fn host_ceiling_mb() -> Option<u64> {
    let (desktop, total) = host_desktop_and_total()?;
    Some(ceiling_for(total, desktop) >> 20)
}

pub fn slice_name(session: &str) -> String {
    let id: String = session.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{}-{id}.slice", root_slice())
}

#[cfg(target_os = "linux")]
fn set_max(slice: &str, mb: u64) {
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "set-property", "--runtime", slice])
        .arg(format!("MemoryMax={mb}M"))
        .arg("MemorySwapMax=0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(target_os = "linux"))]
fn set_max(_slice: &str, _mb: u64) {}

#[cfg(target_os = "linux")]
fn slice_usage(slice: &str) -> Option<(u64, u64)> {
    let out = std::process::Command::new("systemctl")
        .args([
            "--user",
            "show",
            slice,
            "-p",
            "LoadState",
            "-p",
            "ActiveState",
            "-p",
            "MemoryCurrent",
            "-p",
            "MemoryPeak",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_usage(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_usage(text: &str) -> Option<(u64, u64)> {
    let get = |key: &str| {
        text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(str::trim)
    };
    if get("ActiveState") != Some("active") {
        return None;
    }
    let number = |key: &str| get(key).and_then(|v| v.parse::<u64>().ok());
    let current = number("MemoryCurrent").unwrap_or(0);
    Some((current, number("MemoryPeak").unwrap_or(current)))
}

#[cfg(not(target_os = "linux"))]
fn slice_usage(_slice: &str) -> Option<(u64, u64)> {
    None
}

fn run_reconcile(ceiling: u64) -> Vec<String> {
    let by_slice = floors().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut all = slices().lock().unwrap_or_else(|e| e.into_inner());
    reconcile(&mut all, &by_slice, ceiling, default_floor_mb(), &slice_usage, &mut |n, mb| {
        set_max(n, mb)
    })
}

pub fn refresh() -> Vec<String> {
    match ceiling_mb() {
        Some(mb) => run_reconcile(mb),
        None => Vec::new(),
    }
}

pub fn usage() -> Vec<Usage> {
    let by_slice = floors().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let all = slices().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<Usage> = all
        .iter()
        .filter(|(n, _)| **n != format!("{}.slice", root_slice()))
        .map(|(n, s)| Usage {
            session: n
                .trim_start_matches(&format!("{}-", root_slice()))
                .trim_end_matches(".slice")
                .to_string(),
            cap_mb: s.applied_mb,
            floor_mb: by_slice.get(n).copied().unwrap_or(0).max(default_floor_mb()),
            current_mb: s.current_bytes >> 20,
            peak_mb: s.peak_bytes >> 20,
        })
        .collect();
    out.sort_by(|a, b| a.session.cmp(&b.session));
    out
}

pub fn slice_for(session: &str) -> Option<String> {
    let slice = slice_name(session);
    let Some(mb) = ceiling_mb() else { return Some(slice) };
    slices().lock().unwrap_or_else(|e| e.into_inner()).entry(slice.clone()).or_default();
    run_reconcile(mb);
    Some(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMINFO: &str = "MemTotal:       65000000 kB\nMemAvailable:   40000000 kB\n";
    const GB: u64 = 1 << 30;

    #[test]
    fn a_test_server_names_its_own_root_slice() {
        assert_eq!(root_slice_from(None), "agentbench-workers");
        assert_eq!(root_slice_from(Some("")), "agentbench-workers");
        assert_eq!(root_slice_from(Some("ab-test_1")), "abtest_1");
        assert_eq!(root_slice_from(Some("../x")), "x");
    }

    #[test]
    fn the_desktop_is_what_the_host_uses_beyond_the_server_cgroup() {
        let used = (65_000_000u64 - 40_000_000) * 1024;
        assert_eq!(desktop_resident(MEMINFO, None), Some(used));
        assert_eq!(desktop_resident(MEMINFO, Some(used / 2)), Some(used / 2));
        assert_eq!(desktop_resident(MEMINFO, Some(used * 2)), Some(0));
        assert_eq!(desktop_resident("MemTotal: 1 kB\n", None), None);
    }

    #[test]
    fn the_ceiling_is_total_memory_less_the_desktop() {
        assert_eq!(ceiling_for(62_000, 6_000), 56_000);
        assert_eq!(ceiling_for(1_000, 5_000), 0);
    }

    #[test]
    fn a_session_slice_nests_under_the_workers_slice_by_its_name() {
        assert_eq!(
            slice_name("d49a5fe6-be51-469b"),
            format!("{}-d49a5fe6be51469b.slice", root_slice())
        );
    }

    struct Host {
        all: HashMap<String, Slice>,
        floors: HashMap<String, u64>,
        use_bytes: HashMap<String, u64>,
        set: Vec<(String, u64)>,
    }

    impl Host {
        fn new() -> Self {
            Host {
                all: HashMap::new(),
                floors: HashMap::new(),
                use_bytes: HashMap::new(),
                set: Vec::new(),
            }
        }

        fn tick(&mut self, ceiling_mb: u64, default_floor: u64) -> Vec<String> {
            let use_bytes = self.use_bytes.clone();
            let set = &mut self.set;
            reconcile(
                &mut self.all,
                &self.floors,
                ceiling_mb,
                default_floor,
                &|n| use_bytes.get(n).map(|c| (*c, *c)),
                &mut |n, mb| set.push((n.to_string(), mb)),
            )
        }

        fn cap(&self, slice: &str) -> Option<u64> {
            self.all.get(slice).and_then(|s| s.applied_mb)
        }
    }

    fn busy_desktop_ceiling_mb() -> u64 {
        let total = 62 * GB;
        let desktop = 58 * GB + GB / 2;
        ceiling_for(total, desktop) >> 20
    }

    #[test]
    fn systemctl_usage_reads_current_and_peak_and_an_inactive_slice_is_gone() {
        assert_eq!(
            parse_usage("ActiveState=active\nMemoryCurrent=100\nMemoryPeak=300\n"),
            Some((100, 300))
        );
        assert_eq!(
            parse_usage("ActiveState=active\nMemoryCurrent=[not set]\nMemoryPeak=[not set]\n"),
            Some((0, 0))
        );
        assert_eq!(parse_usage("ActiveState=inactive\nMemoryCurrent=[not set]\n"), None);
    }

    #[test]
    fn a_busy_desktop_snapshot_gives_a_ceiling_of_a_few_gb() {
        assert_eq!(busy_desktop_ceiling_mb(), 3584);
    }

    #[test]
    fn the_cap_follows_the_host_when_the_desktop_gets_quiet() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 0);
        h.tick(busy_desktop_ceiling_mb(), 0);
        assert_eq!(h.cap(&s), Some(3584));
        h.tick(40_000, 0);
        assert_eq!(h.cap(&s), Some(40_000), "raised once the desktop is quiet");
        h.tick(10_000, 0);
        assert_eq!(
            h.cap(&s),
            Some(10_000),
            "lowered when the desktop grows and the slice is small"
        );
    }

    #[test]
    fn a_reading_inside_the_noise_does_not_reapply_the_cap() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 0);
        h.tick(30_000, 0);
        let writes = h.set.len();
        h.tick(30_000 + NOISE_MB, 0);
        h.tick(30_000 - NOISE_MB, 0);
        assert_eq!(h.set.len(), writes);
        h.tick(30_000 + NOISE_MB + 1, 0);
        assert_eq!(h.set.len(), writes + 2, "the slice and the root slice");
    }

    #[test]
    fn the_cap_never_drops_below_what_the_slice_uses() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 8 * GB);
        let notes = h.tick(3584, 0);
        assert_eq!(h.cap(&s), Some(8192));
        assert!(notes.iter().any(|n| n.contains("held at 8192 MB")), "{notes:?}");
        let again = h.tick(3584, 0);
        assert!(again.is_empty(), "the notice is logged once: {again:?}");
    }

    #[test]
    fn a_session_floor_holds_against_a_low_ceiling_and_is_logged() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), GB);
        h.floors.insert(s.clone(), 16_000);
        let notes = h.tick(3584, 0);
        assert_eq!(h.cap(&s), Some(16_000));
        assert!(notes.iter().any(|n| n.contains("floor of 16000 MB")), "{notes:?}");
        assert_eq!(
            h.cap(&format!("{}.slice", root_slice())),
            Some(16_000),
            "the root slice never caps a child below its floor"
        );
    }

    #[test]
    fn the_default_floor_applies_to_every_slice() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 0);
        h.tick(3584, 12_288);
        assert_eq!(h.cap(&s), Some(12_288));
    }

    #[test]
    fn a_raised_floor_is_applied_even_when_the_cap_did_not_move() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 0);
        h.tick(20_000, 0);
        h.floors.insert(s.clone(), 20_100);
        h.tick(20_000, 0);
        assert_eq!(h.cap(&s), Some(20_100));
    }

    #[test]
    fn an_ended_session_slice_is_dropped_and_not_set_again() {
        let mut h = Host::new();
        let s = slice_name("a");
        h.all.insert(s.clone(), Slice::default());
        h.use_bytes.insert(s.clone(), 0);
        h.tick(20_000, 0);
        h.use_bytes.clear();
        h.tick(40_000, 0);
        assert!(!h.all.contains_key(&s));
        assert!(h.set.iter().all(|(n, mb)| n != &s || *mb == 20_000));
    }

    #[test]
    fn a_command_scope_is_not_capped_by_the_ceiling_it_started_under() {
        set_ceiling_mb(Some(3584));
        set_total_mb(Some(62_000));
        assert_eq!(
            effective_mb(None),
            Some(62_000),
            "the slice is the guard, not a snapshot on the scope"
        );
        assert_eq!(effective_mb(Some(500)), Some(500));
        set_total_mb(None);
        set_ceiling_mb(None);
        assert_eq!(effective_mb(None), None);
    }
}
