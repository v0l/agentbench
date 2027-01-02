use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use web_time::Instant;

#[derive(Clone, Copy)]
pub enum Part {
    Header,
    Panels,
    Transcript,
    Entries,
    Composer,
}

const PARTS: usize = 5;
const NAMES: [&str; PARTS] = ["header", "panels", "transcript", "entries", "composer"];

static ON: AtomicBool = AtomicBool::new(false);
static REPAINTS: AtomicU64 = AtomicU64::new(0);
static UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
static SURFACE_LOGGED: AtomicBool = AtomicBool::new(false);
static NANOS: [AtomicU64; PARTS] = [const { AtomicU64::new(0) }; PARTS];
static WINDOW: Mutex<Window> = Mutex::new(Window::new());

struct Window {
    since: Option<Instant>,
    frames: Vec<f64>,
    parts: [f64; PARTS],
    last: Option<Report>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub fps: f64,
    pub mean_ms: f64,
    pub worst_1pct_ms: f64,
    pub repaints_per_sec: f64,
    pub parts_ms: [f64; PARTS],
    pub upload_kb_per_sec: f64,
}

impl Window {
    const fn new() -> Self {
        Window { since: None, frames: Vec::new(), parts: [0.0; PARTS], last: None }
    }
}

impl Report {
    pub fn short(&self) -> String {
        format!(
            "{:.0} fps  {:.1} ms mean  {:.1} ms worst  {:.0} rp/s  {:.0} kB/s",
            self.fps,
            self.mean_ms,
            self.worst_1pct_ms,
            self.repaints_per_sec,
            self.upload_kb_per_sec
        )
    }

    pub fn line(&self) -> String {
        let parts: Vec<String> =
            NAMES.iter().zip(self.parts_ms).map(|(n, ms)| format!("{n} {ms:.2}")).collect();
        format!(
            "PROBE fps {:.1} mean {:.2} ms worst1% {:.2} ms repaints/s {:.1} upload {:.1} kB/s | {}",
            self.fps,
            self.mean_ms,
            self.worst_1pct_ms,
            self.repaints_per_sec,
            self.upload_kb_per_sec,
            parts.join(", ")
        )
    }
}

pub fn enable(on: bool) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        reset();
    }
}

pub fn from_env() {
    if std::env::var_os("AGENTBENCH_PROBE").is_some_and(|v| !v.is_empty() && v != "0") {
        enable(true);
    }
}

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn trace_scroll(following: bool, view: f32, content: f32, offset: f32, busy: bool) {
    if std::env::var_os("AGENTBENCH_TRACE_SCROLL").is_some_and(|v| !v.is_empty() && v != "0") {
        eprintln!(
            "scroll following={following} view={view:.1} content={content:.1} offset={offset:.1} gap={:.2} busy={busy}",
            content - offset - view
        );
    }
}

pub fn reset() {
    REPAINTS.store(0, Ordering::Relaxed);
    UPLOAD_BYTES.store(0, Ordering::Relaxed);
    for n in &NANOS {
        n.store(0, Ordering::Relaxed);
    }
    if let Ok(mut w) = WINDOW.lock() {
        *w = Window::new();
    }
}

pub fn count_repaints(ctx: &egui::Context) {
    ctx.set_repaint_observer(|info| {
        crate::stall::note_repaint_requested(info.delay);
        if enabled() {
            REPAINTS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

struct Uploads;

impl egui::Plugin for Uploads {
    fn debug_name(&self) -> &'static str {
        "probe uploads"
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        if !enabled() {
            return;
        }
        let bytes: usize = output
            .textures_delta
            .set
            .values()
            .flat_map(|deltas| deltas.iter())
            .map(|d| d.image.width() * d.image.height() * d.image.bytes_per_pixel())
            .sum();
        UPLOAD_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

pub fn count_uploads(ctx: &egui::Context) {
    ctx.add_plugin(Uploads);
}

pub fn log_surface(ctx: &egui::Context) {
    if !enabled() || SURFACE_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    let ppp = ctx.pixels_per_point();
    let size = ctx.viewport_rect().size();
    log::info!(
        target: "agentbench-probe",
        "SURFACE ppp {ppp:.3} points {:.0}x{:.0} pixels {:.0}x{:.0}",
        size.x,
        size.y,
        size.x * ppp,
        size.y * ppp
    );
}

#[cfg(not(target_arch = "wasm32"))]
pub fn log_renderer(cc: &eframe::CreationContext<'_>, opts: &eframe::NativeOptions) {
    if !enabled() {
        return;
    }
    let Some(rs) = cc.wgpu_render_state.as_ref() else { return };
    let info = rs.adapter.get_info();
    log::info!(
        target: "agentbench-probe",
        "RENDERER backend {:?} device {} type {:?} format {:?} present {:?} msaa {} latency {:?}",
        info.backend,
        info.name,
        info.device_type,
        rs.target_format,
        opts.wgpu_options.surface.present_mode,
        opts.multisampling,
        opts.wgpu_options.surface.desired_maximum_frame_latency
    );
}

pub struct Span {
    part: Part,
    start: Option<Instant>,
}

pub fn span(part: Part) -> Span {
    Span { part, start: enabled().then(Instant::now) }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            NANOS[self.part as usize]
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

pub fn frame_begin() -> Option<Instant> {
    enabled().then(Instant::now)
}

pub fn frame_end(begin: Option<Instant>) {
    let Some(begin) = begin else { return };
    let ms = begin.elapsed().as_secs_f64() * 1000.0;
    let Ok(mut w) = WINDOW.lock() else { return };
    let since = *w.since.get_or_insert(begin);
    w.frames.push(ms);
    for (i, n) in NANOS.iter().enumerate() {
        w.parts[i] += n.swap(0, Ordering::Relaxed) as f64 / 1e6;
    }
    let spent = since.elapsed().as_secs_f64();
    if spent >= 1.0 {
        let repaints = REPAINTS.swap(0, Ordering::Relaxed);
        let frames = std::mem::take(&mut w.frames);
        let n = frames.len() as f64;
        let mut sorted = frames.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let at = ((sorted.len() as f64 * 0.99).ceil() as usize).clamp(1, sorted.len()) - 1;
        let report = Report {
            fps: n / spent,
            mean_ms: frames.iter().sum::<f64>() / n,
            worst_1pct_ms: sorted[at],
            repaints_per_sec: repaints as f64 / spent,
            parts_ms: w.parts.map(|p| p / n),
            upload_kb_per_sec: UPLOAD_BYTES.swap(0, Ordering::Relaxed) as f64 / 1024.0 / spent,
        };
        eprintln!("{}", report.line());
        log::info!(target: "agentbench-probe", "{}", report.line());
        w.last = Some(report);
        w.parts = [0.0; PARTS];
        w.since = Some(Instant::now());
    }
}

pub fn last() -> Option<Report> {
    WINDOW.lock().ok().and_then(|w| w.last.clone())
}

pub fn repaints_so_far() -> u64 {
    REPAINTS.load(Ordering::Relaxed)
}
