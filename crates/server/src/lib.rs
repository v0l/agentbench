pub mod add_project;
pub mod admission;
pub mod approvals;
pub mod agent;
pub mod api;
pub mod attention;
pub mod autopilot;
pub mod checkin;
pub mod cli;
pub mod compact;
pub mod ctx;
#[cfg(test)]
mod ctx_fixture;
pub mod connect;
pub mod devices;
pub mod finish;
pub mod gatescope;
pub mod sccache;
pub mod gatepass;
pub mod ciplan;
pub mod mergegate;
mod merging;
#[cfg(test)]
mod merging_tests;
mod pendingmerge;
pub mod git;
pub mod gitfs;
pub mod fdlimit;
pub mod heap;
pub mod jobs;
pub mod github;
pub mod groom;
pub mod guards;
mod injection;
pub mod judge_diff;
pub mod judging;
#[cfg(all(test, unix))]
mod testing_stub;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod env_guard;
#[cfg(test)]
mod raw_rows_guard;
#[cfg(test)]
mod liveness;
#[cfg(test)]
mod spawn_budget;
#[cfg(test)]
mod lock_order;
pub mod attribution;
pub mod host;
pub mod iodev;
pub mod ledger;
pub mod local;
pub mod loadread;
pub mod osread;
pub mod maindirty;
pub mod memory;
pub mod models;
pub mod nodes;
pub mod nodeupdate;
pub mod node_deps;
pub mod node_git;
#[cfg(test)]
mod cluster_tests;
pub mod worker;
pub mod scope;
pub mod search;
pub mod link;
pub mod parking;
pub mod ownership;
pub mod placement;
pub mod placing;
pub mod gpu;
pub mod probe;
pub mod needs;
pub mod process;
pub mod projects;
pub mod quota;
pub mod pressure;
pub mod caps;
pub mod providers;
pub mod restart;
pub mod replies;
pub mod shell_setting;
pub mod runner;
pub mod seed;
pub mod store;
pub mod supervisor_log;
pub mod swarm;
pub mod branches;
pub mod disk;
pub mod target_dirs;
pub mod terminal;
pub mod tls;
pub mod titles;
pub mod tools;
pub mod tui;
pub mod web_search;
pub mod worktree_sweep;
pub mod work;
pub mod phases;
pub mod waits;
pub mod engine;
pub mod audio;

pub use agent_native::{fold, http};

use agent::{Agent, JsonCommand};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub listen: Option<SocketAddr>,
    #[serde(default)]
    pub web: Option<PathBuf>,
    #[serde(default)]
    pub model: agent::native::Model,
    #[serde(default)]
    pub title_model: titles::TitleModel,
    /// Language servers behind the `code_*` tools, and the errors put in front of the model.
    #[serde(default)]
    pub code: agent::code::Settings,
    #[serde(default, rename = "agent")]
    pub agents: Vec<JsonCommand>,
    #[serde(default)]
    pub prices: quota::Prices,
    #[serde(default)]
    pub speech: engine::Settings,
    #[serde(default)]
    pub web_search: agent_core::web::Settings,
    #[serde(default)]
    pub tls: TlsSettings,
}

#[derive(Debug, Deserialize)]
pub struct TlsSettings {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_plain: bool,
}

fn yes() -> bool {
    true
}

impl Default for TlsSettings {
    fn default() -> Self {
        TlsSettings { enabled: true, allow_plain: false }
    }
}

pub const DEFAULT_LISTEN: &str = "127.0.0.1:7420";

fn spawn_store_upkeep(store: store::Store) {
    tokio::spawn(async move {
        loop {
            let this = store.clone();
            let started = std::time::Instant::now();
            match tokio::task::spawn_blocking(move || jobs::timed("store upkeep", || this.upkeep(store::CHANGES_REPLAY_WINDOW_MS))).await {
                Ok(Ok(pruned)) => {
                    tracing::info!("store upkeep pruned {pruned} change rows in {:?}", started.elapsed())
                }
                Ok(Err(e)) => tracing::warn!("store upkeep failed: {}", e.0),
                Err(e) => tracing::warn!("store upkeep task failed: {e}"),
            }
            tokio::time::sleep(store::UPKEEP_EVERY).await;
        }
    });
}

