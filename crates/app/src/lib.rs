pub mod app;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod applog;
pub mod attach;
pub mod client;
pub mod fonts;
pub mod hub;
#[cfg(not(target_arch = "wasm32"))]
pub mod media;
mod notify;
#[cfg(target_os = "linux")]
mod old_pipewire;
mod picker;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod play_check;
pub mod probe;
pub mod stall;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod stall_check;
pub mod scan;
pub mod system;
pub mod voice;

pub use app::{App, GhTab, LocalServer, status_counts, waiting_on_you, window_title};

#[cfg(not(target_arch = "wasm32"))]
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("agentbench-bg")
            .build()
            .expect("tokio runtime")
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn log_request_counts() {
    runtime().spawn(async {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            let counts: Vec<String> = client::request_counts().into_iter().map(|(p, n)| format!("{p}={n}")).collect();
            log::info!("requests since start: {}", counts.join(" "));
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub fn spawn(task: impl std::future::Future<Output = ()> + Send + 'static) {
    runtime().spawn(task);
}

#[cfg(target_arch = "wasm32")]
pub fn spawn(task: impl std::future::Future<Output = ()> + 'static) {
    wasm_bindgen_futures::spawn_local(task);
}

#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_blocking(work: impl FnOnce() + Send + 'static) {
    runtime().spawn_blocking(work);
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_blocking(work: impl FnOnce() + 'static) {
    work();
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn local_server(home: Option<std::path::PathBuf>) -> LocalServer {
    LocalServer {
        start: Box::new(move || {
            let local = agentbench_server::local::Local::open(home.clone())?;
            let me = std::env::current_exe().map_err(|e| e.to_string())?;
            local.ensure(&me, &["serve"])?;
            Ok(client::Server::new(local.url(), local.token.clone()))
        }),
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn run_native(home: Option<std::path::PathBuf>) -> eframe::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([420.0, 480.0])
        .with_title("agentbench")
        .with_app_id("agentbench")
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
                .unwrap_or_default(),
        );
    let mut opts = eframe::NativeOptions { viewport, ..Default::default() };
    opts.wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;
    lumina_video::request_video_features(&mut opts.wgpu_options.wgpu_setup);
    eframe::run_native(
        "agentbench",
        opts,
        Box::new(move |cc| {
            if let Some(rs) = cc.wgpu_render_state.as_ref() {
                applog::log_adapters(rs, &format!("{:?}", opts_present()));
            }
            let mut app = App::with_local(&cc.egui_ctx, cc.storage, None, Some(local_server(home)));
            if let Some(dir) = eframe::storage_dir("agentbench") {
                app.watch_speech_file(dir.join("app.ron"));
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn begin_window(dir: &std::path::Path) -> Option<applog::Logging> {
    let logging = applog::init_in(dir);
    agentbench_server::fdlimit::raise_and_log();
    if let Some(l) = &logging {
        applog::log_startup(&l.dir);
    }
    let _in = runtime().enter();
    agentbench_server::fdlimit::watch_descriptors();
    log_request_counts();
    logging
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn opts_present() -> eframe::wgpu::PresentMode {
    eframe::wgpu::PresentMode::AutoNoVsync
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    voice::android::remember_activity(app.activity_as_ptr());
    system::register_ime_wake();
    // eframe has no place to keep state on Android, so it is put in the app's private files.
    let persistence_path = app.internal_data_path().map(|d| d.join("app.ron"));
    let pairing_file = app.internal_data_path().map(|d| d.join("pairing.json"));
    if app.internal_data_path().is_some_and(|d| d.join("probe").exists()) {
        probe::enable(true);
        let backend = app
            .internal_data_path()
            .and_then(|d| std::fs::read_to_string(d.join("probe")).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(backend) = backend {
            unsafe { std::env::set_var("WGPU_BACKEND", backend) };
        }
    }
    if let Some(dir) = app.internal_data_path() {
        media::set_dir(dir.join("media"));
    }
    let mut opts =
        eframe::NativeOptions { android_app: Some(app), persistence_path, ..Default::default() };
    if std::env::var_os("WGPU_BACKEND").is_none() {
        match lumina_video::android_wgpu::android_wgpu_setup() {
            Ok(setup) => opts.wgpu_options.wgpu_setup = setup.into(),
            Err(e) => log::warn!("no device for zero copy video, using the default one: {e}"),
        }
    }
    let renderer_opts = opts.clone();
    let result = eframe::run_native(
        "agentbench",
        opts,
        Box::new(move |cc| {
            log::info!("agentbench frame loop started");
            probe::log_renderer(cc, &renderer_opts);
            Ok(Box::new(App::with_pairing(&cc.egui_ctx, cc.storage, None, None, pairing_file)))
        }),
    );
    if let Err(e) = result {
        log::error!("agentbench frame loop failed: {e}");
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub async fn start() -> Result<(), wasm_bindgen::JsValue> {
    use wasm_bindgen::JsCast;
    let document = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let canvas = document
        .get_element_by_id("agentbench")
        .ok_or("no canvas with id agentbench")?
        .dyn_into::<web_sys::HtmlCanvasElement>()?;
    let origin = web_sys::window().and_then(|w| w.location().origin().ok());
    eframe::WebRunner::new()
        .start(
            canvas,
            eframe::WebOptions::default(),
            Box::new(move |cc| Ok(Box::new(App::new(&cc.egui_ctx, cc.storage, origin)))),
        )
        .await
}
