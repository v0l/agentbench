use crate::App;
use agentbench_core::{Entry, NewIssue};
use agentbench_server::store::Store;
use egui_kittest::Harness;
use std::time::{Duration, Instant};

pub struct Options {
    pub seconds: u64,
    pub delay_ms: u64,
    pub transcript_rows: usize,
    pub json: bool,
}

const TOKEN: &str = "stall-check-token";

pub(crate) fn device_gpu_setup() -> eframe::egui_wgpu::WgpuSetup {
    let mut setup = egui_kittest::wgpu::default_wgpu_setup();
    lumina_video::request_video_features(&mut setup);
    setup
}

fn software_adapter_setup() -> Result<eframe::egui_wgpu::WgpuSetup, String> {
    for (var, want) in [
        ("VK_ICD_FILENAMES", "/usr/share/vulkan/icd.d/lvp_icd.json"),
        ("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json"),
    ] {
        if std::env::var_os(var).is_none() {
            return Err(format!("{var} is not set: stall-check runs on lavapipe only, set {var}={want}"));
        }
    }
    let mut setup = egui_kittest::wgpu::default_wgpu_setup();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(new) = &mut setup {
        new.instance_descriptor.backends = eframe::egui_wgpu::wgpu::Backends::VULKAN;
        new.native_adapter_selector = Some(std::sync::Arc::new(|adapters, _| {
            adapters
                .iter()
                .find(|a| a.get_info().device_type == eframe::egui_wgpu::wgpu::DeviceType::Cpu)
                .cloned()
                .ok_or_else(|| "no software adapter offered: refusing to use a hardware GPU".to_string())
        }));
    }
    Ok(setup)
}

fn seed(dir: &std::path::Path, rows: usize) -> Result<Store, String> {
    let store = Store::open(&dir.join("stall.db")).map_err(|e| e.0)?;
    store.set_setting("token", TOKEN).map_err(|e| e.0)?;
    agentbench_server::projects::ensure_supervisor(&store, &dir.join("supervisor")).map_err(|e| e.0)?;
    let boss = store.supervisor_project().map_err(|e| e.0)?.ok_or("no supervisor project")?;
    let tree = store.main_worktree(boss.id).map_err(|e| e.0)?;
    let session = store.add_session(tree.id, "echo", "Supervisor", None, None).map_err(|e| e.0)?;
    for i in 0..rows {
        let entry = if i % 2 == 0 {
            Entry::user(format!("question {i}: what is the state of the queue and what should run next?"))
        } else {
            Entry::Assistant { text: format!("Answer {i}.\n\n{}\n\n```\nlet x = {i};\n```", "The queue holds several issues and the workers are busy. ".repeat(6)) }
        };
        store.add_message(session.id, &entry).map_err(|e| e.0)?;
    }
    for n in 0..3 {
        let path = dir.join(format!("project-{n}"));
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        for args in [vec!["init", "-q", "-b", "main"], vec!["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "i"]] {
            let ok = std::process::Command::new("git").arg("-C").arg(&path).args(&args).status().map_err(|e| e.to_string())?;
            if !ok.success() {
                return Err(format!("git {args:?} failed in {}", path.display()));
            }
        }
        let project = agentbench_server::projects::add(&store, &path, None, false).map_err(|e| e.0)?;
        store
            .add_issue(&NewIssue { project_id: project.id, title: format!("Issue in project {n}"), ..Default::default() })
            .map_err(|e| e.0)?;
    }
    Ok(store)
}

async fn delay_proxy(upstream: std::net::SocketAddr, delay: Duration) -> std::io::Result<std::net::SocketAddr> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut server) = tokio::net::TcpStream::connect(upstream).await else { return };
                let (mut cr, mut cw) = client.split();
                let (mut sr, mut sw) = server.split();
                let up = tokio::io::copy(&mut cr, &mut sw);
                let down = async {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 16 * 1024];
                    loop {
                        let n = sr.read(&mut buf).await?;
                        if n == 0 {
                            return Ok::<(), std::io::Error>(());
                        }
                        tokio::time::sleep(delay).await;
                        cw.write_all(&buf[..n]).await?;
                    }
                };
                let _ = tokio::join!(up, down);
            });
        }
    });
    Ok(addr)
}