pub fn local_url(listen: SocketAddr) -> String {
    match listen {
        SocketAddr::V4(a) if a.ip().is_unspecified() => format!("http://127.0.0.1:{}", a.port()),
        SocketAddr::V6(a) if a.ip().is_unspecified() => format!("http://[::1]:{}", a.port()),
        a => format!("http://{a}"),
    }
}

pub fn env_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("AGENTBENCH_{name}"))
}

/// Where the database, token and models live.
pub fn home() -> PathBuf {
    if let Some(dir) = env_var("HOME") {
        return PathBuf::from(dir);
    }
    home_in(&data_dir())
}

/// The user's data folder, where the home folder and the window's settings sit side by side.
pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn home_in(data: &Path) -> PathBuf {
    data.join("agentbench")
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn agents(&self) -> Vec<Box<dyn Agent>> {
        self.agents_with(agent::native::Shared::new(self.model.clone()))
    }

    pub fn agents_with(&self, model: agent::native::Shared) -> Vec<Box<dyn Agent>> {
        self.agents_with_titles(model, None)
    }

    /// The agents, with the native agent answering web page prompts using `titles`.
    pub fn agents_with_titles(
        &self,
        model: agent::native::Shared,
        titles: Option<titles::Titles>,
    ) -> Vec<Box<dyn Agent>> {
        self.agents_with_speech(model, titles, None)
    }

    /// The agents, with the native agent reading sound files through `ears` as well.
    pub fn agents_with_speech(
        &self,
        model: agent::native::Shared,
        titles: Option<titles::Titles>,
        ears: Option<Arc<dyn agent::native::Ears>>,
    ) -> Vec<Box<dyn Agent>> {
        let mut native = agent::Native::shared(model);
        native.reader = titles.map(|t| Arc::new(t) as Arc<dyn agent_core::web::Reader>);
        native.ears = ears;
        native.pace.prices = self.prices.clone();
        native.browsers = agent::browser::Browsers::saved_in(home());
        native.code =
            std::sync::Arc::new(agent::code::Code::new(agent::code::unconfined(self.code.clone())));
        let mut all: Vec<Box<dyn Agent>> = vec![Box::new(native)];
        all.extend(providers::cli_agents().into_iter().map(|a| Box::new(a) as Box<dyn Agent>));
        for extra in &self.agents {
            all.retain(|a| a.name() != extra.name);
            all.push(Box::new(extra.clone()));
        }
        all
    }
}

pub fn token(store: &store::Store) -> Result<String, store::StoreError> {
    if let Some(t) = store.setting("token")? {
        agent_native::secrets::guard(agent_native::secrets::Guarded::ServerToken, &t);
        return Ok(t);
    }
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| store::StoreError(e.to_string()))?;
    let t: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    store.set_setting("token", &t)?;
    agent_native::secrets::guard(agent_native::secrets::Guarded::ServerToken, &t);
    Ok(t)
}

pub async fn serve(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    listen: SocketAddr,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    serve_with(store, agents, listen, None, shutdown).await
}

pub fn saved_model(store: &store::Store, fallback: &agent::native::Model) -> agent::native::Model {
    store
        .setting("model")
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| fallback.clone())
}

/// The title model last saved from the window, else the one in `agentbench.toml`.
pub fn saved_title_model(
    store: &store::Store,
    fallback: &titles::TitleModel,
) -> titles::TitleModel {
    store
        .setting("title_model")
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| fallback.clone())
}

fn sweep_session_folders(store: &store::Store) {
    let Some(dir) = dirs::home_dir() else { return };
    let Ok(sessions) = store.sessions() else { return };
    if sessions.is_empty() {
        return;
    }
    agent_native::node_area::claim(&home().to_string_lossy());
    let keep = sessions.iter().map(|s| s.id.to_string()).collect();
    let test_store = env_var("HOME").is_some();
    std::thread::spawn(move || {
        let (proc, grace) = (Path::new("/proc"), agent_native::node_area::GRACE);
        let removed = if test_store {
            agent_native::node_area::sweep_tmp(&dir, proc, &keep, grace)
        } else {
            agent_native::node_area::sweep_with_proc(&dir, proc, &keep, grace)
        };
        tracing::info!("removed {removed} orphaned session folders");
    });
}

