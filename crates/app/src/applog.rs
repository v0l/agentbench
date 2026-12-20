use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{EnvFilter, Registry, reload};

pub const LEVEL_ENV: &str = "AGENTBENCH_LOG";
pub const LEVEL_FILE: &str = "level";
pub const DEFAULT_LEVEL: &str = "info";
pub const KEEP_FILES: usize = 7;
const PREFIX: &str = "agentbench-app";

type Handle = reload::Handle<EnvFilter, Registry>;
type Sub = Box<dyn tracing::Subscriber + Send + Sync>;

static HANDLE: OnceLock<Handle> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();
static APPLIED: Mutex<Option<String>> = Mutex::new(None);

pub struct Logging {
    pub dir: PathBuf,
    _guard: tracing_appender::non_blocking::WorkerGuard,
}

pub fn log_dir() -> PathBuf {
    agentbench_server::home_in(&agentbench_server::data_dir()).join("logs")
}

fn filter_from(env: Option<String>) -> EnvFilter {
    env.as_deref()
        .and_then(|s| EnvFilter::try_new(s).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_LEVEL))
}

pub fn subscriber(dir: &Path, level: Option<String>) -> Result<(Sub, Handle, Logging), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(PREFIX)
        .filename_suffix("log")
        .max_log_files(KEEP_FILES)
        .build(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let (file, guard) = tracing_appender::non_blocking(appender);
    let (filter, handle) = reload::Layer::new(filter_from(level));
    let sub = Registry::default()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(file));
    Ok((Box::new(sub), handle, Logging { dir: dir.to_path_buf(), _guard: guard }))
}

pub fn init() -> Option<Logging> {
    init_in(&log_dir())
}

pub fn init_in(dir: &Path) -> Option<Logging> {
    let level = std::env::var(LEVEL_ENV).ok();
    let (sub, handle, logging) = match subscriber(dir, level) {
        Ok(parts) => parts,
        Err(e) => {
            eprintln!("agentbench: logging to a file is off: {e}");
            return None;
        }
    };
    if tracing::subscriber::set_global_default(sub).is_err() {
        return None;
    }
    let _ = tracing_log::LogTracer::init();
    let _ = HANDLE.set(handle);
    let _ = DIR.set(dir.to_path_buf());
    install_panic_hook();
    Some(logging)
}

pub fn set_level(spec: &str) -> Result<(), String> {
    let filter = EnvFilter::try_new(spec).map_err(|e| format!("{spec}: {e}"))?;
    let handle = HANDLE.get().ok_or("logging is not initialised")?;
    handle.reload(filter).map_err(|e| e.to_string())?;
    tracing::info!("log level set to {spec}");
    Ok(())
}

pub fn apply_level_file() {
    let Some(dir) = DIR.get() else { return };
    let Ok(text) = std::fs::read_to_string(dir.join(LEVEL_FILE)) else { return };
    let spec = text.trim().to_string();
    if spec.is_empty() {
        return;
    }
    let Ok(mut applied) = APPLIED.lock() else { return };
    if applied.as_deref() == Some(spec.as_str()) {
        return;
    }
    *applied = Some(spec.clone());
    if let Err(e) = set_level(&spec) {
        tracing::warn!("log level file ignored: {e}");
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!("panic in thread {}: {info}\n{backtrace}", thread.name().unwrap_or("unnamed"));
        previous(info);
    }));
}

pub fn revision() -> &'static str {
    option_env!("AGENTBENCH_GIT_REV").unwrap_or("unknown")
}

pub fn startup_lines(dir: &Path) -> Vec<String> {
    let home = agentbench_server::home_in(&agentbench_server::data_dir());
    vec![
        format!("agentbench app {} revision {}", env!("CARGO_PKG_VERSION"), revision()),
        format!("platform {} {}", std::env::consts::OS, std::env::consts::ARCH),
        format!("log dir {}, level env {LEVEL_ENV}, keeps {KEEP_FILES} daily files", dir.display()),
        format!("data dir {}", home.display()),
        format!("session type {}", session_type()),
    ]
}

fn session_type() -> String {
    ["XDG_SESSION_TYPE", "WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .map(|k| format!("{k}={}", if std::env::var_os(k).is_some() { "set" } else { "unset" }))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn log_startup(dir: &Path) {
    for line in startup_lines(dir) {
        tracing::info!("startup {line}");
    }
}

pub fn log_adapters(rs: &eframe::egui_wgpu::RenderState, present: &str) {
    let chosen = rs.adapter.get_info();
    tracing::info!(
        "startup gpu chosen {} backend {:?} type {:?} driver {} present {present} format {:?}",
        chosen.name,
        chosen.backend,
        chosen.device_type,
        chosen.driver,
        rs.target_format
    );
    for a in &rs.available_adapters {
        let i = a.get_info();
        if i.name == chosen.name && i.backend == chosen.backend {
            continue;
        }
        tracing::info!(
            "startup gpu offered {} backend {:?} type {:?} not used: {}",
            i.name,
            i.backend,
            i.device_type,
            rejected_reason(&chosen, &i)
        );
    }
}

fn rejected_reason(chosen: &eframe::wgpu::AdapterInfo, other: &eframe::wgpu::AdapterInfo) -> String {
    if other.device_type == chosen.device_type && other.backend != chosen.backend {
        format!("same kind of device on {:?}, wgpu ranks {:?} first", other.backend, chosen.backend)
    } else {
        format!(
            "adapter selection ranked {:?} on {:?} above {:?} on {:?}",
            chosen.device_type, chosen.backend, other.device_type, other.backend
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_of(dir: &Path) -> String {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
            .collect()
    }

    #[test]
    fn a_line_logged_goes_to_the_file_and_the_level_filters_it() {
        let dir = tempfile::tempdir().unwrap();
        let (sub, handle, logging) = subscriber(dir.path(), Some("warn".into())).unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::info!("hidden at warn");
            tracing::warn!("shown at warn");
            handle.reload(EnvFilter::new("info")).unwrap();
            tracing::info!("shown after the level change");
        });
        drop(logging);
        let text = lines_of(dir.path());
        assert!(text.contains("shown at warn"), "{text}");
        assert!(text.contains("shown after the level change"), "{text}");
        assert!(!text.contains("hidden at warn"), "{text}");
    }

    #[test]
    fn a_bad_level_falls_back_to_the_default() {
        let f = filter_from(Some("not a level[[".into()));
        assert_eq!(f.to_string(), DEFAULT_LEVEL);
    }

    #[test]
    fn a_secret_in_the_environment_never_reaches_the_log() {
        let secret = "canary-secret-4f9a1c";
        unsafe {
            std::env::set_var("AGENTBENCH_TOKEN", secret);
            std::env::set_var("AGENTBENCH_URL", secret);
        }
        let dir = tempfile::tempdir().unwrap();
        let (sub, _handle, logging) = subscriber(dir.path(), None).unwrap();
        tracing::subscriber::with_default(sub, || log_startup(dir.path()));
        drop(logging);
        let text = lines_of(dir.path());
        assert!(text.contains("startup agentbench app"), "{text}");
        assert!(!text.contains(secret), "{text}");
    }

    #[test]
    fn the_startup_block_names_version_platform_and_paths() {
        let lines = startup_lines(Path::new("/x/logs")).join("\n");
        for want in [env!("CARGO_PKG_VERSION"), std::env::consts::OS, "/x/logs", "data dir"] {
            assert!(lines.contains(want), "{want} in {lines}");
        }
    }
}
