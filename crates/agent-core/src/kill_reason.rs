use std::process::ExitStatus;
use std::time::Duration;

use tokio::process::Command;

pub const UNIT_ARG: &str = "--unit=";
const SETTLE: Duration = Duration::from_secs(2);
const SETTLE_STEP: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostMemory {
    pub available: u64,
    pub total: u64,
    pub swap_free: u64,
    pub swap_total: u64,
}

impl HostMemory {
    pub fn parse(meminfo: &str) -> Option<HostMemory> {
        let get = |key| crate::cap::meminfo_bytes(meminfo, key);
        Some(HostMemory {
            available: get("MemAvailable")?,
            total: get("MemTotal")?,
            swap_free: get("SwapFree")?,
            swap_total: get("SwapTotal")?,
        })
    }

    pub fn now() -> Option<HostMemory> {
        Self::parse(&std::fs::read_to_string("/proc/meminfo").ok()?)
    }

    fn text(&self) -> String {
        format!(
            " Host memory now: {} of {} MB available, {} of {} MB swap used.",
            self.available >> 20,
            self.total >> 20,
            self.swap_total.saturating_sub(self.swap_free) >> 20,
            self.swap_total >> 20
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ending {
    pub signal: Option<i32>,
    pub unit_oom: bool,
    pub peak: Option<u64>,
    pub cap_mb: Option<u64>,
    pub watched_mb: Option<u64>,
    pub slice_note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    Cap { used_mb: u64, cap_mb: u64 },
    Slice(String),
    Kernel { peak_mb: Option<u64>, cap_mb: Option<u64> },
    Signal(i32),
}

pub fn cause(e: &Ending) -> Option<Cause> {
    let cap_mb = e.cap_mb.unwrap_or_default();
    if let Some(used) = e.watched_mb {
        return Some(Cause::Cap { used_mb: used.max(cap_mb), cap_mb });
    }
    if let Some(note) = e.slice_note.as_ref().filter(|_| e.unit_oom || e.signal == Some(9)) {
        return Some(Cause::Slice(note.clone()));
    }
    if e.unit_oom {
        let peak_mb = e.peak.map(|p| p >> 20);
        return Some(match (peak_mb, e.cap_mb) {
            (Some(used_mb), Some(cap_mb)) if used_mb >= cap_mb => Cause::Cap { used_mb, cap_mb },
            _ => Cause::Kernel { peak_mb, cap_mb: e.cap_mb },
        });
    }
    e.signal.map(Cause::Signal)
}

fn signal_name(signal: i32) -> &'static str {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        15 => "SIGTERM",
        _ => "signal",
    }
}

impl Cause {
    pub fn text(&self, host: Option<HostMemory>) -> String {
        let host = host.map(|h| h.text()).unwrap_or_default();
        let prefix = crate::jobs::KERNEL_KILL_PREFIX;
        match self {
            Cause::Cap { used_mb, cap_mb } => format!("killed: used {used_mb} MB, over memory_mb {cap_mb}"),
            Cause::Slice(note) => note.clone(),
            Cause::Kernel { peak_mb: Some(peak), cap_mb } => {
                let under = cap_mb.map(|c| format!(", under its memory_mb {c}")).unwrap_or_default();
                format!("{prefix}: out of memory outside this job, which peaked at {peak} MB{under}.{host} This is not your command: wait for other jobs to finish before running it again")
            }
            Cause::Kernel { peak_mb: None, cap_mb } => {
                let asked = cap_mb.map(|c| format!("memory_mb {c}, ")).unwrap_or_default();
                format!("{prefix}: out of memory ({asked}the job's peak is unknown).{host}")
            }
            Cause::Signal(n) => {
                format!("killed by signal {n} ({}), sent neither by bash_kill nor by a memory cap.{host}", signal_name(*n))
            }
        }
    }
}

pub fn unit_of(cmd: &Command) -> Option<String> {
    cmd.as_std().get_args().find_map(|a| a.to_str()?.strip_prefix(UNIT_ARG).map(|u| format!("{u}.scope")))
}

#[cfg(unix)]
pub fn signal_of(status: &ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
pub fn signal_of(_status: &ExitStatus) -> Option<i32> {
    None
}

pub fn exit_code(status: &ExitStatus) -> i32 {
    signal_of(status).map(|s| 128 + s).or_else(|| status.code()).unwrap_or(-1)
}

async fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new("systemctl").arg("--user").args(args).stdin(std::process::Stdio::null()).output().await.ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn unit_oom(unit: &str, signalled: bool) -> (bool, Option<u64>) {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let Some(shown) = systemctl(&["show", unit, "-p", "Result", "-p", "ActiveState", "-p", "MemoryPeak"]).await else {
            return (false, None);
        };
        let get = |key: &str| shown.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='));
        if get("Result") == Some("oom-kill") {
            let peak = get("MemoryPeak").and_then(|p| p.parse().ok());
            let _ = systemctl(&["reset-failed", unit]).await;
            return (true, peak);
        }
        let settling = matches!(get("ActiveState"), Some("active" | "deactivating"));
        if !signalled || !settling || tokio::time::Instant::now() >= deadline {
            return (false, None);
        }
        tokio::time::sleep(SETTLE_STEP).await;
    }
}

#[derive(Default)]
pub struct Job<'a> {
    pub unit: Option<&'a str>,
    pub cap_mb: Option<u64>,
    pub oom_before: Option<u64>,
    pub watched_mb: Option<u64>,
}