async fn bind(listen: SocketAddr) -> Result<tokio::net::TcpListener, String> {
    tokio::net::TcpListener::bind(listen).await.map_err(|e| format!("{listen}: {e}"))
}

pub async fn serve_config(
    store: store::Store,
    config: &Config,
    listen: SocketAddr,
    web: Option<PathBuf>,
    ownership: ownership::Ownership,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<bool, String> {
    if let Some(said) = seed::model_from(&store, &config.model, |n| std::env::var(n).ok()).map_err(|e| e.0)? {
        tracing::info!("{said}");
    }
    let model = agent::native::Shared::new(saved_model(&store, &config.model));
    web_search::configure(config.web_search.clone());
    let titles = titles::Titles::new(saved_title_model(&store, &config.title_model), model.clone());
    let audio = Audio::new(config.speech.clone(), home().join("models"), &speech_model(&store), home().join("speech-engine"));
    let agents = config.agents_with_speech(model.clone(), Some(titles.clone()), Some(audio.ears()));
    tls::refuse_plain(listen, config.tls.enabled, config.tls.allow_plain)?;
    let secure = if config.tls.enabled {
        let id = tls::ensure(&home(), listen)?;
        let notes = tls::health(&id, listen);
        for n in &notes {
            tracing::warn!("{n}");
        }
        let _ = store.set_setting("tls_notes", &notes.join("\n"));
        let _ = store.set_setting("tls_fingerprint", &id.fingerprint());
        Some((tls::acceptor(&id)?, config.tls.allow_plain))
    } else {
        let _ = store.set_setting("tls_notes", "");
        let _ = store.set_setting("tls_fingerprint", "");
        None
    };
    std::thread::spawn(agent_core::cap::lift_old_caps);
    if ownership.disabled().is_none() {
        sweep_session_folders(&store);
    }
    let settings = store.clone();
    sccache::start(move || autopilot::state(&settings).stuck_minutes).await;
    serve_inner(
        store,
        agents,
        Some(model),
        Some(titles),
        Some(audio),
        bind(listen).await?,
        secure,
        web,
        ownership,
        config.prices.clone(),
        agent_core::slicemem::root_dir(),
        agent_core::cap::owns_the_host(agent_core::cap::root_slice()),
        shutdown,
    )
    .await
}

#[derive(Clone)]
pub struct Audio {
    pub engines: engine::Engines,
}

impl Audio {
    pub fn new(settings: engine::Settings, models: PathBuf, default: &str, dir: PathBuf) -> Audio {
        Audio { engines: engine::Engines::new(settings, models, default, dir) }
    }

    pub fn ears(&self) -> Arc<dyn agent::native::Ears> {
        Arc::new(audio::Ears(self.engines.clone()))
    }
}

/// The model a speech request gets when it names none of ours: set it with
/// AGENTBENCH_SPEECH_MODEL, or it is the one saved, or Whisper large v3 turbo.
fn speech_model(store: &store::Store) -> String {
    env_var("SPEECH_MODEL")
        .and_then(|v| v.into_string().ok())
        .or_else(|| store.setting("speech_model").ok().flatten())
        .unwrap_or_else(|| "whisper-large-v3-turbo".into())
}

pub async fn serve_with(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    listen: SocketAddr,
    web: Option<PathBuf>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    serve_inner(store, agents, None, None, None, bind(listen).await?, None, web, Default::default(), Default::default(), None, false, shutdown).await.map(|_| ())
}

/// Serve with these agents, keeping downloaded models in `models` rather than the data folder:
/// what a test uses, so it never writes into the user's own.
pub async fn serve_agents(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    model: Option<agent::native::Shared>,
    listener: tokio::net::TcpListener,
    models: PathBuf,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    serve_agents_with(store, agents, model, listener, models.clone(), engine::Settings::default(), models.join("speech-engine"), shutdown).await
}

pub async fn serve_agents_secure(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    id: &tls::Identity,
    listener: tokio::net::TcpListener,
    models: PathBuf,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    serve_agents_tls(store, agents, id, false, listener, models, shutdown).await
}

pub async fn serve_agents_tls(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    id: &tls::Identity,
    allow_plain: bool,
    listener: tokio::net::TcpListener,
    models: PathBuf,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let audio = Audio::new(engine::Settings::default(), models.clone(), &speech_model(&store), models.join("speech-engine"));
    let secure = Some((tls::acceptor(id)?, allow_plain));
    serve_inner(store, agents, None, None, Some(audio), listener, secure, None, Default::default(), Default::default(), None, false, shutdown).await.map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub async fn serve_agents_with(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    model: Option<agent::native::Shared>,
    listener: tokio::net::TcpListener,
    models: PathBuf,
    speech: engine::Settings,
    engine_dir: PathBuf,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let audio = Audio::new(speech, models, &speech_model(&store), engine_dir);
    serve_inner(store, agents, model, None, Some(audio), listener, None, None, Default::default(), Default::default(), None, false, shutdown).await.map(|_| ())
}

#[allow(clippy::too_many_arguments)]
async fn serve_inner(
    store: store::Store,
    agents: Vec<Box<dyn Agent>>,
    model: Option<agent::native::Shared>,
    titles: Option<titles::Titles>,
    audio: Option<Audio>,
    listener: tokio::net::TcpListener,
    secure: Option<(tokio_rustls::TlsAcceptor, bool)>,
    web: Option<PathBuf>,
    ownership: ownership::Ownership,
    prices: quota::Prices,
    slice_dir: Option<PathBuf>,
    sweeps_host: bool,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<bool, String> {
    let listen = listener.local_addr().map_err(|e| e.to_string())?;
    crate::fdlimit::watch_descriptors();
    let stale = store.reset_running().map_err(|e| e.0)?;
    if let Some(why) = ownership.disabled() {
        tracing::warn!("{why}: no turn is resumed and no agent, autopilot or judge runs");
    } else if !stale.is_empty() {
        tracing::info!(
            "resuming {} sessions that were running when agentbench last stopped",
            stale.len()
        );
    }
    if let Some(dir) = dirs::home_dir() {
        // A home folder that is a project itself is left alone.
        let _ = projects::ensure_home(&store, &dir);
    }
    let _ = projects::ensure_supervisor(&store, &home().join("supervisor"));
    shell_setting::apply(&store);
    autopilot::migrate(&store).map_err(|e| e.0)?;
    let token = token(&store).map_err(|e| e.0)?;
    let Audio { engines } = audio.unwrap_or_else(|| {
        Audio::new(Default::default(), home().join("models"), &speech_model(&store), home().join("speech-engine"))
    });
    let mut runner = runner::Runner::new(store, agents);
    runner.prices = prices;
    runner.slice_dir = slice_dir;
    runner.sweeps_host = sweeps_host;
    runner.scratch_home = dirs::home_dir();
    agent_native::node_area::claim(&home().to_string_lossy());
    if let Some(why) = ownership.disabled() {
        runner.disable_agents(why);
    }
    let titles = titles.or_else(|| {
        model
            .clone()
            .map(|m| titles::Titles::new(saved_title_model(runner.store(), &Default::default()), m))
    });
    if let Some(titles) = titles {
        runner = runner.with_titles(titles);
    }
    *runner.base.lock().unwrap_or_else(|e| e.into_inner()) =
        runner::Base { url: local_url(listen), token: token.clone(), listen: Some(listen), tls: secure.is_some() };
    let api = api::Api { runner, token, engines, overview: Default::default(), home: dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")) };
    let owner = ownership.disabled().is_none();
    web_search::spawn_alerts(api.runner.store().clone());
    api.runner.resume(&stale);
    if owner {
        api.runner.deliver_backlog();
        if let Err(e) = parking::migrate(&api.runner) {
            tracing::warn!("could not strip the parking labels: {}", e.0);
        }
        autopilot::spawn(api.runner.clone());
        spawn_store_upkeep(api.runner.store().clone());
        api.runner.watch_nodes();
        if let Some(m) = api.runner.native_model() {
            quota::spawn_poll(api.runner.clone(), m);
        }
        github::spawn(api.runner.clone());
        github::review::spawn(api.runner.clone());
        process::spawn(api.runner.clone());
        fold_watch(api.runner.clone());
    }
    heap::spawn_trim();
    api::watch_worktrees(api.clone(), std::time::Duration::from_secs(15));
    tracing::info!("listening on {}://{}", if secure.is_some() { "https" } else { "http" }, listener.local_addr().map_err(|e| e.to_string())?);
    let runner = api.runner.clone();
    let _release = ReleaseTools(runner.clone());
    let mut app = api::router(api);
    if let Some(dir) = web.filter(|d| d.join("index.html").is_file()) {
        tracing::info!("serving the web app from {}", dir.display());
        app = app.fallback_service(tower_http::services::ServeDir::new(dir));
    }
    let (tell, told) = tokio::sync::watch::channel(false);
    let drain = restart::stopped(runner.clone(), shutdown);
    tokio::spawn(async move {
        drain.await;
        let _ = tell.send(true);
    });
    let mut quit = told.clone();
    let serving = async move {
        let shut = async move {
            let _ = quit.wait_for(|v| *v).await;
        };
        match secure {
            Some((acceptor, allow_plain)) => {
                let listener = tls::TlsListener::new(listener, acceptor, allow_plain).map_err(|e| e.to_string())?;
                axum::serve(listener, app).with_graceful_shutdown(shut).await.map_err(|e| e.to_string())
            }
            None => axum::serve(listener, app).with_graceful_shutdown(shut).await.map_err(|e| e.to_string()),
        }
    };
    let mut stopping = told;
    restart::serve_until(serving, async move {
        let _ = stopping.wait_for(|v| *v).await;
    })
    .await?;
    Ok(restart::relaunching(&runner))
}

struct ReleaseTools(runner::Runner);

impl Drop for ReleaseTools {
    fn drop(&mut self) {
        self.0.release_tools();
    }
}

fn fold_watch(runner: runner::Runner) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            runner.fold_idle(store::now());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_adds_and_overrides_agents() {
        let c: Config = toml::from_str(
            r#"
            listen = "0.0.0.0:9000"
            
            [[agent]]
            name = "aider"
            program = "aider"
            args = ["--json"]
            text = "/content"

            [[agent]]
            name = "codex"
            program = "/usr/local/bin/my-codex"
            text = "/msg"
            "#,
        )
        .unwrap();
        assert_eq!(c.listen, Some("0.0.0.0:9000".parse().unwrap()));
        let agents = c.agents();
        let names: Vec<_> = agents.iter().map(|a| a.name()).collect();
        assert_eq!(names, ["native", "claude", "aider", "codex"]);
    }

    #[test]
    fn the_token_is_made_once_and_kept() {
        let s = store::Store::memory().unwrap();
        let t = token(&s).unwrap();
        assert_eq!(t.len(), 48);
        assert_eq!(token(&s).unwrap(), t);
    }

    #[test]
    fn the_config_reads_from_toml_and_runs_servers_as_the_user() {
        let c: crate::Config = toml::from_str(
            "[code]\nrole = \"developer\"\ndiagnostics = false\n\n[[code.lsp]]\nname = \"zig\"\ncommand = \"zls\"\nextensions = [\"zig\"]\nmarkers = [\"build.zig\"]\n[code.lsp.ids]\nzon = \"zon\"\n",
        )
        .unwrap();
        assert_eq!(c.code.role, "developer");
        assert!(!c.code.diagnostics);
        assert_eq!(c.code.lsp[0].extensions, ["zig"]);
        assert_eq!(c.code.lsp[0].ids["zon"], "zon");
        let d: crate::Config = toml::from_str("").unwrap();
        assert!(d.code.diagnostics && d.code.role == "user" && d.code.lsp.is_empty());
        let open = agent_native::code::unconfined(d.code);
        assert!(!open.confine.sandboxed());
        assert!(open.configured_in.contains("agentbench.toml"));
    }
}
