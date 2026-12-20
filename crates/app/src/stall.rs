use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Phase {
    AfterUi,
    Layout,
    Replies,
    SpeechFile,
    IconFile,
    ClipboardWrite,
    VoiceClipWrite,
}

impl Phase {
    pub const ALL: [Phase; 7] = [
        Phase::AfterUi,
        Phase::Layout,
        Phase::Replies,
        Phase::SpeechFile,
        Phase::IconFile,
        Phase::ClipboardWrite,
        Phase::VoiceClipWrite,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Phase::AfterUi => "after_ui: tessellate, wgpu submit, present, event loop wait",
            Phase::Layout => "layout and widgets",
            Phase::Replies => "client replies",
            Phase::SpeechFile => "speech settings file",
            Phase::IconFile => "icon file read and decode",
            Phase::ClipboardWrite => "system clipboard write",
            Phase::VoiceClipWrite => "voice clip file write",
        }
    }

    fn from(n: u8) -> Phase {
        Phase::ALL.get(n as usize).copied().unwrap_or(Phase::AfterUi)
    }
}

pub const BASELINE_WINDOW: Duration = Duration::from_secs(1);
pub const SUMMARY_EVERY: Duration = Duration::from_secs(60);

static ORIGIN: OnceLock<Instant> = OnceLock::new();
static PHASE: AtomicU8 = AtomicU8::new(0);
static PHASE_SINCE: AtomicU64 = AtomicU64::new(0);
static PENDING_SINCE: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_END: AtomicU64 = AtomicU64::new(0);
static FRAME_NO: AtomicU64 = AtomicU64::new(0);
static REPORTED_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static LIMIT_NS: AtomicU64 = AtomicU64::new(0);
static REQUESTS: AtomicUsize = AtomicUsize::new(0);
static OFFLINE: AtomicBool = AtomicBool::new(false);
static REFRESH_READ: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::new());
static RECORDS: Mutex<Vec<Record>> = Mutex::new(Vec::new());
static WATCHER: std::sync::Once = std::sync::Once::new();
static WATCHER_THREAD: OnceLock<std::thread::Thread> = OnceLock::new();
static FDS_OPEN: AtomicU64 = AtomicU64::new(u64::MAX);
static FDS_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static FDS_PEAK: AtomicU64 = AtomicU64::new(0);
static FDS_WARNED: AtomicBool = AtomicBool::new(false);
static FDS_SAMPLED: AtomicU64 = AtomicU64::new(0);

pub fn descriptors_line() -> String {
    let open = FDS_OPEN.load(Ordering::Relaxed);
    let limit = FDS_LIMIT.load(Ordering::Relaxed);
    let show = |v: u64| if v == u64::MAX { "unread".to_string() } else { v.to_string() };
    format!("open descriptors {} of soft limit {}, peak {}", show(open), show(limit), FDS_PEAK.load(Ordering::Relaxed))
}

pub fn descriptors_short_of_room(open: u64, limit: u64, peak: u64) -> bool {
    limit.saturating_sub(open) < peak
}

#[cfg(target_os = "linux")]
fn read_descriptors() -> Option<(u64, u64)> {
    let open = std::fs::read_dir("/proc/self/fd").ok()?.count() as u64;
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
        return None;
    }
    Some((open, rl.rlim_cur))
}

#[cfg(not(target_os = "linux"))]
fn read_descriptors() -> Option<(u64, u64)> {
    None
}

fn sample_descriptors() {
    let now = now_ns();
    let last = FDS_SAMPLED.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 1_000_000_000 {
        return;
    }
    FDS_SAMPLED.store(now, Ordering::Relaxed);
    let Some((open, limit)) = read_descriptors() else { return };
    FDS_OPEN.store(open, Ordering::Relaxed);
    FDS_LIMIT.store(limit, Ordering::Relaxed);
    let peak = FDS_PEAK.fetch_max(open, Ordering::Relaxed).max(open);
    if descriptors_short_of_room(open, limit, peak) && !FDS_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            target: "agentbench::stall",
            "descriptors nearly out: {open} open of soft limit {limit}, the room left {} is below the {peak} this process has needed at peak since start",
            limit.saturating_sub(open)
        );
    }
}

struct State {
    baseline: Vec<f64>,
    latency: Vec<f64>,
    baseline_start: Option<Instant>,
    refresh_mhz: Option<u32>,
    limit_source: String,
    window: Vec<f64>,
    window_start: Option<Instant>,
    all: Vec<f64>,
    limit_note_logged: bool,
}

