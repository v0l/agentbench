#![allow(dead_code)]

use agentbench::App;
use agentbench_core::{Entry, NewIssue};
use agentbench_server::agent::JsonCommand;
use agentbench_server::store::Store;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const TOKEN: &str = "test-token";

pub const OPEN: u8 = 0;
pub const DOWN: u8 = 1;
pub const LOSE_THE_ACK: u8 = 2;
pub const HOLD_POSTS: u8 = 3;

pub struct Link {
    pub url: String,
    pub mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

pub fn flaky(upstream: &str) -> Link {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU8, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let mode = std::sync::Arc::new(AtomicU8::new(OPEN));
    let seen = mode.clone();
    let upstream = upstream.trim_start_matches("http://").trim_start_matches("https://").to_string();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            if seen.load(Ordering::SeqCst) == DOWN {
                let _ = client.shutdown(Shutdown::Both);
                continue;
            }
            let Ok(up) = TcpStream::connect(&upstream) else { continue };
            let mode = seen.clone();
            let (mut from, mut to) = (client.try_clone().unwrap(), up.try_clone().unwrap());
            let cut = client.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    while buf[..n].starts_with(b"POST ") && mode.load(Ordering::SeqCst) == HOLD_POSTS {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    match mode.load(Ordering::SeqCst) {
                        DOWN => break,
                        LOSE_THE_ACK if buf[..n].starts_with(b"POST /api/sessions/") => {
                            let _ = to.write_all(&buf[..n]);
                            std::thread::sleep(Duration::from_millis(400));
                            mode.store(OPEN, Ordering::SeqCst);
                            let _ = cut.shutdown(Shutdown::Both);
                            break;
                        }
                        _ => {
                            if to.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = to.shutdown(Shutdown::Both);
            });
            let (mut from, mut to) = (up, client);
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 1 << 20];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 || to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Link { url, mode }
}

pub struct Rig {
    pub url: String,
    pub store: Store,
    pub _dir: tempfile::TempDir,
    pub _rt: tokio::runtime::Runtime,
}

impl Rig {
    pub fn engine_log(&self) -> String {
        std::fs::read_to_string(self._dir.path().join("speech-engine/engine.log"))
            .unwrap_or_default()
    }
}

pub fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ],
    ] {
        assert!(Command::new("git").arg("-C").arg(dir).args(&args).status().unwrap().success());
    }
}

pub fn worktree(main: &Path, branch: &str) {
    let path = main.parent().unwrap().join(format!("demo-{branch}"));
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(main)
            .args(["worktree", "add", "-q", "-b", branch])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
}

pub fn rig() -> Rig {
    rig_with(Vec::new())
}

pub fn rig_with(extra: Vec<Box<dyn agentbench_server::agent::Agent>>) -> Rig {
    rig_on("http://127.0.0.1:9/v1", extra)
}

pub fn speech_settings() -> agentbench_server::engine::Settings {
    let gpu = std::env::var("AGENTBENCH_SPEECH_GPU").ok().and_then(|g| g.parse().ok());
    agentbench_server::engine::Settings {
        program: std::env::var("AGENTBENCH_REAL_ENGINE").unwrap_or_default(),
        cpu: gpu.is_none(),
        gpu,
        ..Default::default()
    }
}

pub fn speech_engine() -> Option<String> {
    let p = std::env::var("AGENTBENCH_REAL_ENGINE").ok().filter(|p| Path::new(p).is_file());
    if p.is_none() {
        eprintln!(
            "speech needs an inference-bench-server with the audio routes: set AGENTBENCH_REAL_ENGINE"
        );
    }
    p
}

pub fn rig_with_models(
    extra: Vec<Box<dyn agentbench_server::agent::Agent>>,
    models: PathBuf,
) -> Rig {
    rig_model_full(
        agentbench_server::agent::native::Model {
            url: "http://127.0.0.1:9/v1".into(),
            model: "test-model".into(),
            ..Default::default()
        },
        extra,
        Some(models),
    )
}

/// A model server that lists `n` models, for as many requests as come.
pub fn model_server(n: usize) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let data: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"id":"vendor-{}/model-{i:05}-instruct"}}"#, i % 40))
            .collect();
        let body = format!(r#"{{"data":[{}]}}"#, data.join(","));
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/v1")
}

pub fn rig_on(model_url: &str, extra: Vec<Box<dyn agentbench_server::agent::Agent>>) -> Rig {
    rig_named(model_url, "test-model", extra)
}

