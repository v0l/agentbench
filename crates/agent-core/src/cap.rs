use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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

pub fn owns_the_host(root: &str) -> bool {
    root == DEFAULT_ROOT_SLICE
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub peak_bytes: u64,
    pub current_bytes: u64,
    seen: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub session: String,
    pub cap_mb: Option<u64>,
    pub floor_mb: u64,
    pub current_mb: u64,
    pub peak_mb: u64,
}

fn slices() -> &'static Mutex<HashMap<String, Slice>> {
    static SLICES: std::sync::OnceLock<Mutex<HashMap<String, Slice>>> = std::sync::OnceLock::new();
    SLICES.get_or_init(Default::default)
}

fn measure(all: &mut HashMap<String, Slice>, read: &dyn Fn(&str) -> Option<(u64, u64)>) {
    all.retain(|name, s| match read(name) {
        Some((current, peak)) => {
            s.current_bytes = current;
            s.peak_bytes = s.peak_bytes.max(peak).max(current);
            s.seen = true;
            true
        }
        None => !s.seen,
    });
}

pub(crate) fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

pub fn slice_name(session: &str) -> String {
    let id: String = session.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{}-{id}.slice", root_slice())
}

pub const MERGE_GATE_SLICE: &str = "merge-gate";

pub fn server_slice_names() -> Vec<String> {
    [MERGE_GATE_SLICE].iter().map(|s| slice_name(s)).collect()
}

pub fn capped_slices(control: &Path, root: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(control) else { return Vec::new() };
    let own = format!("{root}-");
    let limited = |dir: PathBuf| {
        ["50-MemoryMax.conf", "50-MemorySwapMax.conf"].iter().any(|file| {
            std::fs::read_to_string(dir.join(file))
                .is_ok_and(|t| t.lines().any(|l| l.starts_with("Memory") && !l.ends_with("=infinity")))
        })
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let unit = e.file_name().to_str()?.strip_suffix(".d")?.to_string();
            let name = unit.strip_suffix(".slice")?;
            ((name == root || name.starts_with(&own)) && limited(e.path())).then_some(unit)
        })
        .collect();
    out.sort();
    out
}

#[cfg(target_os = "linux")]
pub fn lift_old_caps() {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let capped = capped_slices(&Path::new(&runtime).join("systemd/user.control"), root_slice());
    for slice in &capped {
        let done = std::process::Command::new("systemctl")
            .args(["--user", "set-property", "--runtime", slice, "MemoryMax=infinity", "MemorySwapMax=infinity"])
            .stdin(std::process::Stdio::null())
            .output();
        if !done.as_ref().is_ok_and(|o| o.status.success()) {
            tracing::warn!(slice = %slice, why = ?done, "could not lift an old memory cap");
        }
    }
    if !capped.is_empty() {
        tracing::info!(count = capped.len(), "lifted the memory caps an older build left on worker slices");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn lift_old_caps() {}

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

pub fn refresh() {
    measure(&mut slices().lock().unwrap_or_else(|e| e.into_inner()), &slice_usage);
}

pub fn usage() -> Vec<Usage> {
    let all = slices().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<Usage> = all
        .iter()
        .filter(|(_, s)| s.seen)
        .map(|(n, s)| Usage {
            session: n
                .trim_start_matches(&format!("{}-", root_slice()))
                .trim_end_matches(".slice")
                .to_string(),
            current_mb: s.current_bytes >> 20,
            peak_mb: s.peak_bytes >> 20,
            ..Usage::default()
        })
        .collect();
    out.sort_by(|a, b| a.session.cmp(&b.session));
    out
}

pub fn slice_for(session: &str) -> Option<String> {
    let slice = slice_name(session);
    slices().lock().unwrap_or_else(|e| e.into_inner()).entry(slice.clone()).or_default();
    Some(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_slices_are_named_slices_and_include_the_merge_gate() {
        let names = server_slice_names();
        assert!(names.contains(&slice_name(MERGE_GATE_SLICE)), "{names:?}");
        assert!(names.iter().all(|n| n.ends_with(".slice")), "{names:?}");
    }

    #[test]
    fn a_test_server_names_its_own_root_slice() {
        assert_eq!(root_slice_from(None), "agentbench-workers");
        assert_eq!(root_slice_from(Some("")), "agentbench-workers");
        assert_eq!(root_slice_from(Some("ab-test_1")), "abtest_1");
        assert_eq!(root_slice_from(Some("../x")), "x");
        assert!(owns_the_host(&root_slice_from(None)));
        assert!(!owns_the_host(&root_slice_from(Some("agentbenchtest"))), "a test server would sweep the host");
    }

    #[test]
    fn a_session_slice_nests_under_the_workers_slice_by_its_name() {
        assert_eq!(
            slice_name("d49a5fe6-be51-469b"),
            format!("{}-d49a5fe6be51469b.slice", root_slice())
        );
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
    fn a_slice_keeps_its_peak_and_is_dropped_once_it_has_ended() {
        let mut all = HashMap::from([("a".to_string(), Slice::default())]);
        measure(&mut all, &|_| None);
        assert!(all.contains_key("a"), "not started yet");
        measure(&mut all, &|_| Some((10, 30)));
        measure(&mut all, &|_| Some((20, 20)));
        assert_eq!((all["a"].current_bytes, all["a"].peak_bytes), (20, 30));
        measure(&mut all, &|_| None);
        assert!(all.is_empty());
    }

    #[test]
    fn a_slice_is_not_reported_before_it_has_been_measured() {
        slice_for("never-started");
        assert!(!usage().iter().any(|u| u.session == "neverstarted"));
    }

    #[test]
    fn only_our_slices_with_a_real_limit_are_lifted() {
        let d = tempfile::tempdir().unwrap();
        let drop_in = |unit: &str, file: &str, line: &str| {
            let dir = d.path().join(format!("{unit}.d"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), format!("[Slice]\n{line}\n")).unwrap();
        };
        drop_in("w.slice", "50-MemoryMax.conf", "MemoryMax=18897856102");
        drop_in("w-a.slice", "50-MemorySwapMax.conf", "MemorySwapMax=0");
        drop_in("w-b.slice", "50-MemoryMax.conf", "MemoryMax=infinity");
        drop_in("w-c.slice", "50-CPUWeight.conf", "CPUWeight=30");
        drop_in("other.slice", "50-MemoryMax.conf", "MemoryMax=1");
        drop_in("w-d.scope", "50-MemoryMax.conf", "MemoryMax=1");
        assert_eq!(capped_slices(d.path(), "w"), ["w-a.slice", "w.slice"]);
    }
}
