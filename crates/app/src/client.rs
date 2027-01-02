use agentbench_core::{
    Comment, Id, IssuePatch, Message, NewComment, NewIssue, NewProject, NewSession, NewWorktree,
    Overview, ProjectPatch, SendMessage, SessionId,
};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, Sender, channel};
use web_time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub url: String,
    pub token: String,
    pub pin: String,
}

impl Server {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Server {
        Server { url: url.into(), token: token.into(), pin: String::new() }
    }

    pub fn pinned(mut self, pin: impl Into<String>) -> Server {
        self.pin = pin.into();
        self
    }

    pub fn base(&self) -> String {
        let url = self.url.trim().trim_end_matches('/');
        if url.starts_with("http://") || url.starts_with("https://") {
            url.to_string()
        } else {
            format!("http://{url}")
        }
    }
}

#[allow(clippy::large_enum_variant)]
pub enum Reply {
    Overview(Overview),
    IssueRows(Vec<agentbench_core::IssueList>),
    Started(agentbench_core::Session),
    StartFailed(Id, Option<Id>, String),
    Supervisor(agentbench_core::Session),
    Model(agentbench_core::ModelSettings),
    Title(agentbench_core::TitleSettings),
    SupervisorModel(String),
    ToolMediaSettings(agentbench_core::ToolMediaSettings),
    RestartSettings(agentbench_core::RestartSettings),
    ShellSettings(agentbench_core::ShellSettings),
    WebSearch(agentbench_core::WebSearchStatus),
    WebSearchTest(Result<agentbench_core::WebSearchTestResult, String>),
    /// Where the server runs its speech models. `None` when the server is too old to say.
    Audio(Option<agentbench_core::AudioStatus>),
    /// The voices the server reads aloud in, as (id, label). `None` when it cannot say.
    Voices(Option<Vec<(String, String)>>),
    /// The models the server reads speech with, as (id, label). `None` when it cannot say.
    SpeechModels(Option<Vec<(String, String)>>),
    TitleModels(Result<Vec<String>, String>),
    Models(Result<Vec<String>, String>),
    Onboarding(agentbench_core::Onboarding),
    Providers(Vec<agentbench_core::Provider>),
    ProviderTest(agentbench_core::ProviderKind, agentbench_core::ProviderCheck),
    ProviderModels(agentbench_core::ProviderKind, Result<Vec<String>, String>),
    ProviderHealth(Vec<agentbench_core::ProviderHealth>),
    LoginScreen(Option<agentbench_core::Screen>),
    AgentModels(String, Result<Vec<String>, String>),
    Changed(Id),
    Touched(Id, Vec<SessionId>),
    Issue(agentbench_core::Issue),
    IssuePage(IssuePageKey, Vec<agentbench_core::Issue>),
    Messages(SessionId, Vec<Message>),
    Older(SessionId, Vec<Message>, usize),
    Sent(SessionId, String, agentbench_core::SendAck),
    SendFailed(SessionId, String, String, bool),
    LoadFailed(SessionId, bool, String, bool),
    Interrupted(SessionId, Vec<String>, Vec<String>),
    Rewound(SessionId),
    RewindRefused(SessionId, String),
    Jobs(SessionId, Vec<agentbench_core::Job>),
    Screen(SessionId, agentbench_core::Screen),
    Comments(Id, Vec<Comment>),
    IssueWork(Id, agentbench_core::work::IssueWork),
    WorkSummary(Id, agentbench_core::work::WorkSummary),
    Notes(Id, Vec<agentbench_core::NoteHistory>),
    Prompts(Id, Vec<agentbench_core::prompts::Template>),
    Nodes(Vec<agentbench_core::nodes::Node>),
    Caps(Vec<agentbench_core::SessionMemory>),
    NodeDrained(agentbench_core::nodes::Node),
    NodeLink(agentbench_core::nodes::NodeLinkMade),
    VisionVersions(Id, Vec<agentbench_core::Vision>),
    GithubStatus(Id, agentbench_core::GithubStatus),
    Outbox(Id, agentbench_core::OutboxList),
    Pulls(Id, Vec<agentbench_core::PullRequest>),
    GithubSettings(Id, agentbench_core::GithubSettings),
    WebhookSecret(Id, agentbench_core::WebhookSecret),
    SupervisorLog(agentbench_core::LogQuery, agentbench_core::SupervisorLog),
    Approvals(Vec<agentbench_core::OpenApproval>),
    OpenMessages(SessionId, Vec<agentbench_core::OpenMessage>),
    Search(agentbench_core::SearchResults),
    Disk(agentbench_core::disk::DiskReport),
    Branches(agentbench_core::branches::BranchReport),
    Done(String),
    ApprovalGone(String),
    Failed(String),
    Offline(String),
    Reset,
}

pub struct Client {
    pub server: Server,
    http: reqwest::Client,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    wake: Arc<dyn Fn() + Send + Sync>,
    watch_wait: u64,
    overview_state: Arc<Mutex<(bool, bool)>>,
    overview_cache: Arc<Mutex<Option<Tagged>>>,
    waiting: Arc<Mutex<BTreeMap<u64, web_time::Instant>>>,
    started: u64,
    pub pending: usize,
    #[cfg(not(target_arch = "wasm32"))]
    writes: tokio::sync::mpsc::UnboundedSender<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
    #[cfg(not(target_arch = "wasm32"))]
    cancel: tokio::sync::watch::Sender<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    reads: Arc<tokio::sync::Semaphore>,
}

/// The long poll asks the server to hold for this long (the server's `wait` parameter). No client timer follows it: a dead peer is reported by TCP keepalive.
const WATCH_WAIT: u64 = 20;
const KEEPALIVE: Duration = Duration::from_secs(15);
pub const TOKEN_REFUSED: &str = "the server refused the token";

pub const REQUEST_KINDS_AT_ONCE: usize = 16;

fn request_counts_cell() -> &'static Mutex<BTreeMap<String, u64>> {
    static COUNTS: std::sync::OnceLock<Mutex<BTreeMap<String, u64>>> = std::sync::OnceLock::new();
    COUNTS.get_or_init(Default::default)
}

type Tagged = (Option<String>, Overview);

fn count_request(what: &str) {
    let shape: String = what
        .split('/')
        .map(|p| if p.chars().any(|c| c.is_ascii_digit()) { "N" } else { p })
        .collect::<Vec<_>>()
        .join("/");
    if let Ok(mut c) = request_counts_cell().lock() {
        *c.entry(shape).or_insert(0) += 1;
    }
}

pub fn request_counts() -> BTreeMap<String, u64> {
    request_counts_cell().lock().map(|c| c.clone()).unwrap_or_default()
}

async fn describe(r: reqwest::Response) -> String {
    #[derive(serde::Deserialize)]
    struct Err {
        error: String,
    }
    let status = r.status();
    match r.json::<Err>().await {
        Ok(e) => e.error,
        Err(_) => status.to_string(),
    }
}