fn step_for(h: &mut Harness<'static, App>, what: &str, until: impl Fn(&App) -> bool, limit: Duration) {
    let start = Instant::now();
    while !until(h.state()) && start.elapsed() < limit {
        h.step();
        std::thread::sleep(Duration::from_millis(16));
    }
    tracing::info!(target: "agentbench::stall_check", "step {what} took {} ms", start.elapsed().as_millis());
}

fn frames_for(h: &mut Harness<'static, App>, span: Duration) {
    let start = Instant::now();
    while start.elapsed() < span {
        h.step();
        std::thread::sleep(Duration::from_millis(16));
    }
}

pub fn run(options: Options) -> Result<i32, String> {
    let setup = software_adapter_setup()?;
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let store = seed(dir.path(), options.transcript_rows)?;
    let rt = crate::runtime();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).map_err(|e| e.to_string())?;
    let upstream = listener.local_addr().map_err(|e| e.to_string())?;
    let models = dir.path().join("models");
    let engine_dir = dir.path().join("speech-engine");
    let serve_store = store.clone();
    rt.spawn(async move {
        let _ = agentbench_server::serve_agents_with(
            serve_store,
            vec![],
            None,
            listener,
            models,
            Default::default(),
            engine_dir,
            std::future::pending(),
        )
        .await;
    });
    let addr = if options.delay_ms > 0 {
        rt.block_on(delay_proxy(upstream, Duration::from_millis(options.delay_ms))).map_err(|e| e.to_string())?
    } else {
        upstream
    };
    crate::stall::reset();
    let mut h = Harness::builder()
        .with_size([1280.0, 800.0])
        .wgpu_setup(setup)
        .build_eframe(move |cc| {
            let mut mem = StallStorage::default();
            mem.0.insert("url".into(), addr.to_string());
            mem.0.insert("token".into(), TOKEN.into());
            App::new(&cc.egui_ctx, Some(&mem), None)
        });
    let wait = Duration::from_secs(options.seconds.max(5));
    step_for(&mut h, "fonts", |a| a.fonts_settled(), wait);
    step_for(&mut h, "overview", |a| a.overview().is_some(), wait);
    let deadline = Instant::now() + Duration::from_secs(options.seconds);
    frames_for(&mut h, crate::stall::BASELINE_WINDOW + Duration::from_millis(500));
    while Instant::now() < deadline {
        h.state_mut().open_supervisor();
        step_for(&mut h, "supervisor chat", |a| a.supervisor_chat().is_some(), wait);
        frames_for(&mut h, Duration::from_millis(600));
        h.state_mut().show_all_projects();
        frames_for(&mut h, Duration::from_millis(400));
        h.state_mut().open_settings_page("general");
        frames_for(&mut h, Duration::from_millis(400));
        for dy in [-400.0, -400.0, 800.0, -1200.0, 1200.0] {
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, dy),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            });
            frames_for(&mut h, Duration::from_millis(150));
        }
    }
    std::thread::sleep(Duration::from_millis(200));
    let frames = crate::stall::all_frames();
    let summary = crate::stall::summarize(&frames);
    let records = crate::stall::records();
    let limit = crate::stall::limit();
    if options.json {
        let json = serde_json::json!({
            "frames": summary.as_ref().map(|s| serde_json::json!({"count": s.count, "median_ms": s.median_ms, "worst_ms": s.worst_ms})),
            "limit_ms": limit.map(|l| l.as_millis() as u64),
            "stalls": records.iter().map(|r| serde_json::json!({"phase": r.phase, "elapsed_ms": r.elapsed_ms, "outstanding": r.outstanding, "line": r.line()})).collect::<Vec<_>>(),
        });
        println!("{json}");
    } else {
        match &summary {
            Some(s) => println!("frame summary: {}", s.line()),
            None => println!("frame summary: no frames"),
        }
        match limit {
            Some(l) => println!("stall limit: {} ms", l.as_millis()),
            None => println!("stall limit: not derived (too few baseline frames)"),
        }
        println!("stalls: {}", records.len());
        for r in &records {
            println!("  {}", r.line());
        }
    }
    Ok(if records.is_empty() { 0 } else { 1 })
}

#[derive(Default)]
struct StallStorage(std::collections::HashMap<String, String>);

impl eframe::Storage for StallStorage {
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