pub fn rig_named(
    model_url: &str,
    model_name: &str,
    extra: Vec<Box<dyn agentbench_server::agent::Agent>>,
) -> Rig {
    let model = agentbench_server::agent::native::Model {
        url: model_url.to_string(),
        model: model_name.to_string(),
        ..Default::default()
    };
    rig_model(model, extra)
}

pub fn rig_model(
    model: agentbench_server::agent::native::Model,
    extra: Vec<Box<dyn agentbench_server::agent::Agent>>,
) -> Rig {
    rig_model_full(model, extra, None)
}

fn rig_model_full(
    model: agentbench_server::agent::native::Model,
    extra: Vec<Box<dyn agentbench_server::agent::Agent>>,
    models: Option<PathBuf>,
) -> Rig {
    abort_on_stall(wait_ceiling());
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("demo");
    repo(&main);
    let store = Store::open(&dir.path().join("f.db")).unwrap();
    store.set_setting("token", TOKEN).unwrap();
    agentbench_server::projects::ensure_supervisor(&store, &dir.path().join("supervisor")).unwrap();
    worktree(&main, "request-log");
    worktree(&main, "fix-login");
    let project = agentbench_server::projects::add(&store, &main, None, false).unwrap();
    store
        .add_issue(&NewIssue {
            project_id: project.id,
            title: "Write a README".into(),
            ..Default::default()
        })
        .unwrap();
    let main_tree = store.main_worktree(project.id).unwrap();
    let session = store.add_session(main_tree.id, "echo", "say hello", None, None).unwrap();
    store.add_message(session.id, &Entry::user("say hello")).unwrap();
    store
        .add_message(session.id, &Entry::Assistant { text: "Hello from **the agent**.".into() })
        .unwrap();
    let side = store
        .worktrees(Some(project.id))
        .unwrap()
        .into_iter()
        .find(|w| w.branch.as_deref() == Some("fix-login"))
        .unwrap();
    store.add_session(side.id, "echo", "#3 Fix the login loop", None, None).unwrap();
    let second = store.add_session(side.id, "echo", "review the fix", None, None).unwrap();
    store.set_status(second.id, agentbench_core::SessionStatus::Stopped).unwrap();
    store
        .add_message(
            session.id,
            &Entry::Tool {
                call_id: "c1".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "ls -la"}),
                output: Some("README.md".into()),
                error: false, live: None,
                media: Vec::new(),
            },
        )
        .unwrap();

    let echo = JsonCommand {
        name: "echo".into(),
        label: Some("Echo".into()),
        program: PathBuf::from("sh"),
        args: vec!["-c".into(), r#"read p; echo "{\"text\":\"echo: $p\"}""#.into()],
        resume_args: vec![],
        model_args: vec![],
        prompt_on_stdin: true,
        session: None,
        text: Some("/text".into()),
        error: None,
        input_tokens: None,
        output_tokens: None,
        plain: false,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let models = models.unwrap_or_else(|| dir.path().join("models"));
    let engine_dir = dir.path().join("speech-engine");
    let mut extra = Some(extra);
    let mut echo = Some(echo);
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    {
        let s = store.clone();
        let model = model.clone();
        let (extra, echo) = (extra.take().unwrap(), echo.take().unwrap());
        rt.spawn(async move {
            let config = agentbench_server::Config { model, ..Default::default() };
            let model = agentbench_server::agent::native::Shared::new(config.model.clone());
            let mut agents: Vec<Box<dyn agentbench_server::agent::Agent>> = vec![Box::new(echo)];
            agents.push(Box::new(agentbench_server::agent::Native::shared(model.clone())));
            agents.extend(extra);
            let _ = agentbench_server::serve_agents_with(
                s,
                agents,
                Some(model),
                listener,
                models,
                speech_settings(),
                engine_dir,
                std::future::pending(),
            )
            .await;
        });
    }
    let url = addr.to_string();
    let (status, _) = http(&url, "GET", "/api/health", "");
    assert!(status > 0, "the server never answered");
    Rig { url, store, _dir: dir, _rt: rt }
}

static UI_LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

static PROGRESS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static COMPLETED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn beat() {
    PROGRESS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(file) = UI_LOCK.get() {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

fn on_hardware() -> bool {
    std::env::var_os("AGENTBENCH_UI_TESTS_HARDWARE").is_some()
}

fn hold_gpu_lock() {
    if !on_hardware() || std::env::var_os("AGENTBENCH_UI_LOCK_INHERITED").is_some() {
        return;
    }
    UI_LOCK.get_or_init(|| {
        let path = std::env::temp_dir().join("agentbench-ui-tests.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .expect("open gpu lock");
        lock_within(file, wait_ceiling()).unwrap_or_else(|e| panic!("{e}"))
    });
}

pub fn share_one_device() {}

pub fn gpu_setup() -> eframe::egui_wgpu::WgpuSetup {
    shared_gpu_setup()
}

fn shared_gpu_setup() -> eframe::egui_wgpu::WgpuSetup {
    hold_gpu_lock();
    agent_ui::testing::shared_gpu_setup(|new| {
        new.instance_descriptor.backends = eframe::egui_wgpu::wgpu::Backends::VULKAN;
        if !on_hardware() {
            new.native_adapter_selector = Some(std::sync::Arc::new(|adapters, _| {
                adapters
                    .iter()
                    .find(|a| a.get_info().device_type == eframe::egui_wgpu::wgpu::DeviceType::Cpu)
                    .cloned()
                    .ok_or_else(|| {
                        "no software adapter: set VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json (or AGENTBENCH_UI_TESTS_HARDWARE=1 to use the GPU)".to_string()
                    })
            }));
        }
    })
}

fn wait_while_working<T, M: PartialEq>(
    ceiling: Duration,
    pause: Duration,
    mut mark: impl FnMut() -> M,
    mut attempt: impl FnMut() -> Option<T>,
) -> Option<T> {
    let mut start = Instant::now();
    let mut seen = None;
    loop {
        let now = Some(mark());
        if now != seen {
            seen = now;
            start = Instant::now();
        }
        if let Some(got) = attempt() {
            COMPLETED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Some(got);
        }
        if start.elapsed() >= ceiling {
            return None;
        }
        std::thread::sleep(pause);
    }
}

fn progress() -> usize {
    PROGRESS.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn settled_within<T>(ceiling: Duration, attempt: impl FnMut() -> Option<T>) -> Option<T> {
    wait_while_working(ceiling, Duration::ZERO, || COMPLETED.load(std::sync::atomic::Ordering::SeqCst), attempt)
}

pub fn lock_within(file: std::fs::File, ceiling: Duration) -> Result<std::fs::File, String> {
    let mut beaten = None;
    let holder_beat = || {
        let now = file.metadata().and_then(|m| m.modified()).ok();
        if beaten.is_some_and(|before| before != now) {
            beat();
        }
        beaten = Some(now);
        now
    };
    let taken = wait_while_working(ceiling, Duration::from_millis(50), holder_beat, || match file.try_lock() {
        Ok(()) => Some(Ok(())),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(e)) => Some(Err(format!("the ui test lock failed: {e}"))),
    });
    match taken {
        Some(result) => result.map(|()| file),
        None => Err(format!(
            "timed out after {ceiling:?} waiting for the shared ui test lock held by another test binary that made no progress"
        )),
    }
}

pub fn mutex_within<'a, T>(
    mutex: &'a std::sync::Mutex<T>,
    what: &str,
    ceiling: Duration,
) -> Result<std::sync::MutexGuard<'a, T>, String> {
    let guard = wait_while_working(ceiling, Duration::from_millis(20), progress, || match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    })
    .ok_or_else(|| {
        format!("timed out after {ceiling:?} waiting for {what}, held by another test that made no progress")
    })?;
    beat();
    Ok(guard)
}

pub fn take_permit_within(permits: &std::sync::atomic::AtomicI64, ceiling: Duration) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    wait_while_working(ceiling, Duration::from_millis(1), progress, || {
        permits.try_update(SeqCst, SeqCst, |p| (p > 0).then(|| p - 1)).ok()
    })
    .is_some()
}

