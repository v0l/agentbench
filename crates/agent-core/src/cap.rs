use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, RwLock};

const ROOT_SLICE: &str = "agentbench-workers";

static CEILING_MB: RwLock<Option<u64>> = RwLock::new(None);

fn made() -> &'static Mutex<HashSet<String>> {
    static MADE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    MADE.get_or_init(Default::default)
}

pub fn ceiling_mb() -> Option<u64> {
    *CEILING_MB.read().unwrap_or_else(|e| e.into_inner())
}

pub fn set_ceiling_mb(mb: Option<u64>) {
    let mut now = CEILING_MB.write().unwrap_or_else(|e| e.into_inner());
    if *now == mb {
        return;
    }
    *now = mb;
    drop(now);
    made().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub fn effective_mb(asked: Option<u64>) -> Option<u64> {
    asked.or_else(ceiling_mb)
}

pub fn ceiling_for(mem_total: u64, desktop: u64) -> u64 {
    mem_total.saturating_sub(desktop)
}

fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

pub fn desktop_resident(meminfo: &str, own_cgroup_current: Option<u64>) -> Option<u64> {
    let total = meminfo_bytes(meminfo, "MemTotal")?;
    let available = meminfo_bytes(meminfo, "MemAvailable")?;
    Some(total.saturating_sub(available).saturating_sub(own_cgroup_current.unwrap_or(0)))
}

#[cfg(target_os = "linux")]
fn own_cgroup_current() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    let current = |p: String| -> Option<u64> {
        std::fs::read_to_string(format!("/sys/fs/cgroup{p}/memory.current")).ok()?.trim().parse().ok()
    };
    let own = current(path.to_string())?;
    let manager = path.find("/user@").and_then(|at| path[at..].find(".service").map(|end| &path[..at + end + 8]));
    let workers = manager.and_then(|m| current(format!("{m}/{ROOT_SLICE}.slice"))).unwrap_or(0);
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
    format!("{ROOT_SLICE}-{id}.slice")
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

pub fn slice_for(session: &str) -> Option<String> {
    let mb = ceiling_mb()?;
    let slice = slice_name(session);
    let mut made = made().lock().unwrap_or_else(|e| e.into_inner());
    if made.insert(ROOT_SLICE.to_string()) {
        set_max(&format!("{ROOT_SLICE}.slice"), mb);
    }
    if made.insert(slice.clone()) {
        set_max(&slice, mb);
    }
    Some(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEMINFO: &str = "MemTotal:       65000000 kB\nMemAvailable:   40000000 kB\n";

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
        assert_eq!(slice_name("d49a5fe6-be51-469b"), "agentbench-workers-d49a5fe6be51469b.slice");
    }
}