pub(crate) fn error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if is_connect(e) {
        "connect"
    } else if e.is_decode() {
        "decode"
    } else if e.is_body() {
        "body"
    } else if e.is_request() {
        "request"
    } else {
        "other"
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_connect(e: &reqwest::Error) -> bool {
    e.is_connect()
}

#[cfg(target_arch = "wasm32")]
fn is_connect(_e: &reqwest::Error) -> bool {
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IssuePageKey {
    pub project: Option<Id>,
    pub state: agentbench_core::IssueState,
    pub slot: u32,
}

const CHANGES_PAGE: usize = 1000;

#[derive(serde::Deserialize)]
pub struct Changes {
    pub cursor: Id,
    #[serde(default)]
    pub changes: Vec<ChangeRow>,
}

#[derive(serde::Deserialize)]
pub struct ChangeRow {
    #[serde(default)]
    pub kind: String,
    #[serde(default, rename = "ref")]
    pub target: serde_json::Value,
}

impl Changes {
    pub fn reply(self) -> Reply {
        let light = !self.changes.is_empty()
            && self.changes.len() < CHANGES_PAGE
            && self.changes.iter().all(|c| agentbench_core::change_reaction(&c.kind) == agentbench_core::ChangeReaction::RefetchChats);
        if !light {
            return Reply::Changed(self.cursor);
        }
        let mut sessions: Vec<SessionId> = Vec::new();
        for c in self.changes.iter().filter(|c| c.kind == "message") {
            if let Some(id) = c.target.as_str().and_then(|s| s.parse().ok())
                && !sessions.contains(&id)
            {
                sessions.push(id);
            }
        }
        Reply::Touched(self.cursor, sessions)
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn read_body(mut r: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        match r.chunk().await {
            Err(e) => return Err(reason(&e)),
            Ok(None) => return Ok(out),
            Ok(Some(b)) => out.extend_from_slice(&b),
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn read_body(r: reqwest::Response) -> Result<Vec<u8>, String> {
    r.bytes().await.map(|b| b.to_vec()).map_err(|e| reason(&e))
}

pub(crate) fn failure_line(what: &str, kind: &str, text: &str) -> String {
    format!("agentbench request failed: {what} [{kind}] {text}")
}

pub(crate) fn reason(e: &reqwest::Error) -> String {
    let mut out = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn ordered_writes() -> tokio::sync::mpsc::UnboundedSender<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>();
    crate::spawn(async move {
        while let Some(task) = rx.recv().await {
            task.await;
        }
    });
    tx
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tls_config() -> rustls::ClientConfig {
    agentbench_core::pin::client_config(None)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn http(pin: &str) -> reqwest::Client {
    let tls = agentbench_core::pin::client_config(Some(pin));
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .tcp_keepalive(KEEPALIVE)
        .tcp_keepalive_interval(KEEPALIVE)
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(REQUEST_KINDS_AT_ONCE)
        .build()
        .expect("an http client")
}

#[cfg(target_arch = "wasm32")]
fn http(_pin: &str) -> reqwest::Client {
    reqwest::Client::new()
}

impl Client {
    pub fn new(server: Server, wake: impl Fn() + Send + Sync + 'static) -> Client {
        let (tx, rx) = channel();
        let http = http(&server.pin);
        Client {
            server,
            http,
            tx,
            rx,
            wake: Arc::new(wake),
            watch_wait: WATCH_WAIT,
            overview_state: Arc::default(),
            overview_cache: Arc::default(),
            waiting: Arc::default(),
            started: 0,
            pending: 0,
            #[cfg(not(target_arch = "wasm32"))]
            writes: ordered_writes(),
            #[cfg(not(target_arch = "wasm32"))]
            cancel: tokio::sync::watch::channel(0).0,
            #[cfg(not(target_arch = "wasm32"))]
            reads: Arc::new(tokio::sync::Semaphore::new(REQUEST_KINDS_AT_ONCE)),
        }
    }

    pub fn with_watch_wait(mut self, seconds: u64) -> Client {
        self.watch_wait = seconds;
        self
    }

    pub fn set_watch_wait(&mut self, seconds: u64) {
        self.watch_wait = seconds;
    }

    pub fn slow_after(&self) -> Duration {
        Duration::from_secs(self.watch_wait)
    }

    pub fn outstanding_for(&self) -> Option<Duration> {
        let waiting = self.waiting.lock().ok()?;
        waiting.values().map(|at| at.elapsed()).max()
    }

    pub fn poll(&mut self) -> Vec<Reply> {
        let replies: Vec<Reply> = self.rx.try_iter().collect();
        self.pending = self.pending.saturating_sub(replies.len());
        if replies.iter().any(|r| {
            matches!(r, Reply::Offline(e) | Reply::SendFailed(_, _, e, true) | Reply::LoadFailed(_, _, e, true) if e != TOKEN_REFUSED)
        }) {
            self.reset();
        }
        replies
    }

    pub fn reset(&mut self) {
        self.http = http(&self.server.pin);
        if let Ok(mut s) = self.overview_state.lock() {
            *s = (false, false);
        }
        if let Ok(mut c) = self.overview_cache.lock() {
            *c = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.cancel.send_modify(|n| *n += 1);
            self.pending = 0;
            if let Ok(mut w) = self.waiting.lock() {
                w.clear();
            }
        }
        let _ = self.tx.send(Reply::Reset);
        (self.wake)();
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> reqwest::RequestBuilder {
        let url = format!("{}{path}", self.server.base());
        let mut req = self
            .http
            .request(method, url)
            .header("Accept", "application/json")
            .header(agentbench_core::API_HEADER, agentbench_core::API_VERSION.to_string())
            .bearer_auth(self.server.token.trim());
        if let Some(body) = body {
            req = req.header("Content-Type", "application/json").body(body);
        }
        req
    }

    /// Send a request in the background; its reply arrives through [`Client::poll`].
    fn send<T: DeserializeOwned + 'static>(
        &mut self,
        req: reqwest::RequestBuilder,
        done: impl FnOnce(T) -> Reply + Send + 'static,
    ) {
        self.dispatch(req, move |res| match res {
            Err(r) => r,
            Ok(bytes) if bytes.is_empty() => match serde_json::from_slice::<T>(b"null") {
                Ok(v) => done(v),
                Err(_) => Reply::Done(String::new()),
            },
            Ok(bytes) => match serde_json::from_slice::<T>(&bytes) {
                Ok(v) => done(v),
                Err(e) => Reply::Failed(format!("unexpected reply: {e}")),
            },
        });
    }

    fn dispatch(
        &mut self,
        req: reqwest::RequestBuilder,
        finish: impl FnOnce(Result<Vec<u8>, Reply>) -> Reply + Send + 'static,
    ) {
        self.dispatch_tagged(req, |res, _| finish(res));
    }

    fn dispatch_tagged(
        &mut self,
        req: reqwest::RequestBuilder,
        finish: impl FnOnce(Result<Vec<u8>, Reply>, Option<String>) -> Reply + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        let built = req.try_clone().and_then(|r| r.build().ok());
        let method = built.as_ref().map(|r| r.method().clone());
        let slow_after = Duration::from_secs(self.watch_wait);
        let what = built.map(|r| format!("{} {}", r.method(), r.url().path())).unwrap_or_default();
        let ordered =
            method.as_ref().is_some_and(|m| matches!(*m, Method::PUT | Method::PATCH | Method::DELETE));
        let reading = method == Some(Method::GET);
        let long_poll = what.ends_with("/api/changes");
        #[cfg(not(target_arch = "wasm32"))]
        let gate = (reading && !long_poll).then(|| self.reads.clone());
        count_request(&what);
        self.started += 1;
        let ticket = self.started;
        let waiting = self.waiting.clone();
        if !long_poll && let Ok(mut w) = waiting.lock() {
            w.insert(ticket, web_time::Instant::now());
        }
        self.pending += 1;
        let task = async move {
            #[cfg(not(target_arch = "wasm32"))]
            let _permit = match &gate {
                Some(g) => g.acquire().await.ok(),
                None => None,
            };
            let started = web_time::Instant::now();
            let mut tag = None;
            let res = match req.send().await {
                Err(e) => {
                    let text = reason(&e);
                    log::info!("{}", failure_line(&what, error_kind(&e), &text));
                    Err(Reply::Offline(text))
                }
                Ok(r) if r.status() == 401 => {
                    log::info!("{}", failure_line(&what, "status 401", TOKEN_REFUSED));
                    Err(Reply::Offline(TOKEN_REFUSED.into()))
                }
                Ok(r) if reading && r.status() == 404 => Err(Reply::Done(String::new())),
                Ok(r) if reading && r.status() == 304 => Ok(Vec::new()),
                Ok(r) if !r.status().is_success() => Err(Reply::Failed(describe(r).await)),
                Ok(r) => {
                    tag = r.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
                    match read_body(r).await {
                        Ok(b) => Ok(b),
                        Err(text) => {
                            log::info!("{}", failure_line(&what, "body", &text));
                            Err(Reply::Offline(text))
                        }
                    }
                }
            };
            let waited = started.elapsed();
            if let Ok(mut w) = waiting.lock() {
                w.remove(&ticket);
            }
            if waited > slow_after && !long_poll {
                log::info!("agentbench slow reply: {what} waited {}s, connection alive: {}", waited.as_secs(), res.is_ok());
            }
            let _ = tx.send(finish(res, tag));
            wake();
        };
        self.run(task, ordered, reading);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn run(&self, task: impl std::future::Future<Output = ()> + Send + 'static, ordered: bool, cancellable: bool) {
        if ordered {
            let _ = self.writes.send(Box::pin(task));
        } else if !cancellable {
            crate::spawn(task);
        } else {
            let mut cancelled = self.cancel.subscribe();
            crate::spawn(async move {
                tokio::select! {
                    _ = task => {}
                    _ = cancelled.changed() => {}
                }
            });
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn run(&self, task: impl std::future::Future<Output = ()> + 'static, _ordered: bool, _cancellable: bool) {
        crate::spawn(task);
    }

    fn json<B: Serialize>(body: &B) -> Option<Vec<u8>> {
        serde_json::to_vec(body).ok()
    }

    pub fn overview(&mut self) {
        {
            let Ok(mut s) = self.overview_state.lock() else { return };
            if s.0 {
                s.1 = true;
                return;
            }
            s.0 = true;
        }
        let state = self.overview_state.clone();
        let path = agentbench_core::overview_list_path();
        let mut req = self.request(Method::GET, &path, None);
        let cached = self
            .overview_cache
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .filter(|(_, o)| o.api_version >= agentbench_core::API_CONDITIONAL_GET);
        if let Some((Some(tag), _)) = &cached {
            req = req.header("If-None-Match", tag);
        }
        let cache = self.overview_cache.clone();
        self.dispatch_tagged(req, move |res, tag| {
            let reply = match res {
                Err(r) => r,
                Ok(bytes) if bytes.is_empty() => match cached {
                    Some((_, o)) => Reply::Overview(o),
                    None => Reply::Failed("unexpected empty overview".into()),
                },
                Ok(bytes) => match serde_json::from_slice::<Overview>(&bytes) {
                    Ok(v) => {
                        if let Ok(mut c) = cache.lock() {
                            *c = Some((tag, v.clone()));
                        }
                        Reply::Overview(v)
                    }
                    Err(e) => Reply::Failed(format!("unexpected reply: {e}")),
                },
            };
            if let Ok(mut s) = state.lock() {
                s.0 = false;
            }
            reply
        });
    }

    pub fn overview_again(&mut self) {
        let again = self.overview_state.lock().map(|mut s| std::mem::take(&mut s.1)).unwrap_or(false);
        if again {
            self.overview();
        }
    }

    pub fn issue(&mut self, id: Id) {
        let req = self.request(Method::GET, &format!("/api/issues/{id}"), None);
        self.send(req, Reply::Issue);
    }

    pub fn issue_rows(&mut self, project: Id, state: Option<agentbench_core::IssueState>) {
        let path = agentbench_core::issue_rows_path(Some(project), state, None, agentbench_core::DONE_PAGE);
        let req = self.request(Method::GET, &path, None);
        self.send(req, Reply::IssueRows);
    }

    pub fn issue_page(&mut self, key: IssuePageKey, cursor: Option<Id>) {
        let path = agentbench_core::issue_page_path(key.project, key.state, cursor, agentbench_core::DONE_PAGE);
        let req = self.request(Method::GET, &path, None);
        self.send(req, move |list| Reply::IssuePage(key, list));
    }

    pub fn watch(&mut self, since: Id) {
        let wait = self.watch_wait;
        let req = self
            .request(Method::GET, &format!("/api/changes?since={since}&wait={wait}"), None);
        self.send(req, |c: Changes| c.reply());
    }

    pub fn messages(&mut self, session: SessionId, after: Id, limit: usize) {
        let req = self.request(
            Method::GET,
            &format!("/api/sessions/{session}/messages?after={after}&limit={limit}"),
            None,
        );
        self.load(req, session, false, move |m| Reply::Messages(session, m));
    }

    pub fn older_messages(&mut self, session: SessionId, before: Id, limit: usize) {
        let req = self.request(
            Method::GET,
            &format!("/api/sessions/{session}/messages?before={before}&limit={limit}"),
            None,
        );
        self.load(req, session, true, move |m| Reply::Older(session, m, limit));
    }

    fn load(
        &mut self,
        req: reqwest::RequestBuilder,
        session: SessionId,
        older: bool,
        done: impl FnOnce(Vec<Message>) -> Reply + Send + 'static,
    ) {
        self.dispatch(req, move |res| match res {
            Err(Reply::Offline(e)) => Reply::LoadFailed(session, older, e, true),
            Err(Reply::Failed(e)) => Reply::LoadFailed(session, older, e, false),
            Err(Reply::Done(_)) => done(Vec::new()),
            Err(other) => other,
            Ok(bytes) => match serde_json::from_slice::<Vec<Message>>(&bytes) {
                Ok(rows) => done(rows),
                Err(e) => Reply::LoadFailed(session, older, format!("unexpected reply: {e}"), false),
            },
        });
    }

    pub fn submit(&mut self, session: SessionId, body: &SendMessage) {
        let client_id = body.client_id.clone().unwrap_or_default();
        let req = self.request(Method::POST, &format!("/api/sessions/{session}/messages"), Self::json(body));
        self.dispatch(req, move |res| match res {
            Ok(body) => Reply::Sent(session, client_id, serde_json::from_slice(&body).unwrap_or_default()),
            Err(Reply::Offline(e)) => Reply::SendFailed(session, client_id, e, true),
            Err(Reply::Failed(e)) => Reply::SendFailed(session, client_id, e, false),
            Err(other) => other,
        });
    }

    pub fn discard_message(&mut self, session: SessionId, client_id: &str) {
        let path = format!("/api/sessions/{session}/messages/{client_id}");
        let req = self.request(Method::DELETE, &path, None);
        self.dispatch(req, |res| match res {
            Err(Reply::Failed(e)) if !e.contains(agentbench_core::ALREADY_READ) => Reply::Done("message discarded".into()),
            Err(other) => other,
            Ok(_) => Reply::Done("message discarded".into()),
        });
    }

    pub fn comments(&mut self, issue: Id) {
        let req = self.request(Method::GET, &format!("/api/issues/{issue}/comments"), None);
        self.send(req, move |c| Reply::Comments(issue, c));
    }

    pub fn issue_work(&mut self, issue: Id) {
        let req = self.request(Method::GET, &format!("/api/issues/{issue}/work"), None);
        self.send(req, move |w| Reply::IssueWork(issue, w));
    }

    pub fn work_summary(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/work/summary?project={project}&by=label"), None);
        self.send(req, move |s| Reply::WorkSummary(project, s));
    }

    fn act<B: Serialize>(&mut self, method: Method, path: &str, body: Option<&B>, said: &str) {
        let said = said.to_string();
        let req = self.request(method, path, body.and_then(Self::json));
        self.send(req, move |_: serde_json::Value| Reply::Done(said));
    }

    pub fn add_project(&mut self, new: &NewProject) {
        self.act(Method::POST, "/api/projects", Some(new), "project added");
    }

    pub fn remove_project(&mut self, id: Id) {
        self.act::<()>(Method::DELETE, &format!("/api/projects/{id}"), None, "project removed");
    }

    pub fn update_project(&mut self, id: Id, patch: &ProjectPatch) {
        self.act(Method::PATCH, &format!("/api/projects/{id}"), Some(patch), "");
    }

    pub fn notes(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/projects/{project}/notes"), None);
        self.send(req, move |n| Reply::Notes(project, n));
    }

    pub fn caps(&mut self) {
        let req = self.request(Method::GET, "/api/caps", None);
        self.send(req, Reply::Caps);
    }

    pub fn nodes(&mut self) {
        let req = self.request(Method::GET, "/api/nodes", None);
        self.send(req, Reply::Nodes);
    }

    pub fn drain_node(&mut self, id: Id) {
        let req = self.request(Method::POST, &format!("/api/nodes/{id}/drain"), None);
        self.send(req, Reply::NodeDrained);
    }

    pub fn forget_node(&mut self, id: Id) {
        self.act::<()>(Method::POST, &format!("/api/nodes/{id}/forget"), None, "node forgotten");
    }

    pub fn node_link(&mut self, name: Option<String>) {
        let body = agentbench_core::nodes::NewNodeLink { name, url: None };
        let req = self.request(Method::POST, "/api/nodes/link", Self::json(&body));
        self.send(req, Reply::NodeLink);
    }

    pub fn prompts(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/projects/{project}/prompts"), None);
        self.send(req, move |p| Reply::Prompts(project, p));
    }

    pub fn restore_note(&mut self, project: Id, version: Id) {
        let body = Self::json(&serde_json::json!({ "version": version }));
        let req = self.request(
            Method::POST,
            &format!("/api/projects/{project}/notes/restore"),
            body,
        );
        self.send(req, move |_: serde_json::Value| Reply::Done("note restored".into()));
        self.notes(project);
    }

    pub fn compact_notes(&mut self, project: Id) {
        let body = Self::json(&serde_json::json!({ "scope": "project", "project": project }));
        let req = self.request(Method::POST, "/api/memory/compact", body);
        self.send(req, move |done: agentbench_core::MemoryCompaction| Reply::Done(done.summary()));
        self.notes(project);
    }

    pub fn vision_versions(&mut self, project: Id) {
        let req =
            self.request(Method::GET, &format!("/api/projects/{project}/vision/versions"), None);
        self.send(req, move |v| Reply::VisionVersions(project, v));
    }

    pub fn put_vision(&mut self, project: Id, body: &agentbench_core::VisionBody) {
        self.act(Method::PUT, &format!("/api/projects/{project}/vision"), Some(body), "vision saved");
    }

    pub fn restore_vision(&mut self, project: Id, version: Id) {
        let body = Self::json(&serde_json::json!({ "version": version }));
        let req = self.request(
            Method::POST,
            &format!("/api/projects/{project}/vision/restore"),
            body,
        );
        self.send(req, move |_: serde_json::Value| Reply::Done("vision restored".into()));
    }

    pub fn sync_project(&mut self, id: Id) {
        self.act::<()>(Method::POST, &format!("/api/projects/{id}/sync"), None, "");
    }

    pub fn resume_project(&mut self, id: Id) {
        self.act::<()>(Method::POST, &format!("/api/projects/{id}/resume"), None, "project resumed");
    }

    pub fn github_status(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/projects/{project}/github"), None);
        self.send(req, move |s| Reply::GithubStatus(project, s));
    }

    pub fn github_sync(&mut self, project: Id) {
        let req = self.request(Method::POST, &format!("/api/projects/{project}/github/sync"), None);
        self.send(req, move |s| Reply::GithubStatus(project, s));
    }

    pub fn search(&mut self, query: &str, project: Option<Id>) {
        let req = self.request(Method::GET, &agentbench_core::view::search_path(query, project), None);
        self.send(req, Reply::Search);
    }

    pub fn approvals(&mut self) {
        let req = self.request(Method::GET, "/api/approvals", None);
        self.send(req, Reply::Approvals);
    }

    pub fn supervisor_log(&mut self, query: &agentbench_core::LogQuery) {
        let q = query.clone();
        let req = self.request(Method::GET, &format!("/api/supervisor/log?{}", q.to_query()), None);
        self.send(req, move |log: agentbench_core::SupervisorLog| Reply::SupervisorLog(q, log));
    }

    pub fn outbox(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/outbox?project={project}"), None);
        self.send(req, move |mut list: agentbench_core::OutboxList| {
            list.items.retain(|i| i.project_id == project);
            Reply::Outbox(project, list)
        });
    }

    pub fn outbox_approve(&mut self, id: Id, text: Option<&str>) {
        let body = serde_json::json!({ "text": text });
        self.act(Method::POST, &format!("/api/outbox/{id}/approve"), Some(&body), "approved");
    }

    pub fn outbox_reject(&mut self, id: Id) {
        self.act::<()>(Method::POST, &format!("/api/outbox/{id}/reject"), None, "rejected");
    }

    pub fn outbox_approve_all(&mut self, project: Id) {
        self.act::<()>(Method::POST, &format!("/api/projects/{project}/outbox/approve-all"), None, "approved all");
    }

    pub fn github_pause(&mut self, paused: bool) {
        let body = serde_json::json!({ "paused": paused });
        self.act(Method::POST, "/api/github/pause", Some(&body), if paused { "posting paused" } else { "posting resumed" });
    }

    pub fn pulls(&mut self, project: Id) {
        let req = self.request(Method::GET, &format!("/api/projects/{project}/pulls"), None);
        self.send(req, move |p| Reply::Pulls(project, p));
    }

    pub fn pull_review(&mut self, project: Id, number: i64) {
        self.act::<()>(Method::POST, &format!("/api/projects/{project}/pulls/{number}/review"), None, "review asked");
    }

    pub fn pull_merge(&mut self, project: Id, number: i64) {
        let req = self
            .request(Method::POST, &format!("/api/projects/{project}/pulls/{number}/merge"), None);
        self.send(req, move |_: serde_json::Value| Reply::Done(format!("merged #{number}")));
    }

    pub fn github_settings(&mut self, project: Id) {
        let req = self.request(Method::GET, "/api/settings/github", None);
        self.send(req, move |s| Reply::GithubSettings(project, s));
    }

    pub fn set_github_settings(&mut self, project: Id, s: &agentbench_core::GithubSettings) {
        let req = self.request(Method::PUT, "/api/settings/github", Self::json(s));
        self.send(req, move |s| Reply::GithubSettings(project, s));
    }

    pub fn webhook_secret(&mut self, project: Id) {
        let req = self.request(Method::POST, &format!("/api/projects/{project}/github/webhook"), None);
        self.send(req, move |s| Reply::WebhookSecret(project, s));
    }

    pub fn webhook_create(&mut self, project: Id) {
        let req = self
            .request(Method::POST, &format!("/api/projects/{project}/github/webhook/create"), None);
        self.send(req, |_: serde_json::Value| Reply::Done("webhook set up on GitHub".into()));
    }

    pub fn add_worktree(&mut self, project: Id, new: &NewWorktree) {
        self.act(
            Method::POST,
            &format!("/api/projects/{project}/worktrees"),
            Some(new),
            "worktree made",
        );
    }

    pub fn remove_worktree(&mut self, id: Id, force: bool) {
        self.act::<()>(
            Method::DELETE,
            &format!("/api/worktrees/{id}?force={force}"),
            None,
            "worktree removed",
        );
    }

    pub fn add_issue(&mut self, new: &NewIssue) {
        self.act(Method::POST, "/api/issues", Some(new), "issue filed");
    }

    pub fn update_issue(&mut self, id: Id, patch: &IssuePatch) {
        self.act(Method::PATCH, &format!("/api/issues/{id}"), Some(patch), "");
    }

    pub fn delete_issue(&mut self, id: Id) {
        self.act::<()>(Method::DELETE, &format!("/api/issues/{id}"), None, "issue deleted");
    }

    pub fn add_comment(&mut self, issue: Id, new: &NewComment) {
        self.act(Method::POST, &format!("/api/issues/{issue}/comments"), Some(new), "");
    }

    pub fn start_issue(&mut self, issue: Id, new: &NewSession) {
        let req =
            self.request(Method::POST, &format!("/api/issues/{issue}/start"), Self::json(new));
        self.send_start(req, new.project_id, Some(issue));
    }

    pub fn add_session(&mut self, new: &NewSession) {
        let req = self.request(Method::POST, "/api/sessions", Self::json(new));
        self.send_start(req, new.project_id, None);
    }

    fn send_start(&mut self, req: reqwest::RequestBuilder, project: Id, issue: Option<Id>) {
        self.dispatch(req, move |res| match res {
            Err(Reply::Failed(e)) => Reply::StartFailed(project, issue, e),
            Err(r) => r,
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(s) => Reply::Started(s),
                Err(e) => Reply::StartFailed(project, issue, format!("unexpected reply: {e}")),
            },
        });
    }

    pub fn open_supervisor(&mut self, agent: &str) {
        let body = serde_json::json!({ "agent": agent });
        let req = self.request(Method::POST, "/api/supervisor", Self::json(&body));
        self.send(req, Reply::Supervisor);
    }

    pub fn autopilot(&mut self, patch: &agentbench_core::AutopilotPatch) {
        self.act(Method::PATCH, "/api/autopilot", Some(patch), "");
    }

    pub fn card_decide(&mut self, id: Id, accept: bool) {
        let verb = if accept { "accept" } else { "reject" };
        self.act::<()>(Method::POST, &format!("/api/triage/{id}/{verb}"), None, "");
    }

    pub fn github_decide(&mut self, issue: Id, work: bool) {
        self.act(Method::POST, &format!("/api/github/issues/{issue}"), Some(&serde_json::json!({ "work": work })), "");
    }

    pub fn send_message(&mut self, session: SessionId, text: &str) {
        self.send_with(session, text, Vec::new());
    }

    pub fn send_with(
        &mut self,
        session: SessionId,
        text: &str,
        attachments: Vec<agentbench_core::Upload>,
    ) {
        self.send_composed(session, text, attachments, false);
    }

    pub fn send_composed(
        &mut self,
        session: SessionId,
        text: &str,
        attachments: Vec<agentbench_core::Upload>,
        voice: bool,
    ) {
        let body = SendMessage { text: text.to_string(), attachments, voice, reply_to: None, client_id: None };
        self.act(Method::POST, &format!("/api/sessions/{session}/messages"), Some(&body), "");
    }

    pub fn send_reply(
        &mut self,
        session: SessionId,
        text: &str,
        attachments: Vec<agentbench_core::Upload>,
        voice: bool,
        reply_to: Id,
    ) {
        let body = SendMessage { text: text.to_string(), attachments, voice, reply_to: Some(reply_to), client_id: None };
        self.act(Method::POST, &format!("/api/sessions/{session}/messages"), Some(&body), "");
    }

    pub fn open_messages(&mut self, session: SessionId) {
        let req = self.request(Method::GET, &format!("/api/sessions/{session}/open-messages"), None);
        self.send(req, move |m| Reply::OpenMessages(session, m));
    }

    pub fn close_message(&mut self, session: SessionId, message: Id) {
        self.act::<()>(Method::POST, &format!("/api/sessions/{session}/messages/{message}/close"), None, "");
    }

    pub fn send_spoken(&mut self, session: SessionId, text: &str) {
        let body = SendMessage { text: text.to_string(), attachments: Vec::new(), voice: true, reply_to: None, client_id: None };
        self.act(Method::POST, &format!("/api/sessions/{session}/messages"), Some(&body), "");
    }

    pub fn decide_approval(&mut self, id: &str, choice: usize, reason: &str) {
        let body = agentbench_core::Decide { choice, reason: reason.to_string() };
        let req = self.request(Method::POST, &format!("/api/approvals/{id}"), Self::json(&body));
        let id = id.to_string();
        self.dispatch(req, move |res| match res {
            Ok(_) => Reply::Done(String::new()),
            Err(Reply::Failed(e)) if e.contains("no longer open") => Reply::ApprovalGone(id),
            Err(other) => other,
        });
    }

    pub fn answer(&mut self, session: SessionId, question: &str, answers: &[String]) {
        let body = agentbench_core::Answer {
            question: question.to_string(),
            answer: answers.join(", "),
            answers: answers.to_vec(),
        };
        self.act(Method::POST, &format!("/api/sessions/{session}/answer"), Some(&body), "");
    }

    pub fn model(&mut self) {
        let req = self.request(Method::GET, "/api/settings/model", None);
        self.send(req, Reply::Model);
    }

    pub fn set_model(&mut self, m: &agentbench_core::ModelSettings) {
        let req = self.request(Method::PUT, "/api/settings/model", Self::json(m));
        self.send(req, Reply::Model);
    }

    /// Ask the server where its speech models run. A server too old to have the endpoint gets
    /// `Audio(None)` back rather than an error in the status bar.
    pub fn audio_status(&mut self) {
        let req = self.request(Method::GET, "/v1/audio/status", None);
        self.dispatch(req, |res| match res {
            Ok(bytes) => Reply::Audio(serde_json::from_slice(&bytes).ok()),
            Err(_) => Reply::Audio(None),
        });
    }

    /// Ask the server which models it reads speech with. Each label carries its size, and says
    /// when the server has it already.
    pub fn speech_models(&mut self) {
        let req = self.request(Method::GET, "/v1/audio/models", None);
        self.dispatch(req, |res| {
            let list = res
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| {
                    v["data"].as_array().map(|a| {
                        a.iter()
                            .filter_map(|m| {
                                let id = m["id"].as_str()?.to_string();
                                let mut label = m["label"].as_str().unwrap_or(&id).to_string();
                                if let Some(mb) = m["size_mb"].as_u64() {
                                    label.push_str(&format!(", {mb} MB"));
                                }
                                if m["installed"].as_bool() == Some(true) {
                                    label.push_str(", on the server");
                                }
                                Some((id, label))
                            })
                            .collect()
                    })
                });
            Reply::SpeechModels(list)
        });
    }

    /// Ask the server which voices it reads aloud in.
    pub fn voices(&mut self) {
        let req = self.request(Method::GET, "/v1/audio/voices", None);
        self.dispatch(req, |res| {
            let list = res
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| {
                    v["voices"].as_array().map(|a| {
                        a.iter()
                            .filter_map(|v| {
                                Some((
                                    v["id"].as_str()?.to_string(),
                                    v["label"].as_str()?.to_string(),
                                ))
                            })
                            .collect()
                    })
                });
            Reply::Voices(list)
        });
    }

    pub fn supervisor_model(&mut self) {
        let req = self.request(Method::GET, "/api/settings/supervisor-model", None);
        self.dispatch(req, |res| {
            let model = res
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v["model"].as_str().map(str::to_string));
            Reply::SupervisorModel(model.unwrap_or_default())
        });
    }

    pub fn set_supervisor_model(&mut self, model: &str) {
        let body = serde_json::json!({ "model": model });
        self.act(Method::PUT, "/api/settings/supervisor-model", Some(&body), "");
    }

    pub fn restart_settings(&mut self) {
        let req = self.request(Method::GET, "/api/settings/restart", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(r) => Reply::RestartSettings(r),
            None => Reply::Done(String::new()),
        });
    }

    pub fn set_restart_settings(&mut self, s: &agentbench_core::RestartSettings) {
        let req = self.request(Method::PUT, "/api/settings/restart", Self::json(s));
        self.send(req, Reply::RestartSettings);
    }

    pub fn tool_media_settings(&mut self) {
        let req = self.request(Method::GET, "/api/settings/tool-media", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(r) => Reply::ToolMediaSettings(r),
            None => Reply::Done(String::new()),
        });
    }

    pub fn set_tool_media_settings(&mut self, s: &agentbench_core::ToolMediaSettings) {
        let req = self.request(Method::PUT, "/api/settings/tool-media", Self::json(s));
        self.send(req, Reply::ToolMediaSettings);
    }

    pub fn shell_settings(&mut self) {
        let req = self.request(Method::GET, "/api/settings/shell", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(r) => Reply::ShellSettings(r),
            None => Reply::Done(String::new()),
        });
    }

    pub fn set_shell_settings(&mut self, s: &agentbench_core::ShellSettings) {
        let req = self.request(Method::PUT, "/api/settings/shell", Self::json(s));
        self.send(req, Reply::ShellSettings);
    }

    pub fn disk(&mut self) {
        let req = self.request(Method::GET, "/api/disk", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(r) => Reply::Disk(r),
            None => Reply::Done(String::new()),
        });
    }

    pub fn branches(&mut self) {
        let req = self.request(Method::GET, "/api/branches", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(r) => Reply::Branches(r),
            None => Reply::Done(String::new()),
        });
    }

    pub fn disk_sweep(&mut self) {
        let body = agentbench_core::disk::DiskSweepRequest { dry_run: false, pressure: false };
        let req = self.request(Method::POST, "/api/disk/sweep", Self::json(&body));
        self.dispatch(req, |res| match res {
            Ok(b) => match serde_json::from_slice::<agentbench_core::disk::DiskSweep>(&b) {
                Ok(s) => Reply::Done(format!("freed {} in {} build dirs", agentbench_core::disk::gb_text(s.freed), s.removed.len())),
                Err(e) => Reply::Failed(e.to_string()),
            },
            Err(r) => r,
        });
    }

    pub fn web_search(&mut self) {
        let req = self.request(Method::GET, "/api/web-search", None);
        self.dispatch(req, |res| match res.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(s) => Reply::WebSearch(s),
            None => Reply::Done(String::new()),
        });
    }

    pub fn test_web_search(&mut self, queries: Vec<String>) {
        let body = agentbench_core::WebSearchTest { queries };
        let req = self
            .request(Method::POST, "/api/web-search/test", Self::json(&body));
        self.dispatch(req, |res| match res {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(r) => Reply::WebSearchTest(Ok(r)),
                Err(e) => Reply::WebSearchTest(Err(e.to_string())),
            },
            Err(Reply::Failed(e) | Reply::Offline(e)) => Reply::WebSearchTest(Err(e)),
            Err(_) => Reply::WebSearchTest(Err("the server did not answer".into())),
        });
    }

    pub fn restart_server(&mut self, drain_secs: u64) {
        let body = agentbench_core::RestartRequest { drain_secs: Some(drain_secs), session: None };
        let req = self
            .request(Method::POST, "/api/server/restart", Self::json(&body));
        self.send(req, |r: agentbench_core::Restarted| Reply::Done(format!("restarting the server: {}", r.summary())));
    }

    pub fn title(&mut self) {
        let req = self.request(Method::GET, "/api/settings/title", None);
        self.send(req, Reply::Title);
    }

    pub fn set_title(&mut self, t: &agentbench_core::TitleSettings) {
        let req = self.request(Method::PUT, "/api/settings/title", Self::json(t));
        self.send(req, Reply::Title);
    }

    pub fn title_models(&mut self, t: &agentbench_core::TitleSettings) {
        let req = self.request(Method::POST, "/api/settings/title/models", Self::json(t));
        self.fetch_models(req, Reply::TitleModels);
    }

    pub fn models(&mut self, m: &agentbench_core::ModelSettings) {
        let req = self.request(Method::POST, "/api/settings/models", Self::json(m));
        self.fetch_models(req, Reply::Models);
    }

    pub fn onboarding(&mut self) {
        let req = self.request(Method::GET, "/api/onboarding", None);
        self.send(req, Reply::Onboarding);
    }

    pub fn set_onboarding(&mut self, status: &str, step: Option<&str>) {
        let patch = agentbench_core::OnboardingPatch {
            status: Some(status.to_string()),
            step: step.map(str::to_string),
        };
        self.act(Method::PATCH, "/api/onboarding", Some(&patch), "");
    }

    pub fn put_providers(&mut self, list: &[agentbench_core::Provider]) {
        let req = self.request(Method::PUT, "/api/onboarding/providers", Self::json(&list));
        self.send(req, Reply::Providers);
    }

    pub fn test_provider(&mut self, p: &agentbench_core::Provider) {
        let kind = p.kind;
        let req = self
            .request(Method::POST, "/api/onboarding/test", Self::json(p));
        self.dispatch(req, move |res| {
            let check = match res {
                Err(Reply::Failed(e) | Reply::Offline(e)) => {
                    agentbench_core::ProviderCheck { ok: false, message: e }
                }
                Err(_) => agentbench_core::ProviderCheck { ok: false, message: "no reply".into() },
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                    agentbench_core::ProviderCheck { ok: false, message: e.to_string() }
                }),
            };
            Reply::ProviderTest(kind, check)
        });
    }

    pub fn provider_models(&mut self, p: &agentbench_core::Provider) {
        let kind = p.kind;
        let req = self.request(Method::POST, "/api/onboarding/models", Self::json(p));
        self.fetch_models(req, move |list| Reply::ProviderModels(kind, list));
    }

    pub fn provider_health(&mut self) {
        let req = self
            .request(Method::GET, "/api/onboarding/health", None);
        self.dispatch(req, |res| match res {
            Ok(bytes) => Reply::ProviderHealth(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(_) => Reply::ProviderHealth(Vec::new()),
        });
    }

    pub fn login_start(&mut self, cli: &str) {
        let start = agentbench_core::LoginStart { cli: cli.to_string() };
        self.act(Method::POST, "/api/onboarding/login", Some(&start), "");
    }

    pub fn login_screen(&mut self) {
        let req = self.request(Method::GET, "/api/onboarding/login/screen", None);
        self.dispatch(req, |res| match res {
            Ok(bytes) => Reply::LoginScreen(serde_json::from_slice(&bytes).ok()),
            Err(_) => Reply::LoginScreen(None),
        });
    }

    pub fn login_send(&mut self, data: &str, rows: u16, cols: u16) {
        let input = agentbench_core::TerminalInput { data: data.to_string(), rows, cols };
        self.act(Method::POST, "/api/onboarding/login/screen", Some(&input), "");
    }

    pub fn login_close(&mut self) {
        self.act::<()>(Method::DELETE, "/api/onboarding/login/screen", None, "");
    }

    pub fn agent_models(&mut self, agent: &str) {
        let req = self.request(Method::GET, &format!("/api/agents/{agent}/models"), None);
        let name = agent.to_string();
        self.fetch_models(req, move |list| Reply::AgentModels(name.clone(), list));
    }

    fn fetch_models(
        &mut self,
        req: reqwest::RequestBuilder,
        reply: impl Fn(Result<Vec<String>, String>) -> Reply + Send + 'static,
    ) {
        self.dispatch(req, move |res| {
            let list = match res {
                Err(Reply::Failed(e) | Reply::Offline(e)) => Err(e),
                Err(_) => Err("no reply".to_string()),
                Ok(bytes) => {
                    serde_json::from_slice::<Vec<String>>(&bytes).map_err(|e| e.to_string())
                }
            };
            reply(list)
        });
    }

    /// Fetch an attachment's bytes and hand them to `done` off the UI thread.
    pub fn attachment(
        &self,
        session: SessionId,
        id: Id,
        done: impl FnOnce(Option<Vec<u8>>) + Send + 'static,
    ) {
        let req = self
            .request(Method::GET, &format!("/api/sessions/{session}/attachments/{id}"), None)
            .header("Accept", "*/*");
        let wake = self.wake.clone();
        crate::spawn(async move {
            let bytes = match req.send().await {
                Ok(r) if r.status().is_success() => r.bytes().await.ok().map(|b| b.to_vec()),
                _ => None,
            };
            done(bytes);
            wake();
        });
    }

    pub fn project_icon(&self, project: Id, done: impl FnOnce(Option<Vec<u8>>) + Send + 'static) {
        let req = self
            .request(Method::GET, &format!("/api/projects/{project}/icon"), None)
            .header("Accept", "*/*");
        let wake = self.wake.clone();
        crate::spawn(async move {
            let bytes = match req.send().await {
                Ok(r) if r.status().is_success() => r.bytes().await.ok().map(|b| b.to_vec()),
                _ => None,
            };
            done(bytes);
            wake();
        });
    }

    pub fn interrupt(&mut self, session: SessionId) {
        let req = self.request(Method::POST, &format!("/api/sessions/{session}/interrupt"), None);
        self.send(req, move |r: agentbench_core::Interrupted| {
            Reply::Interrupted(session, r.queued, r.queued_ids)
        });
    }

    pub fn rewind(&mut self, session: SessionId, message_id: Id, text: Option<&str>, attachments: &[agentbench_core::Upload]) {
        let body = serde_json::json!({
            "message_id": message_id,
            "text": text.map(str::to_string),
            "attachments": attachments,
        });
        let req = self.request(Method::POST, &format!("/api/sessions/{session}/rewind"), Self::json(&body));
        self.dispatch(req, move |res| match res {
            Ok(_) => Reply::Rewound(session),
            Err(Reply::Offline(why) | Reply::Failed(why)) => Reply::RewindRefused(session, why),
            Err(other) => other,
        });
    }

    pub fn jobs(&mut self, session: SessionId) {
        let req = self.request(Method::GET, &format!("/api/sessions/{session}/jobs"), None);
        self.send(req, move |j| Reply::Jobs(session, j));
    }

    pub fn terminal(&mut self, session: SessionId) {
        let req = self.request(Method::GET, &format!("/api/sessions/{session}/terminal"), None);
        self.send(req, move |s| Reply::Screen(session, s));
    }

    pub fn terminal_send(&mut self, session: SessionId, data: &str, rows: u16, cols: u16) {
        let input = agentbench_core::TerminalInput { data: data.to_string(), rows, cols };
        self.act(Method::POST, &format!("/api/sessions/{session}/terminal"), Some(&input), "");
    }

    pub fn terminal_close(&mut self, session: SessionId) {
        self.act::<()>(Method::DELETE, &format!("/api/sessions/{session}/terminal"), None, "");
    }

    pub fn kill_job(&mut self, session: SessionId, handle: &str) {
        self.act::<()>(
            Method::POST,
            &format!("/api/sessions/{session}/jobs/{handle}/kill"),
            None,
            "stopped",
        );
    }

    pub fn rename_session(&mut self, session: SessionId, title: &str) {
        let patch = agentbench_core::SessionPatch { title: Some(title.to_string()), ..Default::default() };
        self.act(Method::PATCH, &format!("/api/sessions/{session}"), Some(&patch), "");
    }

    pub fn release_session(&mut self, session: SessionId) {
        self.act::<()>(Method::POST, &format!("/api/sessions/{session}/release"), None, "");
    }

    pub fn adopt_session(&mut self, session: SessionId) {
        self.act::<()>(Method::POST, &format!("/api/sessions/{session}/adopt"), None, "");
    }

    pub fn delete_session(&mut self, session: SessionId) {
        self.act::<()>(
            Method::DELETE,
            &format!("/api/sessions/{session}"),
            None,
            "session removed",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_of(json: serde_json::Value) -> Reply {
        serde_json::from_value::<Changes>(json).unwrap().reply()
    }

    #[test]
    fn message_only_changes_refresh_chats_without_a_new_overview() {
        let sid = "0e62bbce-cc59-47b3-8d24-93450ea70785";
        let messages = serde_json::json!({"cursor": 9, "changes": [
            {"id": 8, "kind": "message", "ref": sid},
            {"id": 9, "kind": "supervisor_log", "ref": "3"},
        ]});
        match reply_of(messages) {
            Reply::Touched(9, ids) => assert_eq!(ids, vec![sid.parse::<SessionId>().unwrap()]),
            _ => panic!("message changes must not ask for the overview"),
        }
        for kind in ["issue", "session", "project", "autopilot", "triage", "pull_request", "something_new"] {
            let mixed = serde_json::json!({"cursor": 9, "changes": [
                {"id": 8, "kind": "message", "ref": sid},
                {"id": 9, "kind": kind, "ref": "1"},
            ]});
            assert!(matches!(reply_of(mixed), Reply::Changed(9)), "{kind} must refresh the overview");
        }
        assert!(matches!(reply_of(serde_json::json!({"cursor": 9})), Reply::Changed(9)), "an old server sends no kinds");
        let full: Vec<serde_json::Value> =
            (0..CHANGES_PAGE).map(|i| serde_json::json!({"id": i, "kind": "message", "ref": sid})).collect();
        assert!(matches!(reply_of(serde_json::json!({"cursor": 9, "changes": full})), Reply::Changed(9)), "a full page may hide a gap");
    }

    #[cfg(not(target_arch = "wasm32"))]
    type Answering = (super::Client, std::sync::mpsc::Receiver<String>, std::sync::mpsc::Sender<()>);

    #[cfg(not(target_arch = "wasm32"))]
    fn answering(replies: Vec<(u16, &'static str, String)>) -> Answering {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = listener.local_addr().unwrap().to_string();
        let (seen, requests) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status, tag, body) in replies {
                let (mut to, _) = listener.accept().unwrap();
                let head: Vec<String> = BufReader::new(to.try_clone().unwrap())
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|l| !l.is_empty())
                    .collect();
                seen.send(head.join("\n").to_lowercase()).unwrap();
                gate.recv().unwrap();
                let len = body.len();
                write!(to, "HTTP/1.1 {status} X\r\netag: {tag}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n{body}").unwrap();
            }
        });
        (super::Client::new(super::Server::new(url, ""), || {}), requests, go)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn recorded_overview() -> String {
        let mut o: serde_json::Value = serde_json::from_str(include_str!("../../core/tests/fixtures/api/v1/overview.json")).unwrap();
        o["api_version"] = agentbench_core::API_VERSION.into();
        o.to_string()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn replies(client: &mut super::Client) -> Vec<Reply> {
        let start = std::time::Instant::now();
        loop {
            let got = client.poll();
            if !got.is_empty() {
                return got;
            }
            assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "no reply");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_next_overview_cannot_start_before_the_last_one_is_cached() {
        let (mut client, _requests, go) = answering(vec![(200, "1", recorded_overview())]);
        client.overview();
        let cache = client.overview_cache.clone();
        let held = cache.lock().unwrap();
        go.send(()).unwrap();
        let start = std::time::Instant::now();
        while !client.waiting.lock().unwrap().is_empty() {
            assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the request never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(client.overview_state.lock().unwrap().0, "released with the body not yet cached");
        drop(held);
        assert!(matches!(replies(&mut client)[..], [Reply::Overview(_)]));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_overview_that_cannot_be_read_does_not_move_the_etag_off_the_cached_body() {
        let (mut client, requests, go) = answering(vec![
            (200, "old", recorded_overview()),
            (200, "new", "not json".into()),
            (304, "old", String::new()),
        ]);
        for _ in 0..3 {
            go.send(()).unwrap();
            client.overview();
            replies(&mut client);
        }
        let sent: Vec<String> = requests.try_iter().collect();
        assert!(sent[2].contains("if-none-match: old"), "{}", sent[2]);
    }

    #[test]
    fn the_base_url_gets_a_scheme_and_loses_a_trailing_slash() {
        let s = |u: &str| Server::new(u, "").base();
        assert_eq!(s("127.0.0.1:7420"), "http://127.0.0.1:7420");
        assert_eq!(s("https://fm.example.com/"), "https://fm.example.com");
        assert_eq!(s(" http://h:1 "), "http://h:1");
    }
}