pub fn build_lock() -> std::sync::MutexGuard<'static, ()> {
    static BUILD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    mutex_within(&BUILD, "the harness build lock", wait_ceiling()).unwrap_or_else(|e| panic!("{e}"))
}

pub struct Watchdog {
    progress: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: Option<std::sync::mpsc::Sender<()>>,
}

impl Watchdog {
    pub fn arm(what: &str, ceiling: Duration, on_expire: impl FnOnce(String) + Send + 'static) -> Self {
        let progress = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = progress.clone();
        let what = what.to_string();
        let stop = expire_when_still(
            ceiling,
            move || seen.load(std::sync::atomic::Ordering::SeqCst),
            move |frames| {
                on_expire(format!("a frame step hung for {ceiling:?} waiting for {what} after {frames} frames"))
            },
        );
        Watchdog { progress, stop: Some(stop) }
    }

    pub fn frame(&self) {
        beat();
        self.progress.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop.take();
    }
}

fn expire_when_still(
    ceiling: Duration,
    mark: impl Fn() -> usize + Send + 'static,
    on_expire: impl FnOnce(usize) + Send + 'static,
) -> std::sync::mpsc::Sender<()> {
    let (stop, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut last = None;
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(ceiling) {
            let now = mark();
            if last == Some(now) {
                on_expire(now);
                return;
            }
            last = Some(now);
        }
    });
    stop
}