impl State {
    const fn new() -> State {
        State {
            baseline: Vec::new(),
            latency: Vec::new(),
            baseline_start: None,
            refresh_mhz: None,
            limit_source: String::new(),
            window: Vec::new(),
            window_start: None,
            all: Vec::new(),
            limit_note_logged: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Record {
    pub phase: &'static str,
    pub elapsed_ms: u64,
    pub since_last_frame_ms: u64,
    pub outstanding: usize,
    pub offline: bool,
    pub limit_ms: u64,
    pub limit_source: String,
    pub pressure: String,
    pub descriptors: String,
}

impl Record {
    pub fn line(&self) -> String {
        format!(
            "in [{}] for {} ms, {} ms since the last frame, outstanding requests {}, offline {}, limit {} ms ({}), {}, {}",
            self.phase,
            self.elapsed_ms,
            self.since_last_frame_ms,
            self.outstanding,
            self.offline,
            self.limit_ms,
            self.limit_source,
            self.pressure,
            self.descriptors
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub count: usize,
    pub median_ms: f64,
    pub worst_ms: f64,
}

impl Summary {
    pub fn line(&self) -> String {
        format!("frames {} median {:.2} ms worst {:.2} ms", self.count, self.median_ms, self.worst_ms)
    }
}

pub fn summarize(frames: &[f64]) -> Option<Summary> {
    if frames.is_empty() {
        return None;
    }
    let mut sorted = frames.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    let median_ms = if sorted.len() % 2 == 1 { sorted[mid] } else { (sorted[mid - 1] + sorted[mid]) / 2.0 };
    Some(Summary { count: sorted.len(), median_ms, worst_ms: *sorted.last()? })
}

pub struct Limit {
    pub limit: Duration,
    pub source: String,
}

pub fn derive_limit(baseline_ms: &[f64], latency_ms: &[f64], refresh_mhz: Option<u32>) -> Result<Limit, String> {
    let steady = baseline_ms.get(1..).unwrap_or(&[]);
    let Some(worst) = steady.iter().copied().reduce(f64::max) else {
        return Err(format!(
            "stall limit not derivable: {} baseline frames, need at least 2 to skip the warm up frame",
            baseline_ms.len()
        ));
    };
    let wait = latency_ms.get(1..).unwrap_or(&[]).iter().copied().reduce(f64::max).unwrap_or(0.0);
    let refresh_ms = refresh_mhz.filter(|m| *m > 0).map(|m| 1_000_000.0 / m as f64);
    let ms = worst + wait + refresh_ms.unwrap_or(0.0);
    let source = match refresh_ms {
        Some(r) => format!(
            "worst of {} idle baseline frames {worst:.2} ms plus worst repaint wait {wait:.2} ms plus one display refresh period {r:.2} ms from the compositor",
            steady.len()
        ),
        None => format!(
            "worst of {} idle baseline frames {worst:.2} ms plus worst repaint wait {wait:.2} ms, display refresh rate not readable so no refresh period added",
            steady.len()
        ),
    };
    Ok(Limit { limit: Duration::from_secs_f64(ms / 1000.0), source })
}

fn now_ns() -> u64 {
    ORIGIN.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

pub fn refresh_unread() -> bool {
    !REFRESH_READ.swap(true, Ordering::Relaxed)
}

pub fn set_refresh_millihertz(mhz: Option<u32>) {
    if let Ok(mut s) = STATE.lock() {
        s.refresh_mhz = mhz;
    }
    match mhz {
        Some(m) => tracing::info!(target: "agentbench::stall", "startup display refresh {:.2} Hz from the window's monitor", m as f64 / 1000.0),
        None => tracing::warn!(target: "agentbench::stall", "startup display refresh rate not readable from the window's monitor"),
    }
}

pub fn set_status(outstanding: usize, offline: bool) {
    REQUESTS.store(outstanding, Ordering::Relaxed);
    OFFLINE.store(offline, Ordering::Relaxed);
}

pub fn note_repaint_requested(delay: Duration) {
    if delay.is_zero() {
        let _ = PENDING_SINCE.compare_exchange(0, now_ns(), Ordering::Relaxed, Ordering::Relaxed);
    }
}

pub struct Guard {
    previous: u8,
}

pub fn phase(p: Phase) -> Guard {
    let previous = PHASE.swap(p as u8, Ordering::Relaxed);
    PHASE_SINCE.store(now_ns(), Ordering::Relaxed);
    Guard { previous }
}

impl Drop for Guard {
    fn drop(&mut self) {
        PHASE.store(self.previous, Ordering::Relaxed);
        PHASE_SINCE.store(now_ns(), Ordering::Relaxed);
    }
}

pub fn frame_begin() -> Instant {
    let pending = PENDING_SINCE.swap(0, Ordering::Relaxed);
    if pending > 0
        && LIMIT_NS.load(Ordering::Relaxed) == 0
        && let Ok(mut s) = STATE.lock()
    {
        s.latency.push(now_ns().saturating_sub(pending) as f64 / 1e6);
    }
    FRAME_NO.fetch_add(1, Ordering::Relaxed);
    PHASE.store(Phase::Layout as u8, Ordering::Relaxed);
    PHASE_SINCE.store(now_ns(), Ordering::Relaxed);
    Instant::now()
}

pub fn frame_end(begin: Instant) {
    let ms = begin.elapsed().as_secs_f64() * 1000.0;
    PHASE.store(Phase::AfterUi as u8, Ordering::Relaxed);
    let now = now_ns();
    PHASE_SINCE.store(now, Ordering::Relaxed);
    LAST_FRAME_END.store(now, Ordering::Relaxed);
    let Ok(mut s) = STATE.lock() else { return };
    s.all.push(ms);
    let start = *s.baseline_start.get_or_insert(begin);
    if LIMIT_NS.load(Ordering::Relaxed) == 0 {
        if start.elapsed() < BASELINE_WINDOW {
            s.baseline.push(ms);
        } else {
            match derive_limit(&s.baseline, &s.latency, s.refresh_mhz) {
                Ok(l) => {
                    let source = l.source.clone();
                    s.limit_source = l.source;
                    LIMIT_NS.store(l.limit.as_nanos().max(1) as u64, Ordering::Relaxed);
                    if let Some(t) = WATCHER_THREAD.get() {
                        t.unpark();
                    }
                    tracing::info!(target: "agentbench::stall", limit_ms = l.limit.as_millis() as u64, "stall limit {source}");
                }
                Err(why) => {
                    if !s.limit_note_logged {
                        s.limit_note_logged = true;
                        tracing::warn!(target: "agentbench::stall", "{why}");
                    }
                    s.baseline.push(ms);
                }
            }
        }
    }
    let wstart = *s.window_start.get_or_insert(begin);
    s.window.push(ms);
    if wstart.elapsed() >= SUMMARY_EVERY {
        let frames = std::mem::take(&mut s.window);
        s.window_start = Some(Instant::now());
        if let Some(sum) = summarize(&frames) {
            tracing::info!(target: "agentbench::stall", count = sum.count, median_ms = sum.median_ms, worst_ms = sum.worst_ms, "frame summary {}, {}", sum.line(), descriptors_line());
        }
    }
}

pub fn limit() -> Option<Duration> {
    Some(LIMIT_NS.load(Ordering::Relaxed)).filter(|l| *l > 0).map(Duration::from_nanos)
}

pub fn arm_with(limit: Duration, why: &str) {
    if let Ok(mut s) = STATE.lock() {
        s.limit_source = why.to_string();
    }
    LIMIT_NS.store(limit.as_nanos().max(1) as u64, Ordering::Relaxed);
    if let Some(t) = WATCHER_THREAD.get() {
        t.unpark();
    }
}

fn source() -> String {
    STATE.lock().map(|s| s.limit_source.clone()).unwrap_or_default()
}

pub fn records() -> Vec<Record> {
    RECORDS.lock().map(|r| r.clone()).unwrap_or_default()
}

pub fn all_frames() -> Vec<f64> {
    STATE.lock().map(|s| s.all.clone()).unwrap_or_default()
}

pub fn reset() {
    if let Ok(mut r) = RECORDS.lock() {
        r.clear();
    }
    if let Ok(mut s) = STATE.lock() {
        *s = State::new();
    }
    LIMIT_NS.store(0, Ordering::Relaxed);
    PENDING_SINCE.store(0, Ordering::Relaxed);
    REPORTED_FRAME.store(u64::MAX, Ordering::Relaxed);
    PHASE.store(0, Ordering::Relaxed);
}

pub fn pressure() -> String {
    #[cfg(any(target_os = "android", target_arch = "wasm32"))]
    {
        "pressure unread on this platform".to_string()
    }
    #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
    {
        pressure_read()
    }
}

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn pressure_read() -> String {
    let r = agentbench_server::host::Reader::system().sample(&[]);
    let f = |v: Option<f32>| v.map_or("unread".to_string(), |v| format!("{v:.1}"));
    format!(
        "cpu psi some avg10 {} avg60 {}, io psi some avg10 {} avg60 {}, memory psi some avg10 {}, load per core {}, gpu busy {}",
        f(r.cpu_some10),
        f(r.cpu_some60),
        f(r.io_some10),
        f(r.io_some60),
        f(r.memory_some10),
        f(r.load_per_core),
        gpu_busy().map_or("unread".to_string(), |v| format!("{v}%"))
    )
}

fn gpu_busy() -> Option<u32> {
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        let dir = std::fs::read_dir("/sys/class/drm").ok()?;
        dir.flatten().find_map(|e| {
            let text = std::fs::read_to_string(e.path().join("device/gpu_busy_percent")).ok()?;
            text.trim().parse().ok()
        })
    }
}

pub fn check_now() {
    let limit = LIMIT_NS.load(Ordering::Relaxed);
    if limit == 0 {
        return;
    }
    let now = now_ns();
    let phase = Phase::from(PHASE.load(Ordering::Relaxed));
    let since = PHASE_SINCE.load(Ordering::Relaxed);
    let frame = FRAME_NO.load(Ordering::Relaxed);
    let elapsed = if phase == Phase::AfterUi {
        let pending = PENDING_SINCE.load(Ordering::Relaxed);
        if pending == 0 { 0 } else { now.saturating_sub(pending.max(since)) }
    } else {
        now.saturating_sub(since)
    };
    if elapsed <= limit || REPORTED_FRAME.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    let r = Record {
        phase: phase.name(),
        elapsed_ms: elapsed / 1_000_000,
        since_last_frame_ms: now.saturating_sub(LAST_FRAME_END.load(Ordering::Relaxed)) / 1_000_000,
        outstanding: REQUESTS.load(Ordering::Relaxed),
        offline: OFFLINE.load(Ordering::Relaxed),
        limit_ms: limit / 1_000_000,
        limit_source: source(),
        pressure: pressure(),
        descriptors: descriptors_line(),
    };
    tracing::warn!(target: "agentbench::stall", "UI stall {}", r.line());
    if let Ok(mut all) = RECORDS.lock() {
        all.push(r);
    }
}

pub fn start_watcher() {
    WATCHER.call_once(|| {
        let spawned = std::thread::Builder::new().name("agentbench-stall".into()).spawn(|| {
            loop {
                check_now();
                sample_descriptors();
                #[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
                crate::applog::apply_level_file();
                let wait = limit().map_or(BASELINE_WINDOW, |l| (l / 2).max(Duration::from_millis(1)));
                std::thread::park_timeout(wait);
            }
        });
        match spawned {
            Ok(handle) => {
                let _ = WATCHER_THREAD.set(handle.thread().clone());
            }
            Err(e) => tracing::error!(target: "agentbench::stall", "could not start the stall watcher: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_descriptor_warning_fires_when_the_room_left_is_below_the_peak_need() {
        assert!(!descriptors_short_of_room(40, 1024, 40));
        assert!(!descriptors_short_of_room(512, 1024, 512));
        assert!(descriptors_short_of_room(513, 1024, 513));
        assert!(descriptors_short_of_room(1022, 1024, 1022));
        assert!(!descriptors_short_of_room(10, 1_048_576, 10));
    }

    #[test]
    fn the_watcher_reads_this_process_descriptors() {
        FDS_SAMPLED.store(0, Ordering::Relaxed);
        sample_descriptors();
        let line = descriptors_line();
        assert!(!line.contains("unread"), "{line}");
        assert!(FDS_PEAK.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn the_summary_has_count_median_and_worst() {
        assert_eq!(summarize(&[]), None);
        let s = summarize(&[5.0, 1.0, 3.0]).unwrap();
        assert_eq!((s.count, s.median_ms, s.worst_ms), (3, 3.0, 5.0));
        let s = summarize(&[1.0, 2.0, 3.0, 10.0]).unwrap();
        assert_eq!((s.median_ms, s.worst_ms), (2.5, 10.0));
    }

    #[test]
    fn the_limit_is_derived_from_the_baseline_and_the_refresh_period() {
        let l = derive_limit(&[900.0, 4.0, 6.0, 5.0], &[0.0, 3.0, 2.0], Some(60_000)).unwrap();
        assert!((l.limit.as_secs_f64() * 1000.0 - (6.0 + 3.0 + 1000.0 / 60.0)).abs() < 0.01);
        assert!(l.source.contains("compositor"));
        let l = derive_limit(&[900.0, 4.0, 6.0], &[], None).unwrap();
        assert!((l.limit.as_secs_f64() * 1000.0 - 6.0).abs() < 0.01);
        assert!(l.source.contains("not readable"));
        assert!(derive_limit(&[900.0], &[], Some(60_000)).err().unwrap().contains("not derivable"));
        assert!(derive_limit(&[], &[], None).is_err());
    }
}