pub async fn find(status: &ExitStatus, job: Job<'_>) -> Option<Cause> {
    if status.success() && job.watched_mb.is_none() {
        return None;
    }
    let signal = signal_of(status);
    let (unit_oom, peak) = match job.unit {
        Some(unit) => unit_oom(unit, signal.is_some() || status.code().is_some_and(|c| c > 128)).await,
        None => (false, None),
    };
    let slice_note = crate::slicemem::killed_note_since(job.oom_before, job.cap_mb.unwrap_or(u64::MAX >> 20));
    cause(&Ending { signal, unit_oom, peak, cap_mb: job.cap_mb, watched_mb: job.watched_mb, slice_note })
}

pub async fn note(status: &ExitStatus, job: Job<'_>) -> Option<String> {
    find(status, job).await.map(|c| c.text(HostMemory::now()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_a_job_is_killed_has_a_reason() {
        let base = Ending { cap_mb: Some(8192), ..Ending::default() };
        let slice = Some("slice full".to_string());
        let table = [
            ("own exit code", base.clone(), None),
            ("watcher", Ending { watched_mb: Some(9000), signal: Some(9), ..base.clone() }, Some(Cause::Cap { used_mb: 9000, cap_mb: 8192 })),
            ("cap, stopped by systemd", Ending { signal: Some(15), unit_oom: true, peak: Some(8192 << 20), ..base.clone() }, Some(Cause::Cap { used_mb: 8192, cap_mb: 8192 })),
            ("host oom under the cap", Ending { signal: Some(15), unit_oom: true, peak: Some(3000 << 20), ..base.clone() }, Some(Cause::Kernel { peak_mb: Some(3000), cap_mb: Some(8192) })),
            ("oom, no peak", Ending { unit_oom: true, ..base.clone() }, Some(Cause::Kernel { peak_mb: None, cap_mb: Some(8192) })),
            ("oom, nothing asked", Ending { unit_oom: true, peak: Some(3000 << 20), ..Ending::default() }, Some(Cause::Kernel { peak_mb: Some(3000), cap_mb: None })),
            ("slice full", Ending { signal: Some(9), slice_note: slice.clone(), ..base.clone() }, Some(Cause::Slice("slice full".into()))),
            ("slice note but own failure", Ending { slice_note: slice, ..base.clone() }, None),
            ("someone else's signal", Ending { signal: Some(15), ..base }, Some(Cause::Signal(15))),
            ("unscoped signal", Ending { signal: Some(9), ..Ending::default() }, Some(Cause::Signal(9))),
        ];
        for (name, ending, want) in table {
            assert_eq!(cause(&ending), want, "{name}");
        }
    }

    #[test]
    fn a_host_oom_says_so_with_the_host_numbers() {
        let host = HostMemory::parse("MemTotal: 65011712 kB\nMemAvailable: 6291456 kB\nSwapTotal: 55574528 kB\nSwapFree: 1048576 kB\n").unwrap();
        let text = Cause::Kernel { peak_mb: Some(3000), cap_mb: None }.text(Some(host));
        assert!(!text.contains("memory_mb"), "{text}");
        assert!(text.starts_with("killed by the kernel: out of memory outside this job"), "{text}");
        assert!(text.contains("6144 of 63488 MB available, 53248 of 54272 MB swap used"), "{text}");
    }

    #[test]
    fn nothing_makes_the_user_systemd_manager_reload() {
        fn scan(dir: &std::path::Path, bad: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    scan(&path, bad);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let reloads = "daemon-reload revert reenable".split(' ').map(|verb| format!("\"{verb}\""));
                    if reloads.into_iter().any(|r| text.contains(&r)) {
                        bad.push(path.display().to_string());
                    }
                }
            }
        }
        let mut bad = Vec::new();
        scan(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap(), &mut bad);
        assert!(bad.is_empty(), "a reload while a job is being killed loses the kill: {bad:?}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_job_under_its_cap_killed_by_an_outer_limit_is_not_blamed_on_its_cap() {
        use crate::jobs::scope;
        let _units = scope::tracked_units();
        if !scope::available() {
            return;
        }
        let slice = format!("abtest-outer{}.slice", std::process::id());
        let user = |args: &[&str]| std::process::Command::new(args[0]).args(&args[1..]).output().unwrap();
        let manager = ["org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager"];
        let mut start = vec!["busctl", "--user", "call"];
        start.extend(manager);
        start.extend(["StartTransientUnit", "ssa(sv)a(sa(sv))", &slice, "fail", "2", "MemoryMax", "t", "67108864", "MemorySwapMax", "t", "0", "0"]);
        assert!(user(&start).status.success());
        let mut inner = Command::new("python3");
        inner.args(["-c", "import ctypes; ctypes.CDLL(None).prctl(41, 1, 0, 0, 0); b = bytearray(300 << 20)"]);
        let mut wrapped = scope::wrap_in(inner, Some(512), Some(&slice));
        let unit = unit_of(&wrapped);
        let status = wrapped.output().await.unwrap().status;
        let found = find(&status, Job { unit: unit.as_deref(), cap_mb: Some(512), ..Job::default() }).await;
        user(&["systemctl", "--user", "stop", &slice]);
        assert!(matches!(found, Some(Cause::Kernel { peak_mb: Some(p), cap_mb: Some(512) }) if p <= 64), "{found:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_is_an_exit_code_over_128() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(exit_code(&ExitStatus::from_raw(15)), 143);
        assert_eq!(exit_code(&ExitStatus::from_raw(2 << 8)), 2);
    }
}