fn thread_report() -> String {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return String::new() };
    tasks
        .flatten()
        .map(|task| {
            let read = |file| std::fs::read_to_string(task.path().join(file)).unwrap_or_default();
            format!(
                "thread {} {} waiting in {}\n",
                task.file_name().to_string_lossy(),
                read("comm").trim(),
                read("wchan")
            )
        })
        .collect()
}

fn abort_hung(msg: String) -> ! {
    let _ = writeln!(std::io::stderr(), "{msg}\n{}", thread_report());
    std::process::abort();
}

pub fn abort_on_stall(ceiling: Duration) {
    static GUARD: std::sync::OnceLock<std::sync::mpsc::Sender<()>> = std::sync::OnceLock::new();
    beat();
    GUARD.get_or_init(|| {
        let mark = || progress() + COMPLETED.load(std::sync::atomic::Ordering::SeqCst);
        expire_when_still(ceiling, mark, move |_| {
            abort_hung(format!("the test binary made no progress for {ceiling:?}"))
        })
    });
}

pub fn watch_steps(what: &str) -> Watchdog {
    Watchdog::arm(what, wait_ceiling(), |msg| abort_hung(msg))
}

pub fn harness(url: String) -> Harness<'static, App> {
    harness_at(url, [1280.0, 800.0])
}

pub fn harness_at(url: String, size: [f32; 2]) -> Harness<'static, App> {
    harness_cfg(vec![("url".into(), url)], Cfg { size, ..Cfg::default() })
}

#[derive(Clone, Copy, Debug)]
pub struct Cfg {
    pub size: [f32; 2],
    pub scale: f32,
    pub insets: [f32; 4],
    pub ppp: f32,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg { size: [1280.0, 800.0], scale: 1.0, insets: [0.0; 4], ppp: 1.0 }
    }
}

pub fn harness_cfg(storage: Vec<(String, String)>, cfg: Cfg) -> Harness<'static, App> {
    let mut h = harness_unsettled(storage, cfg);
    let settled = settled_within(wait_ceiling(), || {
        if h.state().fonts_settled() {
            return Some(());
        }
        h.step();
        std::thread::sleep(Duration::from_millis(10));
        None
    });
    assert!(settled.is_some(), "the fonts never settled");
    h.run_steps(3);
    h
}

pub fn harness_unsettled(storage: Vec<(String, String)>, cfg: Cfg) -> Harness<'static, App> {
    abort_on_stall(wait_ceiling());
    let _build = build_lock();
    let mut h = Harness::builder()
        .with_size(cfg.size)
        .with_pixels_per_point(cfg.ppp)
        .wgpu_setup(gpu_setup())
        .build_eframe(move |cc| {
            let mut mem = Mem::default();
            mem.0.insert("token".into(), TOKEN.into());
            mem.0.insert("font_size".into(), (agentbench::fonts::BASE * cfg.scale).to_string());
            for (k, v) in storage {
                mem.0.insert(k, v);
            }
            App::new(&cc.egui_ctx, Some(&mem), None)
        });
    let [left, top, right, bottom] = cfg.insets;
    if cfg.insets != [0.0; 4] {
        h.input_mut().safe_area_insets =
            Some(egui::SafeAreaInsets(egui::epaint::MarginF32 { left, right, top, bottom }));
    }
    h
}

#[derive(Default)]
pub struct Mem(pub std::collections::HashMap<String, String>);

impl eframe::Storage for Mem {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.into(), value);
    }
    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }
    fn flush(&mut self) {}
}

pub fn wait_ceiling() -> Duration {
    agent_core::testing::LOADED_CEILING
}

fn timed_out(h: &Harness<'_, App>, what: &str, frames: u32) -> String {
    format!("timed out waiting for {what} after {frames} frames: {}", h.state().wait_state())
}

pub fn until(h: &mut Harness<'_, App>, what: &str, ok: impl Fn(&Harness<'_, App>) -> bool) {
    let mut frames = 0;
    let watch = watch_steps(what);
    let met = settled_within(wait_ceiling(), || {
        if ok(h) && h.state().fonts_settled() {
            return Some(());
        }
        h.step();
        watch.frame();
        frames += 1;
        std::thread::sleep(Duration::from_millis(30));
        None
    });
    assert!(met.is_some(), "{}", timed_out(h, what, frames));
    h.run_steps(3);
}

pub fn until_quiet(h: &mut Harness<'_, App>, what: &str, ok: impl Fn(&Harness<'_, App>) -> bool) {
    let mut quiet = 0;
    let mut frames = 0;
    let watch = watch_steps(what);
    let met = settled_within(wait_ceiling(), || {
        if ok(h) && h.state().fonts_settled() {
            return Some(());
        }
        h.step();
        watch.frame();
        frames += 1;
        if h.state().requests_outstanding() == 0 {
            quiet += 1;
        } else {
            quiet = 0;
        }
        if quiet < 3 {
            std::thread::sleep(Duration::from_millis(30));
        }
        None
    });
    assert!(met.is_some(), "{}", timed_out(h, what, frames));
    h.run_steps(3);
}

pub fn until_refreshing(
    h: &mut Harness<'_, App>,
    what: &str,
    session: agentbench_core::SessionId,
    ok: impl Fn(&Harness<'_, App>) -> bool,
) {
    let mut frames = 0;
    let watch = watch_steps(what);
    let met = settled_within(wait_ceiling(), || {
        if ok(h) && h.state().fonts_settled() {
            return Some(());
        }
        frames += 1;
        h.state_mut().refresh_chat_for_test(session);
        h.step();
        watch.frame();
        std::thread::sleep(Duration::from_millis(30));
        None
    });
    assert!(met.is_some(), "{}", timed_out(h, what, frames));
    h.run_steps(3);
}

pub fn until_label(h: &mut Harness<'_, App>, label: &str) {
    until(h, label, |h| h.query_by_label(label).is_some());
}

pub fn click_until(h: &mut Harness<'_, App>, label: &str, what: &str, ok: impl Fn() -> bool) {
    for _ in agent_core::testing::polls() {
        until_label(h, label);
        h.get_by_label(label).click();
        let clicked = std::time::Instant::now();
        while clicked.elapsed() < Duration::from_millis(600) {
            h.step();
            if ok() {
                h.run_steps(3);
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    panic!("clicking {label} never changed {what}");
}

pub fn open_home_row(h: &mut Harness<'_, App>) {
    h.state_mut().blank_chat_in_home();
    h.run_steps(3);
}

pub fn http(url: &str, method: &str, path: &str, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let host = url.trim_start_matches("http://");
    let mut s = std::net::TcpStream::connect(host).unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    (status, raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default())
}

pub fn shot(h: &mut Harness<'_, App>, name: &str) {
    if let Ok(dir) = std::env::var("AGENTBENCH_SHOTS") {
        let img = h.render().expect("rendered");
        img.save(Path::new(&dir).join(format!("{name}.png"))).unwrap();
    }
}

#[derive(Debug)]
pub struct Sound {
    pub rms: f32,
    pub zcr: f32,
    pub swing: f32,
}

pub fn sound_of(pcm: &[f32], rate: u32) -> Sound {
    let rms = (pcm.iter().map(|v| v * v).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
    let crossings = pcm.windows(2).filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0)).count();
    let zcr = crossings as f32 / pcm.len().max(2) as f32;
    let block = (rate / 50) as usize;
    let levels: Vec<f32> = pcm
        .chunks(block)
        .map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt())
        .collect();
    let mean = levels.iter().sum::<f32>() / levels.len().max(1) as f32;
    let var = levels.iter().map(|l| (l - mean).powi(2)).sum::<f32>() / levels.len().max(1) as f32;
    Sound { rms, zcr, swing: var.sqrt() / mean.max(1e-9) }
}

pub fn speech_like(s: &Sound) -> bool {
    (0.01..0.5).contains(&s.rms) && (0.01..0.25).contains(&s.zcr) && s.swing > 0.3
}

pub fn voice_clip_file() -> String {
    let path =
        std::env::temp_dir().join(format!("agentbench-test-voice-{}.wav", std::process::id()));
    if !path.is_file() {
        let part = path.with_extension(format!("{:?}.part", std::thread::current().id()));
        std::fs::write(&part, include_bytes!("../fixtures/voice/speech.wav")).unwrap();
        std::fs::rename(&part, &path).unwrap();
    }
    path.display().to_string()
}

pub fn click(h: &mut Harness<'_, App>, x: f32, y: f32) {
    let pos = egui::pos2(x, y);
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

pub fn two_quota_server(used_pct: u32, resets_in_secs: i64) -> String {
    let resets =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
            as i64
            + resets_in_secs;
    let entry = format!(
        r#"{{"summary":{{"used_pct":{used_pct},"window":"7d","resets_at":{resets},"exhausted":false}}}}"#
    );
    let body = format!(r#"{{"models":{{"code-high":{entry},"code-x-high":{entry}}}}}"#);
    serve_json(body)
}

pub fn quota_server(used_pct: u32, resets_in_secs: i64) -> String {
    let resets =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
            as i64
            + resets_in_secs;
    serve_json(format!(r#"{{"window":"5h","used_pct":{used_pct},"resets_at":{resets}}}"#))
}

fn serve_json(body: String) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}/v1")
}

pub fn canned_server(overview: String) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let overview = overview.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let (code, body) = if head.starts_with("GET /api/overview") {
                    ("200 OK", overview)
                } else if head.starts_with("GET /api/changes") {
                    std::thread::sleep(Duration::from_secs(5));
                    ("200 OK", r#"{"cursor":1,"changes":[]}"#.to_string())
                } else {
                    ("404 Not Found", r#"{"error":"no such route"}"#.to_string())
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    addr
}

pub fn recorded_overview() -> serde_json::Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/api/v1/overview.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

pub struct SlowOverview {
    pub url: String,
    pub hold: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub hold_start: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub start_permits: std::sync::Arc<std::sync::atomic::AtomicI64>,
    pub posts_seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub posts_forwarded: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

pub fn slow_overview(upstream: &str) -> SlowOverview {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let hold = Arc::new(AtomicU64::new(0));
    let held = hold.clone();
    let hold_start = Arc::new(AtomicU64::new(0));
    let held_start = hold_start.clone();
    let start_permits = Arc::new(std::sync::atomic::AtomicI64::new(i64::MAX));
    let permits = start_permits.clone();
    let posts_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let posts_forwarded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen_count, forwarded_count) = (posts_seen.clone(), posts_forwarded.clone());
    let upstream = upstream.to_string();
    std::thread::spawn(move || {
        for down in listener.incoming().flatten() {
            let up = std::net::TcpStream::connect(&upstream).unwrap();
            let held = held.clone();
            let held_start = held_start.clone();
            let permits = permits.clone();
            let (seen_count, forwarded_count) = (seen_count.clone(), forwarded_count.clone());
            let (mut from, mut to) = (down.try_clone().unwrap(), up.try_clone().unwrap());
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if buf[..n].starts_with(b"GET /api/overview") {
                        std::thread::sleep(Duration::from_millis(held.load(Ordering::SeqCst)));
                    }
                    if buf[..n].starts_with(b"POST /api/sessions ") {
                        seen_count.fetch_add(1, Ordering::SeqCst);
                        if !take_permit_within(&permits, wait_ceiling()) {
                            eprintln!("the slow overview proxy never got a start permit for POST /api/sessions");
                        }
                        std::thread::sleep(Duration::from_millis(
                            held_start.load(Ordering::SeqCst),
                        ));
                        forwarded_count.fetch_add(1, Ordering::SeqCst);
                    }
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
            let (mut from, mut to) = (up, down);
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 || to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    SlowOverview { url, hold, hold_start, start_permits, posts_seen, posts_forwarded }
}

pub fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([40, 160, 220, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A long chat: markdown, code blocks, tables, tool calls with long output and thinking.
pub fn long_chat(rig: &Rig, turns: usize) -> agentbench_core::Session {
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "echo", "a very long chat", None, None).unwrap();
    let add = |e: Entry| {
        rig.store.add_message(s.id, &e).unwrap();
    };
    let long_out: String = (0..400)
        .map(|i| {
            format!("src/module_{i}/file.rs:{i}: fn handler_{i}(request: &Request) -> Response {{")
        })
        .collect::<Vec<_>>()
        .join("\n");
    for n in 0..turns {
        add(Entry::user(format!(
            "Turn {n}: look at **how credits are applied** and `tell me` what to change, see https://example.com/{n}.\n\n- first\n- second"
        )));
        add(Entry::Thinking {
            text: format!(
                "Thinking about turn {n}. Credits are applied without a ledger row, so the user can never see them. I should look in the billing worker."
            ),
        });
        add(Entry::Tool {
            call_id: format!("a{n}"),
            name: "search_files".into(),
            input: serde_json::json!({"pattern": "apply_credit"}),
            output: Some(
                "src/billing.rs:88: fn apply_credit(\nsrc/api.rs:210: apply_credit(".into(),
            ),
            error: false, live: None,
            media: Vec::new(),
        });
        add(Entry::Tool {
            call_id: format!("b{n}"),
            name: "bash".into(),
            input: serde_json::json!({"command": "cargo test -p billing"}),
            output: Some(long_out.clone()),
            error: n % 7 == 3, live: None,
            media: Vec::new(),
        });
        add(Entry::Assistant {
            text: format!(
                "## Turn {n}\n\nCredits are added to the balance with no **ledger row**, which is why users cannot see them. This paragraph is long enough to wrap over a couple of lines on a phone so that the layout has some work to do, with a [link](https://example.com) in it.\n\n1. Record every credit in `ledger`.\n2. Show the ledger on the billing page.\n3. Add a test.\n\n```rust\nfn apply_credit(user: &mut User, amount: u64) {{\n    user.credit += amount;\n    ledger.record(user, amount, Reason::Credit);\n}}\n```\n\n| column | meaning |\n|---|---|\n| a | first |\n| b | second |\n\n> a quoted remark about turn {n}"
            ),
        });
    }
    s
}

pub fn lsp(
    name: &str,
    dir: &str,
    health: agentbench_core::LspHealth,
    detail: &str,
) -> agentbench_core::Lsp {
    agentbench_core::Lsp { name: name.into(), dir: dir.into(), health, detail: detail.into() }
}

/// Give the "say hello" chat a model, a context and three language servers in different states.
pub fn give_usage(rig: &Rig) -> agentbench_core::Session {
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    rig.store
        .add_usage(
            session.id,
            &agentbench_core::Usage {
                input_tokens: 2_000,
                cache_read_tokens: 6_000,
                context: 84_000,
                window: 128_000,
                model: "qwen3-coder".into(),
                host: "gpu.lan:11434".into(),
                effort: "medium".into(),
                turns: 1,
                lsp: vec![
                    lsp("rust", ".", agentbench_core::LspHealth::Ready, ""),
                    lsp("typescript", "web", agentbench_core::LspHealth::Indexing, ""),
                    lsp(
                        "go",
                        ".",
                        agentbench_core::LspHealth::Missing,
                        "go install golang.org/x/tools/gopls@latest",
                    ),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    session
}

pub fn click_settled(h: &mut Harness<'_, App>, label: &str) {
    let mut last = None;
    let mut still = 0;
    let held = settled_within(Duration::from_secs(60), || {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
        let now = h.query_by_label(label).map(|n| n.rect());
        if now.is_some() && now == last {
            still += 1;
        } else {
            still = 0;
        }
        last = now;
        (still >= 5).then_some(())
    });
    assert!(held.is_some(), "{label} never held still");
    click_label(h, label);
}

pub fn run_settled(h: &mut Harness<'_, App>, frames: usize) {
    h.run_steps(frames);
    let mut quiet = 0;
    let watch = watch_steps("the requests to settle");
    let settled = settled_within(wait_ceiling(), || {
        h.step();
        watch.frame();
        if !h.state().timed_request_in_flight() {
            quiet += 1;
        } else {
            quiet = 0;
            std::thread::sleep(Duration::from_millis(30));
        }
        (quiet >= 3).then_some(())
    });
    assert!(settled.is_some(), "the requests never settled");
}

pub fn click_label(h: &mut Harness<'_, App>, label: &str) {
    h.get_by_label(label).click();
    run_settled(h, 3);
}

fn text_fields<'a>(h: &'a Harness<'_, App>) -> impl Iterator<Item = egui_kittest::Node<'a>> {
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .chain(h.query_all_by_role(egui::accesskit::Role::MultilineTextInput))
}

fn composer_near(h: &Harness<'_, App>, at: egui::Pos2) -> Option<egui::Rect> {
    text_fields(h)
        .map(|n| n.rect())
        .min_by(|a, b| a.distance_to_pos(at).total_cmp(&b.distance_to_pos(at)))
}

pub fn focus_composer(h: &mut Harness<'_, App>, x: f32, y: f32) -> egui::Pos2 {
    let at = egui::pos2(x, y);
    let mut last = None;
    let mut still = 0;
    let held = settled_within(wait_ceiling(), || {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
        let now = composer_near(h, at);
        if now.is_some() && now == last {
            still += 1;
        } else {
            still = 0;
        }
        last = now;
        (still >= 3).then_some(())
    });
    assert!(held.is_some(), "no text field ever held still near ({x}, {y})");
    let to = last.unwrap().center();
    click(h, to.x, to.y);
    until(h, "the text field under the click to take focus", |h| text_fields(h).any(|n| n.is_focused()));
    to
}

pub fn type_in_composer(h: &mut Harness<'_, App>, x: f32, y: f32, text: &str) {
    focus_composer(h, x, y);
    h.event(egui::Event::Text(text.into()));
    h.run_steps(2);
}

pub fn add_project_request(rig: &Rig, dir: &std::path::Path) -> agentbench_core::Id {
    let request = agentbench_core::AddProject {
        mode: agentbench_core::AddMode::Import,
        path: dir.to_string_lossy().into_owned(),
        name: "newcomer".into(),
        remote: Some("https://github.com/v0l/newcomer".into()),
        branch: Some("main".into()),
        head: Some("abcdef1234".into()),
        free_bytes: None,
        requester: None,
    };
    let proposal = agentbench_core::Proposal {
        id: 0,
        kind: agentbench_core::ProposalKind::AddProject,
        summary: "add newcomer".into(),
        issues: vec![],
        sessions: vec![],
        projects: vec![],
        changes: vec![agentbench_core::Change::AddProject { request }],
        state: agentbench_core::ProposalState::Pending,
        created_at: 0,
    };
    rig.store.add_proposal("add_project:test", &proposal).unwrap()
}

pub fn crowd_the_supervisor(rig: &Rig) {
    for i in 0..23 {
        let dir = rig._dir.path().join(format!("crowd-{i}"));
        repo(&dir);
        agentbench_server::projects::add(&rig.store, &dir, None, false).unwrap();
    }
}

#[derive(Debug)]
pub struct Dropped {
    pub path: std::path::PathBuf,
    pub bytes: Vec<u8>,
}

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        Ok(self.bytes.clone())
    }
}

pub fn drop_file(h: &mut Harness<'_, App>, name: &str, bytes: Vec<u8>) {
    h.input_mut().dropped_files.push(std::sync::Arc::new(Dropped { path: name.into(), bytes }));
    h.step();
}

pub const LONG_TITLES: [&str; 8] = [
    "Merge JSON mode for the structured output path of the native agent, with the grammar cache",
    "payment-gateway sandbox credentials rotate every night and the integration tests keep failing",
    "Windows test pass for the installer, the updater and the service wrapper on a clean machine",
    "Perf: close the gaps in the qwen3-moe and qwen3-next gguf decode path on the Spark",
    "Keep the directory as data, not as code, so the fleet can be described in one file",
    "Preempt by swapping KV caches between the two Spark nodes during decode under load",
    "Review the migration plan for the ledger and its rollback before the Friday deploy window",
    "Fix on main: the retry storm that happens after a deploy of the api gateway to production",
];

pub const LONG_BRANCHES: [&str; 3] = [
    "issue-817-perf-pass-gaps-qwen3-moe-qwen3-next-gguf",
    "issue-402-something-extremely-long-without-any-break-at-all-so-it-cannot-wrap",
    "payment-gateway-sandbox-master-merge-candidate-for-release-v0-9-2",
];

pub fn real_world_rig() -> Rig {
    use agentbench_core::SessionStatus;
    let model = agentbench_server::agent::native::Model {
        url: two_quota_server(64, 7 * 86_400 - 3600),
        model: "code-high".into(),
        high: agentbench_server::agent::native::Level {
            model: "code-x-high".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let rig = rig_model(model, Vec::new());
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let main = rig.store.main_worktree(project.id).unwrap();
    for branch in LONG_BRANCHES {
        worktree_row(&rig, project.id, branch);
    }
    let trees = rig.store.worktrees(Some(project.id)).unwrap();
    let parent = rig
        .store
        .add_session(main.id, "native", "Merge JSON mode, working, 14 children", None, None)
        .unwrap();
    rig.store
        .add_usage(
            parent.id,
            &agentbench_core::Usage { cost_usd: 947.94, turns: 1, ..Default::default() },
        )
        .unwrap();
    for i in 0..25 {
        let tree = &trees[i % trees.len()];
        let s = rig
            .store
            .add_session(tree.id, "native", LONG_TITLES[i % LONG_TITLES.len()], None, None)
            .unwrap();
        rig.store
            .set_status(s.id, if i < 9 { SessionStatus::Running } else { SessionStatus::Idle })
            .unwrap();
        if i < 14 {
            rig.store.set_parent(s.id, Some(parent.id)).unwrap();
        }
    }
    rig.store.set_status(parent.id, SessionStatus::Running).unwrap();
    rig
}

fn worktree_row(rig: &Rig, project: agentbench_core::Id, branch: &str) {
    let main = rig.store.worktrees(Some(project)).unwrap().into_iter().find(|w| w.main).unwrap();
    let dir = std::path::PathBuf::from(&main.path);
    let target = dir.parent().unwrap().join(format!("demo-{}", &branch[..12.min(branch.len())]));
    let ok = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["worktree", "add", "-q", "-b", branch])
        .arg(&target)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    agentbench_server::projects::sync(&rig.store, project, None).unwrap();
}
