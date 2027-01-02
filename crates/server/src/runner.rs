use crate::agent::{
    Agent, Api, Attached, CancellationToken, Context, Event, Io, Steer, Turn, async_trait,
};
use crate::store::{Deferred, Store, StoreError};
use crate::titles::Titles;
use agent_native::secrets::redact;
use agentbench_core::notice::{COMPACT_PROMPT, SUMMARY_NOT_A_REPLY, compaction_dump};
use agentbench_core::{
    Attachment, Entry, Id, NewSession, Place, Question, Session, SessionId, SessionStatus, Upload,
    branch_slug, issue_prompt,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot};

mod lease;
mod node_loss;

const TEXT_FLUSH: Duration = Duration::from_millis(250);
const TITLE_MAX: usize = 40;
const ANSWER_PATIENCE: Duration = Duration::from_secs(24 * 3600);

/// Questions put to the user, each waiting on the channel its answers arrive on.
type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Vec<String>>>>>;

struct Detached {
    session: SessionId,
    asked: String,
    answer: oneshot::Sender<Vec<String>>,
}

type Permits = HashMap<(SessionId, String), Option<String>>;

type Pauses = Arc<Mutex<HashMap<SessionId, (String, Arc<Notify>)>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopBy {
    User,
    Supervisor,
    AutopilotStuck,
    AutopilotMissingCap,
    AutopilotMerge,
    Escalation,
    NodeLost,
}

impl StopBy {
    pub fn as_str(self) -> &'static str {
        match self {
            StopBy::User => "user",
            StopBy::Supervisor => "supervisor",
            StopBy::AutopilotStuck => "autopilot_silent",
            StopBy::AutopilotMissingCap => "autopilot_missing_cap",
            StopBy::AutopilotMerge => "autopilot_merge",
            StopBy::Escalation => "escalation",
            StopBy::NodeLost => "node_lost",
        }
    }
}

#[derive(Clone)]
pub(crate) struct Live {
    stop: CancellationToken,
    stopped_by: Arc<Mutex<Option<StopBy>>>,
    inbox: Arc<Mutex<Vec<Message>>>,
    questions: Waiting,
}

#[cfg(all(test, unix))]
pub(crate) fn live_of(stop: CancellationToken) -> Live {
    Live {
        stop,
        stopped_by: Arc::new(Mutex::new(None)),
        inbox: Arc::new(Mutex::new(Vec::new())),
        questions: Arc::new(Mutex::new(HashMap::new())),
    }
}

#[cfg(all(test, unix))]
impl Runner {
    pub(crate) fn test_live(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn expand_prompt(cwd: &str, text: &str) -> Option<agentbench_core::prompts::Expanded> {
    agentbench_core::prompts::command_name(text)?;
    let home = dirs::home_dir()?;
    let templates = agentbench_core::prompts::load(&home, Some(std::path::Path::new(cwd)));
    agentbench_core::prompts::expand_command(text, &templates)
}

/// What the user sent: the words, and the files kept with them. `from` names the sources of a
/// message the system sent instead.
#[derive(Clone, Debug, Default)]
struct Message {
    text: String,
    attachments: Vec<Attachment>,
    from: Vec<String>,
    voice: bool,
    reply_to: Option<Id>,
    client_ids: Vec<String>,
}

pub const VOICE_STYLE: &str = "The user is talking to you and hears your reply read aloud. Speak in short plain sentences. No tables, no code blocks, no lists, no issue numbers or ids read out. Say what changed in plain words. When you start workers, say so in one sentence and stay free to talk. Never read results out as a wall of text.";

pub const VOICE_SETTING: &str = "supervisor_voice";

fn styled_for_voice(prompt: &str, voice: bool, supervisor: bool) -> String {
    if voice && supervisor {
        format!("{prompt}\n\n{}{VOICE_STYLE}", agentbench_core::notice::VOICE_MARK)
    } else {
        prompt.to_string()
    }
}

impl Message {
    fn entry(&self) -> Entry {
        Entry::User {
            text: self.text.clone(),
            attachments: self.attachments.clone(),
            from: self.from.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Origin {
    pub source: std::borrow::Cow<'static, str>,
    pub worker: Option<SessionId>,
    pub urgent: bool,
}

impl Origin {
    pub fn new(source: &'static str, worker: Option<SessionId>) -> Origin {
        Origin { source: source.into(), worker, urgent: false }
    }

    pub fn named(source: String, worker: Option<SessionId>) -> Origin {
        Origin { source: source.into(), worker, urgent: false }
    }

    pub fn urgent(self, urgent: bool) -> Origin {
        Origin { urgent, ..self }
    }
}

pub const URGENT_AFTER_SETTING: &str = "supervisor_urgent_secs";
const URGENT_AFTER_DEFAULT: u64 = 600;
const DIGEST_MAX: usize = 12;
const MAX_FOLDS: usize = 6;

pub fn issue_branch(i: &agentbench_core::Issue) -> String {
    match (i.source, i.external_number) {
        (agentbench_core::IssueSource::Github, Some(n)) => format!("issue-{n}-{}", branch_slug(&i.title)),
        _ => format!("issue-{}-{}", i.id, branch_slug(&i.title)),
    }
}

#[derive(Clone)]
pub struct Runner {
    store: Store,
    agents: Arc<HashMap<String, Arc<dyn Agent>>>,
    live: Arc<Mutex<HashMap<SessionId, Live>>>,
    routed: Arc<Mutex<HashMap<SessionId, Routed>>>,
    detached: Arc<Mutex<HashMap<String, Detached>>>,
    permits: Arc<Mutex<Permits>>,
    approvals: Arc<Mutex<HashMap<String, agentbench_core::OpenApproval>>>,
    folded: Arc<Mutex<HashMap<SessionId, i64>>>,
    pauses: Pauses,
    model_waits: Arc<Mutex<HashMap<SessionId, i64>>>,
    api: Arc<dyn Api>,
    titles: Option<Titles>,
    model: crate::agent::native::Shared,
    pub base: Arc<Mutex<Base>>,
    pub changed: Arc<Notify>,
    pub attention: Arc<crate::attention::Attention>,
    pub terminals: crate::terminal::Terminals,
    pub quotas: crate::quota::Quotas,
    pub prices: crate::quota::Prices,
    pub slice_dir: Option<std::path::PathBuf>,
    pub sweeps_host: bool,
    pub scratch_home: Option<std::path::PathBuf>,
    pub pressure: crate::pressure::Shared,
    pub links: crate::link::Links,
    pub lsp: Arc<agent_core::pool::Pool>,
    /// This runner, as the tracker tools see it, for starting and messaging sessions.
    me: crate::tools::Handle,
    pub(crate) claims: Arc<Mutex<()>>,
    draining: Arc<std::sync::atomic::AtomicBool>,
    held: Arc<Mutex<()>>,
    started_at: i64,
    drained: Arc<tokio::sync::Mutex<Option<agentbench_core::Restarted>>>,
    parked: Arc<Mutex<Vec<SessionId>>>,
    node_parked: Arc<Mutex<Vec<SessionId>>>,
    resumed: Arc<Mutex<HashMap<SessionId, bool>>>,
    instance: Arc<str>,
    copy: Arc<Mutex<Option<String>>>,
    #[cfg(test)]
    pub(crate) swallow_tells: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) relaunch: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) restart: Arc<Notify>,
}

const HELD_SETTING: &str = "restart_held";
const INTERRUPTED_SETTING: &str = "restart_interrupted";
const PARKED_SETTING: &str = "restart_parked";
const DRAINING_SETTING: &str = "restart_draining";
const CARRY_ON_NOTICE: &str = "the server restarted; carrying on from the last tool call";
const WIND_DOWN: Duration = Duration::from_secs(10);

#[derive(serde::Serialize, serde::Deserialize)]
struct Held {
    session: SessionId,
    text: String,
    #[serde(default)]
    attachments: Vec<Attachment>,
    #[serde(default)]
    from: Vec<String>,
    #[serde(default)]
    client_ids: Vec<String>,
}

pub struct LevelChoice {
    pub session: Option<String>,
    pub quota: String,
    pub note: String,
}

#[allow(clippy::large_enum_variant)]
pub enum Claim {
    Started(Session),
    Taken(SessionId),
}

pub fn holds_the_issue(s: &Session) -> bool {
    !s.released && matches!(s.status, SessionStatus::Idle | SessionStatus::Running | SessionStatus::Waiting)
}

const SUPERVISOR_PATIENCE_SETTING: &str = "supervisor_answer_secs";
const SUPERVISOR_PATIENCE_DEFAULT: u64 = 600;

#[derive(Clone)]
struct Routed {
    question: String,
    escalate: Arc<Notify>,
    recommendation: Arc<Mutex<Option<String>>>,
}

#[derive(Clone, Debug, Default)]
pub struct Base {
    pub url: String,
    pub token: String,
    pub listen: Option<std::net::SocketAddr>,
    pub tls: bool,
}

fn concrete(runner: &Runner, agent: &str, choice: &agentbench_core::ModelChoice) -> Option<String> {
    if choice.model.is_empty() {
        return Some(String::new());
    }
    if choice.level.is_empty() {
        return Some(choice.model.clone());
    }
    let own = crate::providers::level_model(&runner.store, agent, &choice.level).filter(|m| !m.is_empty());
    let named = match own {
        Some(model) => Some(model),
        None if choice.set_here => Some(choice.model.clone()),
        None => runner.model().level(&choice.level).map(|m| m.model).filter(|m| !m.is_empty()),
    };
    match (named, choice.set_here) {
        (Some(model), _) => Some(model),
        (None, false) => Some(String::new()),
        (None, true) => None,
    }
}

pub fn attachment_dir(session: SessionId) -> std::path::PathBuf {
    std::env::temp_dir().join("agentbench").join(session.to_string())
}

#[cfg(unix)]
fn owner_only(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

impl Runner {
    pub fn new(store: Store, agents: Vec<Box<dyn Agent>>) -> Runner {
        let changed = Arc::new(Notify::new());
        let me = crate::tools::Handle::default();
        let api =
            Arc::new(crate::tools::StoreApi::notifying(store.clone(), changed.clone(), me.clone()));
        let agents = agents.into_iter().map(|a| (a.name().to_string(), Arc::from(a))).collect();
        let runner = Runner {
            store,
            agents: Arc::new(agents),
            live: Arc::new(Mutex::new(HashMap::new())),
            routed: Arc::new(Mutex::new(HashMap::new())),
            detached: Default::default(),
            permits: Default::default(),
            approvals: Arc::new(Mutex::new(HashMap::new())),
            folded: Arc::new(Mutex::new(HashMap::new())),
            pauses: Arc::new(Mutex::new(HashMap::new())),
            model_waits: Default::default(),
            api,
            titles: None,
            model: crate::agent::native::Shared::new(crate::agent::native::Model::default()),
            base: Arc::new(Mutex::new(Base::default())),
            changed,
            attention: Default::default(),
            terminals: Default::default(),
            quotas: Default::default(),
            prices: Default::default(),
            slice_dir: None,
            sweeps_host: false,
            scratch_home: None,
            pressure: Default::default(),
            links: Default::default(),
            lsp: agent_core::pool::Pool::global(),
            me,
            claims: Default::default(),
            draining: Default::default(),
            held: Default::default(),
            started_at: crate::store::now(),
            drained: Default::default(),
            parked: Default::default(),
            node_parked: Default::default(),
            resumed: Default::default(),
            instance: format!("{}:{}", std::process::id(), uuid::Uuid::new_v4().simple()).into(),
            copy: Default::default(),
            #[cfg(test)]
            swallow_tells: Default::default(),
            relaunch: Default::default(),
            restart: Default::default(),
        };
        runner.me.set(runner.clone());
        runner.install_router();
        runner
    }

    pub fn disable_agents(&self, why: &str) {
        *self.copy.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
    }

    pub fn agents_disabled(&self) -> Option<String> {
        self.copy.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn install_router(&self) {
        let (store, links) = (self.store.downgrade(), self.links.clone());
        let (resolve_store, resolve_links) = (store.clone(), links.clone());
        crate::node_git::install(Arc::new(move |dir: &std::path::Path| {
            let store = resolve_store.upgrade()?;
            let node = store.node_of_path(&dir.to_string_lossy()).ok().flatten()?;
            resolve_links.remote(node)
        }));
        let router: agent_native::Router = Arc::new(move |root: &std::path::Path| {
            let Some(node) = store
                .upgrade()
                .ok_or_else(|| "the store is gone".to_string())?
                .node_of_path(&root.to_string_lossy())
                .map_err(|e| e.0)?
            else {
                return Ok(None);
            };
            match links.remote(node) {
                Some(remote) => Ok(Some(remote as Arc<dyn agent_native::ToolHost>)),
                None => Err(format!("node {node} is offline")),
            }
        });
        for agent in self.agents.values() {
            agent.route(router.clone());
        }
    }

    pub fn release_tools(&self) {
        self.me.clear();
    }

    /// Name chats with a small model once the agent has answered.
    pub fn with_titles(mut self, titles: Titles) -> Runner {
        self.model = titles.shared();
        self.titles = Some(titles);
        self.me.set(self.clone());
        self
    }

    pub fn observe_quota(&self, quota: agentbench_core::Quota) {
        self.observe_quota_at(quota, crate::quota::now());
    }

    fn observe_quota_at(&self, quota: agentbench_core::Quota, now: i64) {
        if let Some(hint) = self.quotas.observe(quota, now) {
            self.notify_model(&hint.model, &hint.text, hint.exhausted, now);
        }
        let _ = self.store.usage_changed();
        self.changed.notify_waiters();
    }

    fn pauses(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, (String, Arc<Notify>)>> {
        self.pauses.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn wake_paused(&self) {
        let ids: Vec<SessionId> = self.pauses().keys().copied().collect();
        for id in ids {
            self.wake_paused_session(id);
        }
    }

    fn wake_paused_session(&self, id: SessionId) {
        let now = crate::quota::now();
        let Some((model, wake)) = self.pauses().get(&id).cloned() else { return };
        if self.quotas.exhausted_until(&model, now).is_some() {
            return;
        }
        if self.pauses().remove(&id).is_none() {
            return;
        }
        crate::quota::set_paused(&self.store, id, None);
        let _ = self.store.add_message(id, &Entry::Notice { text: "quota available again, resuming".into() });
        wake.notify_one();
        self.changed.notify_waiters();
    }

    pub fn expire_quotas(&self) {
        self.expire_quotas_at(crate::quota::now());
    }

    fn expire_quotas_at(&self, now: i64) {
        for q in self.quotas.expire(now) {
            self.notify_model(&q.model, &format!("Quota {} reset", q.window), false, now);
            let _ = self.store.usage_changed();
        }
        self.quotas.unblock(now);
    }

    fn notify_model(&self, model: &str, text: &str, exhausted: bool, now: i64) {
        let ids: Vec<SessionId> = self.live().keys().copied().collect();
        let base = self.model();
        for id in ids {
            let Ok(session) = self.store.session(id) else { continue };
            if !self.quotas.resolves_to(&base, session.model.as_deref(), model) {
                continue;
            }
            if self.quotas.may_notify(id, model, exhausted, now) {
                let _ = self.store.add_message(id, &Entry::Notice { text: text.to_string() });
            }
        }
    }

    pub fn titles(&self) -> Option<&Titles> {
        self.titles.as_ref()
    }

    pub fn model(&self) -> crate::agent::native::Model {
        self.model.get()
    }

    pub fn shared_model(&self) -> &crate::agent::native::Shared {
        &self.model
    }

    pub fn native_model(&self) -> Option<crate::agent::native::Shared> {
        self.agents.contains_key("native").then(|| self.model.clone())
    }

    /// Replace a stand-in title with one the title model writes from the
    /// conversation so far. Runs in the background; a failure leaves the
    /// stand-in in place and is tried again after the next turn.
    fn retitle(&self, session: SessionId, force: bool) {
        let Some(titles) = self.titles.clone() else { return };
        if titles.target().is_none() {
            return;
        }
        let (auto, at) = self.store.title_state(session).unwrap_or_default();
        let standing = self.store.session(session).is_ok_and(|s| self.is_supervisor(&s));
        if !force && (auto == 0 || standing) {
            return;
        }
        let (store, changed) = (self.store.clone(), self.changed.clone());
        tokio::spawn(async move {
            let entries: Vec<Entry> =
                agentbench_core::shown(&store.messages(session, 0).unwrap_or_default())
                    .into_iter()
                    .map(|m| m.entry)
                    .collect();
            let turns = crate::titles::user_turns(&entries);
            let due = auto == crate::store::TITLE_GENERATED
                && turns >= at as usize + crate::titles::REFRESH_EVERY;
            if !force && auto == crate::store::TITLE_GENERATED && !due {
                return;
            }
            let current = store.session(session).map(|s| s.title).unwrap_or_default();
            let named = if auto == crate::store::TITLE_GENERATED {
                titles.refresh(&entries, &current).await
            } else {
                titles.title(&entries).await
            };
            match named {
                Ok(title) => {
                    if matches!(store.set_generated_title(session, &title, force, turns), Ok(true))
                    {
                        changed.notify_waiters();
                    }
                }
                Err(e) => tracing::debug!("no title for session {session}: {e}"),
            }
        });
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn tools_handle(&self) -> crate::tools::Handle {
        self.me.clone()
    }

    pub fn tools(&self) -> &dyn Api {
        self.api.as_ref()
    }

    /// Make a session, and a worktree for it when asked, and send it its first prompt. A prompt
    /// is taken from the issue when none is given. Must run inside the tokio runtime, because the
    /// first turn is spawned.
    pub fn start_session(&self, new: NewSession) -> Result<Session, StoreError> {
        if let Some(why) = self.agents_disabled() {
            return Err(StoreError(format!("{why}: no agent runs here")));
        }
        let bad = |t: String| StoreError(t);
        let store = &self.store;
        let agent =
            self.agent(&new.agent).ok_or_else(|| bad(format!("no agent named {}", new.agent)))?;
        if !agent.available() {
            return Err(bad(format!("{} is not ready: {}", agent.label(), agent.about())));
        }
        let project = store.project(new.project_id)?;
        let issue = new.issue_id.map(|id| store.issue(id)).transpose()?;
        if let Some(i) = issue.as_ref().filter(|i| i.project_id != project.id) {
            return Err(bad(format!("issue #{} belongs to another project", i.id)));
        }
        let asked = new.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
        let levelled = match issue.as_ref().filter(|_| asked.is_none()) {
            Some(i) => match self.level_choice(&new.agent, project.id, i.start_level()) {
                Ok(c) => c.session.filter(|m| !m.is_empty()),
                Err(why) if i.wanted_level().is_some() => return Err(bad(why)),
                Err(_) => None,
            },
            None => None,
        };
        let (own_branch, reused) = match (&new.place, issue.as_ref()) {
            (Place::New { branch }, Some(i)) if branch.trim().is_empty() || branch.trim() == issue_branch(i) => {
                let (name, tree) = self.issue_tree(i);
                (Some(name), tree)
            }
            _ => (None, None),
        };
        let worktree = match (new.place.clone(), reused) {
            (Place::New { .. }, Some(t)) => t,
            (Place::Main, _) => store.main_worktree(project.id)?,
            (Place::Existing { worktree_id }, _) => {
                let w = store.worktree(worktree_id)?;
                if w.project_id != project.id {
                    return Err(bad("that worktree belongs to another project".into()));
                }
                w
            }
            (Place::New { .. }, None) if !project.has_worktrees() => {
                return Err(
                    bad("this project is not a git repo, so it has no worktrees".into()),
                );
            }
            (Place::New { branch }, None) => {
                let branch = match own_branch {
                    Some(name) => name,
                    None if branch.trim().is_empty() => return Err(bad("name the branch for the new worktree".into())),
                    None => branch.trim().to_string(),
                };
                crate::projects::add_worktree(store, project.id, &branch, None)?
            }
        };
        if worktree.node != 0 && store.node(worktree.node).is_ok_and(|n| n.drained) {
            return Err(bad(format!("node {} is drained and takes no new sessions", worktree.node_name)));
        }
        if worktree.node != 0 && matches!(new.place, Place::Existing { .. }) {
            self.refuse_busy_worktree(worktree.id)?;
            self.refuse_lost_node(worktree.id)?;
        }
        if worktree.missing || (worktree.node == 0 && !std::path::Path::new(&worktree.path).is_dir()) {
            return Err(bad(format!("{} no longer exists", worktree.path)));
        }
        let chosen = new
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| issue.as_ref().map(|i| format!("#{} {}", i.id, i.title)));
        let stand_in = chosen.is_none();
        let title = chosen
            .or_else(|| new.prompt.as_deref().map(|p| agentbench_core::short_title(p, TITLE_MAX)))
            .unwrap_or_else(|| {
                if project.supervisor {
                    format!("{} supervising", agent.label())
                } else if project.home {
                    format!("{} in ~", agent.label())
                } else {
                    format!("{} on {}", agent.label(), worktree.label())
                }
            });
        let asked = asked.map(|m| match agentbench_core::level_word(&m).map(|word| self.choice(agent.name(), project.id, word)) {
            Some(Ok(choice)) if choice.set_here => choice.model,
            _ => m,
        });
        let model = asked
            .or(levelled)
            .or_else(|| {
                project
                    .supervisor
                    .then(|| crate::providers::supervisor_model(store, agent.name()))
                    .flatten()
            });
        let session =
            store.add_session(worktree.id, agent.name(), title.trim(), model.as_deref(), new.issue_id)?;
        if let Some(model) = model.as_deref() {
            self.take_level_effort(session.id, agent.name(), project.id, model)?;
        }
        if let Some(parent) = new.parent {
            store.set_parent(session.id, Some(parent))?;
        }
        if stand_in {
            store.set_title_auto(session.id, true)?;
        }
        let prompt = new.prompt.clone().filter(|p| !p.trim().is_empty()).or_else(|| {
            issue.as_ref().map(|i| issue_prompt(i, &store.comments(i.id).unwrap_or_default()))
        });
        let prompt = match prompt.map(|p| (expand_prompt(&worktree.path, &p), p)) {
            Some((Some(e), _)) => {
                store.add_message(
                    session.id,
                    &Entry::Notice { text: format!("/{} {EXPANDED_NOTICE}", e.name) },
                )?;
                Some(e.text)
            }
            Some((None, p)) => Some(p),
            None => None,
        };
        let prompt = match (prompt, new.parent) {
            (Some(p), Some(parent)) if !p.contains("PARENT=") => Some(format!("{p}\n\nPARENT={parent}")),
            (p, _) => p,
        };
        if let Some(i) = issue.as_ref()
            && !worktree.main
        {
            crate::target_dirs::record(store, &project, i, &worktree, session.id, prompt.as_deref());
        }
        if prompt.is_some() || !new.attachments.is_empty() {
            self.send_with(&session, prompt.as_deref().unwrap_or_default(), &new.attachments)?;
        }
        self.changed.notify_waiters();
        store.session(session.id)
    }

    pub fn issue_worker(&self, issue: Id) -> Option<SessionId> {
        let sessions = self.store.sessions().unwrap_or_default();
        let exists = |id: SessionId| sessions.iter().any(|s| s.id == id);
        let registered = self
            .store
            .workers()
            .unwrap_or_default()
            .into_iter()
            .find(|w| w.issue == issue && exists(w.session))
            .map(|w| w.session);
        registered.or_else(|| {
            sessions
                .iter()
                .find(|s| s.issue_id == Some(issue) && (self.is_running(s.id) || holds_the_issue(s)))
                .map(|s| s.id)
        })
    }

    pub fn level_choice(
        &self,
        agent: &str,
        project: Id,
        level: agentbench_core::ModelLevel,
    ) -> Result<LevelChoice, String> {
        let word = agentbench_core::level_word(level.as_str()).unwrap_or("high");
        let choice = self.choice(agent, project, word)?;
        let top = crate::models::top_model(&self.store, project);
        let note = crate::models::cost_note(&top, &choice.model);
        if !note.is_empty() {
            tracing::info!(project, agent, level = %word, model = %choice.model, "a worker is about to start on the top model");
        }
        Ok(LevelChoice { session: Some(choice.model.clone()), quota: choice.model, note })
    }

    pub fn choice(&self, agent: &str, project: Id, asked: &str) -> Result<agentbench_core::ModelChoice, String> {
        let table = self.store.project(project).map(|p| p.model_levels).unwrap_or_default();
        let default = self.agent_default(agent);
        let mut choice = agentbench_core::resolve_choice(&table, &default, asked);
        let concrete = concrete(self, agent, &choice);
        let levelled = !choice.level.is_empty();
        let named = self.known(agent, &choice);
        let unknown = choice.model.is_empty() || !named;
        match (&concrete, levelled, unknown) {
            (Some(model), _, false) => {
                choice.model = model.clone();
                Ok(choice)
            }
            (None, _, true) => Err(self.unknown_model(agent, &table, &default, &choice)),
            (None, _, false) => Ok(choice),
            (Some(_), _, true) => Err(self.unknown_model(agent, &table, &default, &choice)),
        }
    }

    fn known(&self, agent: &str, choice: &agentbench_core::ModelChoice) -> bool {
        let base = self.model();
        let own = |level: &str| base.level(level).map(|m| m.model);
        if crate::providers::level_model(&self.store, agent, &choice.level).is_some() {
            return true;
        }
        if own(&choice.level).is_some() {
            return true;
        }
        if choice.model.is_empty() {
            return true;
        }
        let names: Vec<String> = ["low", "medium", "high"]
            .into_iter()
            .filter_map(|l| base.level(l).map(|l| l.model))
            .chain(std::iter::once(base.model.clone()))
            .collect();
        names.iter().any(|n| n == &choice.model) || choice.model == self.agent_default(agent)
    }

    fn unknown_model(
        &self,
        agent: &str,
        table: &agentbench_core::ModelLevels,
        default: &str,
        choice: &agentbench_core::ModelChoice,
    ) -> String {
        let mut names: Vec<String> = ["low", "medium", "high"]
            .into_iter()
            .filter_map(|level| {
                let asked = agentbench_core::resolve_choice(table, default, level);
                concrete(self, agent, &asked)
                    .filter(|m| !m.is_empty())
                    .map(|model| format!("{} ({model})", agentbench_core::ModelLevel::parse(level).map_or(level, |l| l.as_str())))
            })
            .collect();
        names.push(format!("the agent's default ({default})"));
        format!(
            "{} is not a model this server can run for agent {agent}; the models here are {}",
            choice.model,
            if names.is_empty() { "none set".to_string() } else { names.join(", ") }
        )
    }

    pub fn concrete(&self, agent: &str, project: Id, word: &str) -> Option<String> {
        let table = self.store.project(project).map(|p| p.model_levels).unwrap_or_default();
        let named = match word {
            "low" => table.low,
            "medium" => table.med,
            _ => table.high,
        };
        let choice = agentbench_core::ModelChoice {
            level: word.to_string(),
            set_here: !named.trim().is_empty(),
            ..Default::default()
        };
        concrete(self, agent, &agentbench_core::ModelChoice { model: named, ..choice })
    }

    pub fn table_name(&self, project: Id, level: agentbench_core::ModelLevel) -> String {
        self.store
            .project(project)
            .map(|p| p.model_levels.get(level).trim().to_string())
            .unwrap_or_default()
    }

    pub fn levels_set(&self, project: Id) -> Vec<String> {
        let Ok(project) = self.store.project(project) else { return Vec::new() };
        let table = &project.model_levels;
        agentbench_core::ModelLevel::ALL
            .into_iter()
            .filter(|l| *l != agentbench_core::ModelLevel::Unknown)
            .filter(|l| !table.get(*l).trim().is_empty())
            .map(|l| l.as_str().to_string())
            .collect()
    }

    pub fn preview(&self, session: &agentbench_core::Session, asked: &str) -> Result<agentbench_core::ModelChoice, String> {
        self.choice(&session.agent, session.project_id, asked)
    }

    pub fn top_model_allowed(&self, project: Id, model: &str, force: bool) -> bool {
        force || model.is_empty() || crate::models::top_model(&self.store, project) != model
    }

    pub fn agent_default(&self, _agent: &str) -> String {
        let base = self.model();
        let own = |level: &str| {
            base.level(level).map(|m| m.model).filter(|m| !m.is_empty())
        };
        own("medium").or_else(|| own("high")).unwrap_or_default()
    }

    pub fn set_session_model(
        &self,
        id: SessionId,
        asked: &str,
    ) -> Result<(agentbench_core::Session, agentbench_core::ModelChoice), String> {
        let session = self.store.session(id).map_err(|e| e.0)?;
        let choice = self.choice(&session.agent, session.project_id, asked)?;
        let before = session.model.clone().unwrap_or_default();
        self.store.set_model(id, Some(choice.model.as_str())).map_err(|e| e.0)?;
        let asked_level = if choice.level.is_empty() { choice.model.as_str() } else { choice.level.as_str() };
        self.take_level_effort(id, &session.agent, session.project_id, asked_level).map_err(|e| e.0)?;
        self.changed.notify_waiters();
        let after = choice.model.clone();
        let was = if before.is_empty() { "(the agent default)".to_string() } else { before };
        let line = format!("session {id} model {was} -> {after} (asked {})", choice.asked);
        let _ = self.store.log_autopilot(Some(session.project_id), session.issue_id, &line);
        let _ = self.store.add_message(id, &agentbench_core::Entry::Notice { text: line.clone() });
        tracing::info!(session = %id, before = %was, after = %after, "session model changed");
        let session = self.store.session(id).map_err(|e| e.0)?;
        Ok((session, choice))
    }

    fn take_level_effort(&self, id: SessionId, agent: &str, project: Id, model: &str) -> Result<(), StoreError> {
        if let Some(effort) = self.level_effort(agent, project, model) {
            self.store.set_effort(id, effort.as_deref())?;
        }
        Ok(())
    }

    fn level_effort(&self, agent: &str, project: Id, model: &str) -> Option<Option<String>> {
        if crate::providers::subscription_kind(agent).is_some() {
            return None;
        }
        let level = agentbench_core::level_word(model)
            .or_else(|| {
                ["low", "medium", "high"]
                    .into_iter()
                    .find(|l| self.choice(agent, project, l).is_ok_and(|c| c.model == model))
            })?;
        let base = self.model();
        let set = match level {
            "low" => &base.low,
            "medium" => &base.medium,
            _ => &base.high,
        };
        Some(Some(set.effort.trim().to_string()).filter(|e| !e.is_empty()))
    }

    pub fn start_worker(&self, mut new: NewSession, force: bool) -> Result<Claim, StoreError> {
        let Some(issue) = new.issue_id else {
            return self.start_session(new).map(Claim::Started);
        };
        if let Some(level) = self.store.issue(issue).ok().and_then(|i| i.wanted_level()) {
            let choice = self.level_choice(&new.agent, new.project_id, level).map_err(StoreError)?;
            if !self.top_model_allowed(new.project_id, &choice.quota, force) {
                return Err(StoreError(format!(
                    "issue #{issue} would start on {} which is the most expensive model here; pass force: true to start it on it, or set another model for the {} level",
                    choice.quota,
                    level.as_str()
                )));
            }
            let asked = new.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
            match asked {
                None => new.model = choice.session,
                Some(m)
                    if level == agentbench_core::ModelLevel::High
                        && !force
                        && !m.eq_ignore_ascii_case("high")
                        && m != choice.quota
                        && choice.session.as_deref() != Some(m) =>
                {
                    return Err(StoreError(format!(
                        "issue #{issue} is tagged high, so it starts on the high model, not {m}; start it with model=high, or pass force: true"
                    )));
                }
                Some(_) => {}
            }
        }
        let _claim = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        if !force && let Some(other) = self.issue_worker(issue) {
            return Ok(Claim::Taken(other));
        }
        if let Place::Existing { worktree_id } = new.place
            && let Some(other) = self.issue_holder(issue, worktree_id)
        {
            return Err(StoreError(format!(
                "session {other} is working issue #{issue} in that worktree; leave `worktree` out to get a new one"
            )));
        }
        let project = new.project_id;
        let started = self.start_session(new)?;
        self.store.add_worker(started.id, issue, project)?;
        Ok(Claim::Started(started))
    }

    fn issue_holder(&self, issue: Id, worktree: Id) -> Option<SessionId> {
        self.store
            .sessions()
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.worktree_id == worktree && s.issue_id == Some(issue) && (self.is_busy(s.id) || holds_the_issue(s)))
            .map(|s| s.id)
    }

    pub fn issue_tree(&self, issue: &agentbench_core::Issue) -> (String, Option<agentbench_core::Worktree>) {
        let trees = self.store.worktrees(Some(issue.project_id)).unwrap_or_default();
        let base = issue_branch(issue);
        let mut name = base.clone();
        let mut next = 2;
        loop {
            let tree = trees.iter().find(|t| t.branch.as_deref() == Some(name.as_str()) && !t.missing);
            match tree {
                Some(t) if self.worktree_busy(t.id) || self.issue_holder(issue.id, t.id).is_some() => {
                    name = format!("{base}-{next}");
                    next += 1;
                }
                _ => return (name, tree.cloned()),
            }
        }
    }

    pub fn link_worker(&self, session: SessionId, issue: Id, project: Id) {
        let _ = self.store.add_worker(session, issue, project);
    }

    pub fn supervisor_session(&self) -> Option<Session> {
        let project = self.store.supervisor_project().ok().flatten()?;
        self.store
            .sessions()
            .ok()?
            .into_iter()
            .filter(|s| s.project_id == project.id)
            .min_by_key(|s| s.created_at)
    }

    /// The one standing supervisor chat, made on first use.
    pub fn open_supervisor(&self, agent: &str) -> Result<Session, StoreError> {
        if let Some(s) = self.supervisor_session() {
            if s.model.is_none() {
                let model = crate::providers::supervisor_model(&self.store, &s.agent);
                self.store.set_model(s.id, model.as_deref())?;
                return self.store.session(s.id);
            }
            return Ok(s);
        }
        let project = self
            .store
            .supervisor_project()?
            .ok_or_else(|| StoreError("the supervisor is not set up on this server".into()))?;
        self.start_session(NewSession {
            project_id: project.id,
            agent: agent.to_string(),
            title: Some("Supervisor".into()),
            ..Default::default()
        })
    }

    pub fn agent(&self, name: &str) -> Option<Arc<dyn Agent>> {
        self.agents.get(name).cloned()
    }

    pub fn end(&self, session: SessionId) {
        self.terminals.close(session);
        for agent in self.agents.values() {
            agent.end(session);
        }
        let id = session.to_string();
        let store = self.store.clone();
        crate::target_dirs::record_session_dirs(&store, session);
        let target = store.session(session).ok().and_then(|s| {
            let project = store.project(s.project_id).ok()?;
            crate::target_dirs::session_dir(&store, &project.name, s.issue_id, session)
        });
        let home = self.scratch_home.clone();
        std::thread::spawn(move || {
            agent_core::leftovers::stop_session(&id);
            if let Some(home) = home {
                agent_native::node_area::remove_tmp(&home, &id);
            }
            if let Some(target) = target
                && std::fs::remove_dir_all(&target).is_ok()
            {
                let _ = store.forget_target_dir(&target.to_string_lossy());
            }
        });
    }

    pub fn jobs(&self, session: SessionId) -> Vec<agentbench_core::Job> {
        self.agents.values().flat_map(|a| a.jobs(session)).collect()
    }

    pub async fn kill_job(&self, session: SessionId, handle: &str) -> Result<(), String> {
        for agent in self.agents.values() {
            if agent.jobs(session).iter().any(|j| j.handle == handle) {
                return agent.kill_job(session, handle).await;
            }
        }
        Err(format!("no background command called {handle:?}"))
    }

    pub fn agents(&self) -> Vec<Arc<dyn Agent>> {
        let mut all: Vec<_> = self.agents.values().cloned().collect();
        all.sort_by(|a, b| a.name().cmp(b.name()));
        all
    }

    fn live(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn model_waits(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, i64>> {
        self.model_waits.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn model_wait(&self, session: SessionId) -> Option<i64> {
        self.model_waits().get(&session).copied()
    }

    pub fn is_running(&self, session: SessionId) -> bool {
        self.live().contains_key(&session)
    }

    pub fn accepted(&self, session: SessionId) -> bool {
        self.is_running(session)
            || self.draining()
            || self.resume_pending(session)
            || self.store.deferred_count(session).unwrap_or_default() > 0
    }

    #[cfg(all(test, unix))]
    pub(crate) fn mark_live(&self, session: SessionId) {
        self.live().insert(
            session,
            Live {
                stop: CancellationToken::new(),
                stopped_by: Arc::new(Mutex::new(None)),
                inbox: Arc::new(Mutex::new(Vec::new())),
                questions: Arc::new(Mutex::new(HashMap::new())),
            },
        );
    }

    pub fn superseded(&self, session: &Session) -> bool {
        let Some(issue) = session.issue_id else { return false };
        if holds_the_issue(session) {
            return false;
        }
        self.store
            .sessions()
            .unwrap_or_default()
            .iter()
            .any(|o| o.id != session.id && o.issue_id == Some(issue) && holds_the_issue(o))
    }

    pub fn running_turns(&self) -> Vec<SessionId> {
        self.live().keys().copied().collect()
    }

    pub fn queued(&self, session: SessionId) -> Vec<String> {
        self.live()
            .get(&session)
            .map(|l| {
                l.inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .map(|m| m.text.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn fail_lost_sends(&self) {
        let held: Vec<Held> = self
            .store
            .setting(HELD_SETTING)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        let lost = self.store.unstored_client_sends(self.started_at).unwrap_or_default();
        for (session, client_id) in lost {
            if held.iter().any(|h| h.session == session && h.client_ids.contains(&client_id)) {
                continue;
            }
            let why = "the server restarted before the agent read it";
            tracing::warn!("message {client_id} of session {session} was not sent: {why}");
            let notice = Entry::Notice { text: format!("{}, {why}", agentbench_core::NOT_SENT) };
            let _ = self.store.add_message_linked(session, &notice, &[client_id]);
        }
    }

    pub fn discard_queued(&self, session: SessionId, client_id: &str) -> bool {
        let from_inbox = self.live().get(&session).is_some_and(|l| {
            let mut inbox = l.inbox.lock().unwrap_or_else(|e| e.into_inner());
            let before = inbox.len();
            inbox.retain(|m| !m.client_ids.iter().any(|c| c == client_id));
            inbox.len() != before
        });
        let from_held = {
            let _lock = self.held.lock().unwrap_or_else(|e| e.into_inner());
            let mut held: Vec<Held> = self
                .store
                .setting(HELD_SETTING)
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default();
            let before = held.len();
            held.retain(|h| !(h.session == session && h.client_ids.iter().any(|c| c == client_id)));
            let found = held.len() != before;
            if found {
                let _ = self.store.set_setting(HELD_SETTING, &serde_json::to_string(&held).unwrap_or_default());
            }
            found
        };
        let found = from_inbox || from_held;
        if found {
            let notice = Entry::Notice { text: "a queued message was discarded".into() };
            let _ = self.store.add_message_linked(session, &notice, &[client_id.to_string()]);
            let _ = self.store.touch_session(session);
            tracing::info!(
                "message {client_id} of session {session} discarded before the agent read it ({})",
                if from_inbox { "queued in the running turn" } else { "held for the restart" }
            );
            self.changed.notify_waiters();
        }
        found
    }

    pub fn with_queued(&self, mut sessions: Vec<Session>) -> Vec<Session> {
        if sessions.is_empty() {
            return sessions;
        }
        let keys: Vec<String> = sessions
            .iter()
            .flat_map(|s| {
                [format!("no_plan_{}", s.id), format!("check_in_stuck_{}", s.id), format!("quota_pause_{}", s.id)]
            })
            .collect();
        let settings = self.store.settings(&keys).unwrap_or_default();
        let carded: std::collections::HashSet<SessionId> = self.detached().values().map(|d| d.session).collect();
        for s in &mut sessions {
            if s.status == SessionStatus::Idle && carded.contains(&s.id) {
                s.status = SessionStatus::Waiting;
            }
            let key = |what: &str| settings.get(&format!("{what}_{}", s.id)).cloned();
            s.queued = self.queued(s.id);
            s.no_plan_reads = key("no_plan").and_then(|n| n.parse().ok());
            s.deferred = self.store.deferred_count(s.id).unwrap_or_default();
            s.paused_until = key("quota_pause").and_then(|t| t.parse().ok());
            s.stuck = key("check_in_stuck").as_deref() == Some("1");
            s.node_lost = !s.node.is_empty() && self.node_lost_for(s.id);
            s.merging = crate::merging::shown(&self.store, s);
            s.verdict = self
                .store
                .latest_verdict(s.id)
                .ok()
                .flatten()
                .filter(|j| !j.acted && matches!(j.verdict.as_str(), "blocked" | "waiting_on_user"))
                .map(|j| j.verdict);
        }
        sessions
    }

    fn queues_system(&self, session: &Session) -> bool {
        session.queue_system
            || self.store.project(session.project_id).is_ok_and(|p| p.supervisor)
    }

    /// Send a message the system wrote rather than the user. A supervisor, or a session set to
    /// queue them, gets these only when it is idle, gathered into one digest; anyone else is
    /// steered with it as with any message.
    pub fn tell(&self, session: &Session, text: &str, origin: Origin) -> Result<(), StoreError> {
        #[cfg(test)]
        if self.swallow_tells.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        if !self.queues_system(session) {
            let text = text.trim();
            if text.is_empty() {
                return Err(StoreError("nothing to send".into()));
            }
            let msg = Message {
                text: text.to_string(),
                attachments: Vec::new(),
                from: vec![origin.source.to_string()],
                voice: false,
                reply_to: None, client_ids: Vec::new(),
            };
            return self.send_text(session, msg, Mode::Chat);
        }
        let text = text.trim();
        if text.is_empty() {
            return Err(StoreError("nothing to send".into()));
        }
        if origin.source == "judge"
            && let Some(worker) = origin.worker
            && self.is_supervisor(session)
            && crate::ledger::duplicate_judge(&self.store, worker)
        {
            let why = if self.store.session(worker).is_ok() { "head already judged" } else { "session closed" };
            let _ = self.store.log_autopilot(None, None, &format!("dropped a judge request for {worker}: {why}"));
            return Ok(());
        }
        self.store.defer(session.id, &origin.source, origin.worker, origin.urgent, text)?;
        if self.is_supervisor(session) {
            crate::ledger::delivered(&self.store, session.id, &origin.source, origin.worker, text);
        }
        self.changed.notify_waiters();
        self.deliver_deferred(session.id)
    }

    fn is_supervisor(&self, session: &Session) -> bool {
        self.store.project(session.project_id).is_ok_and(|p| p.supervisor)
    }

    fn remember_voice(&self, voice: bool) {
        let setting = if voice {
            self.store.set_setting(VOICE_SETTING, "1")
        } else {
            self.store.delete_setting(VOICE_SETTING)
        };
        if let Err(e) = setting {
            tracing::warn!("could not remember the supervisor's voice mode: {}", e.0);
        }
    }

    fn spoken(&self, session: &Session, msg: &Message) -> bool {
        if !self.is_supervisor(session) {
            return false;
        }
        msg.voice
            || (!msg.from.is_empty()
                && self.store.setting(VOICE_SETTING).ok().flatten().as_deref() == Some("1"))
    }

    fn pending_for(&self, session: &Session, mode: Mode) -> Option<String> {
        if mode != Mode::Chat || !self.is_supervisor(session) {
            return None;
        }
        let block = crate::ledger::pending_block(&self.store, session.id, crate::store::now());
        (!block.is_empty()).then_some(block)
    }

    fn hold_for_pending_todos(&self, session: &Session, inbox: &Arc<Mutex<Vec<Message>>>) -> bool {
        if session.issue_id.is_none() || !inbox.lock().unwrap_or_else(|e| e.into_inner()).is_empty() || self.store.deferred_count(session.id).unwrap_or_default() > 0 {
            return false;
        }
        let Some(text) = crate::ledger::todo_continuation(&self.store, session.id) else { return false };
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push(Message { text, from: vec!["ledger".into()], ..Default::default() });
        true
    }

    fn hold_for_open_items(&self, session: &Session, inbox: &Arc<Mutex<Vec<Message>>>) -> bool {
        let supervisor = self.is_supervisor(session);
        if !supervisor && self.hold_for_pending_todos(session, inbox) {
            return true;
        }
        if !inbox.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            || self.store.deferred_count(session.id).unwrap_or_default() > 0
        {
            return false;
        }
        let children = crate::ledger::open_children(&self.store, session.id);
        if !supervisor && children.is_empty() {
            return false;
        }
        match crate::ledger::at_turn_end(&self.store, session.id, crate::store::now()) {
            crate::ledger::Hold::Clear if !supervisor => false,
            crate::ledger::Hold::Clear => match crate::replies::nudge(&self.store, session.id) {
                Some(text) => {
                    inbox.lock().unwrap_or_else(|e| e.into_inner()).push(Message {
                        text,
                        attachments: Vec::new(),
                        from: vec!["ledger".into()],
                        voice: false,
                        reply_to: None, client_ids: Vec::new(),
                    });
                    true
                }
                None => false,
            },
            crate::ledger::Hold::Nudge(text) => {
                inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Message { text, attachments: Vec::new(), from: vec!["ledger".into()], voice: false, reply_to: None, client_ids: Vec::new() });
                true
            }
            crate::ledger::Hold::GiveUp(lines) => {
                let who = if supervisor { "the supervisor" } else { "this session" };
                let text = format!(
                    "notice: {who} left {} items open after {} reminders:\n{}",
                    lines.len(),
                    crate::ledger::MAX_NUDGES,
                    lines.join("\n")
                );
                let _ = self.store.add_message(session.id, &Entry::Notice { text: text.clone() });
                if supervisor {
                    crate::tools::desktop_notice("supervisor", &text);
                } else {
                    for child in children {
                        if let Ok(child) = self.store.session(child) {
                            self.hand_up(&child);
                        }
                    }
                }
                false
            }
        }
    }

    pub fn hand_up(&self, child: &Session) {
        let Some(parent) = child.parent else { return };
        let Some(sup) = self.supervisor_session().filter(|s| s.id != parent && s.id != child.id) else { return };
        if child.status.busy() || crate::autopilot::human_ahead_of_supervisor(&self.store, child) {
            return;
        }
        if self.store.set_parent(child.id, Some(sup.id)).is_err() {
            return;
        }
        crate::ledger::child_handled(&self.store, parent, child.id);
        let _ = self.store.log_autopilot(
            Some(child.project_id),
            child.issue_id,
            &format!("session {} was not dealt with by its parent {parent}; handed to the supervisor", child.id),
        );
        let (text, source) = if child.status == SessionStatus::Idle && !crate::autopilot::already_judged(&self.store, child) {
            (crate::autopilot::judge_request(&self.store, child), "judge")
        } else {
            let text = format!("Session {} (\"{}\") is {} and its parent {parent} left it: merge or close it.", child.id, child.title, child.status.as_str());
            crate::ledger::child_stopped(&self.store, sup.id, child.id, &text);
            (text, "watch")
        };
        let _ = self.tell(&sup, &text, Origin::new(source, Some(child.id)));
    }

    fn deliver_deferred(&self, id: SessionId) -> Result<(), StoreError> {
        if self.draining() || self.resume_pending(id) {
            return Ok(());
        }
        let session = self.store.session(id)?;
        self.dispatch(&session, Mode::Chat, |running| {
            if running { None } else { self.digest(id, |_| true) }
        })
    }

    /// Hand every idle session the messages that waited for it while the server was down.
    pub fn deliver_backlog(&self) {
        for id in self.store.sessions_with_deferred().unwrap_or_default() {
            if let Err(e) = self.deliver_deferred(id) {
                tracing::warn!("could not deliver the waiting messages to {id}: {}", e.0);
            }
        }
    }

    /// The deferred messages that `pick` chooses, taken out of the queue as one message.
    fn digest(&self, id: SessionId, pick: impl Fn(&Deferred) -> bool) -> Option<Message> {
        let all: Vec<Deferred> =
            self.store.deferred(id).ok()?.into_iter().filter(|d| pick(d)).collect();
        if all.is_empty() {
            return None;
        }
        let ids: Vec<Id> = all.iter().map(|d| d.id).collect();
        let _ = self.store.remove_deferred(id, &ids);
        Some(digest_of(all))
    }

    fn not_sent(&self, session: SessionId, why: &str, dropped: Vec<Message>) {
        for m in dropped {
            let text = format!("{}, {why}: {}", agentbench_core::NOT_SENT, m.text);
            if m.client_ids.is_empty() {
                let _ = self.store.add_message(session, &Entry::Warning { text });
                continue;
            }
            tracing::warn!("message {} of session {session} was not sent: {why}", m.client_ids.join(", "));
            let _ = self.store.add_message_linked(session, &Entry::Notice { text }, &m.client_ids);
        }
        let _ = self.store.touch_session(session);
        self.changed.notify_waiters();
    }

    pub fn interrupt_by(&self, session: SessionId, by: StopBy) -> bool {
        let Some(dropped) = self.stop(session, by) else {
            return false;
        };
        self.not_sent(session, "the agent was stopped first", dropped);
        true
    }

    pub fn interrupt_returning_queued(&self, session: SessionId, by: StopBy) -> Option<(Vec<String>, Vec<String>)> {
        let dropped = self.stop(session, by)?;
        let texts = dropped.iter().map(|m| m.text.clone()).collect();
        let ids: Vec<String> = dropped.iter().flat_map(|m| m.client_ids.clone()).collect();
        for m in dropped.iter().filter(|m| !m.client_ids.is_empty()) {
            let notice = Entry::Notice { text: "a queued message was taken back when the agent stopped".into() };
            let _ = self.store.add_message_linked(session, &notice, &m.client_ids);
        }
        let files: Vec<Message> =
            dropped.into_iter().filter(|m| !m.attachments.is_empty()).collect();
        self.not_sent(session, "the agent was stopped first", files);
        Some((texts, ids))
    }

    fn stop(&self, session: SessionId, by: StopBy) -> Option<Vec<Message>> {
        let live = self.live();
        let l = live.get(&session)?;
        l.stop.cancel();
        *l.stopped_by.lock().unwrap_or_else(|e| e.into_inner()) = Some(by);
        l.questions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let dropped = l.inbox.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        Some(dropped)
    }

    pub fn uploads_of(&self, session: SessionId, at: Id) -> Result<Vec<Upload>, StoreError> {
        use base64::Engine;
        let row = self.store.message_row(session, at)?;
        let shown = agentbench_core::shown(std::slice::from_ref(&row));
        let Some(Entry::User { attachments, .. }) = shown.into_iter().map(|m| m.entry).find(|e| matches!(e, Entry::User { .. })) else {
            return Ok(Vec::new());
        };
        attachments
            .iter()
            .map(|a| {
                let (a, data) = self.store.session_attachment(session, a.id)?;
                Ok(Upload { name: a.name, mime: a.mime, data: base64::engine::general_purpose::STANDARD.encode(data) })
            })
            .collect()
    }

    pub fn rewind(
        &self,
        session_id: SessionId,
        at: Id,
        text: Option<&str>,
        attachments: &[Upload],
    ) -> Result<usize, StoreError> {
        if self.is_running(session_id) {
            return Err(StoreError(
                "the session has a running turn, stop it before rewinding".into(),
            ));
        }
        if let Some(why) = self.agents_disabled() {
            return Err(StoreError(format!("{why}: no agent runs here")));
        }
        let session = self.store.session(session_id)?;
        self.check_session_dir(&session)?;
        let agent = self
            .agent(&session.agent)
            .ok_or_else(|| StoreError(format!("no agent named {}", session.agent)))?;
        if !agent.rewinds() {
            return Err(StoreError(format!(
                "{} cannot rewind: it carries its own conversation",
                agent.label()
            )));
        }
        let row = self.store.message_row(session_id, at)?;
        let shown = agentbench_core::shown(std::slice::from_ref(&row));
        if !shown
            .iter()
            .any(|m| matches!(&m.entry, Entry::User { from, .. } if from.is_empty()))
        {
            return Err(StoreError("only a user message of this session can be rewound to".into()));
        }
        let body = agentbench_core::notice::typed_text(text.unwrap_or_default());
        let edit = !body.is_empty() || !attachments.is_empty();
        decode_uploads(attachments)?;
        if attachments.is_empty()
            && let Some((cmd, arg)) = agentbench_core::parse_slash(body)
        {
            self.check_command(&session, cmd.name, arg)?;
        }
        let from = self.rewind_start(session_id, row.id)?;
        let removed = self.store.rewind_from(session_id, from)?;
        self.store.clear_agent_session(session_id)?;
        self.store.set_title_auto(session_id, true)?;
        self.drop_held(session_id);
        let typed: Vec<String> = agentbench_core::shown(&removed)
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, from, .. } if from.is_empty() => {
                    Some(agentbench_core::notice::typed_text(&text).to_string())
                }
                _ => None,
            })
            .collect();
        self.record_rewind(&session, row.id, removed.len(), typed.first().map_or("", String::as_str));
        if self.is_supervisor(&session) {
            crate::ledger::rewound(&self.store, session_id, row.created_at, &typed);
        }
        tracing::info!(
            "rewound session {session_id} from message {}: {} rows removed, {}",
            row.id,
            removed.len(),
            if edit { "sending the edited message" } else { "nothing runs" }
        );
        self.changed.notify_waiters();
        if edit {
            let sent = self.send_inner(&self.store.session(session_id)?, body, attachments, false, None, None);
            if let Err(e) = sent {
                let _ = self.store.restore_rewound(session_id, &removed);
                return Err(e);
            }
        }
        Ok(removed.len())
    }

    fn rewind_start(&self, session: SessionId, at: Id) -> Result<Id, StoreError> {
        let rows = self.store.messages(session, 0)?;
        let before: Vec<_> = rows.iter().take_while(|m| m.id < at).collect();
        let conversation = before.iter().any(|m| match &m.entry {
            Entry::Wire { messages } => messages.iter().any(|s| s.message["role"] != "system"),
            Entry::User { .. } | Entry::Assistant { .. } | Entry::Summary { .. } => true,
            _ => false,
        });
        if !conversation {
            return Ok(0);
        }
        Ok(match before.last() {
            Some(m) if matches!(&m.entry, Entry::Notice { text } if text.ends_with(EXPANDED_NOTICE)) => m.id,
            _ => at,
        })
    }

    fn drop_held(&self, session: SessionId) {
        let _lock = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut held) = self
            .store
            .setting(HELD_SETTING)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str::<Vec<Held>>(&v).ok())
        else {
            return;
        };
        held.retain(|h| h.session != session);
        let _ = self.store.set_setting(HELD_SETTING, &serde_json::to_string(&held).unwrap_or_default());
    }

    fn record_rewind(&self, session: &Session, at: Id, rewound: usize, old_text: &str) {
        let line = format!(
            "the user rewound session {} to message {at}, {rewound} message{} rewound; the old text was: {}",
            session.id,
            if rewound == 1 { "" } else { "s" },
            old_text.trim()
        );
        let _ = self.store.log_autopilot(Some(session.project_id), session.issue_id, &line);
        if let Some(issue) = session.issue_id {
            let _ = self.store.add_comment_local(
                issue,
                &agentbench_core::NewComment { author: Some("agentbench".into()), body: line },
            );
        }
    }

    pub fn answer(
        &self,
        session: SessionId,
        question: &str,
        answers: Vec<String>,
    ) -> Result<(), StoreError> {
        if self.approvals.lock().unwrap_or_else(|e| e.into_inner()).contains_key(question) {
            return Err(StoreError("an approval is decided with one of its choices, not with text".into()));
        }
        self.deliver(session, question, answers)
    }

    fn deliver(
        &self,
        session: SessionId,
        question: &str,
        answers: Vec<String>,
    ) -> Result<(), StoreError> {
        let tx = self
            .live()
            .get(&session)
            .and_then(|l| l.questions.lock().unwrap_or_else(|e| e.into_inner()).remove(question));
        let tx = tx
            .or_else(|| {
                let mut detached = self.detached();
                detached.get(question).filter(|d| d.session == session)?;
                detached.remove(question).map(|d| d.answer)
            })
            .ok_or_else(|| StoreError("that question is no longer waiting".into()))?;
        tx.send(answers).map_err(|_| StoreError("the agent stopped waiting".into()))
    }

    pub fn open_approvals(&self) -> Vec<agentbench_core::OpenApproval> {
        let mut all: Vec<_> = self.approvals.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        all.sort_by_key(|a| a.at);
        all
    }

    pub fn decide_approval(&self, id: &str, choice: usize, reason: &str) -> Result<(), StoreError> {
        let open = self
            .approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| StoreError("that approval is no longer open".into()))?;
        if open.approval.choices.get(choice).is_none() {
            return Err(StoreError(format!("{choice} is not one of the choices")));
        }
        let session: SessionId = open.session_id.parse().map_err(|_| StoreError("bad session".into()))?;
        let reply = vec![format!("{}{choice}", agentbench_core::approval::CHOICE_PREFIX), reason.to_string()];
        self.deliver(session, id, reply)
    }

    fn detached(&self) -> std::sync::MutexGuard<'_, HashMap<String, Detached>> {
        self.detached.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn permits(&self) -> std::sync::MutexGuard<'_, Permits> {
        self.permits.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close_detached_cards(&self) {
        let cards: Vec<Detached> = self.detached().drain().map(|(_, d)| d).collect();
        for card in cards {
            let text = format!("the server restart closed this card before the user answered it, raise it again if it is still wanted: {}", card.asked);
            if let Err(e) = self.store.defer(card.session, "server", None, false, &text) {
                tracing::warn!("could not tell {} its card was closed: {}", card.session, e.0);
            }
        }
    }

    fn routed(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Routed>> {
        self.routed.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn answer_routed(&self, worker: SessionId, answers: Vec<String>) -> Result<(), StoreError> {
        let question = self
            .routed()
            .get(&worker)
            .map(|r| r.question.clone())
            .ok_or_else(|| StoreError("that session has no question waiting on you".into()))?;
        self.answer(worker, &question, answers)
    }

    pub fn escalate_routed(&self, worker: SessionId, recommendation: &str) -> Result<(), StoreError> {
        let routed = self
            .routed()
            .get(&worker)
            .cloned()
            .ok_or_else(|| StoreError("that session has no question waiting on you".into()))?;
        *routed.recommendation.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(recommendation.trim().to_string());
        routed.escalate.notify_one();
        Ok(())
    }

    fn supervisor_of(&self, session: SessionId) -> Option<Session> {
        let parent = self.store.session(session).ok()?.parent?;
        let parent = self.store.session(parent).ok()?;
        self.store.project(parent.project_id).ok()?.supervisor.then_some(parent)
    }

    pub fn send(&self, session: &Session, text: &str) -> Result<(), StoreError> {
        self.send_with(session, text, &[])
    }

    pub fn send_spoken(
        &self,
        session: &Session,
        text: &str,
        uploads: &[Upload],
        voice: bool,
    ) -> Result<(), StoreError> {
        self.send_inner(session, text, uploads, voice, None, None)
    }

    pub fn send_reply(
        &self,
        session: &Session,
        text: &str,
        uploads: &[Upload],
        voice: bool,
        reply_to: Option<Id>,
        client_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let reply_to = match reply_to {
            Some(to) => Some(self.store.shown_id(session.id, to)?),
            None => None,
        };
        let client_id = client_id.map(str::trim).filter(|c| !c.is_empty());
        if let Some(c) = client_id
            && !self.store.claim_client_send(session.id, c)?
        {
            return Ok(());
        }
        let sent = self.send_inner(session, text, uploads, voice, reply_to, client_id);
        if sent.is_err()
            && let Some(c) = client_id
        {
            let _ = self.store.release_client_send(session.id, c);
        }
        sent
    }

    /// Send a message with files attached. The files are kept with the session.
    pub fn send_with(
        &self,
        session: &Session,
        text: &str,
        uploads: &[Upload],
    ) -> Result<(), StoreError> {
        self.send_inner(session, text, uploads, false, None, None)
    }

    fn send_inner(
        &self,
        session: &Session,
        text: &str,
        uploads: &[Upload],
        voice: bool,
        reply_to: Option<Id>,
        client_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let text = text.trim();
        if uploads.is_empty()
            && let Some((cmd, arg)) = agentbench_core::parse_slash(text)
        {
            self.check_command(session, cmd.name, arg)?;
            let linked: Vec<String> = client_id.map(str::to_string).into_iter().collect();
            self.store.add_message_linked(session.id, &Entry::user(text), &linked)?;
            self.changed.notify_waiters();
            return self.command(session, cmd.name, arg);
        }
        let expanded = expand_prompt(&session.cwd, text);
        if let Some(e) = &expanded {
            self.store.add_message(
                session.id,
                &Entry::Notice { text: format!("/{} {EXPANDED_NOTICE}", e.name) },
            )?;
        }
        let text = expanded.as_ref().map_or(text, |e| e.text.trim());
        let tagged;
        let text = if voice && !text.is_empty() {
            tagged = agentbench_core::spoken_prefix(text);
            tagged.as_str()
        } else {
            text
        };
        if self.is_supervisor(session) {
            self.remember_voice(voice);
        }
        let decoded = decode_uploads(uploads)?;
        if text.is_empty() && decoded.is_empty() {
            return Err(StoreError("nothing to send".into()));
        }
        let mut attachments = Vec::new();
        for (u, data) in decoded {
            let name = file_name(&u.name);
            let mime = Some(u.mime.trim())
                .filter(|m| !m.is_empty())
                .or_else(|| agentbench_core::mime_for(&name))
                .unwrap_or("application/octet-stream");
            attachments.push(self.store.add_attachment(session.id, &name, mime, &data)?);
        }
        if self.is_supervisor(session) {
            crate::ledger::delivered(&self.store, session.id, "user", None, if text.is_empty() { "(files)" } else { text });
        }
        self.send_text(
            session,
            Message {
                text: text.to_string(),
                attachments,
                from: Vec::new(),
                voice,
                reply_to,
                client_ids: client_id.map(str::to_string).into_iter().collect(),
            },
            Mode::Chat,
        )
    }

    /// The files of a message, written to a folder of this session's so an agent can read them.
    fn materialise(&self, session: SessionId, attachments: &[Attachment]) -> Vec<Attached> {
        let dir = attachment_dir(session);
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(unix)]
        owner_only(&dir, 0o700);
        attachments
            .iter()
            .filter_map(|a| {
                let path = dir.join(a.file_name());
                if !path.is_file() {
                    let (_, data) = self.store.attachment(a.id).ok()?;
                    std::fs::write(&path, data).ok()?;
                    #[cfg(unix)]
                    owner_only(&path, 0o600);
                }
                Some(Attached { name: a.name.clone(), mime: a.mime.clone(), path })
            })
            .collect()
    }

    fn check_command(&self, session: &Session, name: &str, arg: &str) -> Result<(), StoreError> {
        match name {
            "stop" => Ok(()),
            "clear" if self.is_running(session.id) => Err(StoreError("stop the agent before clearing".into())),
            "clear" => Ok(()),
            "model" => {
                if let Some(pinned) = self.pinned_model(session) {
                    let pinned = pinned.unwrap_or_default();
                    if Some(arg).filter(|m| !m.is_empty()).is_some_and(|m| m != pinned) {
                        return Err(StoreError(format!(
                            "the supervisor is pinned to the supervisor model ({pinned}); change which model that is in settings"
                        )));
                    }
                }
                Ok(())
            }
            "thinking" => {
                let arg = arg.to_lowercase();
                if !arg.is_empty() && !agentbench_core::EFFORTS.contains(&arg.as_str()) {
                    return Err(StoreError(format!(
                        "thinking is one of {}",
                        agentbench_core::EFFORTS.join(", ")
                    )));
                }
                Ok(())
            }
            "title" => {
                if arg.is_empty() && self.titles.as_ref().and_then(|t| t.target()).is_none() {
                    return Err(StoreError(
                        "no title model: set one under [title_model] in agentbench.toml, or give a title: /title my title".into(),
                    ));
                }
                Ok(())
            }
            "compact" if self.is_running(session.id) => {
                Err(StoreError("stop the agent or let it finish before compacting".into()))
            }
            "compact" => Ok(()),
            other => Err(StoreError(format!("/{other} is handled by the window"))),
        }
    }

    fn command(&self, session: &Session, name: &str, arg: &str) -> Result<(), StoreError> {
        let note = |text: String| -> Result<(), StoreError> {
            self.store.add_message(session.id, &Entry::Notice { text })?;
            self.changed.notify_waiters();
            Ok(())
        };
        match name {
            "stop" => {
                if !self.interrupt_by(session.id, StopBy::User) {
                    note("nothing to stop".into())?;
                }
                Ok(())
            }
            "clear" => {
                if self.is_running(session.id) {
                    return Err(StoreError("stop the agent before clearing".into()));
                }
                self.store.add_message(session.id, &Entry::Summary { text: String::new() })?;
                self.store.clear_agent_session(session.id)?;
                self.store.set_title_auto(session.id, true)?;
                self.drop_held(session.id);
                if self.is_supervisor(session) {
                    crate::ledger::cleared(&self.store, session.id);
                }
                note("the agent starts afresh from here; the transcript above is kept".into())
            }
            "model" => {
                let model = Some(arg).filter(|m| !m.is_empty());
                if let Some(pinned) = self.pinned_model(session) {
                    let pinned = pinned.unwrap_or_default();
                    if model.is_some_and(|m| m != pinned) {
                        return Err(StoreError(format!(
                            "the supervisor is pinned to the supervisor model ({pinned}); change which model that is in settings"
                        )));
                    }
                    self.store.set_model(session.id, Some(pinned.as_str()).filter(|m| !m.is_empty()))?;
                    return note(format!("the supervisor stays on {pinned}"));
                }
                self.store.set_model(session.id, model)?;
                if let Some(m) = model {
                    self.take_level_effort(session.id, &session.agent, session.project_id, m)?;
                }
                note(match model {
                    Some(m) => format!("this chat now uses {m}"),
                    None => "this chat now uses the agent's default model".into(),
                })
            }
            "thinking" => {
                let arg = arg.to_lowercase();
                let effort = Some(arg.as_str()).filter(|e| !e.is_empty());
                if let Some(e) = effort
                    && !agentbench_core::EFFORTS.contains(&e)
                {
                    return Err(StoreError(format!(
                        "thinking is one of {}",
                        agentbench_core::EFFORTS.join(", ")
                    )));
                }
                self.store.set_effort(session.id, effort)?;
                note(match effort {
                    Some(e) => format!("this chat now thinks at {e}"),
                    None => "this chat now thinks as set under agent settings".into(),
                })
            }
            "title" => {
                if !arg.is_empty() {
                    self.store.set_title(
                        session.id,
                        &agentbench_core::short_title(arg, 80),
                        true,
                    )?;
                    self.changed.notify_waiters();
                    return Ok(());
                }
                if self.titles.as_ref().and_then(|t| t.target()).is_none() {
                    return Err(StoreError(
                        "no title model: set one under [title_model] in agentbench.toml, or give a title: /title my title".into(),
                    ));
                }
                self.retitle(session.id, true);
                note("asking the title model for a new title".into())
            }
            "compact" => {
                if self.is_running(session.id) {
                    return Err(StoreError(
                        "stop the agent or let it finish before compacting".into(),
                    ));
                }
                let prompt = Message { text: COMPACT_PROMPT.into(), ..Default::default() };
                self.send_text(session, prompt, Mode::Compact)
            }
            other => Err(StoreError(format!("/{other} is handled by the window"))),
        }
    }

    pub fn resume(&self, sessions: &[SessionId]) {
        if self.agents_disabled().is_some() {
            return;
        }
        let _ = self.store.delete_setting(DRAINING_SETTING);
        self.fail_lost_sends();
        let sessions = self.claim_resume(sessions.to_vec());
        let sessions = sessions.as_slice();
        let interrupted = self.take_setting::<SessionId>(INTERRUPTED_SETTING);
        let parked: Vec<SessionId> = self
            .take_setting::<SessionId>(PARKED_SETTING)
            .into_iter()
            .filter(|id| !interrupted.contains(id))
            .collect();
        let mut all: Vec<SessionId> = sessions.iter().copied().filter(|id| !parked.contains(id)).collect();
        for id in interrupted {
            if !all.contains(&id) {
                all.push(id);
            }
        }
        for id in &parked {
            let Ok(session) = self.store.session(*id) else { continue };
            if self.is_running(*id) {
                continue;
            }
            if let Err(e) = self.carry_on(&session) {
                tracing::warn!("could not carry on the parked turn of {id}: {}", e.0);
            }
        }
        crate::process::restarted(&self.store, all.len());
        let note = restart_note(crate::store::now());
        for id in &all {
            let Ok(session) = self.store.session(*id) else { continue };
            if self.superseded(&session) || self.is_running(*id) {
                continue;
            }
            let note = match crate::restart::report_for(&self.store, *id) {
                Some(report) => format!("{note} The restart you asked for {report}."),
                None => note.clone(),
            };
            let msg = Message { text: note, attachments: Vec::new(), from: vec!["server".into()], voice: false, reply_to: None, client_ids: Vec::new() };
            if let Err(e) = self.send_text(&session, msg, Mode::Chat) {
                tracing::warn!("could not resume session {id}: {}", e.0);
            }
        }
        let held = {
            let _lock = self.held.lock().unwrap_or_else(|e| e.into_inner());
            self.take_setting::<Held>(HELD_SETTING)
        };
        for h in held {
            let Ok(session) = self.store.session(h.session) else { continue };
            let msg = Message { text: h.text, attachments: h.attachments, from: h.from, voice: false, reply_to: None, client_ids: h.client_ids };
            if let Err(e) = self.send_text(&session, msg.clone(), Mode::Chat) {
                tracing::warn!("could not send the held message to {}: {}", h.session, e.0);
                self.not_sent(h.session, "it could not be delivered after the restart", vec![msg]);
            }
        }
        let mut done: Vec<SessionId> = all.clone();
        done.extend(parked.iter().copied());
        for id in done {
            self.resume_done(id);
            let _ = self.deliver_deferred(id);
        }
    }

    fn take_setting<T: serde::de::DeserializeOwned>(&self, key: &str) -> Vec<T> {
        let found = self.store.setting(key).ok().flatten();
        if found.is_some() {
            let _ = self.store.delete_setting(key);
        }
        found.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
    }

    pub fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub async fn shut_down(&self, limit: Duration, except: Option<SessionId>) -> agentbench_core::Restarted {
        let mut done = self.drained.lock().await;
        if let Some(d) = done.clone() {
            return d;
        }
        let d = self.drain(limit, except).await;
        *done = Some(d.clone());
        d
    }

    fn hold(&self, session: SessionId, msg: Message) {
        {
            let _lock = self.held.lock().unwrap_or_else(|e| e.into_inner());
            let mut held: Vec<Held> = self
                .store
                .setting(HELD_SETTING)
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default();
            held.push(Held { session, text: msg.text, attachments: msg.attachments, from: msg.from, client_ids: msg.client_ids });
            let _ = self.store.set_setting(HELD_SETTING, &serde_json::to_string(&held).unwrap_or_default());
        }
        let text = "the server is restarting: this message waits and starts after the server restarts".to_string();
        let _ = self.store.add_message(session, &Entry::Notice { text });
        self.changed.notify_waiters();
    }

    pub async fn drain(&self, limit: Duration, except: Option<SessionId>) -> agentbench_core::Restarted {
        self.draining.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.store.set_setting(DRAINING_SETTING, &crate::store::now().to_string());
        self.changed.notify_waiters();
        let busy = |id: &SessionId| self.store.session(*id).is_ok_and(|s| s.status.busy());
        let waited: Vec<SessionId> =
            self.live().keys().copied().filter(|id| Some(*id) != except).filter(busy).collect();
        let deadline = tokio::time::Instant::now() + limit;
        let left = || -> Vec<SessionId> {
            let live = self.live();
            waited.iter().copied().filter(|id| live.contains_key(id)).collect()
        };
        while !left().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let cut = left();
        let parked: Vec<SessionId> = {
            let all = self.parked_turns();
            waited.iter().copied().filter(|id| all.contains(id) && !cut.contains(id)).collect()
        };
        let carried: Vec<SessionId> = self.parked_turns().clone();
        if !carried.is_empty() {
            let _ = self.store.set_setting(PARKED_SETTING, &serde_json::to_string(&carried).unwrap_or_default());
        }
        let mut resumed = cut.clone();
        if let Some(me) = except {
            resumed.push(me);
        }
        if !resumed.is_empty() {
            let _ = self.store.set_setting(INTERRUPTED_SETTING, &serde_json::to_string(&resumed).unwrap_or_default());
        }
        if !cut.is_empty() {
            let text = format!(
                "this turn was interrupted by the server restart after {} s; it resumes when the server is back",
                limit.as_secs()
            );
            for id in &cut {
                let _ = self.store.add_message(*id, &Entry::Notice { text: text.clone() });
                if let Some(l) = self.live().get(id) {
                    l.stop.cancel();
                }
            }
            let wind_down = tokio::time::Instant::now() + WIND_DOWN;
            while !left().is_empty() && tokio::time::Instant::now() < wind_down {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.close_detached_cards();
        self.changed.notify_waiters();
        agentbench_core::Restarted {
            waited: waited.len(),
            finished: waited.len() - cut.len() - parked.len(),
            interrupted: cut.len(),
            restarting: false,
            parked,
            cut,
        }
    }

    fn parked_turns(&self) -> std::sync::MutexGuard<'_, Vec<SessionId>> {
        self.parked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn carry_on(&self, session: &Session) -> Result<(), StoreError> {
        self.dispatch(session, Mode::Chat, |_| Some(Message::default()))
    }

    fn send_text(&self, session: &Session, msg: Message, mode: Mode) -> Result<(), StoreError> {
        if msg.text.is_empty() && msg.attachments.is_empty() {
            return Err(StoreError("nothing to send".into()));
        }
        self.dispatch(session, mode, |_| Some(msg))
    }

    /// Start a turn with what `make` gives, or put it in the inbox of the turn already running.
    /// `make` is told whether one is running, and is called under the lock that decides it.
    fn dispatch(
        &self,
        session: &Session,
        mode: Mode,
        make: impl FnOnce(bool) -> Option<Message>,
    ) -> Result<(), StoreError> {
        if let Some(why) = self.agents_disabled() {
            return Err(StoreError(format!("{why}: no agent runs here")));
        }
        let agent = self
            .agent(&session.agent)
            .ok_or_else(|| StoreError(format!("no agent named {}", session.agent)))?;
        let mut all = self.live();
        if let Some(l) = all.get(&session.id) {
            let Some(msg) = make(true) else { return Ok(()) };
            if !msg.client_ids.is_empty() {
                tracing::info!("message {} of session {} queued behind the running turn", msg.client_ids.join(", "), session.id);
            }
            l.inbox.lock().unwrap_or_else(|e| e.into_inner()).push(msg);
            drop(all);
            self.wake_paused_session(session.id);
            self.store.touch_session(session.id)?;
            self.changed.notify_waiters();
            return Ok(());
        }
        let Some(first) = make(false) else { return Ok(()) };
        if mode == Mode::Chat
            && self.resume_pending(session.id)
            && let Some(source) = first.from.first().filter(|s| s.as_str() != "server")
        {
            drop(all);
            self.store.defer(session.id, source, None, false, &first.text)?;
            self.changed.notify_waiters();
            return Ok(());
        }
        if !self.draining() {
            drop(all);
            self.refresh_node_main(session.id);
            all = self.live();
            if let Some(l) = all.get(&session.id) {
                l.inbox.lock().unwrap_or_else(|e| e.into_inner()).push(first);
                drop(all);
                self.wake_paused_session(session.id);
                self.store.touch_session(session.id)?;
                self.changed.notify_waiters();
                return Ok(());
            }
        }
        if self.draining() {
            drop(all);
            if mode == Mode::Compact {
                return Err(StoreError("the server is restarting; compact once it is back".into()));
            }
            self.hold(session.id, first);
            return Ok(());
        }
        let epoch = self.begin_turn(session.id)?;
        let live = Live {
            stop: CancellationToken::new(),
            stopped_by: Arc::new(Mutex::new(None)),
            inbox: Arc::new(Mutex::new(Vec::new())),
            questions: Arc::new(Mutex::new(HashMap::new())),
        };
        all.insert(session.id, live.clone());
        drop(all);
        let runner = self.clone();
        let session_id = session.id;
        tokio::spawn(runner.drive(agent, session_id, live, epoch, Some(first), mode));
        Ok(())
    }

    async fn drive(
        self,
        agent: Arc<dyn Agent>,
        session_id: SessionId,
        live: Live,
        epoch: i64,
        first: Option<Message>,
        mode: Mode,
    ) {
        let runner = self;
        let Live { stop, stopped_by, inbox, questions } = live;
        let mut gone = false;
        let mut next = first;
        let ran = next.is_some();
        if next.is_none() {
            runner.fold_sections(agent.as_ref(), session_id, &stop, true).await;
            next = runner.next_message(session_id, &inbox, &mut gone);
            if next.is_some() {
                runner.refresh_node_main(session_id);
            }
        }
        while let Some(prompt) = next.take() {
            if stop.is_cancelled() {
                break;
            }
            let session = match runner.store.session(session_id) {
                Ok(s) => s,
                Err(_) => break,
            };
            let status = runner
                .turn(agent.as_ref(), &session, &prompt, &stop, &inbox, &questions, mode)
                .await;
            crate::github::caps::count_session_turn(&runner.store, &session, crate::store::now());
            let held = status == SessionStatus::Idle
                && mode == Mode::Chat
                && runner.hold_for_open_items(&session, &inbox);
            if !held {
                let _ = runner.store.set_status(session_id, status);
            }
            runner.changed.notify_waiters();
            if status == SessionStatus::Idle && mode == Mode::Chat {
                runner.retitle(session_id, false);
            }
            if status != SessionStatus::Idle || mode == Mode::Compact {
                break;
            }
            if runner.full(agent.as_ref(), session_id) {
                runner.fold_sections(agent.as_ref(), session_id, &stop, false).await;
            }
            if runner.full(agent.as_ref(), session_id) {
                let status = runner
                    .auto_compact(agent.as_ref(), session_id, &stop, &inbox, &questions)
                    .await;
                let _ = runner.store.set_status(session_id, status);
                runner.changed.notify_waiters();
                if status != SessionStatus::Idle {
                    break;
                }
            }
            next = runner.next_message(session_id, &inbox, &mut gone);
            if runner.draining()
                && let Some(msg) = next.take()
            {
                runner.hold(session_id, msg);
            }
            if next.is_some() {
                runner.refresh_node_main(session_id);
            }
        }
        // A turn that failed or was stopped never reads what was waiting.
        let left: Vec<Message> =
            inbox.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        if !gone {
            runner.live().remove(&session_id);
        }
        runner.end_turn(session_id, epoch);
        if runner.draining() {
            for msg in left {
                runner.hold(session_id, msg);
            }
        } else if agent.writes_log() && runner.node_parked().contains(&session_id) {
            for msg in left {
                runner.keep_for_the_node(session_id, &msg);
            }
        } else if !left.is_empty() {
            runner.not_sent(session_id, "the turn ended first", left);
        }
        runner.changed.notify_waiters();
        let parked = runner.parked_turns().contains(&session_id) || runner.node_parked().contains(&session_id);
        let who = stopped_by.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(by) = who
            && runner.store.session(session_id).is_ok_and(|s| s.status == SessionStatus::Stopped)
        {
            let _ = runner.store.set_stopped_by(session_id, by.as_str());
        }
        if ran && !parked {
            if let Ok(done) = runner.store.session(session_id)
                && done.status == SessionStatus::Idle
            {
                crate::process::from_reply(&runner.store, &done, &crate::autopilot::last_reply(&runner.store, session_id));
            }
            runner.tell_watchers(session_id);
            if let Ok(done) = runner.store.session(session_id) {
                crate::autopilot::tell_user_driven_finish(&runner, &done);
            }
        }
        if !parked && runner.store.session(session_id).is_ok_and(|s| s.status == SessionStatus::Idle) {
            let _ = runner.deliver_deferred(session_id);
        }
    }

    fn keep_for_the_node(&self, session: SessionId, msg: &Message) {
        let files = self.materialise(session, &msg.attachments);
        let Ok(row) = self.store.add_message_linked(session, &unsent(msg, &msg.text, &files), &msg.client_ids) else {
            return;
        };
        if let Some(to) = msg.reply_to {
            let reply = agentbench_core::Reply { to, status: agentbench_core::ReplyStatus::Answered, issue: None, due: None };
            let _ = self.store.set_reply(row.id, &reply);
        }
    }

    fn next_message(
        &self,
        session_id: SessionId,
        inbox: &Arc<Mutex<Vec<Message>>>,
        gone: &mut bool,
    ) -> Option<Message> {
        let mut all = self.live();
        let queued: Vec<Message> =
            inbox.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        let next = if queued.is_empty() {
            self.digest(session_id, |_| true)
        } else {
            Some(Message {
                voice: queued.iter().any(|m| m.voice),
                reply_to: queued.iter().find_map(|m| m.reply_to),
                client_ids: queued.iter().flat_map(|m| m.client_ids.clone()).collect(),
                text: queued.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n\n"),
                attachments: queued.into_iter().flat_map(|m| m.attachments).collect(),
                from: Vec::new(),
            })
        };
        if next.is_none() {
            all.remove(&session_id);
            *gone = true;
        }
        next
    }

    pub fn fold_idle(&self, now: i64) -> usize {
        if self.draining() || self.agents_disabled().is_some() {
            return 0;
        }
        let Ok(sessions) = self.store.sessions() else { return 0 };
        let mut started = 0;
        for session in sessions {
            if session.status != SessionStatus::Idle {
                continue;
            }
            let Some(agent) = self.agent(&session.agent) else { continue };
            let Some(folding) = agent.folding() else { continue };
            if !session.usage.past(folding.at)
                || now.saturating_sub(session.updated_at) < folding.idle.as_millis() as i64
                || self.folded_at().get(&session.id) == Some(&session.updated_at)
            {
                continue;
            }
            let mut all = self.live();
            if all.contains_key(&session.id) {
                continue;
            }
            let Ok(epoch) = self.begin_turn(session.id) else { continue };
            let live = Live {
                stop: CancellationToken::new(),
                stopped_by: Arc::new(Mutex::new(None)),
                inbox: Arc::new(Mutex::new(Vec::new())),
                questions: Arc::new(Mutex::new(HashMap::new())),
            };
            all.insert(session.id, live.clone());
            drop(all);
            self.folded_at().insert(session.id, session.updated_at);
            started += 1;
            let runner = self.clone();
            let id = session.id;
            tokio::spawn(async move {
                runner.clone().drive(agent, id, live, epoch, None, Mode::Chat).await;
                if let Ok(after) = runner.store.session(id) {
                    runner.folded_at().insert(id, after.updated_at);
                }
            });
        }
        started
    }

    fn folded_at(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, i64>> {
        self.folded.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn fold_sections(
        &self,
        agent: &dyn Agent,
        id: SessionId,
        stop: &CancellationToken,
        idle: bool,
    ) {
        if agent.folding().is_none() {
            return;
        }
        let mut rounds = 0;
        while rounds < MAX_FOLDS && (idle && rounds == 0 || !idle && self.full(agent, id)) {
            rounds += 1;
            if !self.fold_once(agent, id, stop, idle).await {
                break;
            }
        }
    }

    async fn fold_once(
        &self,
        agent: &dyn Agent,
        id: SessionId,
        stop: &CancellationToken,
        idle: bool,
    ) -> bool {
        let Ok(session) = self.store.session(id) else { return false };
        let entries: Vec<Entry> = self
            .store
            .messages(id, 0)
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.entry)
            .collect();
        let chosen = match self.pinned_model(&session) {
            Some(pinned) => pinned,
            None => session.model.clone(),
        };
        let model = self.cli_model(&session.agent, chosen.as_deref());
        let folded = tokio::select! {
            _ = stop.cancelled() => return false,
            done = agent.fold(id, &entries, model.as_deref(), stop) => done,
        };
        if stop.is_cancelled() {
            return false;
        }
        match folded {
            Ok(Some(f)) => {
                let _ = self.store.add_message(
                    id,
                    &Entry::Section { text: f.text, covers: f.covers, topic: f.topic.clone() },
                );
                let while_idle = if idle { " while idle" } else { "" };
                let _ = self.store.add_message(
                    id,
                    &Entry::Notice {
                        text: format!(
                            "folded {} older messages (topic: {}) into a summary{while_idle}",
                            f.covers, f.topic
                        ),
                    },
                );
                if f.before > 0 {
                    let context = session.usage.context as u128 * f.after as u128 / f.before as u128;
                    let _ = self.store.set_context(id, context as u64);
                }
                self.changed.notify_waiters();
                true
            }
            Ok(None) => false,
            Err(e) => {
                let _ = self
                    .store
                    .add_message(id, &Entry::Warning { text: format!("could not fold the older messages: {e}") });
                self.changed.notify_waiters();
                false
            }
        }
    }

    fn tell_watchers(&self, finished: SessionId) {
        let Ok(mut watchers) = self.store.take_watchers(finished) else { return };
        let Ok(done) = self.store.session(finished) else { return };
        let grouped = crate::swarm::finished(self, &done);
        let quiet = matches!(done.stopped_by.as_deref(), Some("user") | Some("supervisor"));
        if quiet {
            let stopped_by_its_parent = done.stopped_by.as_deref() == Some("supervisor")
                && !self.store.workers().is_ok_and(|w| w.iter().any(|w| w.session == finished));
            if let Some(parent) = done.parent.filter(|_| stopped_by_its_parent) {
                let text = format!("Session {finished} (\"{}\") was stopped.", done.title);
                crate::ledger::child_stopped(&self.store, parent, finished, &text);
                if let Some(parent) = self.store.session(parent).ok().filter(|p| !self.is_supervisor(p) && !self.is_running(p.id)) {
                    let _ = self.tell(&parent, &text, Origin::new("watch", Some(finished)));
                }
            }
            return;
        }
        if let Some(parent) = done.parent {
            if self.store.session(parent).is_err() {
                self.hand_up(&done);
            } else if grouped {
                watchers.retain(|w| *w != parent);
            } else if !watchers.contains(&parent) {
                watchers.push(parent);
            }
            let asked_by_autopilot = done.status == SessionStatus::Idle
                && self.store.workers().is_ok_and(|w| w.iter().any(|w| w.session == finished));
            if asked_by_autopilot {
                watchers.retain(|w| *w != parent);
            }
        }
        if watchers.is_empty() {
            return;
        }
        let plain = format!(
            "Session {finished} (\"{}\", project {}) changed state to {}. Read its reply with read_session.",
            done.title,
            done.project_id,
            done.status.as_str(),
        );
        let child_plain = format!(
            "{plain} Its last reply: {}",
            crate::autopilot::last_reply(&self.store, finished).chars().take(400).collect::<String>(),
        );
        for id in watchers {
            if let Ok(watcher) = self.store.session(id) {
                let judges = done.parent == Some(id)
                    && done.status == SessionStatus::Idle
                    && self.store.project(watcher.project_id).is_ok_and(|p| p.supervisor);
                if judges && crate::autopilot::already_judged(&self.store, &done) {
                    continue;
                }
                let (text, source) = if judges {
                    (crate::autopilot::judge_request(&self.store, &done), "judge")
                } else if done.parent == Some(id) {
                    (child_plain.clone(), "watch")
                } else {
                    (plain.clone(), "watch")
                };
                if done.parent == Some(id) && !judges {
                    crate::ledger::child_stopped(&self.store, id, finished, &plain);
                }
                let _ = self.tell(&watcher, &text, Origin::new(source, Some(finished)));
            }
        }
    }

    /// Whether the chat has outgrown the agent's context enough to summarise it now.
    fn full(&self, agent: &dyn Agent, id: SessionId) -> bool {
        self.store.session(id).is_ok_and(|s| s.usage.past(agent.compact_at()))
    }

    /// Summarise a chat that has filled up, so the next turn starts from the summary.
    async fn auto_compact(
        &self,
        agent: &dyn Agent,
        id: SessionId,
        stop: &CancellationToken,
        inbox: &Arc<Mutex<Vec<Message>>>,
        questions: &Waiting,
    ) -> SessionStatus {
        let Ok(session) = self.store.session(id) else { return SessionStatus::Failed };
        let used = session.usage.fill().unwrap_or_default();
        let _ = self.store.add_message(
            id,
            &Entry::Notice {
                text: format!("the context is {:.0}% full, so it is being compacted", used * 100.0),
            },
        );
        let prompt = Message { text: COMPACT_PROMPT.into(), ..Default::default() };
        self.turn(agent, &session, &prompt, stop, inbox, questions, Mode::Compact).await
    }

    fn cli_model(&self, agent: &str, chosen: Option<&str>) -> Option<String> {
        let chosen = chosen.map(str::trim).filter(|m| !m.is_empty())?;
        match agentbench_core::level_word(chosen).filter(|_| matches!(agent, "claude" | "codex")) {
            Some(level) => crate::providers::level_model(&self.store, agent, level),
            None => Some(chosen.to_string()),
        }
    }

    fn pinned_model(&self, session: &Session) -> Option<Option<String>> {
        let project = self.store.project(session.project_id).ok()?;
        project.supervisor.then(|| crate::providers::supervisor_model(&self.store, &session.agent))
    }

    fn context(&self, session: &Session) -> Context {
        let project = self.store.project(session.project_id).ok();
        let branch = self.store.worktree(session.worktree_id).ok().and_then(|w| w.branch);
        let base = self.base.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let home = project.as_ref().is_some_and(|p| p.home);
        let supervisor = project.as_ref().is_some_and(|p| p.supervisor);
        let on_node = self.store.node_of_path(&session.cwd).ok().flatten().is_some();
        let command_heavy = session
            .issue_id
            .and_then(|i| self.store.issue(i).ok())
            .is_some_and(|i| i.labels.iter().any(|l| l.eq_ignore_ascii_case(agentbench_core::commands::COMMAND_HEAVY_LABEL)));
        Context {
            scratch_home: self.scratch_home.clone().filter(|_| !on_node),
            target_dir: project
                .as_ref()
                .filter(|_| !on_node)
                .and_then(|p| crate::target_dirs::session_dir(&self.store, &p.name, session.issue_id, session.id)),
            on_node,
            command_heavy,
            session: session.id,
            project_id: session.project_id,
            project: project.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
            project_path: project.map(|p| p.path).unwrap_or_default(),
            branch,
            home,
            supervisor,
            issue: session.issue_id,
            untrusted_issue: !supervisor && session.issue_id.and_then(|i| self.store.issue(i).ok()).is_some_and(|i| i.trust.is_untrusted()),
            api_url: base.url,
            token: if supervisor { base.token } else { crate::scope::mint(&base.token, session.id) },
            notes: self.store.notes(session.project_id).unwrap_or_default(),
            global_notes: self.store.global_notes().unwrap_or_default(),
            automation: if supervisor { crate::autopilot::summary(&self.store) } else { String::new() },
            quota: if supervisor { self.quotas.summary(crate::store::now()) } else { String::new() },
            vision: if supervisor {
                crate::autopilot::visions(&self.store)
            } else {
                self.store
                    .vision(session.project_id)
                    .ok()
                    .flatten()
                    .map(|v| v.brief())
                    .unwrap_or_default()
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn turn(
        &self,
        agent: &dyn Agent,
        session: &Session,
        msg: &Message,
        stop: &CancellationToken,
        inbox: &Arc<Mutex<Vec<Message>>>,
        questions: &Waiting,
        mode: Mode,
    ) -> SessionStatus {
        let history: Vec<Entry> = self
            .store
            .messages_since_summary(session.id)
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.entry)
            .collect();
        let carrying_on = mode == Mode::Chat && msg.text.is_empty() && msg.attachments.is_empty();
        let entry = match mode {
            Mode::Chat if carrying_on => Entry::Notice { text: CARRY_ON_NOTICE.into() },
            Mode::Chat => msg.entry(),
            Mode::Compact => Entry::Notice { text: "compacting the conversation".into() },
        };
        let linked: &[String] = if mode == Mode::Chat && !carrying_on { &msg.client_ids } else { &[] };
        let Ok(prompt_row) = self.store.add_message_linked(session.id, &entry, linked) else {
            return SessionStatus::Failed;
        };
        if let Some(to) = msg.reply_to.filter(|_| mode == Mode::Chat) {
            let _ = self.store.set_reply(
                prompt_row.id,
                &agentbench_core::Reply { to, status: agentbench_core::ReplyStatus::Answered, issue: None, due: None },
            );
        }
        if mode == Mode::Chat {
            crate::autopilot::clear_final_message(&self.store, session.id);
        }
        let summary = history.iter().rev().find_map(|e| match e {
            Entry::Summary { text } => Some(text.clone()),
            _ => None,
        });
        let fresh_after_summary =
            session.agent_session.is_none() && summary.as_ref().is_some_and(|s| !s.is_empty());
        let prompt = msg.text.as_str();
        let pending_text;
        let prompt = match self.pending_for(session, mode) {
            Some(block) => {
                pending_text = format!("{block}\n\n{prompt}");
                pending_text.as_str()
            }
            None => prompt,
        };
        let spoken_text = styled_for_voice(
            prompt,
            mode == Mode::Chat && self.spoken(session, msg),
            self.is_supervisor(session),
        );
        let prompt = spoken_text.as_str();
        let prompt_text;
        let prompt = if fresh_after_summary && !agent.steerable() {
            prompt_text = format!(
                "Here is a summary of our conversation so far. Carry on from it.\n\n{}\n\n---\n\n{prompt}",
                summary.unwrap_or_default()
            );
            prompt_text.as_str()
        } else {
            prompt
        };
        let files = self.materialise(session.id, &msg.attachments);
        let _ = self.store.set_status(session.id, SessionStatus::Running);
        if mode == Mode::Chat {
            crate::ledger::worker_resumed(&self.store, session.id);
        }
        crate::quota::set_paused(&self.store, session.id, None);
        self.changed.notify_waiters();
        let cwd = PathBuf::from(&session.cwd);
        if mode == Mode::Chat && self.node_stalled(session.id) {
            if agent.writes_log() && !carrying_on {
                let _ = self.store.update_message(prompt_row.id, &unsent(msg, prompt, &files));
            }
            let _ = self.store.add_message(
                session.id,
                &Entry::Notice { text: "node lost: this turn is parked until its node is back".into() },
            );
            self.node_parked().push(session.id);
            self.changed.notify_waiters();
            return SessionStatus::Running;
        }
        let context = self.context(session);
        let resume = session.agent_session.as_deref().filter(|_| agent.resumable());
        let chosen = match self.pinned_model(session) {
            Some(pinned) => {
                if pinned != session.model {
                    let _ = self.store.set_model(session.id, pinned.as_deref());
                }
                pinned
            }
            None => session.model.clone(),
        };
        let cli_model = self.cli_model(&session.agent, chosen.as_deref());
        let turn = Turn {
            prompt,
            files: &files,
            cwd: &cwd,
            model: cli_model.as_deref(),
            effort: session.effort.as_deref(),
            resume,
            history: &history,
            context: &context,
        };
        let _ = self.store.delete_setting(&crate::checkin::looping_key(session.id));
        let sink = Sink {
            store: self.store.clone(),
            session: session.id,
            changed: self.changed.clone(),
            state: Mutex::new(SinkState {
                capture: mode == Mode::Compact,
                raw: agent.writes_log(),
                prompt: msg.attachments.clone(),
                from: msg.from.clone(),
                typed: (mode == Mode::Chat && !carrying_on).then_some(prompt_row.id),
                ..SinkState::default()
            }),
            stop: stop.clone(),
            inbox: inbox.clone(),
            questions: questions.clone(),
            steerable: agent.steerable(),
            api: self.api.clone(),
            runner: self.clone(),
            began: Instant::now(),
            watched: mode == Mode::Chat && (session.issue_id.is_some() || session.parent.is_some()),
        };
        let result = agent.run(&turn, &sink).await;
        sink.flush();
        let errored = sink.state.lock().unwrap_or_else(|e| e.into_inner()).errored;
        let unavailable = sink.lock().unavailable;
        let needs_fresh = sink.lock().needs_fresh_session;
        let misbehaving = sink.lock().route_misbehaving;
        if stop.is_cancelled() {
            sink.entry(Entry::Notice { text: "stopped".into() });
            return SessionStatus::Stopped;
        }
        if sink.lock().parked {
            if self.draining() {
                self.parked_turns().push(session.id);
            } else {
                let _ = self.store.add_message(
                    session.id,
                    &Entry::Notice { text: "node lost: this turn is parked until its node is back".into() },
                );
                self.node_parked().push(session.id);
            }
            return SessionStatus::Running;
        }
        if mode == Mode::Compact && result.is_ok() && !errored {
            let text = std::mem::take(&mut sink.lock().captured);
            if text.trim().is_empty() {
                sink.entry(Entry::Error { text: "the agent gave no summary".into() });
                return SessionStatus::Failed;
            }
            let _ = self
                .store
                .add_message(session.id, &Entry::Summary { text: text.trim().to_string() });
            let _ = self.store.clear_agent_session(session.id);
            self.changed.notify_waiters();
            return SessionStatus::Idle;
        }
        if mode == Mode::Chat && result.is_ok() && !errored && sink.ends_with_a_summary() {
            sink.entry(Entry::Error { text: SUMMARY_NOT_A_REPLY.into() });
            return SessionStatus::Failed;
        }
        match result {
            Ok(()) if !errored => SessionStatus::Idle,
            Ok(()) if misbehaving => SessionStatus::Idle,
            Ok(()) => SessionStatus::Failed,
            Err(e) => {
                if !e.is_empty() {
                    sink.entry(Entry::Error { text: e });
                }
                if needs_fresh {
                    SessionStatus::Stopped
                } else if unavailable {
                    SessionStatus::Unavailable
                } else {
                    SessionStatus::Failed
                }
            }
        }
    }
}

fn clock(ms: i64) -> String {
    let secs = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn label(d: &Deferred) -> String {
    match d.worker {
        Some(w) => format!("{} {w}", d.source),
        None => d.source.clone(),
    }
}

/// Messages that waited for an idle session, as one: oldest first, repeats dropped, and only the
/// newest `DIGEST_MAX` written out.
fn rank(source: &str) -> u8 {
    match source.split_whitespace().next().unwrap_or_default() {
        "user" => 0,
        "judge" => 1,
        "check_in" => 2,
        _ => 3,
    }
}

fn digest_of(all: Vec<Deferred>) -> Message {
    let mut kept: Vec<Deferred> = Vec::new();
    for d in all {
        if !kept.iter().any(|k| k.worker == d.worker && k.source == d.source && k.text == d.text) {
            kept.push(d);
        }
    }
    let folded = kept.len().saturating_sub(DIGEST_MAX);
    let mut older_labels: Vec<String> = kept[..folded].iter().map(label).collect();
    let mut shown = kept.split_off(folded);
    shown.sort_by_key(|d| rank(&d.source));
    let mut from: Vec<String> = Vec::new();
    for d in kept.iter().chain(shown.iter()) {
        let l = label(d);
        if !from.contains(&l) {
            from.push(l);
        }
    }
    let mut lines = match kept.len() + shown.len() {
        1 => Vec::new(),
        n => vec![format!("{n} messages for you, sent while you were busy, numbered with user messages first, then judge requests, then check-ins and the rest, oldest first within each:")],
    };
    if folded > 0 {
        lines.push(format!(
            "({folded} older ones are folded in and not repeated here, from: {})",
            std::mem::take(&mut older_labels).join(", ")
        ));
    }
    let numbered = shown.len() > 1;
    for (n, d) in shown.iter().enumerate() {
        let at = if numbered { format!("{}. ", n + 1) } else { String::new() };
        lines.push(format!("{at}{}", agentbench_core::notice::digest_entry(&clock(d.created_at), &label(d), &d.text)));
    }
    Message { text: lines.join("\n\n"), attachments: Vec::new(), from, voice: false, reply_to: None, client_ids: Vec::new() }
}

/// A name safe to write to disk and show: the last part of what was sent, never empty.
const EXPANDED_NOTICE: &str = "expanded from a prompt template";

fn decode_uploads(uploads: &[Upload]) -> Result<Vec<(&Upload, Vec<u8>)>, StoreError> {
    use base64::Engine;
    if uploads.len() > agentbench_core::ATTACHMENTS_MAX {
        return Err(StoreError(format!("at most {} files go with one message", agentbench_core::ATTACHMENTS_MAX)));
    }
    uploads
        .iter()
        .map(|u| {
            let data = base64::engine::general_purpose::STANDARD
                .decode(u.data.trim())
                .map_err(|e| StoreError(format!("{} is not base64: {e}", u.name)))?;
            if data.len() > agentbench_core::ATTACHMENT_MAX {
                return Err(StoreError(format!("{} is over {} MB", u.name, agentbench_core::ATTACHMENT_MAX >> 20)));
            }
            Ok((u, data))
        })
        .collect()
}

fn file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let clean: String =
        base.chars().filter(|c| !c.is_control()).collect::<String>().chars().take(120).collect();
    if clean.is_empty() || clean == "." || clean == ".." { "file".to_string() } else { clean }
}

fn unsent(msg: &Message, text: &str, files: &[Attached]) -> Entry {
    let message = serde_json::json!({ "role": "user", "content": crate::agent::with_files(text, files) });
    let said = agentbench_core::Said::Typed { attachments: msg.attachments.clone(), from: msg.from.clone() };
    Entry::Wire { messages: vec![agentbench_core::Sent { message, said, media: Vec::new() }] }
}

fn restart_note(at: i64) -> String {
    format!("{}{} UTC; continue where you left off.", agentbench_core::notice::RESTART_NOTE, &clock(at)[..5])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Chat,
    Compact,
}

#[derive(Default)]
struct SinkState {
    capture: bool,
    raw: bool,
    prompt: Vec<Attachment>,
    from: Vec<String>,
    typed: Option<Id>,
    captured: String,
    text: Option<(Id, String)>,
    dirty: Option<Instant>,
    thinking: Option<(Id, String)>,
    tools: HashMap<String, (Id, serde_json::Value)>,
    tails: HashMap<String, String>,
    media: HashMap<String, Vec<agentbench_core::ToolMedia>>,
    errored: bool,
    parked: bool,
    needs_fresh_session: bool,
    route_misbehaving: bool,
    outage: Option<Id>,
    unavailable: bool,
    progress: crate::agent::progress::Watchdog,
}

struct Sink {
    store: Store,
    session: SessionId,
    changed: Arc<Notify>,
    state: Mutex<SinkState>,
    stop: CancellationToken,
    inbox: Arc<Mutex<Vec<Message>>>,
    questions: Waiting,
    steerable: bool,
    runner: Runner,
    api: Arc<dyn Api>,
    began: Instant,
    watched: bool,
}

impl Sink {
    fn watch_progress(&self, tool: &str) {
        if !self.watched || !self.steerable {
            return;
        }
        let nudge = self.lock().progress.observe(tool, self.began.elapsed());
        let key = format!("no_plan_{}", self.session);
        match nudge {
            None => {
                if !crate::agent::progress::reads_only(tool) && self.store.setting(&key).ok().flatten().is_some() {
                    let _ = self.store.delete_setting(&key);
                }
            }
            Some(crate::agent::progress::Nudge::Remind(n)) => {
                let _ = self.store.set_setting(&key, &n.to_string());
                let text = crate::agent::progress::reminder(n);
                self.inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Message { text, ..Default::default() });
            }
            Some(crate::agent::progress::Nudge::Escalate(n)) => {
                let _ = self.store.set_setting(&key, &n.to_string());
                let text = format!(
                    "Session {} has made {n} read-only calls with no plan and no edit. Tell it to write its steps with todo_write, or stop it.",
                    self.session
                );
                for id in self.store.watchers(self.session).unwrap_or_default() {
                    if let Ok(watcher) = self.store.session(id) {
                        let origin = Origin::new("watchdog", Some(self.session)).urgent(true);
                        let _ = self.runner.tell(&watcher, &text, origin);
                    }
                }
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SinkState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn entry(&self, entry: Entry) -> Option<Id> {
        self.entry_linked(entry, &[])
    }

    fn entry_linked(&self, entry: Entry, client_ids: &[String]) -> Option<Id> {
        self.flush();
        let mut st = self.lock();
        st.text = None;
        st.thinking = None;
        if matches!(entry, Entry::Error { .. }) {
            st.errored = true;
        }
        drop(st);
        let id = self.store.add_message_linked(self.session, &entry, client_ids).ok().map(|m| m.id);
        self.changed.notify_waiters();
        id
    }

    fn outage(&self, text: String) {
        if text.is_empty() {
            self.lock().outage = None;
            return;
        }
        let entry = Entry::Warning { text };
        let known = self.lock().outage;
        match known {
            Some(id) => {
                let _ = self.store.update_message(id, &entry);
            }
            None => {
                let id = self.entry(entry);
                self.lock().outage = id;
            }
        }
        self.changed.notify_waiters();
    }

    fn ends_with_a_summary(&self) -> bool {
        self.lock().text.as_ref().is_some_and(|(_, text)| compaction_dump(text))
    }

    fn flush(&self) {
        let mut st = self.lock();
        if st.dirty.take().is_none() {
            return;
        }
        if let Some((id, text)) = &st.text {
            let _ = self.store.update_message(*id, &Entry::Assistant { text: text.clone() });
        }
        if let Some((id, text)) = &st.thinking {
            let _ = self.store.update_message(*id, &Entry::Thinking { text: text.clone() });
        }
        drop(st);
        self.changed.notify_waiters();
    }

    fn append(&self, delta: &str, thinking: bool) {
        let mut st = self.lock();
        if st.capture {
            if !thinking {
                st.captured.push_str(delta);
            }
            return;
        }
        let slot = if thinking { &mut st.thinking } else { &mut st.text };
        if let Some((_, text)) = slot {
            text.push_str(delta);
            let due = st.dirty.get_or_insert_with(Instant::now).elapsed() >= TEXT_FLUSH;
            drop(st);
            if due {
                self.flush();
            }
            return;
        }
        let delta = delta.trim_start().to_string();
        if delta.is_empty() {
            return;
        }
        drop(st);
        let entry = if thinking {
            Entry::Thinking { text: delta.clone() }
        } else {
            Entry::Assistant { text: delta.clone() }
        };
        self.flush();
        let mut st = self.lock();
        if thinking {
            st.text = None;
        } else {
            st.thinking = None;
        }
        drop(st);
        let id = self.store.add_message(self.session, &entry).ok().map(|m| m.id);
        self.changed.notify_waiters();
        let mut st = self.lock();
        let slot = if thinking { &mut st.thinking } else { &mut st.text };
        *slot = id.map(|id| (id, delta));
    }
}

impl Sink {
    fn urgent(&self) -> Option<Message> {
        let after = self
            .store
            .setting(URGENT_AFTER_SETTING)
            .ok()
            .flatten()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(URGENT_AFTER_DEFAULT);
        if self.began.elapsed() < Duration::from_secs(after) {
            return None;
        }
        self.runner.digest(self.session, |d| d.urgent)
    }

    fn pictures_removed(&self, note: &str) {
        self.rewrite(|entry| agentbench_core::remove_pictures_from(entry, note));
    }

    fn trimmed(&self, trims: &[agentbench_core::Trim]) {
        self.rewrite(|entry| agentbench_core::apply_trims_to(entry, trims));
    }

    fn rewrite(&self, mut change: impl FnMut(&mut Entry) -> bool) {
        if self.lock().capture || !self.lock().raw {
            return;
        }
        self.flush();
        let Ok(rows) = self.store.messages(self.session, 0) else { return };
        for mut row in rows {
            if change(&mut row.entry) {
                let _ = self.store.update_message(row.id, &row.entry);
            }
        }
        self.changed.notify_waiters();
    }

    fn sent(&self, mut messages: Vec<agentbench_core::Sent>) {
        if self.lock().capture || !self.lock().raw {
            return;
        }
        self.flush();
        let mut st = self.lock();
        let mut typed = None;
        for s in &mut messages {
            if s.message["role"] == "tool"
                && let Some(media) = s.message["tool_call_id"].as_str().and_then(|id| st.media.remove(id))
            {
                s.media = media;
            }
            if let agentbench_core::Said::Typed { attachments, from } = &mut s.said {
                *attachments = std::mem::take(&mut st.prompt);
                *from = std::mem::take(&mut st.from);
                typed = st.typed.take();
            }
        }
        let streamed = match messages.first() {
            Some(s) if s.said == agentbench_core::Said::Kept => None,
            Some(s) if s.message["role"] == "assistant" => st.text.take().map(|(id, _)| id),
            Some(s) if s.message["role"] == "system" => st.typed.take(),
            _ => typed,
        };
        st.thinking = None;
        drop(st);
        let entry = Entry::Wire { messages };
        match streamed {
            Some(id) => {
                let _ = self.store.update_message(id, &entry);
            }
            None => {
                let _ = self.store.add_message(self.session, &entry);
            }
        }
        self.changed.notify_waiters();
    }

    fn tell_supervisor(&self, supervisor: &Session, asked: &str, answerable: bool) {
        let me = self.store.session(self.session).ok();
        let title = me.as_ref().map(|m| m.title.clone()).unwrap_or_default();
        let issue = me
            .and_then(|m| m.issue_id)
            .map(|i| format!(", issue #{i}"))
            .unwrap_or_default();
        let how = if answerable {
            format!(
                "Reply with answer_session id={} answer=..., or escalate_question id={} recommendation=... to put it to the user. Decide yourself when you can.",
                self.session, self.session
            )
        } else {
            "This goes to the user; you are only told.".to_string()
        };
        let text = format!("Worker {} (\"{title}\"{issue}) asks:\n{asked}\n{how}", self.session);
        let origin = Origin::new("question", Some(self.session)).urgent(!answerable);
        let _ = self.runner.tell(supervisor, &text, origin);
    }

    fn tell_parent_waiting(&self, asked: &str) {
        let Some(me) = self.store.session(self.session).ok() else { return };
        let Some(parent) = me.parent.and_then(|p| self.store.session(p).ok()) else { return };
        let text = format!(
            "Session {} (\"{}\", project {}) changed state to waiting on a question: {asked}",
            me.id, me.title, me.project_id
        );
        let _ = self.runner.tell(&parent, &text, Origin::new("watch", Some(me.id)));
    }

    async fn wait(
        &self,
        id: &str,
        open: Entry,
        answered: impl FnOnce(&[String]) -> Entry + Send + 'static,
        card: Option<OpenGuard>,
        then: Option<(String, serde_json::Value)>,
    ) -> Result<Vec<String>, String> {
        let (tx, rx) = oneshot::channel();
        self.questions.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), tx);
        let secret = match &open {
            Entry::Question { question, .. } => question.secret,
            Entry::Questions { questions, .. } => questions.iter().any(|q| q.secret),
            Entry::Approval { .. } => true,
            _ => false,
        };
        let can_wait_outside_the_turn = !secret || matches!(open, Entry::Approval { .. });
        let holds_a_supervisor = can_wait_outside_the_turn
            && self.store.session(self.session).is_ok_and(|s| self.runner.is_supervisor(&s));
        let supervisor = self.runner.supervisor_of(self.session);
        let asked = describe_question(&open);
        let msg = self.entry(open);
        let mut rx = rx;
        let mut early = None;
        if let Some(sup) = supervisor.as_ref().filter(|_| !secret) {
            let routed = Routed {
                question: id.to_string(),
                escalate: Arc::new(Notify::new()),
                recommendation: Arc::new(Mutex::new(None)),
            };
            self.runner.routed().insert(self.session, routed.clone());
            self.tell_supervisor(sup, &asked, true);
            let patience = Duration::from_secs(
                self.store
                    .setting(SUPERVISOR_PATIENCE_SETTING)
                    .ok()
                    .flatten()
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(SUPERVISOR_PATIENCE_DEFAULT),
            );
            tokio::select! {
                _ = self.stop.cancelled() => early = Some(Err("stopped".to_string())),
                _ = tokio::time::sleep(patience) => {}
                _ = routed.escalate.notified() => {}
                a = &mut rx => early = Some(a.map_err(|_| "the question was withdrawn".to_string())),
            }
            self.runner.routed().remove(&self.session);
            if early.is_none() {
                let note = routed
                    .recommendation
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .map(|r| format!("the supervisor recommends: {r}"))
                    .unwrap_or_else(|| "the supervisor did not answer, so it is yours".into());
                self.entry(Entry::Notice { text: note });
            }
        } else if let Some(sup) = supervisor.as_ref() {
            self.tell_supervisor(sup, &asked, false);
        }
        if supervisor.is_none() {
            self.tell_parent_waiting(&asked);
        }
        let answer = match early {
            Some(a) => a,
            None => {
                let _ = self.store.set_status(self.session, SessionStatus::Waiting);
                crate::tools::desktop_notice("needs you", "a chat is waiting for your answer");
                self.changed.notify_waiters();
                let first = tokio::select! {
                    _ = self.stop.cancelled() => Some(Err("stopped".to_string())),
                    _ = tokio::time::sleep(ANSWER_PATIENCE) => Some(Err("nobody answered in a day".to_string())),
                    a = &mut rx => Some(a.map_err(|_| "the question was withdrawn".to_string())),
                    _ = self.messages_waiting(), if holds_a_supervisor => None,
                };
                match first {
                    Some(a) => a,
                    None => {
                        let sender = self.questions.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
                        match sender {
                            Some(answer) => {
                                let detached = Detached { session: self.session, asked: asked.clone(), answer };
                                self.runner.detached().insert(id.to_string(), detached);
                                self.answer_later(id.to_string(), asked, rx, msg, answered, card, then);
                                let _ = self.store.set_status(self.session, SessionStatus::Running);
                                self.changed.notify_waiters();
                                return Err(format!(
                                    "{} the user has not answered and messages are waiting for you. The card stays with them and their answer reaches you as a message. Do not raise it again. End your turn now.",
                                    agent_native::gate::STILL_OPEN
                                ));
                            }
                            None => rx.await.map_err(|_| "the question was withdrawn".to_string()),
                        }
                    }
                }
            }
        };
        self.questions.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        if let (Some(m), Ok(a)) = (msg, &answer) {
            let _ = self.store.update_message(m, &answered(a));
        }
        let _ = self.store.set_status(self.session, SessionStatus::Running);
        self.changed.notify_waiters();
        answer
    }
}

fn describe_question(open: &Entry) -> String {
    let one = |q: &Question| {
        if q.options.is_empty() {
            q.text.clone()
        } else {
            format!("{} (options: {})", q.text, q.options.join(" | "))
        }
    };
    match open {
        Entry::Question { question, .. } => one(question),
        Entry::Questions { questions, .. } => questions
            .iter()
            .enumerate()
            .map(|(i, q)| format!("{}. {}", i + 1, one(q)))
            .collect::<Vec<_>>()
            .join("\n"),
        Entry::Approval { approval, .. } => approval.text(),
        _ => String::new(),
    }
}

impl Sink {
    async fn ask_one(&self, question: Question) -> Result<String, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let open = Entry::Question { id: id.clone(), question: question.clone(), answer: None };
        let row = id.clone();
        let answered = move |a: &[String]| Entry::Question {
            id: row,
            answer: Some(if question.secret {
                agentbench_core::SECRET_SHOWN.into()
            } else {
                a.join(", ")
            }),
            question,
        };
        let answers = self.wait(&id, open, answered, None, None).await?;
        Ok(answers.join(", "))
    }

    async fn messages_waiting(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let typed = !self.inbox.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            if typed || self.store.deferred(self.session).is_ok_and(|d| !d.is_empty()) {
                return;
            }
            changed.await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_later(
        &self,
        id: String,
        asked: String,
        answer: oneshot::Receiver<Vec<String>>,
        row: Option<Id>,
        answered: impl FnOnce(&[String]) -> Entry + Send + 'static,
        card: Option<OpenGuard>,
        then: Option<(String, serde_json::Value)>,
    ) {
        let (runner, api, session) = (self.runner.clone(), self.api.clone(), self.session);
        tokio::spawn(async move {
            let Ok(Ok(answers)) = tokio::time::timeout(ANSWER_PATIENCE, answer).await else {
                runner.detached().remove(&id);
                return;
            };
            if let Some(late) = runner.permits().get_mut(&(session, asked.clone())) {
                *late = Some(answers.join(", "));
            }
            let entry = answered(&answers);
            if let Some(row) = row {
                let _ = runner.store.update_message(row, &entry);
            }
            drop(card);
            let text = match &entry {
                Entry::Approval { approval, decision: Some(d), .. } if d.choice.kind.allows() => {
                    let granted = then.map(|(tool, mut args)| {
                        args["scope"] = match d.choice.scope.as_str() {
                            "" => "once",
                            other => other,
                        }
                        .into();
                        api.call(&tool, &args, session)
                    });
                    let failed = match granted {
                        Some(Err(e)) => format!(" Recording the yes failed: {e}"),
                        _ => String::new(),
                    };
                    format!("The user answered the card `{}`: {}. Run the call it was for again now if it is still wanted.{failed}", approval.title, d.choice.label)
                }
                Entry::Approval { approval, decision: Some(d), .. } => format!(
                    "The user answered the card `{}`: {}. {} Do not try it again unless they ask.",
                    approval.title,
                    d.choice.label,
                    d.reason.trim()
                ),
                _ => format!("The user answered your question.\n{asked}\nAnswer: {}", answers.join(", ")),
            };
            let told = runner.store.session(session).and_then(|s| runner.tell(&s, &text, Origin::new("server", None).urgent(true)));
            if let Err(e) = told {
                tracing::warn!("could not give {session} the user's answer: {}", e.0);
            }
            runner.changed.notify_waiters();
        });
    }

    async fn decide(
        &self,
        approval: agentbench_core::Approval,
        then: Option<(String, serde_json::Value)>,
    ) -> Result<agentbench_core::ApprovalDecision, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let open = Entry::Approval { id: id.clone(), approval: Box::new(approval.clone()), decision: None, at: agentbench_core::now_ms() };
        let shown = approval.clone();
        let session_title = self.store.session(self.session).map(|s| s.title).unwrap_or_default();
        self.runner.approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(
            id.clone(),
            agentbench_core::OpenApproval {
                id: id.clone(),
                session_id: self.session.to_string(),
                session_title,
                at: agentbench_core::now_ms(),
                approval: approval.clone(),
            },
        );
        let guard = OpenGuard { runner: self.runner.clone(), id: id.clone(), session: self.session, approval: approval.clone() };
        let card = id.clone();
        let answered = move |a: &[String]| {
            let decision = shown.from_reply(a, "user", agentbench_core::now_ms());
            Entry::Approval { id: card, approval: Box::new(shown), decision: Some(decision), at: agentbench_core::now_ms() }
        };
        let reply = self.wait(&id, open, answered, Some(guard), then).await;
        Ok(approval.from_reply(&reply?, "user", agentbench_core::now_ms()))
    }
}

struct OpenGuard {
    runner: Runner,
    id: String,
    session: SessionId,
    approval: agentbench_core::Approval,
}

impl OpenGuard {
    fn abandon(&self) {
        let Ok(rows) = self.runner.store.messages(self.session, 0) else { return };
        let Some(row) = rows
            .iter()
            .rev()
            .find(|m| matches!(&m.entry, Entry::Approval { id, decision: None, .. } if *id == self.id))
        else {
            return;
        };
        let now = agentbench_core::now_ms();
        let mut decision = self.approval.denied("system", now);
        decision.choice.label = "No longer waiting".into();
        decision.reason = "the turn ended".into();
        let closed = Entry::Approval { id: self.id.clone(), approval: Box::new(self.approval.clone()), decision: Some(decision), at: now };
        if self.runner.store.update_message(row.id, &closed).is_ok() {
            tracing::info!(approval = %self.id, kind = ?self.approval.kind, session = %self.session, "approval closed because its turn ended");
            self.runner.changed.notify_waiters();
        }
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.abandon();
        self.runner.approvals.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        self.runner.changed.notify_waiters();
    }
}

fn redacted(input: serde_json::Value) -> serde_json::Value {
    serde_json::from_str(&redact(&input.to_string())).unwrap_or(input)
}

#[async_trait]
impl Io for Sink {
    fn emit(&self, event: Event) {
        match event {
            Event::Started { agent_session } => {
                let _ = self.store.set_agent_session(self.session, &agent_session);
            }
            Event::Text { delta } => self.append(&delta, false),
            Event::Thinking { text } => self.append(&text, true),
            Event::ToolStart { .. } | Event::ToolEnd { .. } | Event::ToolOutput { .. } | Event::Diagnostics { .. }
                if self.lock().raw => {}
            Event::ToolMedia { call_id, media } => {
                let kept: Vec<_> = media.into_iter().filter_map(|m| self.store.keep_tool_media(self.session, m)).collect();
                if !kept.is_empty() {
                    self.lock().media.insert(call_id, kept);
                }
            }
            Event::ToolOutput { call_id, name, tail } => {
                let open = self.lock().tools.get(&call_id).cloned();
                if let Some((id, input)) = open {
                    let tail = redact(&tail);
                    self.lock().tails.insert(call_id.clone(), tail.clone());
                    let entry = Entry::Tool { call_id, name, input, output: None, error: false, live: Some(tail), media: Vec::new() };
                    if self.store.update_message(id, &entry).is_ok() {
                        self.changed.notify_waiters();
                    }
                }
            }
            Event::ToolStart { call_id, name, input } => {
                self.watch_progress(&name);
                crate::gatepass::tool_started(&self.store, self.session, &call_id, &name, &input);
                let input = redacted(input);
                let entry = Entry::Tool {
                    call_id: call_id.clone(),
                    name,
                    input: input.clone(),
                    output: None,
                    error: false, live: None,
                    media: Vec::new(),
                };
                if let Some(id) = self.entry(entry) {
                    self.lock().tools.insert(call_id, (id, input));
                }
            }
            Event::ToolEnd { call_id, name, output, error } => {
                let output = redact(&output);
                if error
                    && let Ok(me) = self.store.session(self.session)
                {
                    crate::process::tool_error(&self.store, &me, &name, &output);
                }
                let known = self.lock().tools.remove(&call_id);
                let live = self.lock().tails.remove(&call_id);
                let media = self.lock().media.remove(&call_id).unwrap_or_default();
                if let Some((_, input)) = &known {
                    crate::gatepass::tool_ended(&self.store, self.session, &call_id, &name, input, &output, error);
                }
                match known {
                    Some((id, input)) => {
                        let entry =
                            Entry::Tool { call_id, name, input, output: Some(output), error, live, media };
                        let _ = self.store.update_message(id, &entry);
                        self.changed.notify_waiters();
                    }
                    None => {
                        self.entry(Entry::Tool {
                            call_id,
                            name,
                            input: serde_json::Value::Null,
                            output: Some(output),
                            error, live: None, media,
                        });
                    }
                }
            }
            Event::Steered { .. } => {}
            Event::Usage(u) => {
                let quota = u.quota.clone();
                let _ = self.store.add_usage(self.session, &u);
                if (u.bash_edits > 0 || u.bash_sleeps > 0)
                    && let Ok(me) = self.store.session(self.session)
                {
                    crate::process::usage(&self.store, &me, &u);
                }
                if let Some(q) = quota {
                    self.runner.observe_quota(q);
                }
            }
            Event::Paused { until, text, long, model } => {
                self.runner.pauses().insert(self.session, (model.clone(), Arc::new(Notify::new())));
                crate::quota::set_paused(&self.store, self.session, Some(until));
                self.runner.quotas.block(&model, until);
                self.entry(Entry::Warning { text: text.clone() });
                let _ = self.store.set_status(self.session, SessionStatus::Running);
                if long {
                    crate::tools::desktop_notice("quota exhausted", &text);
                }
                self.changed.notify_waiters();
            }
            Event::Resumed => {
                self.runner.pauses().remove(&self.session);
                crate::quota::set_paused(&self.store, self.session, None);
                self.runner.quotas.unblock(crate::quota::now());
                let _ = self.store.set_status(self.session, SessionStatus::Running);
                self.changed.notify_waiters();
            }
            Event::Notice(text) => {
                self.entry(Entry::Notice { text });
            }
            Event::Warning(text) => {
                self.entry(Entry::Warning { text });
            }
            Event::Looping(text) => {
                let _ = self.store.set_setting(&crate::checkin::looping_key(self.session), &text);
                if let Ok(me) = self.store.session(self.session) {
                    let issue = me.issue_id;
                    let _ = self.store.log_autopilot(Some(me.project_id), issue, &format!("session {} is looping: {}", self.session, text));
                }
                self.entry(Entry::Warning { text });
            }
            Event::Outage(text) => self.outage(text),
            Event::Unavailable => self.lock().unavailable = true,
            Event::NeedsFreshSession => self.lock().needs_fresh_session = true,
            Event::RouteMisbehaving(text) => {
                self.lock().route_misbehaving = true;
                if let Ok(me) = self.store.session(self.session) {
                    let issue = me.issue_id;
                    let _ = self.store.log_autopilot(Some(me.project_id), issue, &format!("session {} is on a misbehaving route: {}", self.session, text));
                }
                self.entry(Entry::Warning { text });
            }
            Event::PicturesRemoved(note) => self.pictures_removed(&note),
            Event::Trimmed(trims) => self.trimmed(&trims),
            Event::Diagnostics { text, broken } => {
                self.entry(Entry::Diagnostics { text, broken });
            }
            Event::Sent(messages) => self.sent(messages),
            Event::Summary(text) => {
                self.flush();
                let _ = self.store.add_message(self.session, &Entry::Summary { text });
                let _ = self.store.clear_agent_session(self.session);
                self.changed.notify_waiters();
            }
            Event::Error(text) => {
                self.entry(Entry::Error { text });
            }
            Event::Parked => {
                self.flush();
                self.lock().parked = true;
            }
            Event::Done => self.flush(),
        }
    }

    fn parking(&self) -> bool {
        !self.lock().capture && (self.runner.draining() || self.runner.node_stalled(self.session))
    }

    fn stop(&self) -> &CancellationToken {
        &self.stop
    }

    fn wake(&self) -> Option<Arc<Notify>> {
        self.runner.pauses().get(&self.session).map(|(_, n)| n.clone())
    }

    fn model_waiting(&self, waiting: bool) {
        let now = agentbench_core::now_ms();
        if waiting {
            self.runner.model_waits().entry(self.session).or_insert(now);
            return;
        }
        let since = self.runner.model_wait(self.session);
        if let Some(since) = since.filter(|since| now - since >= 60_000) {
            let text = crate::phases::queued_text(now - since);
            tracing::info!("session {} was {text}", self.session);
            self.flush();
            let mut st = self.lock();
            st.text = None;
            st.thinking = None;
            drop(st);
            let _ = self.store.add_message_since(self.session, &Entry::Notice { text }, since);
            self.changed.notify_waiters();
        } else if since.is_some() {
            let _ = self.store.touch_session(self.session);
        }
        self.runner.model_waits().remove(&self.session);
    }

    fn steer(&self) -> Option<Steer> {
        if !self.steerable || self.lock().capture {
            return None;
        }
        let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = (!inbox.is_empty()).then(|| inbox.remove(0));
        drop(inbox);
        let msg = waiting.or_else(|| self.urgent())?;
        let id = self.entry_linked(msg.entry(), &msg.client_ids);
        if let (Some(row), Some(to)) = (id, msg.reply_to) {
            let _ = self.store.set_reply(
                row,
                &agentbench_core::Reply { to, status: agentbench_core::ReplyStatus::Answered, issue: None, due: None },
            );
        }
        let mut st = self.lock();
        st.prompt = msg.attachments.clone();
        st.from = msg.from.clone();
        st.typed = id;
        drop(st);
        let files = self.runner.materialise(self.session, &msg.attachments);
        let text = self.runner.with_node_news(self.session, msg.text);
        Some(Steer { text, files })
    }

    async fn ask(&self, question: Question) -> Result<String, String> {
        let secret = question.secret;
        let answer = self.ask_one(question).await?;
        if secret {
            self.runner.refresh_node_main(self.session);
            return Ok(answer);
        }
        Ok(self.runner.with_node_news(self.session, answer))
    }

    async fn permit(&self, question: Question) -> Result<String, String> {
        let open = Entry::Question { id: String::new(), question: question.clone(), answer: None };
        let key = (self.session, describe_question(&open));
        if let Some(late) = self.runner.permits().remove(&key).flatten() {
            return Ok(late);
        }
        self.runner.permits().insert(key.clone(), None);
        let answer = self.ask_one(question).await;
        if !matches!(&answer, Err(why) if why.starts_with(agent_native::gate::STILL_OPEN)) {
            self.runner.permits().remove(&key);
        }
        answer
    }

    async fn approve(&self, approval: agentbench_core::Approval) -> Result<agentbench_core::ApprovalDecision, String> {
        self.decide(approval, None).await
    }

    async fn approve_then(
        &self,
        approval: agentbench_core::Approval,
        tool: &str,
        args: serde_json::Value,
    ) -> Result<agentbench_core::ApprovalDecision, String> {
        self.decide(approval, Some((tool.to_string(), args))).await
    }

    async fn ask_many(&self, questions: Vec<Question>) -> Result<Vec<String>, String> {
        let id = uuid::Uuid::new_v4().to_string();
        let open = Entry::Questions { id: id.clone(), questions: questions.clone(), answers: None };
        let n = questions.len();
        let secret = questions.last().is_some_and(|q| q.secret);
        let row = id.clone();
        let answered = move |a: &[String]| Entry::Questions { id: row, questions, answers: Some(a.to_vec()) };
        let mut answers = self.wait(&id, open, answered, None, None).await?;
        answers.resize(n, String::new());
        if let Some(last) = answers.last_mut().filter(|_| !secret) {
            *last = self.runner.with_node_news(self.session, std::mem::take(last));
        }
        Ok(answers)
    }

    fn api(&self) -> &dyn Api {
        self.api.as_ref()
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn a_proposal_stays_listed_as_open_until_its_closing_is_recorded() {
        let (runner, s) = setup(script_agent("echo", "read p"));
        let approval = agentbench_core::Approval::default();
        let open = Entry::Approval { id: "a1".into(), approval: Box::new(approval.clone()), decision: None, at: 1 };
        runner.store.add_message(s.id, &open).unwrap();
        runner.approvals.lock().unwrap().insert("a1".into(), Default::default());
        let guard = super::OpenGuard { runner: runner.clone(), id: "a1".into(), session: s.id, approval };
        let writer = runner.store.db_for_test();
        let closing = std::thread::spawn(move || drop(guard));
        std::thread::sleep(Duration::from_millis(200));
        let listed = runner.open_approvals().len();
        drop(writer);
        closing.join().unwrap();
        assert_eq!(listed, 1, "taken off the open list before its closing was written");
        assert!(runner.open_approvals().is_empty());
    }

    #[test]
    fn every_harness_notice_the_runner_and_agent_produce_classifies_as_a_notice() {
        use super::{Deferred, digest_of, restart_note};
        use agentbench_core::notice::{Item, classify};
        let only_notice = |what: &str, text: &str| {
            let items = classify(text);
            assert!(!items.is_empty() && items.iter().all(|i| matches!(i, Item::Notice(_))), "{what}: {items:?} for {text}");
        };
        only_notice("restart", &restart_note(1_000_000));
        only_notice("context", &agent_native::ctx::context_notice(70, true));
        only_notice("context stop", &agent_native::ctx::context_stop_notice(90));
        only_notice("media", &agent_native::native::media_note());
        only_notice("todo", crate::ledger::TODO_CONTINUE);
        let mk = |i: i64, source: &str| Deferred {
            id: i,
            source: source.into(),
            worker: None,
            urgent: false,
            text: format!("text {i}"),
            created_at: i * 1000,
        };
        let sources = ["judge", "check_in", "watch", "idle", "judge_issues x", "process"];
        let all: Vec<Deferred> = sources.iter().enumerate().map(|(i, s)| mk(i as i64, s)).collect();
        only_notice("digest", &digest_of(all).text);
    }

    #[test]
    fn the_voice_instruction_is_added_only_for_a_spoken_supervisor_turn() {
        use super::{VOICE_STYLE, styled_for_voice};
        assert_eq!(styled_for_voice("hi", false, true), "hi");
        assert_eq!(styled_for_voice("hi", true, false), "hi");
        let on = styled_for_voice("hi", true, true);
        assert!(on.starts_with("hi") && on.contains(VOICE_STYLE));
    }

    use super::*;
    use crate::agent::JsonCommand;
    use agentbench_core::Usage;

    fn script_agent(name: &str, script: &str) -> Box<dyn Agent> {
        Box::new(JsonCommand {
            name: name.into(),
            label: None,
            program: "sh".into(),
            args: vec!["-c".into(), script.into(), "sh".into()],
            resume_args: vec!["{session}".into()],
            model_args: vec![],
            prompt_on_stdin: true,
            session: Some("/session".into()),
            text: Some("/text".into()),
            error: Some("/error".into()),
            input_tokens: Some("/in".into()),
            output_tokens: None,
            plain: false,
        })
    }

    async fn wait_idle(runner: &Runner, id: SessionId) -> Session {
        for _ in agent_core::testing::polls() {
            if !runner.is_running(id) {
                tokio::time::sleep(Duration::from_millis(20)).await;
                return runner.store().session(id).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("session {id} never finished");
    }

    fn setup(agent: Box<dyn Agent>) -> (Runner, Session) {
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let s = store.add_session(main.id, agent.name(), "t", None, None).unwrap();
        let runner = Runner::new(store, vec![agent]);
        runner.shared_model().set(crate::agent::native::Model {
            model: "code".into(),
            low: crate::agent::native::Level { model: "code-low".into(), ..Default::default() },
            medium: crate::agent::native::Level { model: "code-med".into(), ..Default::default() },
            high: crate::agent::native::Level { model: "code-x-high".into(), ..Default::default() },
            ..Default::default()
        });
        (runner, s)
    }

    fn quota_runner() -> (Runner, Session, Session) {
        let (runner, high) = setup(script_agent("echo", "true"));
        let store = runner.store().clone();
        let other = store.add_session(high.project_id, "echo", "o", None, None).unwrap();
        store.set_model(high.id, Some("high")).unwrap();
        store.set_model(other.id, Some("local-vllm")).unwrap();
        let base = crate::agent::native::Model {
            model: "code".into(),
            high: crate::agent::native::Level { model: "code-high".into(), ..Default::default() },
            ..Default::default()
        };
        runner.shared_model().set(base);
        for id in [high.id, other.id] {
            runner.live().insert(
                id,
                Live {
                    stop: CancellationToken::new(),
                    stopped_by: Arc::new(Mutex::new(None)),
                    inbox: Arc::new(Mutex::new(Vec::new())),
                    questions: Arc::new(Mutex::new(HashMap::new())),
                },
            );
        }
        (runner, high, other)
    }

    fn notices(runner: &Runner, s: &Session) -> usize {
        runner
            .store()
            .messages(s.id, 0)
            .unwrap()
            .iter()
            .filter(|m| matches!(m.entry, Entry::Notice { .. }))
            .count()
    }

    fn reading(window: &str, pct: f64, resets: i64) -> agentbench_core::Quota {
        agentbench_core::Quota {
            host: "h".into(),
            model: "code-high".into(),
            window: window.into(),
            used_pct: pct,
            resets_at: resets,
            ..Default::default()
        }
    }

    const T0: i64 = 1_800_000_000_000;
    const MIN: i64 = 60_000;

    #[tokio::test]
    async fn a_quota_hint_reaches_only_sessions_on_that_model() {
        let (runner, high, other) = quota_runner();
        runner.observe_quota_at(reading("5h", 80.0, T0 + 3_600_000), T0);
        assert_eq!(notices(&runner, &high), 1);
        assert_eq!(notices(&runner, &other), 0);
    }

    #[tokio::test]
    async fn a_quota_reset_notice_reaches_only_sessions_on_that_model() {
        let (runner, high, other) = quota_runner();
        runner.observe_quota_at(reading("5h", 50.0, T0 + MIN), T0);
        runner.expire_quotas_at(T0 + 2 * MIN);
        assert_eq!(notices(&runner, &high), 1);
        assert_eq!(notices(&runner, &other), 0);
    }

    #[tokio::test]
    async fn the_flipping_7d_readings_from_the_field_give_one_notice_per_30_minutes() {
        let (runner, high, _) = quota_runner();
        let reset = T0 + 3_600_000;
        let pcts = [77.0, 78.0, 78.0, 79.0];
        for i in 0..40i64 {
            let flip = if i % 2 == 0 { 0 } else { MIN - 30_000 };
            let mut q = reading("7d", pcts[(i as usize / 2) % 4], reset + flip);
            q.model = if i % 4 < 2 { "code-high".into() } else { "code-x-high".into() };
            runner.observe_quota_at(q, T0 + i * MIN);
        }
        assert!(notices(&runner, &high) <= 2, "{}", notices(&runner, &high));
    }

    #[tokio::test]
    async fn a_drifting_reset_time_gives_one_hint() {
        let (runner, high, _) = quota_runner();
        let end = T0 + 4 * 3_600_000;
        for i in 0..20i64 {
            let drift = (i % 3 - 1) * 2 * MIN;
            runner.observe_quota_at(reading("5h", 100.0, end + drift), T0 + i * 3 * MIN);
        }
        assert_eq!(notices(&runner, &high), 1);
    }

    #[test]
    fn a_six_minute_forward_jump_is_a_new_window() {
        let held = crate::quota::Quotas::default();
        assert!(held.observe(reading("5h", 80.0, T0 + 3_600_000), T0).is_some());
        assert!(held.observe(reading("5h", 80.0, T0 + 3_600_000 + 4 * MIN), T0 + 1).is_none());
        assert!(held.observe(reading("5h", 80.0, T0 + 3_600_000 + 6 * MIN), T0 + 2).is_some());
    }

    #[test]
    fn windows_switching_at_100_percent_announce_each_once() {
        let held = crate::quota::Quotas::default();
        let end = T0 + 3_600_000;
        let mut sent = 0;
        for i in 0..12i64 {
            let q = match i % 3 {
                0 => reading("5h", 100.0, end),
                1 => reading("7d", 100.0, end + 86_400_000),
                _ => reading("extra", 100.0, 0),
            };
            sent += held.observe(q, T0 + i * MIN).is_some() as i32;
        }
        assert_eq!(sent, 3);
    }

    #[test]
    fn a_reset_notice_does_not_repeat_for_a_window_that_comes_back_drifted() {
        let held = crate::quota::Quotas::default();
        held.observe(reading("5h", 50.0, T0 + MIN), T0);
        assert_eq!(held.expire(T0 + 2 * MIN).len(), 1);
        held.observe(reading("5h", 50.0, T0 + 3 * MIN), T0 + 2 * MIN);
        assert_eq!(held.expire(T0 + 4 * MIN).len(), 0);
    }

    #[tokio::test]
    async fn notices_are_limited_to_one_per_half_hour_but_exhaustion_goes_through() {
        let (runner, high, _) = quota_runner();
        let end = T0 + 5 * 3_600_000;
        for i in 0..20i64 {
            let (w, p) = if i % 2 == 0 { ("5h", 80.0) } else { ("7d", 95.0) };
            runner.observe_quota_at(reading(w, p, end + i * 7 * MIN), T0 + i * 30_000);
        }
        assert_eq!(notices(&runner, &high), 1);
        runner.observe_quota_at(reading("5h", 100.0, end), T0 + 11 * MIN);
        assert_eq!(notices(&runner, &high), 2);
        runner.observe_quota_at(reading("7d", 100.0, end + 3_600_000), T0 + 12 * MIN);
        assert_eq!(notices(&runner, &high), 2);
    }

    #[tokio::test]
    async fn a_turn_streams_into_the_store() {
        let script = r#"read p; echo '{"session":"abc"}'; echo "{\"text\":\"got $p in $AGENTBENCH_SESSION\"}"; echo '{"in":7}'"#;
        let (runner, s) = setup(script_agent("echo", script));
        runner.send(&s, "hello").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        assert_eq!(done.agent_session.as_deref(), Some("abc"));
        assert_eq!(done.usage.input_tokens, 7);
        let msgs = runner.store().messages(s.id, 0).unwrap();
        assert_eq!(msgs[0].entry, Entry::user("hello"));
        assert_eq!(msgs[1].entry, Entry::Assistant { text: format!("got hello in {}", s.id) });
    }

    #[tokio::test]
    async fn the_next_turn_resumes_the_agent_session() {
        let script = r#"echo "{\"session\":\"s1\",\"text\":\"args:$*\"}""#;
        let (runner, s) = setup(script_agent("echo", script));
        runner.send(&s, "one").unwrap();
        wait_idle(&runner, s.id).await;
        let s = runner.store().session(s.id).unwrap();
        runner.send(&s, "two").unwrap();
        wait_idle(&runner, s.id).await;
        let msgs = runner.store().messages(s.id, 0).unwrap();
        assert_eq!(msgs.last().unwrap().entry.text(), "args:s1");
    }

    #[tokio::test]
    async fn a_message_sent_while_working_runs_next() {
        let script = r#"read p; sleep 0.4; echo "{\"text\":\"did $p\"}""#;
        let (runner, s) = setup(script_agent("slow", script));
        runner.send(&s, "first").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.send(&s, "second").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        let said: Vec<String> = runner
            .store()
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Assistant { text } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["did first", "did second"]);
    }

    #[tokio::test]
    async fn a_failing_command_reports_its_stderr() {
        let (runner, s) = setup(script_agent("bad", "echo 'no api key' >&2; exit 3"));
        runner.send(&s, "x").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Failed);
        let last = runner.store().messages(s.id, 0).unwrap().pop().unwrap();
        assert!(
            matches!(&last.entry, Entry::Error { text } if text.contains("exit 3") && text.contains("no api key"))
        );
    }

    #[tokio::test]
    async fn a_claude_refusal_is_stored_and_fails_the_session() {
        let script = r#"echo '{"type":"assistant","message":{"stop_reason":"refusal","content":[{"type":"text","text":"I cannot assist with that."}]}}'"#;
        let (runner, s) = setup(script_agent("c", script));
        runner.send(&s, "x").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Failed);
        let all = runner.store().messages(s.id, 0).unwrap();
        assert!(all.iter().any(|m| matches!(&m.entry, Entry::Error { text } if text.contains("I cannot assist with that."))));
    }

    #[tokio::test]
    async fn an_agent_error_fails_the_session() {
        let (runner, s) = setup(script_agent("e", r#"echo '{"error":"quota"}'"#));
        runner.send(&s, "x").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Failed);
    }

    struct ContextFull;

    #[async_trait]
    impl Agent for ContextFull {
        fn name(&self) -> &str {
            "contextfull"
        }
        fn label(&self) -> &str {
            "ContextFull"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::NeedsFreshSession);
            Err("the model server refused the request: Provider error: upstream returned an unusable response: context window".into())
        }
    }

    #[tokio::test]
    async fn a_provider_context_window_error_stops_the_session_cleanly_not_fails_it() {
        let (runner, s) = setup(Box::new(ContextFull));
        runner.send(&s, "x").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Stopped);
        let rows = runner.store().messages(s.id, 0).unwrap();
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Error { text } if text.contains("context window"))));
    }

    struct ContextStop;

    #[async_trait]
    impl Agent for ContextStop {
        fn name(&self) -> &str {
            "contextstop"
        }
        fn label(&self) -> &str {
            "ContextStop"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Notice(crate::agent::ctx::context_notice(60, true)));
            io.emit(Event::NeedsFreshSession);
            io.emit(Event::Text { delta: crate::agent::ctx::context_stop_ending() });
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_turn_that_reaches_the_stop_share_ends_with_a_handover_note() {
        let (runner, s) = setup(Box::new(ContextStop));
        runner.send(&s, "x").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        let rows = runner.store().messages(s.id, 0).unwrap();
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Notice { text } if text.contains("context at 60 percent"))));
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Assistant { text } if text.contains("fresh session"))));
    }

    #[tokio::test]
    async fn interrupt_kills_the_whole_process_group() {
        let marker = format!("/tmp/agentbench-test-{}", uuid::Uuid::new_v4());
        let script =
            format!(r#"echo '{{"text":"working"}}'; (sleep 600; touch {marker}) & sleep 600"#);
        let (runner, s) = setup(script_agent("slow", &script));
        runner.send(&s, "x").unwrap();
        assert!(until(|| !runner.store().messages(s.id, 0).unwrap().iter().all(|m| matches!(m.entry, Entry::User { .. }))).await);
        assert!(runner.interrupt_by(s.id, StopBy::User));
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Stopped);
        let msgs = runner.store().messages(s.id, 0).unwrap();
        assert_eq!(msgs.last().unwrap().entry, Entry::Notice { text: "stopped".into() });
        let out = std::process::Command::new("pgrep").args(["-f", &marker]).output().unwrap();
        assert!(out.stdout.is_empty(), "the backgrounded child survived");
    }

    #[tokio::test]
    async fn stopping_hands_back_the_queued_messages_instead_of_dropping_them() {
        let (runner, s) = setup(script_agent("slow", r#"echo '{"text":"working"}'; sleep 600"#));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        runner.send(&s, "then this").unwrap();
        runner.send(&s, "and that").unwrap();
        assert_eq!(
            runner.interrupt_returning_queued(s.id, StopBy::User).map(|(texts, _)| texts),
            Some(vec!["then this".to_string(), "and that".to_string()])
        );
        wait_idle(&runner, s.id).await;
        let notices: Vec<String> = runner
            .store()
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } if text.starts_with("not sent") => Some(text),
                _ => None,
            })
            .collect();
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(runner.interrupt_returning_queued(s.id, StopBy::User), None);
    }

    #[tokio::test]
    async fn stopping_gives_back_the_client_ids_of_the_dropped_messages_and_links_them_to_a_row() {
        let (runner, s) = setup(script_agent("slow", r#"echo '{"text":"working"}'; sleep 600"#));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        runner.send_reply(&s, "that pve node is hot", &[], false, None, Some("c-1")).unwrap();
        assert!(runner.store().client_send_seen(s.id, "c-1").unwrap());
        let (texts, ids) = runner.interrupt_returning_queued(s.id, StopBy::User).unwrap();
        assert_eq!(texts, vec!["that pve node is hot".to_string()]);
        assert_eq!(ids, vec!["c-1".to_string()]);
        assert!(
            runner.store().client_send_seen(s.id, "c-1").unwrap(),
            "the id stays claimed and is linked to a row every client receives"
        );
        let rows = runner.store().messages(s.id, 0).unwrap();
        let linked = runner.store().client_ids_of(s.id, &rows.iter().map(|m| m.id).collect::<Vec<_>>()).unwrap();
        assert!(linked.values().any(|v| v == &vec!["c-1".to_string()]), "{linked:?}");
        wait_idle(&runner, s.id).await;
    }

    #[tokio::test]
    async fn a_queued_message_the_turn_never_read_is_reported_not_sent_under_its_id() {
        let (runner, s) = setup(script_agent("slow", r#"echo '{"text":"working"}'; sleep 600"#));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        runner.send_reply(&s, "that pve node is hot", &[], false, None, Some("c-1")).unwrap();
        assert!(runner.interrupt_by(s.id, StopBy::User));
        wait_idle(&runner, s.id).await;
        let rows = runner.store().messages(s.id, 0).unwrap();
        let linked = runner.store().client_ids_of(s.id, &rows.iter().map(|m| m.id).collect::<Vec<_>>()).unwrap();
        let row = rows.iter().find(|m| linked.get(&m.id).is_some_and(|ids| ids == &["c-1"]));
        let row = row.unwrap_or_else(|| panic!("no row names the dropped message: {rows:?}"));
        assert!(matches!(&row.entry, Entry::Notice { text } if text.starts_with("not sent, ")), "{:?}", row.entry);
    }

    struct Steerable;

    #[async_trait]

    impl Agent for Steerable {
        fn name(&self) -> &str {
            "steerable"
        }
        fn label(&self) -> &str {
            "Steerable"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            for _ in agent_core::testing::polls() {
                if let Some(steer) = io.steer() {
                    io.emit(Event::Steered { text: steer.text });
                    io.emit(Event::Done);
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err("never steered".into())
        }
    }

    struct LoggingSteerable;

    #[async_trait]
    impl Agent for LoggingSteerable {
        fn name(&self) -> &str {
            "logging-steerable"
        }
        fn label(&self) -> &str {
            "LoggingSteerable"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        fn writes_log(&self) -> bool {
            true
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Sent(vec![agentbench_core::Sent {
                message: serde_json::json!({"role": "user", "content": turn.prompt}),
                said: agentbench_core::Said::Typed { attachments: Vec::new(), from: Vec::new() },
                media: Vec::new(),
            }]));
            for _ in agent_core::testing::polls() {
                if let Some(steer) = io.steer() {
                    io.emit(Event::Steered { text: steer.text.clone() });
                    io.emit(Event::Sent(vec![agentbench_core::Sent {
                        message: serde_json::json!({"role": "user", "content": steer.text}),
                        said: agentbench_core::Said::Typed { attachments: Vec::new(), from: Vec::new() },
                        media: Vec::new(),
                    }]));
                    io.emit(Event::Done);
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err("never steered".into())
        }
    }

    #[tokio::test]
    async fn a_steer_the_agent_logs_is_still_one_shown_row_with_its_client_id() {
        let (runner, s) = setup(Box::new(LoggingSteerable));
        runner.send_reply(&s, "go", &[], false, None, Some("c-0")).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.send_reply(&s, "left instead", &[], false, None, Some("c-1")).unwrap();
        wait_idle(&runner, s.id).await;
        let rows = runner.store().messages(s.id, 0).unwrap();
        let shown = agentbench_core::shown(&rows);
        let mine: Vec<&agentbench_core::Message> = shown
            .iter()
            .filter(|m| matches!(&m.entry, Entry::User { text, .. } if text == "left instead"))
            .collect();
        assert_eq!(mine.len(), 1, "one shown row: {shown:?}");
        let ids: Vec<Id> = rows.iter().map(|m| m.id).collect();
        let linked = runner.store().client_ids_of(s.id, &ids).unwrap();
        let row = mine[0].id / agentbench_core::SHOWN_PER_ROW;
        assert_eq!(linked.get(&row), Some(&vec!["c-1".to_string()]));
        assert!(!linked.values().any(|v| v.len() > 1), "{linked:?}");
    }

    #[tokio::test]
    async fn a_steered_message_is_one_row_that_carries_its_client_id() {
        let (runner, s) = setup(Box::new(Steerable));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.send_reply(&s, "left instead", &[], false, None, Some("c-1")).unwrap();
        runner.send_reply(&s, "left instead", &[], false, None, Some("c-1")).unwrap();
        wait_idle(&runner, s.id).await;
        let rows = runner.store().messages(s.id, 0).unwrap();
        let mine: Vec<Id> = rows
            .iter()
            .filter(|m| matches!(&m.entry, Entry::User { text, .. } if text == "left instead"))
            .map(|m| m.id)
            .collect();
        assert_eq!(mine.len(), 1, "one row for one message");
        let linked = runner.store().client_ids_of(s.id, &mine).unwrap();
        assert_eq!(linked.get(&mine[0]), Some(&vec!["c-1".to_string()]));
    }

    #[tokio::test]
    async fn a_queued_message_is_kept_aside_until_the_agent_reads_it() {
        let (runner, s) = setup(Box::new(Steerable));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.send(&s, "left instead").unwrap();
        let users = |runner: &Runner| -> Vec<String> {
            agentbench_core::shown(&runner.store().messages(s.id, 0).unwrap())
                .into_iter()
                .filter_map(|m| match m.entry {
                    Entry::User { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(users(&runner), ["go"], "not in the chat while it waits");
        assert_eq!(runner.queued(s.id), ["left instead"]);
        assert_eq!(
            runner.with_queued(vec![fresh_session(&runner, s.id)])[0].queued,
            ["left instead"]
        );
        wait_idle(&runner, s.id).await;
        assert_eq!(users(&runner), ["go", "left instead"]);
        assert!(runner.queued(s.id).is_empty());
    }

    struct Scripted(Vec<&'static str>, Mutex<Vec<String>>);

    #[test]
    fn every_word_for_the_middle_level_gets_its_model_and_effort() {
        let runner = Runner::new(Store::memory().unwrap(), Vec::new());
        let level = crate::agent::native::Level { model: "m".into(), effort: "high".into(), ..Default::default() };
        runner.shared_model().set(crate::agent::native::Model { medium: level, ..Default::default() });
        for word in ["med", "medium", "Med"] {
            assert_eq!(runner.level_effort("agentbench", 1, word), Some(Some("high".into())), "{word}");
            assert_eq!(runner.cli_model("claude", Some(word)), runner.cli_model("claude", Some("medium")), "{word}");
        }
    }

    struct SharedScripted(Arc<Scripted>);

    #[async_trait]
    impl Agent for SharedScripted {
        fn name(&self) -> &str {
            "scripted"
        }
        fn label(&self) -> &str {
            "Scripted"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            for (i, tool) in self.0.0.iter().enumerate() {
                io.emit(Event::ToolStart {
                    call_id: i.to_string(),
                    name: (*tool).into(),
                    input: serde_json::Value::Null,
                });
                io.emit(Event::ToolEnd {
                    call_id: i.to_string(),
                    name: (*tool).into(),
                    output: String::new(),
                    error: false,
                });
                while let Some(steer) = io.steer() {
                    self.0.1.lock().unwrap().push(steer.text);
                }
            }
            Ok(())
        }
    }

    struct Printing(Arc<tokio::sync::Notify>);

    #[async_trait]
    impl Agent for Printing {
        fn name(&self) -> &str {
            "scripted"
        }
        fn label(&self) -> &str {
            "Scripted"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let (call_id, name) = ("c".to_string(), "bash".to_string());
            io.emit(Event::ToolStart { call_id: call_id.clone(), name: name.clone(), input: serde_json::json!({"command": "make"}) });
            io.emit(Event::ToolOutput { call_id: call_id.clone(), name: name.clone(), tail: "compiling".into() });
            self.0.notified().await;
            io.emit(Event::ToolEnd { call_id: call_id.clone(), name: name.clone(), output: "done\n[exit 0 in 1.0s]".into(), error: false });
            io.emit(Event::ToolOutput { call_id, name, tail: "late".into() });
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_running_command_keeps_its_live_lines_on_its_own_row_until_it_ends() {
        let go = Arc::new(tokio::sync::Notify::new());
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let s = store.add_session(main.id, "scripted", "t", None, None).unwrap();
        let runner = Runner::new(store.clone(), vec![Box::new(Printing(go.clone()))]);
        runner.send(&s, "go").unwrap();
        let row = || {
            store.messages_page(s.id, 0, None, 100).unwrap().into_iter().find_map(|m| match m.entry {
                Entry::Tool { output, live, .. } => Some((output, live)),
                _ => None,
            })
        };
        while row().and_then(|(_, live)| live).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(row(), Some((None, Some("compiling".to_string()))));
        go.notify_one();
        wait_idle(&runner, s.id).await;
        assert_eq!(row(), Some((Some("done\n[exit 0 in 1.0s]".to_string()), Some("compiling".to_string()))));
    }

    async fn run_scripted(
        tools: Vec<&'static str>,
        with_issue: bool,
        with_parent: bool,
    ) -> (Vec<String>, Runner, Session) {
        let script = Arc::new(Scripted(tools, Mutex::new(Vec::new())));
        let agent = SharedScripted(script.clone());
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let issue = with_issue.then(|| {
            store
                .add_issue(&agentbench_core::NewIssue {
                    project_id: main.project_id,
                    title: "t".into(),
                    ..Default::default()
                })
                .unwrap()
                .id
        });
        let s = store.add_session(main.id, "scripted", "t", None, issue).unwrap();
        if with_parent {
            let lead = store.add_session(main.id, "scripted", "lead", None, None).unwrap();
            store.set_parent(s.id, Some(lead.id)).unwrap();
        }
        let s = store.session(s.id).unwrap();
        let runner = Runner::new(store, vec![Box::new(agent)]);
        runner.send(&s, "go").unwrap();
        wait_idle(&runner, s.id).await;
        let got = script.1.lock().unwrap().clone();
        (got, runner, s)
    }

    async fn reminders_for(tools: Vec<&'static str>) -> Vec<String> {
        run_scripted(tools, true, false).await.0
    }

    #[tokio::test]
    async fn a_worker_that_only_reads_is_told_to_write_its_steps_then_a_planner_is_left_alone() {
        let mut reads = vec!["read_file"; 16];
        reads.push("todo_write");
        reads.extend(vec!["read_file"; 40]);
        let (got, runner, s) = run_scripted(reads, true, false).await;
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("read 15 files") && got[0].contains("todo_write"));
        let lines: Vec<String> = runner
            .store()
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .map(|m| match m.entry {
                Entry::Tool { name, .. } => format!("tool {name}"),
                Entry::User { text, .. } => format!("user {text}"),
                other => format!("{other:?}"),
            })
            .collect();
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
        println!("{}", lines.join("\n"));
        assert!(at("read 15 files") > 14 && at("read 15 files") < at("tool todo_write"));
        assert_eq!(runner.store().setting(&format!("no_plan_{}", s.id)).unwrap(), None);
        let mut planned = vec!["todo_write"];
        planned.extend(vec!["read_file"; 40]);
        assert!(reminders_for(planned).await.is_empty());
    }

    #[tokio::test]
    async fn bash_exploring_does_not_silence_the_watchdog() {
        let got = reminders_for(vec!["bash"; 15]).await;
        assert_eq!(got.len(), 1, "{got:?}");
    }

    #[tokio::test]
    async fn a_chat_with_neither_issue_nor_parent_is_not_watched_but_a_parented_one_is() {
        assert!(run_scripted(vec!["read_file"; 16], false, false).await.0.is_empty());
        assert_eq!(run_scripted(vec!["read_file"; 16], false, true).await.0.len(), 1);
    }

    #[tokio::test]
    async fn the_plan_gap_shows_on_the_session_and_goes_with_it() {
        let (_, runner, s) = run_scripted(vec!["read_file"; 20], true, false).await;
        let shown = runner.with_queued(vec![runner.store().session(s.id).unwrap()]);
        assert_eq!(shown[0].no_plan_reads, Some(15));
        runner.store().delete_session(s.id).unwrap();
        assert_eq!(runner.store().setting(&format!("no_plan_{}", s.id)).unwrap(), None);
    }

    #[tokio::test]
    async fn forty_five_reads_tell_the_watcher() {
        let script = Arc::new(Scripted(vec!["read_file"; 46], Mutex::new(Vec::new())));
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let issue = store
            .add_issue(&agentbench_core::NewIssue {
                project_id: main.project_id,
                title: "t".into(),
                ..Default::default()
            })
            .unwrap();
        let worker = store.add_session(main.id, "scripted", "w", None, Some(issue.id)).unwrap();
        let lead = store.add_session(main.id, "scripted", "lead", None, None).unwrap();
        store.add_watch(worker.id, lead.id).unwrap();
        let runner = Runner::new(store, vec![Box::new(SharedScripted(script))]);
        runner.send(&worker, "go").unwrap();
        wait_idle(&runner, worker.id).await;
        wait_idle(&runner, lead.id).await;
        let said = runner.store().messages(lead.id, 0).unwrap();
        assert!(
            said.iter().any(|m| matches!(&m.entry, Entry::User { text, .. } if text.contains("46 read-only calls") || text.contains("45 read-only calls"))),
            "{said:?}"
        );
    }

    fn fresh_session(runner: &Runner, id: SessionId) -> Session {
        runner.store().session(id).unwrap()
    }

    struct Looker(Mutex<Vec<Steer>>);

    #[async_trait]
    impl Agent for Looker {
        fn name(&self) -> &str {
            "looker"
        }
        fn label(&self) -> &str {
            "Looker"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .push(Steer { text: turn.prompt.into(), files: turn.files.to_vec() });
            for _ in agent_core::testing::polls() {
                if let Some(steer) = io.steer() {
                    self.0.lock().unwrap().push(steer);
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err("never steered".into())
        }
    }

    #[tokio::test]
    async fn a_file_sent_mid_turn_reaches_the_agent_with_its_steer() {
        use base64::Engine;
        let seen = Arc::new(Looker(Mutex::new(Vec::new())));
        struct Shared(Arc<Looker>);
        #[async_trait]
        impl Agent for Shared {
            fn name(&self) -> &str {
                "looker"
            }
            fn label(&self) -> &str {
                "Looker"
            }
            fn available(&self) -> bool {
                true
            }
            fn about(&self) -> String {
                "test".into()
            }
            fn resumable(&self) -> bool {
                false
            }
            fn steerable(&self) -> bool {
                true
            }
            async fn run(&self, t: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
                self.0.run(t, io).await
            }
        }
        let (runner, s) = setup(Box::new(Shared(seen.clone())));
        runner.send(&s, "go").unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let upload = Upload {
            name: "clip.wav".into(),
            mime: String::new(),
            data: base64::engine::general_purpose::STANDARD.encode(b"RIFF"),
        };
        runner.send_with(&s, "and this", &[upload]).unwrap();
        wait_idle(&runner, s.id).await;
        let got = seen.0.lock().unwrap().clone();
        assert_eq!(got[0].text, "go");
        assert!(got[0].files.is_empty());
        assert_eq!(got[1].text, "and this");
        assert_eq!(got[1].files[0].name, "clip.wav");
        assert_eq!(got[1].files[0].mime, "audio/wav", "the type is worked out from the name");
        assert_eq!(std::fs::read(&got[1].files[0].path).unwrap(), b"RIFF");
        let shown = runner.store().messages(s.id, 0).unwrap();
        assert!(matches!(
            &shown[1].entry,
            Entry::User { text, attachments, .. } if text == "and this" && attachments.len() == 1
        ));
    }

    struct Asker;

    #[async_trait]

    impl Agent for Asker {
        fn name(&self) -> &str {
            "asker"
        }
        fn label(&self) -> &str {
            "Asker"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let a = io
                .ask(Question {
                    text: "red or blue?".into(),
                    options: vec!["red".into(), "blue".into()],
                    ..Question::default()
                })
                .await?;
            io.emit(Event::Text { delta: format!("you picked {a}") });
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_question_waits_for_its_answer() {
        let (runner, s) = setup(Box::new(Asker));
        runner.send(&s, "pick").unwrap();
        let mut qid = None;
        for _ in agent_core::testing::polls() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if let Some(Entry::Question { id, .. }) = runner
                .store()
                .messages(s.id, 0)
                .unwrap()
                .into_iter()
                .map(|m| m.entry)
                .find(|e| matches!(e, Entry::Question { .. }))
            {
                qid = Some(id);
                break;
            }
        }
        let qid = qid.expect("a question");
        assert_eq!(runner.store().session(s.id).unwrap().status, SessionStatus::Waiting);
        assert!(runner.answer(s.id, "nope", vec!["x".into()]).is_err());
        runner.answer(s.id, &qid, vec!["blue".into()]).unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(
            msgs.iter()
                .any(|e| matches!(e, Entry::Question { answer: Some(a), .. } if a == "blue"))
        );
        assert_eq!(msgs.last().unwrap().text(), "you picked blue");
    }

    struct SecretAsker;

    #[async_trait]
    impl Agent for SecretAsker {
        fn name(&self) -> &str {
            "secretive"
        }
        fn label(&self) -> &str {
            "Secretive"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let a = io
                .ask(Question { text: "key?".into(), secret: true, ..Question::default() })
                .await?;
            io.emit(Event::Text { delta: format!("{} chars", a.len()) });
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_secret_answer_reaches_the_agent_but_not_the_transcript() {
        let (runner, s) = setup(Box::new(SecretAsker));
        runner.send(&s, "go").unwrap();
        let mut qid = None;
        for _ in agent_core::testing::polls() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            qid =
                runner.store().messages(s.id, 0).unwrap().into_iter().find_map(|m| match m.entry {
                    Entry::Question { id, .. } => Some(id),
                    _ => None,
                });
            if qid.is_some() {
                break;
            }
        }
        runner.answer(s.id, &qid.expect("a question"), vec!["hunter22".into()]).unwrap();
        wait_idle(&runner, s.id).await;
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(!format!("{msgs:?}").contains("hunter22"));
        assert!(msgs.iter().any(|e| matches!(e, Entry::Question { answer: Some(a), .. } if a == agentbench_core::SECRET_SHOWN)));
        assert_eq!(msgs.last().unwrap().text(), "8 chars");
    }

    struct Pair;

    #[async_trait]

    impl Agent for Pair {
        fn name(&self) -> &str {
            "pair"
        }
        fn label(&self) -> &str {
            "Pair"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let q = |t: &str, multiple| Question {
                text: t.into(),
                options: vec!["a".into(), "b".into()],
                multiple,
                secret: false,
            };
            let a = io.ask_many(vec![q("one?", false), q("two?", true)]).await?;
            io.emit(Event::Text { delta: a.join("+") });
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn several_questions_wait_for_all_their_answers() {
        let (runner, s) = setup(Box::new(Pair));
        runner.send(&s, "go").unwrap();
        let mut qid = None;
        for _ in agent_core::testing::polls() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if let Some(Entry::Questions { id, .. }) = runner
                .store()
                .messages(s.id, 0)
                .unwrap()
                .into_iter()
                .map(|m| m.entry)
                .find(|e| matches!(e, Entry::Questions { .. }))
            {
                qid = Some(id);
                break;
            }
        }
        let qid = qid.expect("a set of questions");
        assert_eq!(runner.store().session(s.id).unwrap().status, SessionStatus::Waiting);
        runner.answer(s.id, &qid, vec!["a".into(), "a, b".into()]).unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(msgs.iter().any(|e| matches!(
            e,
            Entry::Questions { answers: Some(a), .. } if a == &["a", "a, b"]
        )));
        assert_eq!(msgs.last().unwrap().text(), "a+a, b");
    }

    struct Echo(Mutex<Vec<(String, Option<String>, usize)>>);

    struct EchoShared(std::sync::Arc<Echo>);

    thread_local! { static ECHO: std::sync::Mutex<Option<std::sync::Arc<Echo>>> = const { std::sync::Mutex::new(None) }; }

    #[async_trait]
    impl Agent for EchoShared {
        fn name(&self) -> &str {
            self.0.name()
        }
        fn label(&self) -> &str {
            self.0.label()
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            self.0.about()
        }
        fn resumable(&self) -> bool {
            true
        }
        async fn run(&self, t: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.0.run(t, io).await
        }
    }

    fn echo_of(runner: &Runner) -> std::sync::Arc<Echo> {
        let _ = runner;
        ECHO.with(|e| e.lock().unwrap().clone().expect("the echo agent"))
    }

    #[async_trait]

    impl Agent for Echo {
        fn name(&self) -> &str {
            "echo"
        }
        fn label(&self) -> &str {
            "Echo"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            true
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.0.lock().unwrap().push((
                turn.prompt.to_string(),
                turn.model.map(str::to_string),
                agentbench_core::since_summary(turn.history).len(),
            ));
            io.emit(Event::Started { agent_session: "s1".into() });
            let reply = if turn.prompt.starts_with("Summarise") { "We said hello." } else { "ok" };
            io.emit(Event::Text { delta: reply.into() });
            Ok(())
        }
    }

    /// Reports a nearly full context on every turn, and asks to be compacted at 80%.
    struct Heavy(u64);

    #[async_trait]
    impl Agent for Heavy {
        fn name(&self) -> &str {
            "heavy"
        }
        fn label(&self) -> &str {
            "Heavy"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            true
        }
        fn compact_at(&self) -> u64 {
            self.0
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Started { agent_session: "s1".into() });
            let reply = if turn.prompt.starts_with("Summarise") { "A summary." } else { "ok" };
            io.emit(Event::Text { delta: reply.into() });
            io.emit(Event::Usage(Usage {
                context: 900,
                window: 1000,
                model: "big".into(),
                host: "gpu.lan".into(),
                ..Usage::default()
            }));
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_chat_that_fills_its_window_is_compacted_after_the_turn() {
        let (runner, s) = setup(Box::new(Heavy(80)));
        runner.send(&s, "hello").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(msgs.contains(&Entry::Summary { text: "A summary.".into() }), "{msgs:?}");
        assert!(msgs.iter().any(|e| matches!(e, Entry::Notice { text } if text.contains("90%"))));
        assert_eq!(done.agent_session, None, "the agent starts afresh from the summary");
        assert_eq!(done.usage.context, 0, "the new session holds nothing yet");
        assert_eq!((done.usage.model.as_str(), done.usage.host.as_str()), ("big", "gpu.lan"));
    }

    struct Eager(Mutex<Vec<String>>, std::sync::atomic::AtomicBool);

    #[async_trait]
    impl Agent for Eager {
        fn name(&self) -> &str {
            "eager"
        }
        fn label(&self) -> &str {
            "Eager"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        fn compact_at(&self) -> u64 {
            80
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let compacting = turn.prompt.starts_with("Summarise");
            if compacting {
                io.emit(Event::Text { delta: "A summary.".into() });
                for _ in agent_core::testing::polls() {
                    if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if let Some(steer) = io.steer() {
                    self.0.lock().unwrap().push(format!("stolen: {}", steer.text));
                }
                return Ok(());
            }
            self.0.lock().unwrap().push(format!("turn: {}", turn.prompt));
            io.emit(Event::Usage(Usage {
                context: if turn.prompt == "hello" { 900 } else { 0 },
                window: 1000,
                ..Usage::default()
            }));
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_message_sent_during_compaction_waits_for_the_next_turn() {
        let seen = Arc::new(Eager(Mutex::new(Vec::new()), Default::default()));
        struct Shared(Arc<Eager>);
        #[async_trait]
        impl Agent for Shared {
            fn name(&self) -> &str {
                self.0.name()
            }
            fn label(&self) -> &str {
                self.0.label()
            }
            fn available(&self) -> bool {
                true
            }
            fn about(&self) -> String {
                "test".into()
            }
            fn resumable(&self) -> bool {
                false
            }
            fn steerable(&self) -> bool {
                true
            }
            fn compact_at(&self) -> u64 {
                80
            }
            async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
                self.0.run(turn, io).await
            }
        }
        let (runner, s) = setup(Box::new(Shared(seen.clone())));
        runner.send(&s, "hello").unwrap();
        for _ in agent_core::testing::polls() {
            let started =
                runner.store().messages(s.id, 0).unwrap().iter().any(
                    |m| matches!(&m.entry, Entry::Notice { text } if text.contains("compacting")),
                );
            if started {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        runner.send(&s, "later").unwrap();
        seen.1.store(true, std::sync::atomic::Ordering::SeqCst);
        wait_idle(&runner, s.id).await;
        let log = seen.0.lock().unwrap().clone();
        assert!(!log.iter().any(|l| l.starts_with("stolen")), "{log:?}");
        assert_eq!(log, ["turn: hello", "turn: later"]);
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(msgs.contains(&Entry::Summary { text: "A summary.".into() }), "{msgs:?}");
    }

    #[derive(Clone)]
    struct Foldy {
        log: Arc<Mutex<Vec<String>>>,
        context: u64,
        compact_at: u64,
        shrinks: Arc<Mutex<Vec<usize>>>,
        delay: u64,
        idle: u64,
    }

    impl Foldy {
        fn new(context: u64, compact_at: u64, shrinks: &[usize]) -> Foldy {
            Foldy {
                log: Arc::default(),
                context,
                compact_at,
                shrinks: Arc::new(Mutex::new(shrinks.to_vec())),
                delay: 0,
                idle: 240,
            }
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Agent for Foldy {
        fn name(&self) -> &str {
            "foldy"
        }
        fn label(&self) -> &str {
            "Foldy"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn compact_at(&self) -> u64 {
            self.compact_at
        }
        fn folding(&self) -> Option<crate::agent::Folding> {
            Some(crate::agent::Folding { idle: Duration::from_secs(self.idle), at: 50 })
        }
        async fn fold(
            &self,
            _session: SessionId,
            _entries: &[Entry],
            _model: Option<&str>,
            _stop: &CancellationToken,
        ) -> Result<Option<crate::agent::Folded>, String> {
            tokio::time::sleep(Duration::from_millis(self.delay)).await;
            self.log.lock().unwrap().push("fold".into());
            let mut shrinks = self.shrinks.lock().unwrap();
            if shrinks.is_empty() {
                return Ok(None);
            }
            Ok(Some(crate::agent::Folded {
                covers: 2,
                topic: "login".into(),
                text: "we fixed login".into(),
                before: 1000,
                after: shrinks.remove(0),
            }))
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            if turn.prompt.starts_with("Summarise") {
                io.emit(Event::Text { delta: "A summary.".into() });
                return Ok(());
            }
            self.log.lock().unwrap().push(format!("turn: {}", turn.prompt));
            if turn.prompt == "slow" {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            io.emit(Event::Usage(Usage {
                context: self.context,
                window: 1000,
                ..Usage::default()
            }));
            Ok(())
        }
    }

    fn rows(runner: &Runner, id: SessionId) -> Vec<Entry> {
        runner.store().messages(id, 0).unwrap().into_iter().map(|m| m.entry).collect()
    }

    fn folds(rows: &[Entry]) -> usize {
        rows.iter().filter(|e| matches!(e, Entry::Section { .. })).count()
    }

    async fn idle_chat(agent: &Foldy) -> (Runner, Session) {
        let (runner, s) = setup(Box::new(agent.clone()));
        runner.send(&s, "hello").unwrap();
        let done = wait_idle(&runner, s.id).await;
        (runner, done)
    }

    #[tokio::test]
    async fn a_slash_command_row_survives_a_restart_and_the_next_prompt_is_only_the_next_message() {
        let agent = Foldy::new(10, 0, &[]);
        let (runner, s) = setup(Box::new(agent.clone()));
        let store = runner.store().clone();
        runner.send_reply(&s, "/model high", &[], false, None, Some("c-1")).unwrap();
        runner.send(&fresh_session(&runner, s.id), "next").unwrap();
        wait_idle(&runner, s.id).await;
        assert_eq!(agent.log(), ["turn: next"], "the command was never a prompt");
        let again = Runner::new(store.clone(), vec![Box::new(agent.clone())]);
        let rows = rows(&again, s.id);
        let commands = rows.iter().filter(|e| matches!(e, Entry::User { text, .. } if text == "/model high")).count();
        assert_eq!(commands, 1, "{rows:?}");
        let shown = agentbench_core::shown(&store.messages(s.id, 0).unwrap());
        let commands = shown.iter().filter(|m| matches!(&m.entry, Entry::User { text, .. } if text == "/model high")).count();
        assert_eq!(commands, 1, "the transcript keeps the command once");
        assert!(shown.iter().any(|m| m.client_ids == ["c-1".to_string()]) || store.client_send_seen(s.id, "c-1").unwrap());
    }

    #[tokio::test]
    async fn a_command_row_before_a_clear_stays_in_the_transcript() {
        let agent = Foldy::new(10, 0, &[]);
        let (runner, s) = setup(Box::new(agent.clone()));
        runner.send_reply(&s, "/model high", &[], false, None, Some("c-1")).unwrap();
        runner.send_reply(&fresh_session(&runner, s.id), "/clear", &[], false, None, Some("c-2")).unwrap();
        let shown = agentbench_core::shown(&runner.store().messages(s.id, 0).unwrap());
        let said: Vec<&str> = shown
            .iter()
            .filter_map(|m| match &m.entry {
                Entry::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["/model high", "/clear"]);
        let ids: Vec<Id> = runner.store().messages(s.id, 0).unwrap().iter().map(|m| m.id).collect();
        let linked = runner.store().client_ids_of(s.id, &ids).unwrap();
        let has = |c: &str| linked.values().any(|v| v == &[c.to_string()]);
        assert!(has("c-1") && has("c-2"), "{linked:?}");
        assert!(runner.store().messages_since_summary(s.id).unwrap().iter().all(|m| !matches!(&m.entry, Entry::User { text, .. } if text == "/model high")));
    }

    #[tokio::test]
    async fn an_idle_chat_is_folded_once_the_delay_has_passed() {
        let agent = Foldy::new(600, 0, &[400]);
        let (runner, s) = idle_chat(&agent).await;
        let delay = 240_000;
        assert_eq!(runner.fold_idle(s.updated_at + delay - 1), 0);
        assert_eq!(agent.log(), ["turn: hello"]);
        assert_eq!(runner.fold_idle(s.updated_at + delay), 1);
        wait_idle(&runner, s.id).await;
        assert_eq!(agent.log(), ["turn: hello", "fold"]);
        let rows = rows(&runner, s.id);
        assert!(
            rows.contains(&Entry::Section {
                text: "we fixed login".into(),
                covers: 2,
                topic: "login".into()
            }),
            "{rows:?}"
        );
        assert!(rows.iter().any(|e| matches!(e, Entry::Notice { text }
            if text == "folded 2 older messages (topic: login) into a summary while idle")));
        let after = runner.store().session(s.id).unwrap();
        assert_eq!(after.usage.context, 240, "the reading shrinks with the replay");
        assert_eq!(runner.fold_idle(i64::MAX / 2), 0, "once per quiet spell");
    }

    #[tokio::test]
    async fn a_chat_under_the_threshold_is_not_folded() {
        let agent = Foldy::new(400, 0, &[100]);
        let (runner, _) = idle_chat(&agent).await;
        assert_eq!(runner.fold_idle(i64::MAX / 2), 0);
        assert_eq!(agent.log(), ["turn: hello"]);
    }

    #[tokio::test]
    async fn a_chat_with_a_turn_running_is_not_folded() {
        let agent = Foldy::new(600, 0, &[100]);
        let (runner, s) = setup(Box::new(agent.clone()));
        runner.send(&s, "slow").unwrap();
        assert_eq!(runner.fold_idle(i64::MAX / 2), 0);
        wait_idle(&runner, s.id).await;
        assert_eq!(agent.log(), ["turn: slow"]);
    }

    #[tokio::test]
    async fn a_message_during_an_idle_fold_is_delivered_after_it() {
        let mut agent = Foldy::new(600, 0, &[400]);
        agent.delay = 200;
        let (runner, s) = idle_chat(&agent).await;
        assert_eq!(runner.fold_idle(s.updated_at + 240_000), 1);
        runner.send(&s, "later").unwrap();
        for _ in agent_core::testing::polls() {
            if agent.log().len() == 3 && !runner.is_running(s.id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(agent.log(), ["turn: hello", "fold", "turn: later"]);
        let rows = rows(&runner, s.id);
        assert_eq!(folds(&rows), 1);
        assert!(rows.contains(&Entry::user("later")));
    }

    #[tokio::test]
    async fn stopping_an_idle_fold_writes_nothing() {
        let mut agent = Foldy::new(600, 0, &[400]);
        agent.delay = 300;
        let (runner, s) = idle_chat(&agent).await;
        assert_eq!(runner.fold_idle(s.updated_at + 240_000), 1);
        assert!(runner.interrupt_by(s.id, StopBy::User));
        wait_idle(&runner, s.id).await;
        assert_eq!(folds(&rows(&runner, s.id)), 0);
    }

    #[tokio::test]
    async fn a_stopped_turn_leaves_no_live_entry_behind_an_idle_status() {
        let mut agent = Foldy::new(600, 0, &[400]);
        agent.delay = 300;
        let (runner, s) = idle_chat(&agent).await;
        assert_eq!(runner.fold_idle(s.updated_at + 240_000), 1);
        assert!(runner.is_running(s.id));
        assert!(runner.interrupt_by(s.id, StopBy::User));
        wait_idle(&runner, s.id).await;
        assert_eq!(runner.store().session(s.id).unwrap().status, SessionStatus::Idle);
        assert!(!runner.is_running(s.id));
    }

    #[tokio::test]
    async fn a_full_chat_is_folded_before_it_is_compacted() {
        let agent = Foldy::new(900, 80, &[400]);
        let (runner, s) = setup(Box::new(agent.clone()));
        runner.send(&s, "hello").unwrap();
        wait_idle(&runner, s.id).await;
        let rows = rows(&runner, s.id);
        assert_eq!(folds(&rows), 1);
        assert!(!rows.iter().any(|e| matches!(e, Entry::Summary { .. })), "{rows:?}");
        assert_eq!(agent.log(), ["turn: hello", "fold"]);
    }

    #[tokio::test]
    async fn full_compaction_is_the_last_resort_when_folds_cannot_make_room() {
        let agent = Foldy::new(900, 80, &[900]);
        let (runner, s) = setup(Box::new(agent.clone()));
        runner.send(&s, "hello").unwrap();
        let done = wait_idle(&runner, s.id).await;
        let rows = rows(&runner, s.id);
        assert_eq!(folds(&rows), 1);
        assert!(rows.contains(&Entry::Summary { text: "A summary.".into() }), "{rows:?}");
        assert_eq!(done.usage.context, 0);
    }

    #[tokio::test]
    async fn a_chat_is_left_alone_when_auto_compact_is_off() {
        let (runner, s) = setup(Box::new(Heavy(0)));
        runner.send(&s, "hello").unwrap();
        let done = wait_idle(&runner, s.id).await;
        let msgs: Vec<Entry> =
            runner.store().messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(!msgs.iter().any(|e| matches!(e, Entry::Summary { .. })));
        assert_eq!(done.agent_session.as_deref(), Some("s1"));
        assert_eq!(done.usage.context, 900);
    }

    #[tokio::test]
    async fn slash_commands_compact_clear_and_pick_a_model() {
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let s = store.add_session(main.id, "echo", "t", None, None).unwrap();
        let seen = std::sync::Arc::new(Echo(Mutex::new(Vec::new())));
        struct Shared(std::sync::Arc<Echo>);
        #[async_trait]
        impl Agent for Shared {
            fn name(&self) -> &str {
                self.0.name()
            }
            fn label(&self) -> &str {
                self.0.label()
            }
            fn available(&self) -> bool {
                true
            }
            fn about(&self) -> String {
                self.0.about()
            }
            fn resumable(&self) -> bool {
                true
            }
            async fn run(&self, t: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
                self.0.run(t, io).await
            }
        }
        let runner = Runner::new(store.clone(), vec![Box::new(Shared(seen.clone()))]);
        let fresh = |runner: &Runner| runner.store().session(s.id).unwrap();

        runner.send(&fresh(&runner), "hello").unwrap();
        wait_idle(&runner, s.id).await;
        assert_eq!(fresh(&runner).agent_session.as_deref(), Some("s1"));

        runner.send(&fresh(&runner), "/model qwen-big").unwrap();
        assert_eq!(fresh(&runner).model.as_deref(), Some("qwen-big"));
        runner.send(&fresh(&runner), "/model high").unwrap();
        assert_eq!(fresh(&runner).model.as_deref(), Some("high"));
        runner.send(&fresh(&runner), "/model qwen-big").unwrap();

        runner.send(&fresh(&runner), "/thinking Low").unwrap();
        assert_eq!(fresh(&runner).effort.as_deref(), Some("low"));
        assert!(runner.send(&fresh(&runner), "/thinking turbo").is_err());
        assert_eq!(fresh(&runner).effort.as_deref(), Some("low"));
        runner.send(&fresh(&runner), "/thinking").unwrap();
        assert_eq!(fresh(&runner).effort, None);

        runner.send(&fresh(&runner), "/compact").unwrap();
        wait_idle(&runner, s.id).await;
        let msgs: Vec<Entry> =
            store.messages(s.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert!(msgs.contains(&Entry::Summary { text: "We said hello.".into() }), "{msgs:?}");
        assert!(
            !msgs
                .iter()
                .any(|e| matches!(e, Entry::User { text, .. } if text.starts_with("Summarise"))),
            "the compact prompt is not shown as yours"
        );
        assert!(
            !msgs
                .iter()
                .any(|e| matches!(e, Entry::Assistant { text } if text == "We said hello.")),
            "the summary is not shown twice"
        );
        assert_eq!(
            fresh(&runner).agent_session,
            None,
            "the agent starts a new session from the summary"
        );

        runner.send(&fresh(&runner), "next").unwrap();
        wait_idle(&runner, s.id).await;
        let calls = seen.0.lock().unwrap().clone();
        let last = calls.last().unwrap();
        assert!(
            last.0.contains("We said hello.") && last.0.ends_with("next"),
            "a resumable cli agent gets the summary in its prompt: {}",
            last.0
        );
        assert_eq!(last.1.as_deref(), Some("qwen-big"));

        runner.send(&fresh(&runner), "/clear").unwrap();
        let s2 = fresh(&runner);
        assert_eq!(s2.agent_session, None);
        runner.send(&s2, "after").unwrap();
        wait_idle(&runner, s.id).await;
        let calls = seen.0.lock().unwrap().clone();
        assert_eq!(calls.last().unwrap().0, "after", "clear forgets, with no summary to carry");
        assert_eq!(
            calls.last().unwrap().2,
            2,
            "the history starts at the clear: its marker and its notice"
        );

        assert!(runner.send(&fresh(&runner), "/stop").is_ok());
        let notes: Vec<String> = store
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } => Some(text),
                _ => None,
            })
            .collect();
        assert!(notes.iter().any(|n| n == "nothing to stop"));
    }

    #[tokio::test]
    async fn a_level_stores_its_thinking_effort_on_the_session() {
        let (runner, s) = setup(script_agent("echo", "true"));
        {
            let mut model = runner.model();
            model.low.effort = "low".into();
            model.high.effort = "high".into();
            runner.shared_model().set(model);
        }
        let store = runner.store().clone();
        for asked in ["low", "code-low"] {
            let started = runner
                .start_session(NewSession {
                    project_id: s.project_id,
                    agent: "echo".into(),
                    model: Some(asked.into()),
                    place: Place::Main,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(started.effort.as_deref(), Some("low"), "started on {asked}");
        }
        for (asked, effort) in [("high", Some("high")), ("medium", None), ("low", Some("low")), ("code-x-high", Some("high"))] {
            let (changed, _) = runner.set_session_model(s.id, asked).unwrap();
            assert_eq!(changed.effort.as_deref(), effort, "moved to {asked}");
            assert_eq!(store.session(s.id).unwrap().effort.as_deref(), effort, "moved to {asked}");
        }
    }

    #[tokio::test]
    async fn a_model_change_lands_on_the_next_turn_and_never_cuts_a_running_one() {
        let echo = std::sync::Arc::new(Echo(Mutex::new(Vec::new())));
        ECHO.with(|e| *e.lock().unwrap() = Some(echo.clone()));
        let (runner, s) = setup(Box::new(EchoShared(echo)));
        let store = runner.store().clone();
        let seen = echo_of(&runner);
        let base = crate::agent::native::Model {
            model: "code".into(),
            low: crate::agent::native::Level { model: "code-low".into(), ..Default::default() },
            medium: crate::agent::native::Level { model: "code-med".into(), ..Default::default() },
            high: crate::agent::native::Level { model: "code-x-high".into(), ..Default::default() },
            ..Default::default()
        };
        runner.shared_model().set(base);
        let settle = Duration::from_millis(25);
        let bounded = |runner: Runner, id: SessionId, what: &'static str| async move {
            tokio::time::timeout(settle * 400, wait_idle(&runner, id))
                .await
                .map(|s| s.status)
                .unwrap_or_else(|_| panic!("waited for idle after {what}"))
        };
        runner.send(&store.session(s.id).unwrap(), "hello").unwrap();
        assert_eq!(bounded(runner.clone(), s.id, "the first turn").await, SessionStatus::Idle);

        let (_, choice) = runner.set_session_model(s.id, "high").unwrap();
        assert_eq!(choice.model, "code-x-high");
        runner.send(&store.session(s.id).unwrap(), "next").unwrap();
        assert_eq!(bounded(runner.clone(), s.id, "the model change on turn 2").await, SessionStatus::Idle);
        let calls = seen.0.lock().unwrap().clone();
        assert_eq!(calls.last().unwrap().1.as_deref(), Some("code-x-high"), "the change reached the next turn");

        let why = runner.set_session_model(s.id, "no-such-model").unwrap_err();
        assert!(why.contains("code-med"), "{why}");
        assert_eq!(store.session(s.id).unwrap().model.as_deref(), Some("code-x-high"), "a refused change left the session alone");
        let notes: Vec<String> = store
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } => Some(text),
                _ => None,
            })
            .collect();
        assert!(notes.iter().any(|n| n.contains("model (the agent default) -> code-x-high")), "{notes:?}");
        let feed: Vec<String> = store.autopilot_log(50).unwrap().into_iter().map(|a| a.text).collect();
        assert!(feed.iter().any(|l| l.contains("code-x-high")), "{feed:?}");
    }

    #[tokio::test]
    async fn a_stopped_session_is_not_resumed_on_restart_next_to_its_replacement() {
        let script = r#"read p; echo "{\"text\":\"resumed: $p\"}""#;
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let issue = store
            .add_issue(&agentbench_core::NewIssue { project_id: main.project_id, title: "t".into(), ..Default::default() })
            .unwrap()
            .id;
        let old = store.add_session(main.id, "echo", "old", None, Some(issue)).unwrap();
        let new = store.add_session(main.id, "echo", "new", None, Some(issue)).unwrap();
        store.set_status(old.id, SessionStatus::Running).unwrap();
        let stale = store.reset_running().unwrap();
        let runner = Runner::new(store, vec![script_agent("echo", script)]);
        runner.resume(&stale);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(runner.store().messages(old.id, 0).unwrap().is_empty());
        assert!(runner.store().messages(new.id, 0).unwrap().is_empty());
        assert_eq!(runner.store().session(old.id).unwrap().status, SessionStatus::Stopped);
    }

    #[tokio::test]
    async fn a_copy_of_the_store_resumes_no_turn_and_spawns_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let script = format!("read p; touch {}; echo \"{{\\\"text\\\":\\\"resumed\\\"}}\"", marker.display());
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let busy = store.add_session(main.id, "echo", "busy", None, None).unwrap();
        store.set_status(busy.id, SessionStatus::Running).unwrap();
        let stale = store.reset_running().unwrap();
        let runner = Runner::new(store, vec![script_agent("echo", &script)]);
        runner.disable_agents("copy of the store, agents disabled");
        runner.resume(&stale);
        assert!(runner.send(&runner.store().session(busy.id).unwrap(), "hi").is_err());
        assert_eq!(runner.fold_idle(i64::MAX), 0);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!marker.exists(), "an agent process was spawned");
        assert!(runner.store().messages(busy.id, 0).unwrap().is_empty());
        assert!(!runner.is_running(busy.id));
    }

    #[tokio::test]
    async fn sessions_cut_off_by_a_restart_are_resumed() {
        let script = r#"read p; echo "{\"text\":\"resumed: $p\"}""#;
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        let busy = store.add_session(main.id, "echo", "busy", None, None).unwrap();
        let idle = store.add_session(main.id, "echo", "idle", None, None).unwrap();
        store.set_status(busy.id, SessionStatus::Running).unwrap();
        let stale = store.reset_running().unwrap();
        let runner = Runner::new(store, vec![script_agent("echo", script)]);
        runner.resume(&stale);
        assert_eq!(wait_idle(&runner, busy.id).await.status, SessionStatus::Idle);
        let last = runner.store().messages(busy.id, 0).unwrap().pop().unwrap().entry;
        let Entry::Assistant { text } = last else { panic!("{last:?}") };
        assert!(text.starts_with("resumed: The server restarted at "), "{text}");
        assert!(text.ends_with(" UTC; continue where you left off."), "{text}");
        assert!(runner.store().messages(idle.id, 0).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_turn_cut_off_mid_call_replays_its_answer_before_the_next_prompt() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use agentbench_core::{Said, Sent};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = server(vec![
            (200, streamed(json!({"content": "carrying on"}))),
            (200, streamed(json!({"content": "still fine"}))),
        ]);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let row = |message: serde_json::Value| Entry::Wire {
            messages: vec![Sent { message, said: Said::Plain, media: Vec::new() }],
        };
        for e in [
            row(json!({"role": "system", "content": "s"})),
            row(json!({"role": "user", "content": "one"})),
            row(json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "a", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
            ]})),
        ] {
            store.add_message(s.id, &e).unwrap();
        }
        store.set_status(s.id, SessionStatus::Running).unwrap();
        let stale = store.reset_running().unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let runner = Runner::new(store, vec![Box::new(native)]);
        runner.resume(&stale);
        wait_idle(&runner, s.id).await;
        runner.send(&runner.store().session(s.id).unwrap(), "two").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Idle);
        let roles = |body: &serde_json::Value| -> Vec<String> {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["role"].as_str().unwrap().to_string())
                .collect()
        };
        let asked = seen.lock().unwrap().clone();
        let want = ["system", "user", "assistant", "tool", "user"];
        assert_eq!(roles(&asked[0]), want);
        assert_eq!(roles(&asked[1])[..5], want, "the replay keeps the answer before the prompt");
    }

    #[tokio::test]
    async fn a_rewind_removes_the_message_runs_nothing_and_the_next_request_never_holds_it() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use agentbench_core::{Said, Sent};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = server(vec![(200, streamed(json!({"content": "next turn"})))]);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let wire = |message: serde_json::Value, said: Said| Entry::Wire {
            messages: vec![Sent { message, said, media: Vec::new() }],
        };
        let typed = || Said::Typed { attachments: vec![], from: vec![] };
        let say = |role: &str, text: &str, said: Said| {
            store.add_message(s.id, &wire(json!({"role": role, "content": text}), said)).unwrap().id
        };
        say("system", "s", Said::Plain);
        say("user", "first", typed());
        say("assistant", "did it", Said::Plain);
        let second = say("user", "second", typed());
        say("assistant", "did that", Said::Plain);
        let native = Native::new(Model { url: url.clone(), model: "m".into(), ..Model::default() });
        let runner = Runner::new(store.clone(), vec![Box::new(native)]);
        assert_eq!(runner.rewind(s.id, second, None, &[]).unwrap(), 2);
        assert!(!runner.is_running(s.id), "a rewind starts no turn");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(seen.lock().unwrap().is_empty(), "nothing was asked of the model");
        let texts = || -> Vec<String> {
            agentbench_core::shown(&store.messages(s.id, 0).unwrap()).iter().map(|m| m.entry.text().to_string()).collect()
        };
        assert_eq!(texts(), ["system prompt", "first", "did it"]);
        let again = runner.rewind(s.id, second, None, &[]).unwrap_err();
        assert!(again.0.contains("not found"), "{}", again.0);
        runner.send(&store.session(s.id).unwrap(), "third").unwrap();
        wait_idle(&runner, s.id).await;
        let asked = seen.lock().unwrap()[0]["messages"].clone();
        let sent: Vec<&str> = asked.as_array().unwrap().iter().filter_map(|m| m["content"].as_str()).collect();
        assert_eq!(sent, ["s", "first", "did it", "third"]);
    }

    #[tokio::test]
    async fn a_second_rewind_brings_nothing_back_and_the_first_message_leaves_an_empty_chat() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use agentbench_core::{Said, Sent};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = server(vec![(200, streamed(json!({"content": "ok"})))]);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let say = |message: serde_json::Value, said: Said| {
            let entry = Entry::Wire { messages: vec![Sent { message, said, media: Vec::new() }] };
            store.add_message(s.id, &entry).unwrap().id
        };
        let typed = || Said::Typed { attachments: vec![], from: vec![] };
        say(json!({"role": "system", "content": "old system"}), Said::Plain);
        let first = say(json!({"role": "user", "content": "first-ask"}), typed());
        say(json!({"role": "assistant", "content": "first-reply"}), Said::Plain);
        let second = say(json!({"role": "user", "content": "second-ask"}), typed());
        let native = Native::new(Model { url: url.clone(), model: "m".into(), ..Model::default() });
        let runner = Runner::new(store.clone(), vec![Box::new(native)]);
        runner.rewind(s.id, second, None, &[]).unwrap();
        runner.rewind(s.id, first, None, &[]).unwrap();
        assert!(store.messages(s.id, 0).unwrap().is_empty());
        assert!(store.messages_since_summary(s.id).unwrap().is_empty());
        assert_eq!(store.shown_counts(&[s.id]).unwrap()[&s.id], 0);
        runner.send(&store.session(s.id).unwrap(), "fresh-ask").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Idle);
        let asked = serde_json::to_string(&seen.lock().unwrap()[0]["messages"]).unwrap();
        assert!(asked.contains("fresh-ask"), "{asked}");
        for gone in ["old system", "first-ask", "first-reply", "second-ask"] {
            assert!(!asked.contains(gone), "{gone}: {asked}");
        }
    }

    #[tokio::test]
    async fn a_new_worker_on_a_route_giving_unusable_responses_moves_level_and_stays_there() {
        use crate::agent::native::{Level, Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let error = json!({"error": {"message": "Provider error: upstream returned an unusable response"}});
        let failed = (200, format!("data: {error}\n\n"));
        let mut replies = vec![failed; 4];
        replies.push((200, streamed(json!({"content": "ok"}))));
        let (url, seen) = server(replies);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        store.set_model(s.id, Some("code-high")).unwrap();
        let level = |model: &str| Level { model: model.into(), ..Level::default() };
        let model = Model {
            url,
            model: "code-high".into(),
            low: level("code"),
            medium: level("code-high"),
            high: level("code-x-high"),
            ..Model::default()
        };
        let runner = Runner::new(store.clone(), vec![Box::new(Native::new(model.clone()))]);
        runner.shared_model().set(model);
        runner.send(&s, "go").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Idle);
        let asked: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a["tools"].as_array().is_some_and(|t| !t.is_empty()))
            .map(|a| a["model"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(asked, ["code-high", "code-high", "code-high", "code-high", "code-x-high"]);
        let kept = store.session(s.id).unwrap().model;
        assert!(matches!(kept.as_deref(), Some("high" | "code-x-high")), "{kept:?}");
    }

    #[tokio::test]
    async fn a_native_worker_told_to_switch_to_a_barred_level_stays_where_it_is() {
        use crate::agent::native::{Level, Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let switch = json!({"tool_calls": [
            {"index": 0, "id": "c1", "function": {"name": "switch_model", "arguments": "{\"level\":\"high\"}"}},
        ]});
        let (url, seen) = server(vec![(200, streamed(switch)), (200, streamed(json!({"content": "ok"})))]);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        store.set_model(s.id, Some("low")).unwrap();
        let mut rules = crate::guards::load(&store).unwrap();
        rules.rules.push(crate::guards::Rule {
            id: "no-high".into(),
            tools: vec!["switch_model".into()],
            fields: vec!["level".into()],
            pattern: "^high$".into(),
            action: "refuse".into(),
            message: "use med".into(),
            ..Default::default()
        });
        crate::guards::save(&store, &rules).unwrap();
        let level = |model: &str| Level { model: model.into(), ..Level::default() };
        let model = Model {
            url,
            model: "code".into(),
            low: level("code"),
            medium: level("code-high"),
            high: level("code-x-high"),
            ..Model::default()
        };
        let runner = Runner::new(store.clone(), vec![Box::new(Native::new(model.clone()))]);
        runner.shared_model().set(model);
        runner.send(&s, "go").unwrap();
        wait_idle(&runner, s.id).await;
        let asked = seen.lock().unwrap().clone();
        let turns: Vec<&serde_json::Value> = asked.iter().filter(|a| a["tools"].as_array().is_some_and(|t| !t.is_empty())).collect();
        assert_eq!(turns.len(), 2, "{asked:?}");
        assert!(turns.iter().all(|a| a["model"] == "code"), "the second step stayed on the low model");
        let system = turns[0]["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("- medium: code-high") && !system.contains("code-x-high"), "{system}");
        let reply = turns[1]["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").unwrap();
        assert!(reply["content"].as_str().unwrap().contains("not available") || reply["content"].as_str().unwrap().contains("no-high"), "{reply}");
        assert_eq!(store.session(s.id).unwrap().model.as_deref(), Some("low"));
    }

    #[tokio::test]
    async fn a_rewind_takes_the_summary_made_after_the_message_with_it() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = server(vec![(200, streamed(json!({"content": "ok"})))]);
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let only = store.add_message(s.id, &Entry::user("only")).unwrap();
        store.add_message(s.id, &Entry::Summary { text: "folded".into() }).unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let runner = Runner::new(store.clone(), vec![Box::new(native)]);
        let n = runner.rewind(s.id, only.id, None, &[]).unwrap();
        assert_eq!(n, 2);
        assert!(store.messages_since_summary(s.id).unwrap().is_empty());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_rewind_writes_an_audit_record_with_the_old_text() {
        use crate::agent::native::{Model, Native};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::memory().unwrap();
        let (project, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let issue = store
            .add_issue(&agentbench_core::NewIssue { project_id: project.id, title: "t".into(), ..Default::default() })
            .unwrap()
            .id;
        let s = store.add_session(main.id, "native", "t", None, Some(issue)).unwrap();
        let first = store.add_message(s.id, &Entry::user("refused ask")).unwrap();
        store.add_message(s.id, &Entry::Assistant { text: "no".into() }).unwrap();
        store.add_message(s.id, &Entry::user("later")).unwrap();
        let native = Native::new(Model { url: "http://127.0.0.1:9/v1".into(), model: "m".into(), ..Model::default() });
        let runner = Runner::new(store.clone(), vec![Box::new(native)]);
        let n = runner.rewind(s.id, first.id, None, &[]).unwrap();
        assert_eq!(n, 3);
        let comments = store.comments(issue).unwrap();
        assert!(
            comments.iter().any(|c| c.body.contains("rewound") && c.body.contains("3 messages") && c.body.contains("refused ask")),
            "{comments:?}"
        );
        let feed = store.autopilot_log(10).unwrap();
        assert!(feed.iter().any(|a| a.text.contains("refused ask")), "{feed:?}");
    }

    struct Pacer(Arc<tokio::sync::Notify>);

    #[async_trait]
    impl Agent for Pacer {
        fn name(&self) -> &str {
            "pacer"
        }
        fn label(&self) -> &str {
            "Pacer"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let reading = |pct: f64, resets: i64| Usage {
                quota: Some(agentbench_core::Quota {
                    host: "h".into(),
                    window: "5h".into(),
                    used_pct: pct,
                    resets_at: resets,
                    ..Default::default()
                }),
                ..Usage::default()
            };
            let resets = crate::quota::now() + 7_200_000;
            io.emit(Event::Usage(reading(78.0, resets)));
            io.emit(Event::Usage(reading(80.0, resets)));
            io.emit(Event::Paused { until: resets, text: "h: quota exhausted, resumes at 14:30 UTC".into(), long: true, model: String::new() });
            self.0.notified().await;
            io.emit(Event::Resumed);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_quota_pause_waits_instead_of_failing_and_a_hint_goes_to_each_running_chat_once() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let (runner, s) = setup(Box::new(Pacer(gate.clone())));
        runner.send(&s, "go").unwrap();
        for _ in agent_core::testing::polls() {
            if crate::quota::paused_until(runner.store(), s.id).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let paused = runner.store().session(s.id).unwrap();
        assert_eq!(paused.status, SessionStatus::Running, "a quota pause is not a question");
        assert!(runner.with_queued(vec![paused])[0].paused_until.is_some());
        assert!(runner.quotas.exhausted_until("", crate::quota::now()).is_some());
        let msgs = runner.store().messages(s.id, 0).unwrap();
        let hints = msgs
            .iter()
            .filter(|m| matches!(&m.entry, Entry::Notice { text } if text.starts_with("Quota 5h at 78%")))
            .count();
        assert_eq!(hints, 1, "{msgs:?}");
        assert!(msgs.iter().any(|m| matches!(&m.entry, Entry::Warning { text } if text.contains("quota exhausted, resumes at"))));
        gate.notify_one();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        assert!(crate::quota::paused_until(runner.store(), s.id).is_none());
    }

    struct Sleeper(std::sync::atomic::AtomicBool);

    #[async_trait]
    impl Agent for Sleeper {
        fn name(&self) -> &str {
            "sleeper"
        }
        fn label(&self) -> &str {
            "Sleeper"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            if self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            let until = crate::quota::now() + 3 * 86_400_000;
            io.emit(Event::Paused { until, text: "h: quota exhausted, resumes in 3d".into(), long: true, model: "m".into() });
            let wake = io.wake().expect("a paused turn can be woken");
            wake.notified().await;
            io.emit(Event::Resumed);
            Ok(())
        }
    }

    async fn paused_sleeper() -> (Runner, Session) {
        let (runner, s) = setup(Box::new(Sleeper(Default::default())));
        runner.send(&s, "go").unwrap();
        for _ in agent_core::testing::polls() {
            if crate::quota::paused_until(runner.store(), s.id).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(crate::quota::paused_until(runner.store(), s.id).is_some());
        (runner, s)
    }

    fn woke_notice(runner: &Runner, id: SessionId) -> usize {
        runner
            .store()
            .messages(id, 0)
            .unwrap()
            .iter()
            .filter(|m| matches!(&m.entry, Entry::Notice { text } if text == "quota available again, resuming"))
            .count()
    }

    #[tokio::test]
    async fn a_session_paused_for_days_resumes_when_a_poll_shows_the_model_free() {
        use crate::quota::fake::server;
        let (runner, s) = paused_sleeper().await;
        let body = serde_json::json!({"models": {"m": {"summary": {"used_pct": 56, "window": "7d", "resets_at": 1_900_000_000, "exhausted": false}}}}).to_string();
        let (url, _) = server(vec![], Some(body));
        let model = crate::agent::native::Model { url, model: "m".into(), ..Default::default() };
        crate::quota::poll_once(&runner, &model).await;
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        assert!(crate::quota::paused_until(runner.store(), s.id).is_none());
        assert_eq!(woke_notice(&runner, s.id), 1);
    }

    #[tokio::test]
    async fn a_poll_that_still_shows_the_model_exhausted_keeps_the_pause() {
        use crate::quota::fake::server;
        let (runner, s) = paused_sleeper().await;
        let body = serde_json::json!({"models": {"m": {"summary": {"used_pct": 100, "window": "7d", "resets_at": 4_000_000_000_i64, "exhausted": true, "next_available_at": 4_000_000_000_i64}}}}).to_string();
        let (url, _) = server(vec![], Some(body));
        let model = crate::agent::native::Model { url, model: "m".into(), ..Default::default() };
        crate::quota::poll_once(&runner, &model).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(runner.is_running(s.id));
        assert!(crate::quota::paused_until(runner.store(), s.id).is_some());
        assert_eq!(woke_notice(&runner, s.id), 0);
    }

    #[tokio::test]
    async fn a_30_hour_retry_after_with_quota_at_77_percent_resumes_on_the_next_poll() {
        use crate::agent::native::{Model, Native};
        use crate::quota::fake::{Reply, ok, server};
        use serde_json::json;
        let limited = Reply {
            status: 429,
            headers: vec![("retry-after", "108607".into())],
            body: "Rate limit exceeded".into(),
        };
        let done = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": {"content": "back"}}]}));
        let quota = json!({"models": {"m": {"summary": {"used_pct": 77, "window": "7d", "resets_at": 1_900_500_000, "exhausted": false}}}}).to_string();
        let (url, _) = server(vec![limited, ok(done)], Some(quota));
        let model = Model { url, model: "m".into(), ..Model::default() };
        let (runner, s) = setup(Box::new(Native::new(model.clone())));
        runner.send(&s, "go").unwrap();
        for _ in agent_core::testing::polls() {
            if crate::quota::paused_until(runner.store(), s.id).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let until = crate::quota::paused_until(runner.store(), s.id).expect("paused");
        assert!(until - crate::quota::now() <= 300_000, "capped to the recheck, not 30 h");
        assert_eq!(runner.store().session(s.id).unwrap().status, SessionStatus::Running);
        crate::quota::poll_once(&runner, &model).await;
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        assert_eq!(woke_notice(&runner, s.id), 1);
    }

    #[tokio::test]
    async fn a_queued_message_wakes_a_paused_session_when_the_model_is_free() {
        let (runner, s) = paused_sleeper().await;
        runner.send(&s, "are you there").unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(runner.is_running(s.id), "the model is still blocked");
        runner.quotas.observe(
            agentbench_core::Quota { model: "m".into(), window: "5h".into(), used_pct: 30.0, ..Default::default() },
            crate::quota::now(),
        );
        runner.send(&s, "now").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle);
        assert_eq!(woke_notice(&runner, s.id), 1);
    }

    #[tokio::test]
    async fn the_real_yalr_rate_limit_error_waits_for_the_reset_instead_of_failing() {
        use crate::agent::native::{Model, Native};
        use crate::quota::fake::{ok, server};
        use serde_json::json;
        let refusal = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"error": {"message": "Provider error: Rate limit exceeded. Retry after: 387042000ms"}})
        );
        let done = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"content": "back"}}]})
        );
        let (url, _) = server(vec![ok(refusal), ok(done)], None);
        let start = crate::quota::now();
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let clock = native.pace.clock.clone();
        let (runner, s) = setup(Box::new(native));
        runner.send(&s, "go").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Idle, "not failed");
        assert_eq!(clock.now(), start + 387_042_000, "resumed at the reset");
        let msgs = runner.store().messages(s.id, 0).unwrap();
        assert!(!msgs.iter().any(|m| matches!(m.entry, Entry::Error { .. })), "{msgs:?}");
        let wait = msgs
            .iter()
            .find_map(|m| match &m.entry {
                Entry::Warning { text } if text.contains("quota exhausted, resumes at") => Some(text.clone()),
                _ => None,
            })
            .expect("a waiting notice in the chat");
        assert!(wait.contains("4d 11h"), "{wait}");
        let notices = crate::tools::NOTICES.lock().unwrap();
        assert!(notices.iter().any(|(t, m)| t == "quota exhausted" && m.contains("resumes at")), "{notices:?}");
    }

    struct Thinker;

    #[async_trait]
    impl Agent for Thinker {
        fn name(&self) -> &str {
            "thinker"
        }
        fn label(&self) -> &str {
            "Thinker"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn writes_log(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            for word in ["The", " user", " wants", " a", " list."] {
                io.emit(Event::Thinking { text: word.into() });
            }
            io.emit(Event::Sent(vec![agentbench_core::Sent {
                message: serde_json::json!({"role": "assistant", "content": "", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "list_issues", "arguments": ""}},
                ]}),
                said: agentbench_core::Said::Plain,
                media: Vec::new(),
            }]));
            io.emit(Event::Done);
            Ok(())
        }
    }

    struct Looked;

    #[async_trait::async_trait]
    impl Agent for Looked {
        fn name(&self) -> &str {
            "looked"
        }
        fn label(&self) -> &str {
            "Looked"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn writes_log(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let sent = |message| agentbench_core::Sent { message, said: agentbench_core::Said::Plain, media: Vec::new() };
            io.emit(Event::Sent(vec![sent(serde_json::json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"/tmp/a/shot.png\"}"}},
            ]}))]));
            let mut png = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
            png.extend([0, 0, 0, 40, 0, 0, 0, 30, 8, 6, 0, 0, 0]);
            io.emit(Event::ToolMedia {
                call_id: "c1".into(),
                media: vec![agent_native::media::SeenMedia {
                    file: agent_native::media::SeenFile { name: "shot.png".into(), mime: "image/png".into(), data: png },
                    full: None,
                }],
            });
            io.emit(Event::Sent(vec![sent(serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "seen"}))]));
            io.emit(Event::Done);
            Ok(())
        }
    }

    fn media_of(store: &Store, session: SessionId) -> Vec<agentbench_core::ToolMedia> {
        agentbench_core::shown(&store.messages(session, 0).unwrap())
            .into_iter()
            .find_map(|m| match m.entry {
                Entry::Tool { media, .. } => Some(media),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_picture_the_agent_read_is_kept_with_the_call_bounded_and_dies_with_the_session() {
        let (runner, s) = setup(Box::new(Looked));
        runner.send(&s, "look").unwrap();
        wait_idle(&runner, s.id).await;
        let store = runner.store();
        let media = media_of(store, s.id);
        assert_eq!((media[0].width, media[0].height, media[0].file.name.as_str()), (40, 30, "shot.png"));
        let id = media[0].file.id;
        assert_eq!(store.attachment(id).unwrap().1.len() as u64, media[0].file.size);
        let own = store.add_attachment(s.id, "sent.txt", "text/plain", b"kept").unwrap();
        store.set_tool_media_settings(&agentbench_core::ToolMediaSettings { max_mb: 0 }).unwrap();
        assert!(store.attachment(id).is_err());
        assert!(store.attachment(own.id).is_ok());
        store.delete_session(s.id).unwrap();
        assert!(store.attachment(own.id).is_err());
    }

    struct Trimmer;

    #[async_trait::async_trait]
    impl Agent for Trimmer {
        fn name(&self) -> &str {
            "trimmer"
        }
        fn label(&self) -> &str {
            "Trimmer"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn writes_log(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Sent(vec![agentbench_core::Sent {
                message: serde_json::json!({"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,OLD"}},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,NEW"}},
                ]}),
                said: agentbench_core::Said::Plain,
                media: Vec::new(),
            }]));
            io.emit(Event::Trimmed(vec![agentbench_core::Trim::Picture {
                url: "data:image/png;base64,OLD".into(),
                text: "(picture removed to fit the request)".into(),
            }]));
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_trim_is_kept_in_the_stored_rows() {
        let (runner, s) = setup(Box::new(Trimmer));
        runner.send(&s, "look").unwrap();
        wait_idle(&runner, s.id).await;
        let rows = serde_json::to_string(&runner.store().messages(s.id, 0).unwrap()).unwrap();
        assert!(!rows.contains("base64,OLD"), "{rows}");
        assert!(rows.contains("base64,NEW"), "{rows}");
        assert!(rows.contains("to fit the request"), "{rows}");
    }

    struct Refused;

    struct Down;

    #[async_trait::async_trait]
    impl Agent for Down {
        fn name(&self) -> &str {
            "down"
        }
        fn label(&self) -> &str {
            "Down"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            String::new()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Outage("provider unreachable, retrying (1), next at 10:00 UTC".into()));
            io.emit(Event::Outage("provider unreachable, retrying (2), next at 10:01 UTC".into()));
            io.emit(Event::Unavailable);
            Err("provider unavailable: host".into())
        }
    }

    #[tokio::test]
    async fn an_outage_is_one_updating_line_and_ends_the_turn_provider_unavailable() {
        let (runner, s) = setup(Box::new(Down));
        runner.send(&s, "go").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Unavailable);
        let rows = runner.store().messages(s.id, 0).unwrap();
        let lines: Vec<String> = rows
            .iter()
            .filter_map(|m| match &m.entry {
                Entry::Warning { text } if text.contains("provider unreachable") => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(lines, vec!["provider unreachable, retrying (2), next at 10:01 UTC".to_string()]);
    }

    #[tokio::test]
    async fn a_stopped_outage_is_stopped_not_unavailable() {
        let (runner, s) = setup(Box::new(Down));
        runner.send(&s, "go").unwrap();
        runner.interrupt_by(s.id, StopBy::User);
        let done = wait_idle(&runner, s.id).await;
        assert_ne!(done.status, SessionStatus::Failed);
    }

    #[async_trait::async_trait]
    impl Agent for Refused {
        fn name(&self) -> &str {
            "refused"
        }
        fn label(&self) -> &str {
            "Refused"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn writes_log(&self) -> bool {
            true
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Sent(vec![agentbench_core::Sent {
                message: serde_json::json!({"role": "user", "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}},
                ]}),
                said: agentbench_core::Said::Plain,
                media: Vec::new(),
            }]));
            io.emit(Event::PicturesRemoved(agentbench_core::picture_refused("bad image")));
            io.emit(Event::Warning("retrying in 2s (1/3)".into()));
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_removed_picture_is_gone_from_the_stored_rows_and_a_retry_is_a_warning() {
        let (runner, s) = setup(Box::new(Refused));
        runner.send(&s, "look").unwrap();
        wait_idle(&runner, s.id).await;
        let rows = runner.store().messages(s.id, 0).unwrap();
        assert!(!serde_json::to_string(&rows).unwrap().contains("image_url"));
        assert!(serde_json::to_string(&rows).unwrap().contains("picture removed"));
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Warning { text } if text.contains("retrying"))));
    }

    #[tokio::test]
    async fn thinking_streamed_before_a_sent_message_is_kept_whole() {
        let (runner, s) = setup(Box::new(Thinker));
        runner.send(&s, "list it").unwrap();
        wait_idle(&runner, s.id).await;
        let thinking: Vec<String> = runner
            .store()
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Thinking { text } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, ["The user wants a list."]);
    }

    #[tokio::test]
    async fn a_native_chat_is_resent_from_its_own_rows_byte_for_byte() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Use tabs here.\n").unwrap();
        let long = "x".repeat(5000);
        let call = json!({"tool_calls": [
            {"index": 0, "id": "c1", "function": {"name": "bash", "arguments": json!({"command": format!("echo {long}")}).to_string()}},
            {"index": 1, "id": "c2", "function": {"name": "bash", "arguments": "{\"command\": \"false\"}"}},
        ]});
        let (url, seen) = server(vec![
            (200, streamed(call)),
            (200, streamed(json!({"content": "  done"}))),
            (200, streamed(json!({"content": "again"}))),
            (200, streamed(json!({"content": "We ran echo."}))),
            (200, streamed(json!({"content": "fresh"}))),
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let runner = Runner::new(store, vec![Box::new(native)]);
        let fresh = |runner: &Runner| runner.store().session(s.id).unwrap();
        runner.send(&fresh(&runner), "one").unwrap();
        wait_idle(&runner, s.id).await;
        std::fs::write(dir.path().join("AGENTS.md"), "Use spaces now.\n").unwrap();
        runner.send(&fresh(&runner), "two").unwrap();
        wait_idle(&runner, s.id).await;
        let asked = seen.lock().unwrap().clone();
        let before = asked[1]["messages"].as_array().unwrap();
        let now = asked[2]["messages"].as_array().unwrap();
        assert_eq!(now[..before.len()], before[..], "the second turn changed what was sent");
        assert!(now[0]["content"].as_str().unwrap().contains("Use tabs here."));
        assert!(now.iter().any(|m| m["content"].as_str().is_some_and(|t| t.contains(&long))));
        assert_eq!(now[before.len()], json!({"role": "assistant", "content": "  done"}));
        assert_eq!(now[before.len() + 1], json!({"role": "user", "content": "two"}));

        let shown: Vec<Entry> = agentbench_core::shown(&runner.store().messages(s.id, 0).unwrap())
            .into_iter()
            .map(|m| m.entry)
            .collect();
        assert!(
            matches!(&shown[0], Entry::Tool { name, .. } if name == agentbench_core::SYSTEM_PROMPT)
        );
        assert_eq!(shown[1], Entry::user("one"));
        assert!(
            matches!(&shown[2], Entry::Tool { name, output: Some(o), .. } if name == "bash" && o.contains(&long))
        );
        assert!(matches!(&shown[3], Entry::Tool { error: true, .. }));
        assert_eq!(shown[4], Entry::Assistant { text: "done".into() });
        assert_eq!(shown[5], Entry::user("two"));

        runner.send(&fresh(&runner), "/compact").unwrap();
        wait_idle(&runner, s.id).await;
        runner.send(&fresh(&runner), "three").unwrap();
        wait_idle(&runner, s.id).await;
        let last = seen.lock().unwrap()[4]["messages"].as_array().unwrap().clone();
        assert_eq!(last.len(), 3, "{last:?}");
        assert!(last[0]["content"].as_str().unwrap().contains("Use spaces now."));
        assert!(last[1]["content"].as_str().unwrap().ends_with("We ran echo."));
        assert_eq!(last[2], json!({"role": "user", "content": "three"}));
    }

    #[tokio::test]
    async fn a_tool_result_holding_the_server_token_is_stored_and_sent_masked() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::memory().unwrap();
        let token = crate::token(&store).unwrap();
        std::fs::write(dir.path().join("env.txt"), format!("AGENTBENCH_TOKEN={token}\n")).unwrap();
        let call = json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read_file", "arguments": json!({"path": "env.txt"}).to_string()}}]});
        let (url, seen) = server(vec![(200, streamed(call)), (200, streamed(json!({"content": "done"})))]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let s = store.add_session(main.id, "native", "t", None, None).unwrap();
        let runner = Runner::new(store, vec![Box::new(native)]);
        runner.send(&s, "read it").unwrap();
        wait_idle(&runner, s.id).await;
        let rows = format!("{:?}", runner.store().messages(s.id, 0).unwrap());
        assert!(rows.contains("AGENTBENCH_TOKEN=[redacted server token]"), "{rows}");
        assert!(!rows.contains(&token), "the token was stored");
        let asked = format!("{:?}", seen.lock().unwrap());
        assert!(!asked.contains(&token), "the model was sent the token");
    }

    #[test]
    fn every_kind_of_secret_is_masked_where_the_server_takes_it_in() {
        use agent_native::secrets::{Guarded, redact};
        let store = Store::memory().unwrap();
        let seen = crate::nodes::Seen { version: "1".into(), api_version: 27, os: "linux".into(), arch: "x86_64".into() };
        for kind in Guarded::ALL {
            let fake = format!("Fake-{kind:?}-0123456789");
            let values = match kind {
                Guarded::ServerToken => vec![crate::token(&store).unwrap()],
                Guarded::SessionToken => {
                    vec![crate::scope::mint("server-token-for-minting", agent_native::test_session())]
                }
                Guarded::NodeToken => {
                    let (link, _) = store.new_node_link("box").unwrap();
                    let crate::nodes::Pair::Paired { secret, .. } = store.pair_node(&link, "box", &seen).unwrap() else {
                        panic!("not paired")
                    };
                    vec![link, secret]
                }
                Guarded::ModelKey => {
                    let low = crate::agent::native::Level { key: format!("{fake}-low"), ..Default::default() };
                    let model = crate::agent::native::Model { key: fake.clone(), low, ..Default::default() };
                    crate::agent::native::Shared::new(model);
                    vec![fake.clone(), format!("{fake}-low")]
                }
                Guarded::ProviderKey => {
                    let provider = agentbench_core::Provider { key: fake.clone(), ..Default::default() };
                    crate::providers::save(&store, &[provider]).unwrap();
                    vec![fake]
                }
                Guarded::TitleKey => {
                    let config = crate::titles::TitleModel { key: fake.clone(), ..Default::default() };
                    Titles::new(config, Default::default());
                    vec![fake]
                }
                Guarded::WebSearchKey => {
                    let dir = tempfile::tempdir().unwrap();
                    let file = dir.path().join("key");
                    std::fs::write(&file, &fake).unwrap();
                    let provider = crate::web_search::ProviderConfig {
                        kind: "brave".into(),
                        key_env: "AGENTBENCH_NO_SUCH_KEY".into(),
                        key_file: file.to_string_lossy().into_owned(),
                        ..Default::default()
                    };
                    crate::web_search::configure(crate::web_search::Settings { providers: vec![provider], ..Default::default() });
                    vec![fake]
                }
            };
            for value in values {
                assert_eq!(redact(&format!("X={value};")), format!("X=[redacted {}];", kind.label()), "{kind:?}");
            }
        }
    }

    struct Says(&'static str);

    #[async_trait]
    impl Agent for Says {
        fn name(&self) -> &str {
            "says"
        }
        fn label(&self) -> &str {
            "Says"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, _turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            io.emit(Event::Text { delta: self.0.into() });
            io.emit(Event::Done);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_cli_turn_whose_reply_is_compaction_text_is_failed() {
        let (runner, s) = setup(Box::new(Says("<analysis>\nx\n</analysis>\n<summary>\ny\n</summary>")));
        runner.send(&s, "go").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Failed);
    }

    #[tokio::test]
    async fn a_summary_asked_for_by_compact_may_be_wrapped_in_tags() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use serde_json::json;
        let (url, seen) = server(vec![
            (200, streamed(json!({"content": "done"}))),
            (200, streamed(json!({"content": "<summary>\nwe fixed login\n</summary>"}))),
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let (runner, s) = setup(Box::new(native));
        runner.send(&s, "one").unwrap();
        wait_idle(&runner, s.id).await;
        runner.send(&fresh_session(&runner, s.id), "/compact").unwrap();
        assert_eq!(wait_idle(&runner, s.id).await.status, SessionStatus::Idle);
        assert_eq!(seen.lock().unwrap().len(), 2);
        let rows = runner.store().messages(s.id, 0).unwrap();
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Summary { text } if text.contains("we fixed login"))));
    }

    fn titled(url: String, agent: Box<dyn Agent>, auto: bool) -> (Runner, Session) {
        use crate::agent::native::{Model, Shared};
        use crate::titles::{TitleModel, Titles};
        let (runner, s) = setup(agent);
        let main = Shared::new(Model::default());
        let config = TitleModel { url, model: "tiny".into(), ..TitleModel::default() };
        let runner = runner.with_titles(Titles::new(config, main));
        runner.store().set_title_auto(s.id, auto).unwrap();
        (runner, s)
    }

    #[tokio::test]
    async fn the_supervisor_chat_is_not_retitled_after_its_latest_topic() {
        let (url, seen) = crate::titles::fake::server(vec![
            (200, crate::titles::fake::completion("Latest topic")),
            (200, crate::titles::fake::completion("Latest topic")),
        ]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, other) = titled(url, script_agent("echo", script), true);
        let dir = tempfile::tempdir().unwrap();
        let sup = crate::projects::ensure_supervisor(runner.store(), &dir.path().join("sup")).unwrap();
        let tree = runner.store().main_worktree(sup.id).unwrap();
        let s = runner.store().add_session(tree.id, "echo", "Supervisor", None, None).unwrap();
        runner.store().set_title_auto(s.id, true).unwrap();
        runner.send(&s, "a surround bug").unwrap();
        wait_idle(&runner, s.id).await;
        runner.send(&other, "hello").unwrap();
        wait_idle(&runner, other.id).await;
        assert!(title_becomes(&runner, other.id, "Latest topic").await);
        assert_eq!(runner.store().session(s.id).unwrap().title, "Supervisor");
        assert_eq!(seen.lock().unwrap().len(), 1, "the model is not asked about the supervisor");
    }

    async fn title_becomes(runner: &Runner, id: SessionId, want: &str) -> bool {
        for _ in agent_core::testing::polls() {
            if runner.store().session(id).unwrap().title == want {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_stand_in_title_is_replaced_once_the_agent_has_answered() {
        let (url, seen) = crate::titles::fake::server(vec![(
            200,
            crate::titles::fake::completion("Say hello to the agent"),
        )]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), true);
        runner.send(&s, "hello there").unwrap();
        wait_idle(&runner, s.id).await;
        assert!(title_becomes(&runner, s.id, "Say hello to the agent").await);
        assert!(!runner.store().title_is_auto(s.id).unwrap(), "named once, not again");
        let sent = seen.lock().unwrap();
        let prompt = sent[0]["messages"][1]["content"].as_str().unwrap();
        assert!(prompt.contains("Person: hello there") && prompt.contains("Agent: hi"), "{prompt}");
    }

    #[tokio::test]
    async fn clearing_a_chat_names_it_again_from_the_new_conversation() {
        let (url, seen) = crate::titles::fake::server(vec![
            (200, crate::titles::fake::completion("First topic")),
            (200, crate::titles::fake::completion("Second topic")),
        ]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), true);
        runner.send(&s, "first question").unwrap();
        wait_idle(&runner, s.id).await;
        assert!(title_becomes(&runner, s.id, "First topic").await);
        assert!(!runner.store().title_is_auto(s.id).unwrap());
        let s = runner.store().session(s.id).unwrap();
        runner.send(&s, "/clear").unwrap();
        assert!(runner.store().title_is_auto(s.id).unwrap(), "clearing frees the title");
        runner.send(&s, "second question").unwrap();
        wait_idle(&runner, s.id).await;
        assert!(title_becomes(&runner, s.id, "Second topic").await);
        let sent = seen.lock().unwrap();
        let prompt = sent[1]["messages"][1]["content"].as_str().unwrap();
        assert!(
            prompt.contains("second question") && !prompt.contains("first question"),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn a_generated_title_is_refreshed_every_few_turns() {
        let (url, seen) = crate::titles::fake::server(vec![
            (200, crate::titles::fake::completion("First topic")),
            (200, crate::titles::fake::completion("Moved on to tests")),
        ]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), true);
        for n in 1..=5 {
            let s = runner.store().session(s.id).unwrap();
            runner.send(&s, &format!("question {n}")).unwrap();
            wait_idle(&runner, s.id).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let asked = seen.lock().unwrap().len();
            match n {
                1..=4 => assert_eq!(asked, 1.min(n), "turn {n}"),
                _ => assert_eq!(asked, 2, "turn {n}"),
            }
        }
        assert!(title_becomes(&runner, s.id, "Moved on to tests").await);
        let sent = seen.lock().unwrap();
        let prompt = sent[1]["messages"][1]["content"].as_str().unwrap();
        assert!(prompt.contains("Current title: First topic"), "{prompt}");
        assert!(prompt.contains("question 5") && !prompt.contains("question 1\n"), "{prompt}");
    }

    #[tokio::test]
    async fn a_title_someone_set_by_hand_is_never_refreshed() {
        let (url, seen) =
            crate::titles::fake::server(vec![(200, crate::titles::fake::completion("Not this"))]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), false);
        for n in 1..=6 {
            let s = runner.store().session(s.id).unwrap();
            runner.send(&s, &format!("q{n}")).unwrap();
            wait_idle(&runner, s.id).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_title_someone_chose_is_left_alone() {
        let (url, seen) =
            crate::titles::fake::server(vec![(200, crate::titles::fake::completion("Not this"))]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), false);
        runner.send(&s, "hello").unwrap();
        wait_idle(&runner, s.id).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(runner.store().session(s.id).unwrap().title, "t");
        assert!(seen.lock().unwrap().is_empty(), "the model is not even asked");
    }

    #[tokio::test]
    async fn a_failed_title_leaves_the_stand_in_for_the_next_turn() {
        let (url, _) = crate::titles::fake::server(vec![
            (500, "down".into()),
            (200, crate::titles::fake::completion("Second try")),
        ]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), true);
        runner.send(&s, "one").unwrap();
        wait_idle(&runner, s.id).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(runner.store().session(s.id).unwrap().title, "t");
        assert!(runner.store().title_is_auto(s.id).unwrap());
        runner.send(&runner.store().session(s.id).unwrap(), "two").unwrap();
        wait_idle(&runner, s.id).await;
        assert!(title_becomes(&runner, s.id, "Second try").await);
    }

    #[tokio::test]
    async fn the_title_command_renames_or_asks_the_model() {
        let (url, _) = crate::titles::fake::server(vec![(
            200,
            crate::titles::fake::completion("From the model"),
        )]);
        let script = r#"read p; echo "{\"text\":\"hi\"}""#;
        let (runner, s) = titled(url, script_agent("echo", script), false);
        runner.send(&s, "/title My own name").unwrap();
        assert_eq!(runner.store().session(s.id).unwrap().title, "My own name");
        runner.send(&s, "hello").unwrap();
        wait_idle(&runner, s.id).await;
        runner.send(&runner.store().session(s.id).unwrap(), "/title").unwrap();
        assert!(title_becomes(&runner, s.id, "From the model").await, "a bare /title asks again");

        let (bare, s2) = setup(script_agent("echo", script));
        let err = bare.send(&s2, "/title").unwrap_err();
        assert!(err.0.contains("no title model"), "{err}");
    }

    #[tokio::test]
    async fn a_missing_program_fails_cleanly() {
        let agent = JsonCommand {
            name: "ghost".into(),
            label: None,
            program: "/nonexistent/agent".into(),
            args: vec![],
            resume_args: vec![],
            model_args: vec![],
            prompt_on_stdin: true,
            session: None,
            text: None,
            error: None,
            input_tokens: None,
            output_tokens: None,
            plain: true,
        };
        let (runner, s) = setup(Box::new(agent));
        runner.send(&s, "x").unwrap();
        let done = wait_idle(&runner, s.id).await;
        assert_eq!(done.status, SessionStatus::Failed);
        let last = runner.store().messages(s.id, 0).unwrap().pop().unwrap();
        assert!(matches!(&last.entry, Entry::Error { text } if text.contains("could not start")));
    }

    #[tokio::test]
    async fn a_watcher_is_told_once_when_the_watched_session_finishes() {
        let script = r#"read p; sleep 0.2; echo "{\"text\":\"all done\"}""#;
        let (runner, watched) = setup(script_agent("echo", script));
        let main = runner.store().main_worktree(watched.project_id).unwrap();
        let watcher = runner.store().add_session(main.id, "echo", "boss", None, None).unwrap();
        runner.store().add_watch(watched.id, watcher.id).unwrap();

        runner.send(&watched, "do it").unwrap();
        wait_idle(&runner, watched.id).await;
        for _ in agent_core::testing::polls() {
            if runner.store().messages(watcher.id, 0).unwrap().iter().any(
                |m| matches!(&m.entry, Entry::User { text, .. } if text.contains("changed state to idle")),
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let told: Vec<String> = runner
            .store()
            .messages(watcher.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains(&format!("Session {}", watched.id)), "{told:?}");
        assert!(!told[0].contains("all done"), "{told:?}");
        assert!(told[0].contains("changed state to idle"), "{told:?}");
        assert!(runner.store().take_watchers(watched.id).unwrap().is_empty(), "fires once");
    }

    struct Rig {
        runner: Runner,
        store: Store,
        boss: Session,
        worker: Session,
        _dir: tempfile::TempDir,
    }

    fn rig(agent: Box<dyn Agent>, parented: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        let tree = store.main_worktree(p.id).unwrap();
        let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let sup_tree = store.main_worktree(sup.id).unwrap();
        let name = agent.name().to_string();
        let boss = store.add_session(sup_tree.id, "idle", "boss", None, None).unwrap();
        let worker = store.add_session(tree.id, &name, "worker", None, None).unwrap();
        if parented {
            store.set_parent(worker.id, Some(boss.id)).unwrap();
        }
        let runner = Runner::new(store.clone(), vec![agent, script_agent("idle", "read p; sleep 600")]);
        Rig { runner, store, boss, worker, _dir: dir }
    }

    async fn until(mut f: impl FnMut() -> bool) -> bool {
        for _ in agent_core::testing::polls() {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    struct Carder(Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl Agent for Carder {
        fn name(&self) -> &str {
            "carder"
        }
        fn label(&self) -> &str {
            "Carder"
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.0.lock().unwrap().push(turn.prompt.to_string());
            io.emit(Event::Text { delta: "ok".into() });
            if turn.prompt.contains("guarded") {
                let question = Question {
                    text: "run it?".into(),
                    options: vec!["Allow once".into(), "Deny".into()],
                    multiple: false,
                    secret: false,
                };
                let said = io.permit(question).await.unwrap_or_else(|e| e);
                self.0.lock().unwrap().push(format!("permit: {said}"));
            }
            if turn.prompt.ends_with("restart") {
                let approval = agentbench_core::Approval {
                    kind: agentbench_core::ApprovalKind::RestartServer,
                    project: None,
                    title: "Restart the agentbench server".into(),
                    reason: String::new(),
                    facts: Vec::new(),
                    list: Default::default(),
                    risk: agentbench_core::Risk::Severe,
                    choices: agentbench_core::Approval::standard_choices(),
                };
                let then = serde_json::json!({ "tool": "restart_server", "project": null });
                let said = match io.approve_then(approval, "approve_action", then).await {
                    Ok(d) => format!("decided {}", d.choice.label),
                    Err(e) => e,
                };
                self.0.lock().unwrap().push(said);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_card_the_user_has_not_answered_does_not_hold_the_supervisors_messages() {
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let r = rig(Box::new(Carder(seen.clone())), false);
        let tree = r.store.main_worktree(r.boss.project_id).unwrap();
        let boss = r.store.add_session(tree.id, "carder", "sup", None, None).unwrap();
        r.runner.send(&boss, "restart").unwrap();
        assert!(until(|| !r.runner.open_approvals().is_empty()).await, "no card");
        let card = r.runner.open_approvals()[0].id.clone();
        r.runner.tell(&boss, "check_in about a worker", Origin::new("check_in", Some(r.worker.id))).unwrap();
        let saw = |what: &str| seen.lock().unwrap().iter().any(|p| p.contains(what));
        assert!(until(|| saw("check_in about a worker")).await, "held behind the card: {:?}", seen.lock().unwrap());
        assert!(saw("still open"), "{:?}", seen.lock().unwrap());
        assert_eq!(r.runner.open_approvals().len(), 1, "the card stays for the user");
        assert!(until(|| !r.runner.is_running(boss.id)).await);
        let listed = |status| r.runner.with_queued(r.store.sessions().unwrap()).iter().any(|s| s.id == boss.id && s.status == status);
        assert!(listed(SessionStatus::Waiting), "the user no longer sees the chat needs them");
        r.runner.decide_approval(&card, 0, "").unwrap();
        assert!(until(|| saw("The user answered")).await, "{:?}", seen.lock().unwrap());
        assert!(r.runner.open_approvals().is_empty());
        assert!(until(|| listed(SessionStatus::Idle)).await);
        let rows = r.store.messages(boss.id, 0).unwrap();
        assert!(rows.iter().any(|m| matches!(&m.entry, Entry::Approval { decision: Some(d), .. } if d.choice.kind.allows())));
    }

    #[tokio::test]
    async fn a_late_allow_once_lets_the_same_call_through_one_time() {
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let r = rig(Box::new(Carder(seen.clone())), false);
        let tree = r.store.main_worktree(r.boss.project_id).unwrap();
        let boss = r.store.add_session(tree.id, "carder", "sup", None, None).unwrap();
        let count = |what: &str| seen.lock().unwrap().iter().filter(|p| p.starts_with(what)).count();
        r.runner.send(&boss, "guarded").unwrap();
        assert!(until(|| r.runner.is_running(boss.id) && r.store.session(boss.id).unwrap().status == SessionStatus::Waiting).await);
        let question = r
            .store
            .messages(boss.id, 0)
            .unwrap()
            .into_iter()
            .find_map(|m| match m.entry {
                Entry::Question { id, .. } => Some(id),
                _ => None,
            })
            .unwrap();
        r.runner.tell(&boss, "check_in about a worker", Origin::new("check_in", Some(r.worker.id))).unwrap();
        assert!(until(|| count("permit: still open") == 1).await, "{:?}", seen.lock().unwrap());
        assert!(until(|| !r.runner.is_running(boss.id)).await);
        r.runner.answer(boss.id, &question, vec!["Allow once".into()]).unwrap();
        assert!(until(|| seen.lock().unwrap().iter().any(|p| p.contains("The user answered your question"))).await);
        assert!(until(|| !r.runner.is_running(boss.id)).await);
        r.runner.send(&r.store.session(boss.id).unwrap(), "guarded again").unwrap();
        assert!(until(|| count("permit: Allow once") == 1).await, "{:?}", seen.lock().unwrap());
        assert!(until(|| !r.runner.is_running(boss.id)).await);
        r.runner.send(&r.store.session(boss.id).unwrap(), "guarded once more").unwrap();
        assert!(until(|| r.store.session(boss.id).unwrap().status == SessionStatus::Waiting).await, "the yes was used twice");
    }

    #[tokio::test]
    async fn a_restart_closes_a_detached_card_and_tells_the_supervisor() {
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let r = rig(Box::new(Carder(seen.clone())), false);
        let tree = r.store.main_worktree(r.boss.project_id).unwrap();
        let boss = r.store.add_session(tree.id, "carder", "sup", None, None).unwrap();
        r.runner.send(&boss, "restart").unwrap();
        assert!(until(|| !r.runner.open_approvals().is_empty()).await, "no card");
        r.runner.tell(&boss, "check_in about a worker", Origin::new("check_in", Some(r.worker.id))).unwrap();
        assert!(until(|| seen.lock().unwrap().iter().any(|p| p.contains("still open"))).await);
        assert!(until(|| !r.runner.is_running(boss.id)).await);
        r.runner.drain(Duration::from_secs(5), None).await;
        assert!(until(|| r.runner.open_approvals().is_empty()).await, "the card outlived the drain");
        let told = r.store.deferred(boss.id).unwrap();
        assert!(told.iter().any(|d| format!("{d:?}").contains("closed this card")), "{told:?}");
    }

    fn boss_was_told(r: &Rig) -> Vec<String> {
        r.store
            .messages(r.boss.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_user_stop_of_a_session_tells_no_watchers_and_records_who_stopped_it() {
        let script = r#"read p; sleep 600; echo '{"text":"late"}'"#;
        let r = rig(script_agent("echo", script), true);
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.worker, "go").unwrap();
        assert!(until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Running).await);
        assert!(r.runner.interrupt_by(r.worker.id, StopBy::User));
        wait_idle(&r.runner, r.worker.id).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(r.store.session(r.worker.id).unwrap().status, SessionStatus::Stopped);
        assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some("user"));
        assert!(boss_was_told(&r).is_empty(), "{:?}", boss_was_told(&r));
    }

    #[tokio::test]
    async fn a_stop_by_the_supervisor_of_a_child_sends_the_supervisor_no_notice() {
        let script = r#"read p; sleep 600; echo '{"text":"late"}'"#;
        let r = rig(script_agent("echo", script), true);
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.worker, "go").unwrap();
        assert!(until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Running).await);
        assert!(r.runner.interrupt_by(r.worker.id, StopBy::Supervisor));
        wait_idle(&r.runner, r.worker.id).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some("supervisor"));
        assert!(boss_was_told(&r).is_empty(), "{:?}", boss_was_told(&r));
    }

    #[tokio::test]
    async fn a_stop_by_any_other_actor_is_recorded_and_the_watchers_still_hear_it() {
        let cases = [
            (StopBy::AutopilotStuck, "autopilot_silent"),
            (StopBy::AutopilotMissingCap, "autopilot_missing_cap"),
            (StopBy::AutopilotMerge, "autopilot_merge"),
            (StopBy::Escalation, "escalation"),
            (StopBy::NodeLost, "node_lost"),
        ];
        for (by, expected) in cases {
            let r = rig(script_agent("echo", r#"read p; sleep 600; echo '{"text":"late"}'"#), true);
            r.store.add_watch(r.worker.id, r.boss.id).unwrap();
            r.runner.send(&r.worker, "go").unwrap();
            assert!(until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Running).await, "{expected}");
            assert!(r.runner.interrupt_by(r.worker.id, by), "{expected}");
            wait_idle(&r.runner, r.worker.id).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some(expected));
            let told = boss_was_told(&r);
            assert!(told.iter().any(|t| t.contains(&format!("Session {}", r.worker.id))), "{expected}: {told:?}");
        }
    }

    #[tokio::test]
    async fn a_session_the_user_types_into_after_a_stop_is_no_longer_quiet() {
        let script = r#"read p; sleep 0.2; echo '{"text":"done"}'"#;
        let r = rig(script_agent("echo", script), true);
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.worker, "go").unwrap();
        assert!(until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Running).await);
        assert!(r.runner.interrupt_by(r.worker.id, StopBy::User));
        wait_idle(&r.runner, r.worker.id).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some("user"));
        assert!(boss_was_told(&r).is_empty(), "{:?}", boss_was_told(&r));
        r.runner.send(&r.worker, "again").unwrap();
        wait_idle(&r.runner, r.worker.id).await;
        assert!(until(|| r.store.messages(r.boss.id, 0).unwrap().iter().any(|m| matches!(&m.entry, Entry::User { text, .. } if text.contains(&format!("Judge worker {}", r.worker.id))))).await, "{:?}", boss_was_told(&r));
        assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by, None, "running again clears it");
    }

    #[tokio::test]
    async fn a_supervisor_watching_its_worker_is_asked_for_a_verdict_when_its_turn_ends() {
        let r = rig(script_agent("echo", r#"read p; echo '{"text":"Pushed. Let me know if you want X."}'"#), true);
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.worker, "go").unwrap();
        wait_idle(&r.runner, r.worker.id).await;
        assert!(until(|| !boss_was_told(&r).is_empty()).await);
        let told = boss_was_told(&r).remove(0);
        assert!(told.contains("judge_session") && told.contains("Let me know if you want X"), "{told}");
    }

    #[tokio::test]
    async fn a_workers_question_goes_to_the_supervisor_and_its_answer_returns() {
        let r = rig(Box::new(Asker), true);
        r.runner.send(&r.worker, "pick").unwrap();
        assert!(until(|| !boss_was_told(&r).is_empty()).await, "the supervisor is told");
        let told = boss_was_told(&r).remove(0);
        assert!(told.contains("red or blue?") && told.contains("red | blue"), "{told}");
        assert!(told.contains(&r.worker.id.to_string()) && told.contains("worker"), "{told}");
        let from: Vec<Vec<String>> = r
            .store
            .messages(r.boss.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { from, .. } => Some(from),
                _ => None,
            })
            .collect();
        assert_eq!(from[0], [format!("question {}", r.worker.id)], "a routed question is a system message");
        assert_eq!(r.store.session(r.worker.id).unwrap().status, SessionStatus::Running);
        let args = serde_json::json!({"id": r.worker.id.to_string(), "answer": "blue"});
        r.runner.api.call("answer_session", &args, r.boss.id).unwrap();
        wait_idle(&r.runner, r.worker.id).await;
        let msgs: Vec<Entry> =
            r.store.messages(r.worker.id, 0).unwrap().into_iter().map(|m| m.entry).collect();
        assert_eq!(msgs.last().unwrap().text(), "you picked blue");
    }

    #[tokio::test]
    async fn escalating_puts_the_question_to_the_user_with_a_recommendation() {
        let r = rig(Box::new(Asker), true);
        r.runner.send(&r.worker, "pick").unwrap();
        assert!(until(|| !boss_was_told(&r).is_empty()).await);
        let args = serde_json::json!({"id": r.worker.id.to_string(), "recommendation": "blue"});
        r.runner.api.call("escalate_question", &args, r.boss.id).unwrap();
        assert!(
            until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Waiting).await
        );
        let notes: Vec<String> = r
            .store
            .messages(r.worker.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } => Some(text),
                _ => None,
            })
            .collect();
        assert!(notes.iter().any(|n| n.contains("recommends: blue")), "{notes:?}");
    }

    #[tokio::test]
    async fn a_child_waiting_on_a_question_tells_a_non_supervisor_parent_once() {
        let r = rig(Box::new(Asker), false);
        let tree = r.store.main_worktree(r.worker.project_id).unwrap();
        let lead = r.store.add_session(tree.id, "idle", "lead", None, None).unwrap();
        r.store.set_parent(r.worker.id, Some(lead.id)).unwrap();
        r.runner.send(&r.worker, "pick").unwrap();
        assert!(until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Waiting).await);
        assert!(until(|| r.store.deferred_count(lead.id).unwrap() + r.store.messages(lead.id, 0).unwrap().len() > 0).await);
        let told: Vec<String> = r
            .store
            .messages(lead.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, .. } => Some(text),
                _ => None,
            })
            .filter(|t| t.contains("red or blue?"))
            .collect();
        assert_eq!(told.len() + r.store.deferred_count(lead.id).unwrap(), 1, "{told:?}");
    }

    #[tokio::test]
    async fn an_unanswered_routed_question_falls_to_the_user_after_the_timeout() {
        let r = rig(Box::new(Asker), true);
        r.store.set_setting(SUPERVISOR_PATIENCE_SETTING, "0").unwrap();
        r.runner.send(&r.worker, "pick").unwrap();
        assert!(
            until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Waiting).await
        );
    }

    #[tokio::test]
    async fn a_secret_always_goes_to_the_user_and_the_supervisor_is_only_told() {
        let r = rig(Box::new(SecretAsker), true);
        r.runner.send(&r.worker, "key").unwrap();
        assert!(
            until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Waiting).await
        );
        let told = boss_was_told(&r).join("\n");
        assert!(told.contains("only told"), "{told}");
    }

    #[tokio::test]
    async fn a_session_without_a_supervisor_still_asks_the_user() {
        let r = rig(Box::new(Asker), false);
        r.runner.send(&r.worker, "pick").unwrap();
        assert!(
            until(|| r.store.session(r.worker.id).unwrap().status == SessionStatus::Waiting).await
        );
        assert!(boss_was_told(&r).is_empty());
    }

    #[tokio::test]
    async fn the_supervisor_stops_and_closes_another_projects_session() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        let tree = store.main_worktree(p.id).unwrap();
        let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let sup_tree = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(sup_tree.id, "echo", "boss", None, None).unwrap();
        let worker = store.add_session(tree.id, "echo", "worker", None, None).unwrap();
        let script = r#"read p; sleep 600; echo "{\"text\":\"late\"}""#;
        let runner = Runner::new(store.clone(), vec![script_agent("echo", script)]);
        runner.send(&worker, "slow").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(runner.is_running(worker.id));

        let id = serde_json::json!({"id": worker.id.to_string()});
        let out = runner.api.call("stop_session", &id, boss.id).unwrap();
        assert_eq!(out["was_running"], true);
        wait_idle(&runner, worker.id).await;
        assert_eq!(store.session(worker.id).unwrap().status, SessionStatus::Stopped);

        runner.api.call("close_session", &id, boss.id).unwrap();
        assert!(store.session(worker.id).is_err(), "the chat is gone");
        assert!(store.main_worktree(p.id).is_ok(), "the worktree stays");
    }

    #[tokio::test]
    async fn the_supervisor_chat_defaults_to_the_high_model_level_and_workers_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let runner = Runner::new(store.clone(), vec![script_agent("echo", "read p")]);

        let sup = runner.open_supervisor("echo").unwrap();
        assert_eq!(sup.model.as_deref(), Some("high"));
        store.set_model(sup.id, None).unwrap();
        assert_eq!(runner.open_supervisor("echo").unwrap().model.as_deref(), Some("high"));

        let worker = runner
            .start_session(NewSession {
                project_id: p.id,
                agent: "echo".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(worker.model, None);
    }

    #[tokio::test]
    async fn a_session_in_a_plain_folder_runs_in_place_and_refuses_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("plain");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "x").unwrap();
        let store = Store::memory().unwrap();
        let p = crate::projects::add_folder(&store, &folder, None).unwrap();
        let runner = Runner::new(store.clone(), vec![script_agent("echo", "read p")]);
        let s = runner
            .start_session(NewSession { project_id: p.id, agent: "echo".into(), ..Default::default() })
            .unwrap();
        let w = store.worktree(s.worktree_id).unwrap();
        assert_eq!(std::path::Path::new(&w.path), dunce::canonicalize(&folder).unwrap());
        let refused = runner.start_session(NewSession {
            project_id: p.id,
            agent: "echo".into(),
            place: Place::New { branch: "x".into() },
            ..Default::default()
        });
        assert!(refused.is_err());
        assert!(!folder.join(".git").exists());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn the_supervisor_runs_every_turn_on_the_supervisor_model_and_refuses_model_down() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let seen = Arc::new(Echo(Mutex::new(Vec::new())));
        struct Shared(Arc<Echo>);
        #[async_trait]
        impl Agent for Shared {
            fn name(&self) -> &str {
                self.0.name()
            }
            fn label(&self) -> &str {
                self.0.label()
            }
            fn available(&self) -> bool {
                true
            }
            fn about(&self) -> String {
                self.0.about()
            }
            fn resumable(&self) -> bool {
                true
            }
            async fn run(&self, t: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
                self.0.run(t, io).await
            }
        }
        let runner = Runner::new(store.clone(), vec![Box::new(Shared(seen.clone()))]);
        let pinned = crate::providers::supervisor_model(&store, "echo");

        let sup = runner.open_supervisor("echo").unwrap();
        store.set_model(sup.id, Some("high")).unwrap();
        runner.send(&store.session(sup.id).unwrap(), "hello").unwrap();
        wait_idle(&runner, sup.id).await;
        assert_eq!(seen.0.lock().unwrap().last().unwrap().1, pinned);

        let err = runner.send(&store.session(sup.id).unwrap(), "/model low").unwrap_err();
        assert!(err.0.contains("pinned"), "{}", err.0);
        assert_ne!(store.session(sup.id).unwrap().model.as_deref(), Some("low"));
        let err = runner.send(&store.session(sup.id).unwrap(), "/model medium").unwrap_err();
        assert!(err.0.contains("pinned"), "{}", err.0);
        runner.send(&store.session(sup.id).unwrap(), "/model high").unwrap();
        assert_eq!(store.session(sup.id).unwrap().model.as_deref(), Some("high"));

        let worker = runner
            .start_session(NewSession { project_id: p.id, agent: "echo".into(), ..Default::default() })
            .unwrap();
        runner.send(&worker, "/model low").unwrap();
        assert_eq!(store.session(worker.id).unwrap().model.as_deref(), Some("low"));
        runner.send(&store.session(worker.id).unwrap(), "hi").unwrap();
        wait_idle(&runner, worker.id).await;
        assert_eq!(seen.0.lock().unwrap().last().unwrap().1.as_deref(), Some("low"));
    }

    #[tokio::test]
    async fn the_supervisor_hears_back_from_a_session_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let sup_tree = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(sup_tree.id, "echo", "boss", None, None).unwrap();
        let script = r#"read p; sleep 0.2; echo "{\"text\":\"built it\"}""#;
        let runner = Runner::new(store.clone(), vec![script_agent("echo", script)]);

        let out = runner
            .api
            .call("start_session", &serde_json::json!({"project": p.id, "prompt": "go"}), boss.id)
            .unwrap();
        let child: SessionId = out["session"].as_str().unwrap().parse().unwrap();
        wait_idle(&runner, child).await;
        for _ in agent_core::testing::polls() {
            if !store.messages(boss.id, 0).unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let first = store.messages(boss.id, 0).unwrap().remove(0).entry;
        assert!(first.text().contains(&format!("Judge worker {child}")), "{first:?}");
        assert!(first.text().contains("built it") && first.text().contains("judge_session"));
    }

    #[tokio::test]
    async fn one_session_can_start_another_and_wait_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("r");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &main, None, false).unwrap();
        let tree = store.main_worktree(p.id).unwrap();
        let lead = store.add_session(tree.id, "echo", "lead", None, None).unwrap();
        let issue = store
            .add_issue(&agentbench_core::NewIssue {
                project_id: p.id,
                title: "Fix the thing".into(),
                ..Default::default()
            })
            .unwrap();
        let script = r#"read p; echo "{\"text\":\"did: $p\"}""#;
        let runner = Runner::new(store.clone(), vec![script_agent("echo", script)]);
        let api = crate::tools::StoreApi::new(store.clone());
        // The test api has no runner; the real one is wired through the runner's own handle.
        let e =
            api.call("start_session", &serde_json::json!({"prompt": "x"}), lead.id).unwrap_err();
        assert!(e.contains("cannot be started"));

        let wired = runner.api.clone();
        let out =
            wired.call("start_session", &serde_json::json!({"issue": issue.id}), lead.id).unwrap();
        let child: SessionId = out["session"].as_str().unwrap().parse().unwrap();
        assert!(out["worktree"].as_str().unwrap().starts_with("issue-"), "{out}");
        assert_eq!(store.issue(issue.id).unwrap().state, agentbench_core::IssueState::Doing);
        wait_idle(&runner, child).await;
        let status = wired
            .call("session_status", &serde_json::json!({"id": child.to_string()}), lead.id)
            .unwrap();
        assert_eq!(status["busy"], false);
        assert!(status["last_reply"].as_str().unwrap().contains("Fix the thing"), "{status}");

        wired
            .call(
                "send_message",
                &serde_json::json!({"id": child.to_string(), "text": "more"}),
                lead.id,
            )
            .unwrap();
        wait_idle(&runner, child).await;
        let said = store.messages(child, 0).unwrap();
        assert!(
            said.iter()
                .any(|m| m.entry.text().contains(&format!("Message from session {}", lead.id)))
        );

        let none = wired.call("start_session", &serde_json::json!({}), lead.id).unwrap_err();
        assert!(none.contains("`prompt`"), "{none}");
        let missing = wired
            .call("start_session", &serde_json::json!({"prompt": "x", "agent": "nope"}), lead.id)
            .unwrap_err();
        assert!(missing.contains("no agent named nope"), "{missing}");
    }

    #[tokio::test]
    async fn a_session_starts_in_another_project_only_with_the_users_permission() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        crate::git::testing::repo(&a);
        crate::git::testing::repo(&b);
        let store = Store::memory().unwrap();
        let pa = crate::projects::add(&store, &a, Some("alpha"), false).unwrap();
        let pb = crate::projects::add(&store, &b, Some("beta"), false).unwrap();
        let lead = store
            .add_session(store.main_worktree(pa.id).unwrap().id, "echo", "lead", None, None)
            .unwrap();
        let script = r#"read p; echo "{\"text\":\"did: $p\"}""#;
        let runner = Runner::new(store.clone(), vec![script_agent("echo", script)]);
        let api = runner.api.clone();
        let go = json!({"project": "beta", "prompt": "hello"});

        let listed = api.call("list_projects", &json!({}), lead.id).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 2);
        let e = api.call("start_session", &go, lead.id).unwrap_err();
        assert!(e.contains("needs the user's permission"), "{e}");
        assert!(
            !api.call("check_project", &json!({"project": "beta"}), lead.id).unwrap()["allowed"]
                .as_bool()
                .unwrap()
        );

        // Once: one session, then it asks again.
        api.call("grant_project", &json!({"project": pb.id, "scope": "once"}), lead.id).unwrap();
        let out = api.call("start_session", &go, lead.id).unwrap();
        assert_eq!(out["project"], "beta");
        let child: SessionId = out["session"].as_str().unwrap().parse().unwrap();
        assert_eq!(store.session(child).unwrap().project_id, pb.id);
        assert!(api.call("start_session", &go, lead.id).is_err());
        // The parent can follow the child in the other project; a stranger cannot.
        wait_idle(&runner, child).await;
        let st = api.call("session_status", &json!({"id": child.to_string()}), lead.id).unwrap();
        assert!(st["last_reply"].as_str().unwrap().contains("hello"));
        let stranger = store
            .add_session(store.main_worktree(pa.id).unwrap().id, "echo", "s", None, None)
            .unwrap();
        assert!(
            api.call("session_status", &json!({"id": child.to_string()}), stranger.id).is_err()
        );

        // Always for that project: no more asking, and it is remembered in the store.
        api.call("grant_project", &json!({"project": "beta", "scope": "project"}), lead.id)
            .unwrap();
        assert!(api.call("start_session", &go, stranger.id).is_ok());
        assert!(
            api.call("check_project", &json!({"project": pb.id}), lead.id).unwrap()["allowed"]
                .as_bool()
                .unwrap()
        );
        assert!(
            api.call("start_session", &json!({"project": 999, "prompt": "x"}), lead.id).is_err()
        );
    }
}

#[cfg(all(test, unix))]
mod deferred_tests {
    use super::*;

    struct Recorder {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
        ms: u64,
    }

    #[async_trait]
    impl Agent for Recorder {
        fn name(&self) -> &str {
            self.name
        }
        fn label(&self) -> &str {
            self.name
        }
        fn available(&self) -> bool {
            true
        }
        fn about(&self) -> String {
            "test".into()
        }
        fn resumable(&self) -> bool {
            false
        }
        fn steerable(&self) -> bool {
            true
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("turn: {}", turn.prompt));
            let end = tokio::time::Instant::now() + Duration::from_millis(self.ms);
            while tokio::time::Instant::now() < end {
                if let Some(s) = io.steer() {
                    self.log.lock().unwrap().push(format!("steer: {}", s.text));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            io.emit(Event::Text { delta: "ok".into() });
            Ok(())
        }
    }

    struct Rig {
        runner: Runner,
        store: Store,
        boss: Session,
        worker: Session,
        boss_log: Arc<Mutex<Vec<String>>>,
        worker_log: Arc<Mutex<Vec<String>>>,
        _dir: tempfile::TempDir,
    }

    fn rig_in(dir: tempfile::TempDir, store: Store) -> Rig {
        let boss_log = Arc::new(Mutex::new(Vec::new()));
        let worker_log = Arc::new(Mutex::new(Vec::new()));
        store.set_setting(crate::ledger::HOLD_SETTING, "0").unwrap();
        let sup = match store.supervisor_project().unwrap() {
            Some(p) => p,
            None => crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap(),
        };
        let existing = store.sessions().unwrap();
        let (boss, worker) = match existing.iter().find(|s| s.project_id == sup.id) {
            Some(b) => (b.clone(), existing.iter().find(|s| s.project_id != sup.id).unwrap().clone()),
            None => {
                let main = dir.path().join("r");
                crate::git::testing::repo(&main);
                let p = crate::projects::add(&store, &main, None, false).unwrap();
                let tree = store.main_worktree(p.id).unwrap();
                let sup_tree = store.main_worktree(sup.id).unwrap();
                let boss = store.add_session(sup_tree.id, "boss", "boss", None, None).unwrap();
                let worker = store.add_session(tree.id, "worker", "worker", None, None).unwrap();
                store.set_parent(worker.id, Some(boss.id)).unwrap();
                (boss, worker)
            }
        };
        let runner = Runner::new(
            store.clone(),
            vec![
                Box::new(Recorder { name: "boss", log: boss_log.clone(), ms: 800 }),
                Box::new(Recorder { name: "worker", log: worker_log.clone(), ms: 300 }),
            ],
        );
        Rig { runner, store, boss, worker, boss_log, worker_log, _dir: dir }
    }

    fn rig() -> Rig {
        rig_in(tempfile::tempdir().unwrap(), Store::memory().unwrap())
    }

    async fn idle(runner: &Runner, id: SessionId) {
        for _ in agent_core::testing::polls() {
            if !runner.is_running(id) {
                tokio::time::sleep(Duration::from_millis(30)).await;
                if !runner.is_running(id) {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("session {id} never finished");
    }

    async fn started(r: &Rig, log: &Arc<Mutex<Vec<String>>>) {
        for _ in agent_core::testing::polls() {
            if !log.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never started: {:?}", r.boss_log);
    }

    fn log(l: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        l.lock().unwrap().clone()
    }

    fn said_to(r: &Rig, id: SessionId) -> Vec<(String, Vec<String>)> {
        agentbench_core::shown(&r.store.messages(id, 0).unwrap())
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, from, .. } => Some((text, from)),
                _ => None,
            })
            .collect()
    }

    fn target_of(env: Vec<(String, String)>) -> Vec<String> {
        env.into_iter().filter(|(k, _)| k == "CARGO_TARGET_DIR").map(|(_, v)| v).collect()
    }

    #[tokio::test]
    async fn every_session_builds_in_its_own_folder_that_the_sweep_removes() {
        let r = rig();
        let p = r.worker.project_id;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cargo-target");
        std::fs::create_dir_all(&root).unwrap();
        r.store.set_setting(crate::target_dirs::ROOT_SETTING, &root.to_string_lossy()).unwrap();
        let issue = r
            .store
            .add_issue(&agentbench_core::NewIssue { project_id: p, title: "x".into(), ..Default::default() })
            .unwrap();
        let session = |branch: &str| {
            let tree = crate::projects::add_worktree(&r.store, p, branch, None).unwrap();
            r.store.add_session(tree.id, "worker", branch, None, Some(issue.id)).unwrap()
        };
        let (one, two) = (session("one"), session("two"));
        let first = target_of(r.runner.context(&one).env());
        let second = target_of(r.runner.context(&two).env());
        let plain = target_of(r.runner.context(&r.worker).env());
        assert_eq!((first.len(), second.len(), plain.len()), (1, 1, 1));
        assert!(first != second && first != plain, "{first:?} {second:?} {plain:?}");
        for d in [&first[0], &second[0], &plain[0]] {
            let d = std::path::Path::new(d);
            assert!(d.parent() == Some(root.as_path()) && d.is_dir(), "{}", d.display());
        }
        let kept = vec![("CARGO_TARGET_DIR".to_string(), "/mine".to_string())];
        let kept = agent_native::node_area::own_target(std::path::Path::new(&first[0]), kept);
        assert_eq!(target_of(kept), ["/mine"]);

        let patch = agentbench_core::IssuePatch { state: Some(agentbench_core::IssueState::Done), ..Default::default() };
        r.store.update_issue(issue.id, &patch).unwrap();
        r.store.delete_session(one.id).unwrap();
        r.store.delete_session(two.id).unwrap();
        let ctx = crate::target_dirs::Ctx {
            root: root.clone(),
            proc: dir.path().join("proc"),
            now: crate::store::now() + crate::target_dirs::STALE_MS + 60_000,
        };
        let boss = target_of(r.runner.context(&r.boss).env());
        crate::target_dirs::sweep(&r.store, &ctx);
        for d in [&first[0], &second[0]] {
            assert!(!std::path::Path::new(d).exists(), "{d} survived the sweep");
        }
        for d in [&plain[0], &boss[0]] {
            assert!(std::path::Path::new(d).is_dir(), "{d} was removed while its session exists");
        }
        r.store.delete_session(r.worker.id).unwrap();
        r.store.delete_session(r.boss.id).unwrap();
        crate::target_dirs::sweep(&r.store, &ctx);
        for d in [&plain[0], &boss[0]] {
            assert!(!std::path::Path::new(d).exists(), "{d} outlived its session");
        }
    }

    #[tokio::test]
    async fn the_session_context_carries_notes_read_from_files() {
        let r = rig();
        let p = r.worker.project_id;
        r.store.set_note(p, "tests", "cargo test", "agent", None, None).unwrap();
        r.store.set_global_note("style", "plain words").unwrap();
        let dir = std::fs::read_dir(r.store.memory_root())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|d| std::fs::read_to_string(d.join(".project")).is_ok_and(|s| s.trim() == p.to_string()))
            .unwrap();
        std::fs::write(dir.join("tests.md"), "# tests\n\nedited on disk\n").unwrap();
        let context = r.runner.context(&r.worker);
        assert_eq!(context.notes, [("tests".to_string(), "edited on disk".to_string())]);
        assert_eq!(context.global_notes, [("style".to_string(), "plain words".to_string())]);
    }

    #[tokio::test]
    async fn a_worker_report_turn_is_spoken_while_the_supervisors_voice_mode_is_on() {
        let r = rig();
        let report = || Origin::new("watch", Some(r.worker.id));
        r.runner.tell(&r.boss, "worker finished", report()).unwrap();
        idle(&r.runner, r.boss.id).await;
        let plain = log(&r.boss_log);
        assert!(!plain[0].contains(VOICE_STYLE), "voice mode is off: {:?}", plain[0]);

        r.store.set_setting(VOICE_SETTING, "1").unwrap();
        r.runner.tell(&r.boss, "worker finished again", report()).unwrap();
        idle(&r.runner, r.boss.id).await;
        let spoken = log(&r.boss_log);
        assert!(spoken[1].contains(VOICE_STYLE), "voice mode is on: {:?}", spoken[1]);

        r.runner.send_spoken(&r.boss, "carry on", &[], false).unwrap();
        idle(&r.runner, r.boss.id).await;
        r.runner.tell(&r.boss, "one more report", report()).unwrap();
        idle(&r.runner, r.boss.id).await;
        let off = log(&r.boss_log);
        assert!(!off[3].contains(VOICE_STYLE), "a typed turn said voice off: {:?}", off[3]);
    }

    #[tokio::test]
    async fn a_worker_that_stops_with_open_todo_items_is_sent_the_continuation_once() {
        let r = rig();
        let issue = r
            .store
            .add_issue(&agentbench_core::NewIssue { project_id: r.worker.project_id, title: "t".into(), ..Default::default() })
            .unwrap();
        let tree = r.store.worktree(r.worker.worktree_id).unwrap();
        let w = r.store.add_session(tree.id, "worker", "issue worker", None, Some(issue.id)).unwrap();
        let list = serde_json::json!({"items": [{"text": "run the tests", "status": "pending"}]});
        r.store
            .add_message(w.id, &Entry::Tool { call_id: "t".into(), name: "todo_write".into(), input: list, output: Some(String::new()), error: false, live: None, media: Vec::new() })
            .unwrap();
        r.runner.send(&w, "go").unwrap();
        idle(&r.runner, w.id).await;
        let seen = log(&r.worker_log);
        let nudges = seen.iter().filter(|l| l.contains("Do not stop with items you can do yourself")).count();
        assert_eq!(nudges, 1, "{seen:?}");
        assert!(seen.iter().any(|l| l.contains("- run the tests")), "{seen:?}");
        assert_eq!(r.store.session(w.id).unwrap().status, SessionStatus::Idle);
    }

    #[tokio::test]
    async fn a_spoken_message_reaches_the_agent_tagged_once_and_is_stored_tagged() {
        let r = rig();
        r.runner.send_spoken(&r.worker, "fix the login", &[], true).unwrap();
        idle(&r.runner, r.worker.id).await;
        r.runner.send_spoken(&r.worker, "SST already tagged", &[], true).unwrap();
        idle(&r.runner, r.worker.id).await;
        r.runner.send(&r.worker, "typed words").unwrap();
        idle(&r.runner, r.worker.id).await;
        let seen = log(&r.worker_log);
        assert_eq!(seen[0], "turn: SST fix the login");
        assert_eq!(seen[1], "turn: SST already tagged");
        assert_eq!(seen[2], "turn: typed words");
        let stored: Vec<String> = r
            .store
            .messages(r.worker.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::User { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(stored, ["SST fix the login", "SST already tagged", "typed words"]);
    }

    #[tokio::test]
    async fn a_spoken_supervisor_turn_is_tagged_and_still_gets_the_voice_instruction() {
        let r = rig();
        r.store.set_setting(VOICE_SETTING, "1").unwrap();
        r.runner.send_spoken(&r.boss, "what is running", &[], true).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert!(seen[0].starts_with("turn: SST what is running"), "{:?}", seen[0]);
        assert!(seen[0].contains(VOICE_STYLE));
        assert_eq!(seen[0].matches("SST").count(), 1);
    }

    #[tokio::test]
    async fn a_system_message_waits_for_the_supervisor_to_finish_its_turn() {
        let r = rig();
        r.runner.send(&r.boss, "review the queue").unwrap();
        started(&r, &r.boss_log).await;
        let origin = Origin::new("watch", Some(r.worker.id));
        r.runner.tell(&r.boss, "worker finished", origin).unwrap();
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 1);
        let shown = r.runner.with_queued(vec![r.store.session(r.boss.id).unwrap()]);
        assert_eq!(shown[0].deferred, 1);
        assert!(shown[0].queued.is_empty(), "not in the steer inbox");
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert!(!seen.iter().any(|l| l.starts_with("steer")), "{seen:?}");
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[1].starts_with("turn: [") && seen[1].contains("worker finished"), "{seen:?}");
        assert!(seen[1].contains(&format!("watch {}", r.worker.id)), "{seen:?}");
        let told = said_to(&r, r.boss.id);
        assert_eq!(told.last().unwrap().1, [format!("watch {}", r.worker.id)]);
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 0);
    }

    #[tokio::test]
    async fn the_user_still_steers_a_busy_supervisor() {
        let r = rig();
        r.runner.send(&r.boss, "review the queue").unwrap();
        started(&r, &r.boss_log).await;
        r.runner.send(&r.boss, "stop that, look at the login bug").unwrap();
        idle(&r.runner, r.boss.id).await;
        assert_eq!(
            log(&r.boss_log),
            ["turn: review the queue", "steer: stop that, look at the login bug"]
        );
    }

    #[tokio::test]
    async fn messages_queued_during_a_turn_arrive_as_one_digest_in_order_without_repeats() {
        let r = rig();
        r.runner.send(&r.boss, "go").unwrap();
        started(&r, &r.boss_log).await;
        let w = Some(r.worker.id);
        r.runner.tell(&r.boss, "first", Origin::new("watch", w)).unwrap();
        r.runner.tell(&r.boss, "second", Origin::new("autopilot", w)).unwrap();
        r.runner.tell(&r.boss, "first", Origin::new("watch", w)).unwrap();
        r.runner.tell(&r.boss, "third", Origin::new("session", None)).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert_eq!(seen.len(), 2, "one digest turn: {seen:?}");
        let digest = &seen[1];
        assert!(digest.contains("3 messages"), "{digest}");
        assert_eq!(digest.matches(": first").count(), 1, "{digest}");
        let at = |s: &str| digest.find(s).unwrap();
        assert!(at(": first") < at(": second") && at(": second") < at(": third"), "{digest}");
        let from = said_to(&r, r.boss.id).pop().unwrap().1;
        assert_eq!(
            &from,
            &[
                format!("watch {}", r.worker.id),
                format!("autopilot {}", r.worker.id),
                "session".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn an_unanswered_judge_request_holds_the_supervisor_busy_until_the_cap() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.runner.tell(&r.boss, "judge worker", Origin::new("judge", Some(r.worker.id))).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        let nudges = seen.iter().filter(|l| l.contains("You still have 1 open items")).count();
        assert_eq!(nudges, 3, "{seen:?}");
        let notices: Vec<String> = r
            .store
            .messages(r.boss.id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } => Some(text),
                _ => None,
            })
            .collect();
        assert!(notices.iter().any(|n| n.contains("left 1 items open") && n.contains("judge worker")), "{notices:?}");
        assert_eq!(r.store.session(r.boss.id).unwrap().status, SessionStatus::Idle);
    }

    #[tokio::test]
    async fn a_plain_reply_closes_the_user_ask() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.runner.send(&r.boss, "what about the sessions").unwrap();
        idle(&r.runner, r.boss.id).await;
        let open = r.store.open_items(r.boss.id).unwrap();
        assert!(open.is_empty(), "{open:?} {:?}", log(&r.boss_log));
    }

    #[tokio::test]
    async fn a_long_judge_request_counts_only_parts_the_prompt_carries() {
        let r = rig();
        let tree = crate::projects::add_worktree(&r.store, r.store.session(r.worker.id).unwrap().project_id, "feat", None).unwrap();
        let w = r.store.add_session(tree.id, "worker", "w", None, None).unwrap();
        r.store.set_parent(w.id, Some(r.boss.id)).unwrap();
        std::fs::write(std::path::Path::new(&tree.path).join("big.txt"), "x\n".repeat(20_000)).unwrap();
        std::fs::write(std::path::Path::new(&tree.path).join("small.txt"), "y\n").unwrap();
        for args in [vec!["add", "."], vec!["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "work"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&tree.path).args(&args).status().unwrap().success());
        }
        let session = r.store.session(w.id).unwrap();
        let text = crate::autopilot::judge_request(&r.store, &session);
        r.runner.tell(&r.boss, &text, Origin::new("judge", Some(w.id))).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        let prompt = seen.iter().find(|l| l.contains("Judge worker")).expect("the judge prompt reached the supervisor");
        assert!(prompt.contains("big.txt part 0"), "first part delivered: {}", &prompt[..prompt.len().min(400)]);
        assert!(!prompt.contains("small.txt part 0"), "budget exhausted before small.txt");
        let head = crate::autopilot::head_of(&r.store, &session).unwrap();
        assert_eq!(crate::judge_diff::read_paths(&r.store, w.id, &head), vec!["big.txt#0"]);
        assert!(crate::judge_diff::unread_files(&r.store, w.id, &crate::judge_diff::changed_files(&r.store, &session)).contains(&"small.txt".to_string()));
    }

    #[tokio::test]
    async fn a_judge_session_call_lets_the_supervisor_go_idle() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.runner.tell(&r.boss, "judge worker", Origin::new("judge", Some(r.worker.id))).unwrap();
        started(&r, &r.boss_log).await;
        let args = serde_json::json!({"id": r.worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check boundary check acceptance criteria"});
        r.runner.api.call("judge_session", &args, r.boss.id).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert!(!seen.iter().any(|l| l.contains("You still have")), "{seen:?}");
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_worker_starting_a_chat_turn_closes_its_judge_item() {
        let r = rig();
        crate::ledger::delivered(&r.store, r.boss.id, "judge", Some(r.worker.id), "judge the worker");
        let log_id = r.store.open_items(r.boss.id).unwrap()[0].log_id.unwrap();
        r.runner.send(&r.worker, "carry on").unwrap();
        started(&r, &r.worker_log).await;
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty());
        let log = r.store.log_item(log_id).unwrap().unwrap();
        assert_eq!((log.action.as_str(), log.outcome.as_str()), ("resumed", "worker resumed, judge on next turn end"));
        idle(&r.runner, r.worker.id).await;
    }

    #[tokio::test]
    async fn a_restart_after_a_resumed_turn_ends_with_a_fresh_judge_request() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.runner.send(&r.worker, "do the work").unwrap();
        started(&r, &r.worker_log).await;
        idle(&r.runner, r.worker.id).await;
        r.runner.tell(&r.boss, "judge worker", Origin::new("judge", Some(r.worker.id))).unwrap();
        assert_eq!(r.store.open_items(r.boss.id).unwrap().len(), 1);
        r.runner.stop(r.worker.id, StopBy::User);
        r.worker_log.lock().unwrap().clear();
        r.runner.send(&r.worker, "carry on").unwrap();
        started(&r, &r.worker_log).await;
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty(), "the stale request is dropped on resume");
        idle(&r.runner, r.worker.id).await;
        let open = r.store.open_items(r.boss.id).unwrap();
        assert_eq!(open.len(), 1, "the new turn end asks again");
        assert_eq!(open[0].kind, "judge");
        let args = serde_json::json!({"id": r.worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check boundary check acceptance criteria"});
        r.runner.api.call("judge_session", &args, r.boss.id).unwrap();
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_compaction_turn_leaves_the_judge_item_open() {
        let r = rig();
        crate::ledger::delivered(&r.store, r.boss.id, "judge", Some(r.worker.id), "judge the worker");
        let prompt = Message { text: COMPACT_PROMPT.into(), ..Default::default() };
        r.runner.send_text(&r.worker, prompt, Mode::Compact).unwrap();
        started(&r, &r.worker_log).await;
        idle(&r.runner, r.worker.id).await;
        assert_eq!(r.store.open_items(r.boss.id).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_judge_request_for_a_closed_session_is_dropped_and_logged() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.store.delete_session(r.worker.id).unwrap();
        r.runner.tell(&r.boss, "judge worker", Origin::new("judge", Some(r.worker.id))).unwrap();
        idle(&r.runner, r.boss.id).await;
        assert!(log(&r.boss_log).iter().all(|l| !l.contains("judge worker")), "{:?}", log(&r.boss_log));
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty());
        let feed = r.store.autopilot_log(20).unwrap_or_default();
        assert!(format!("{feed:?}").contains("session closed"), "{feed:?}");
    }

    #[tokio::test]
    async fn a_second_judge_request_for_a_judged_head_is_not_delivered_again() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        let origin = || Origin::new("judge", Some(r.worker.id));
        r.runner.tell(&r.boss, "judge worker", origin()).unwrap();
        started(&r, &r.boss_log).await;
        let args = serde_json::json!({"id": r.worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check boundary check acceptance criteria"});
        r.runner.api.call("judge_session", &args, r.boss.id).unwrap();
        r.runner.tell(&r.boss, "judge worker again", origin()).unwrap();
        idle(&r.runner, r.boss.id).await;
        assert!(!log(&r.boss_log).iter().any(|l| l.contains("again")), "{:?}", log(&r.boss_log));
        assert!(r.store.open_items(r.boss.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_supervisor_that_ignores_the_second_of_two_queued_messages_is_not_let_go_idle() {
        let r = rig();
        r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
        r.runner.send(&r.boss, "go").unwrap();
        started(&r, &r.boss_log).await;
        r.runner.tell(&r.boss, "judge worker", Origin::new("judge", Some(r.worker.id))).unwrap();
        r.runner.tell(&r.boss, "check on worker", Origin::new("check_in", Some(r.worker.id))).unwrap();
        let args = serde_json::json!({"id": r.worker.id.to_string(), "verdict": "concluded_pass", "reason": "ok", "review": "duplicate check boundary check acceptance criteria"});
        r.runner.api.call("judge_session", &args, r.boss.id).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        let reminder = seen.iter().find(|l| l.contains("You still have")).expect("a reminder turn");
        assert!(reminder.contains("1 open items") && reminder.contains("check_in for session"), "{reminder}");
        assert!(!reminder.contains("judge for session"), "{reminder}");
    }

    #[tokio::test]
    async fn two_judge_requests_for_one_worker_leave_one_open_item() {
        let r = rig();
        let origin = || Origin::new("judge", Some(r.worker.id));
        r.runner.tell(&r.boss, "judge worker", origin()).unwrap();
        r.runner.tell(&r.boss, "judge worker, newer", origin()).unwrap();
        assert_eq!(r.store.open_items(r.boss.id).unwrap().len(), 1);
    }

    #[test]
    fn a_batch_is_numbered_with_user_first_then_judge_then_check_in() {
        let mk = |i: i64, source: &str, text: &str| Deferred {
            id: i,
            source: source.into(),
            worker: None,
            urgent: false,
            text: text.into(),
            created_at: i,
        };
        let m = digest_of(vec![
            mk(1, "check_in", "c-one"),
            mk(2, "watch", "w-one"),
            mk(3, "judge", "j-one"),
            mk(4, "user", "u-one"),
        ]);
        let at = |s: &str| m.text.find(s).unwrap();
        assert!(at("u-one") < at("j-one") && at("j-one") < at("c-one") && at("c-one") < at("w-one"), "{}", m.text);
        assert!(m.text.contains("1. [") && m.text.contains("4. ["), "{}", m.text);
    }

    #[test]
    fn a_burst_is_capped_to_the_newest_and_says_how_many_were_folded() {
        let all: Vec<Deferred> = (0..20)
            .map(|i| Deferred {
                id: i,
                source: "watch".into(),
                worker: None,
                urgent: false,
                text: format!("finish number {i:02}"),
                created_at: 0,
            })
            .collect();
        let m = digest_of(all);
        assert!(m.text.starts_with("20 messages"), "{}", m.text);
        assert!(m.text.contains(&format!("{} older ones are folded in", 20 - DIGEST_MAX)), "{}", m.text);
        assert!(!m.text.contains("finish number 07"), "{}", m.text);
        assert!(m.text.contains("finish number 08") && m.text.contains("finish number 19"));
        assert_eq!(m.text.matches("finish number").count(), DIGEST_MAX);
    }

    #[tokio::test]
    async fn an_urgent_message_waits_until_the_turn_is_long_then_interrupts() {
        let r = rig();
        r.runner.send(&r.boss, "go").unwrap();
        started(&r, &r.boss_log).await;
        let urgent = Origin::new("session", Some(r.worker.id)).urgent(true);
        r.runner.tell(&r.boss, "BLOCKED early", urgent.clone()).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert!(!seen.iter().any(|l| l.starts_with("steer")), "under the threshold it waits: {seen:?}");
        assert!(seen.last().unwrap().contains("BLOCKED early"));

        r.boss_log.lock().unwrap().clear();
        r.store.set_setting(URGENT_AFTER_SETTING, "0").unwrap();
        r.runner.send(&r.store.session(r.boss.id).unwrap(), "go again").unwrap();
        started(&r, &r.boss_log).await;
        r.runner.tell(&r.boss, "a plain finish", Origin::new("watch", None)).unwrap();
        r.runner.tell(&r.boss, "BLOCKED late", urgent).unwrap();
        idle(&r.runner, r.boss.id).await;
        let seen = log(&r.boss_log);
        assert!(seen.iter().any(|l| l.starts_with("steer: ") && l.contains("BLOCKED late")), "{seen:?}");
        assert!(!seen.iter().any(|l| l.starts_with("steer: ") && l.contains("a plain finish")), "{seen:?}");
        assert!(seen.last().unwrap().starts_with("turn: ") && seen.last().unwrap().contains("a plain finish"));
    }

    #[tokio::test]
    async fn a_worker_is_still_steered_by_the_supervisor_and_the_autopilot() {
        let r = rig();
        r.runner.send(&r.worker, "build it").unwrap();
        started(&r, &r.worker_log).await;
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "use the new api"});
        r.runner.api.call("send_message", &args, r.boss.id).unwrap();
        r.runner.tell(&r.worker, "Autopilot: no output", Origin::new("autopilot", None)).unwrap();
        idle(&r.runner, r.worker.id).await;
        let seen = log(&r.worker_log);
        assert!(seen.iter().any(|l| l.starts_with("steer: ") && l.contains("use the new api")), "{seen:?}");
        assert!(seen.iter().any(|l| l == "steer: Autopilot: no output"), "{seen:?}");
        assert_eq!(r.store.deferred_count(r.worker.id).unwrap(), 0);
    }

    #[tokio::test]
    async fn a_session_set_to_queue_system_messages_waits_too() {
        let r = rig();
        r.store.set_queue_system(r.worker.id, true).unwrap();
        let worker = r.store.session(r.worker.id).unwrap();
        r.runner.send(&worker, "build it").unwrap();
        started(&r, &r.worker_log).await;
        r.runner.tell(&worker, "Autopilot: no output", Origin::new("autopilot", None)).unwrap();
        idle(&r.runner, r.worker.id).await;
        let seen = log(&r.worker_log);
        assert!(!seen.iter().any(|l| l.starts_with("steer")), "{seen:?}");
        assert_eq!(seen.len(), 2, "{seen:?}");
    }

    #[tokio::test]
    async fn a_restart_keeps_the_waiting_messages_and_an_idle_supervisor_gets_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let (boss, worker) = {
            let r = rig_in(tempfile::tempdir_in(dir.path()).unwrap(), Store::open(&path).unwrap());
            let keep = r._dir.path().to_path_buf();
            r.runner.send(&r.boss, "go").unwrap();
            started(&r, &r.boss_log).await;
            r.runner.tell(&r.boss, "finished while you worked", Origin::new("watch", Some(r.worker.id))).unwrap();
            r.runner.interrupt_by(r.boss.id, StopBy::User);
            idle(&r.runner, r.boss.id).await;
            let _ = keep;
            (r.boss.id, r.worker.id)
        };
        let store = Store::open(&path).unwrap();
        assert_eq!(store.deferred_count(boss).unwrap(), 1, "kept across the restart");
        let r = rig_in(tempfile::tempdir().unwrap(), store);
        assert_eq!((r.boss.id, r.worker.id), (boss, worker));
        r.runner.deliver_backlog();
        started(&r, &r.boss_log).await;
        idle(&r.runner, boss).await;
        let seen = log(&r.boss_log);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].contains("finished while you worked"), "{seen:?}");
        assert_eq!(r.store.deferred_count(boss).unwrap(), 0);
    }

    #[tokio::test]
    async fn watch_notices_and_judge_requests_reach_the_supervisor_as_system_messages() {
        let r = rig();
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.boss, "go").unwrap();
        started(&r, &r.boss_log).await;
        r.runner.send(&r.worker, "build").unwrap();
        idle(&r.runner, r.worker.id).await;
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 1, "the judge request waits");
        idle(&r.runner, r.boss.id).await;
        let from = said_to(&r, r.boss.id).pop().unwrap().1;
        assert_eq!(from, [format!("judge {}", r.worker.id)], "its own idle child is judged");

        r.store.set_parent(r.worker.id, None).unwrap();
        r.store.add_watch(r.worker.id, r.boss.id).unwrap();
        r.runner.send(&r.store.session(r.boss.id).unwrap(), "again").unwrap();
        r.runner.send(&r.store.session(r.worker.id).unwrap(), "build").unwrap();
        idle(&r.runner, r.worker.id).await;
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 1, "the watch notice waits");
        idle(&r.runner, r.boss.id).await;
        let from = said_to(&r, r.boss.id).pop().unwrap().1;
        assert_eq!(from, [format!("watch {}", r.worker.id)]);
    }
    async fn parent_rig(
        r: &Rig,
    ) -> (Session, Session) {
        let tree = r.worker.worktree_id;
        let parent = r.store.add_session(tree, "worker", "parent", None, None).unwrap();
        let child = r.store.add_session(tree, "worker", "child", None, None).unwrap();
        r.store.set_parent(child.id, Some(parent.id)).unwrap();
        (parent, r.store.session(child.id).unwrap())
    }

    #[tokio::test]
    async fn every_way_a_child_stops_is_an_open_item_its_parent_must_act_on() {
        use agentbench_core::SessionStatus::{Failed, Idle, Stopped};
        for (status, by) in [(Idle, None), (Failed, None), (Stopped, Some(crate::runner::StopBy::Supervisor))] {
            let r = rig();
            r.store.set_setting(crate::ledger::HOLD_SETTING, "1").unwrap();
            let (parent, child) = parent_rig(&r).await;
            r.store.set_status(child.id, status).unwrap();
            if let Some(by) = by {
                r.store.set_stopped_by(child.id, by.as_str()).unwrap();
            }
            r.runner.tell_watchers(child.id);
            assert_eq!(crate::ledger::open_children(&r.store, parent.id), [child.id], "{status:?}");
            idle(&r.runner, parent.id).await;
            let nudged = log(&r.worker_log).iter().filter(|l| l.contains("You still have 1 open items") && l.contains(&child.id.to_string())).count();
            assert!(nudged > 0, "{status:?}: the parent ended its turn past the child: {:?}", log(&r.worker_log));
            assert!(crate::ledger::open_children(&r.store, parent.id).is_empty(), "{status:?}");
            assert_eq!(r.store.session(child.id).unwrap().parent, Some(r.boss.id), "{status:?}: handed up");
        }
    }

    #[tokio::test]
    async fn acting_on_a_child_clears_its_item_and_the_users_stop_makes_none() {
        for tool in ["send_message", "close_session", "user_stop"] {
            let r = rig();
            let (parent, child) = parent_rig(&r).await;
            if tool == "user_stop" {
                r.store.set_status(child.id, agentbench_core::SessionStatus::Stopped).unwrap();
                r.store.set_stopped_by(child.id, crate::runner::StopBy::User.as_str()).unwrap();
                r.runner.tell_watchers(child.id);
            } else {
                crate::ledger::child_stopped(&r.store, parent.id, child.id, "stopped");
                let args = serde_json::json!({"id": child.id.to_string(), "text": "carry on"});
                r.runner.api.call(tool, &args, parent.id).unwrap();
                crate::ledger::sweep(&r.store, parent.id);
            }
            assert!(crate::ledger::open_children(&r.store, parent.id).is_empty(), "{tool}");
        }
    }

    #[tokio::test]
    async fn a_child_whose_parent_is_gone_goes_to_the_supervisor() {
        let r = rig();
        let (parent, child) = parent_rig(&r).await;
        r.store.delete_session(parent.id).unwrap();
        r.store.add_watch(child.id, r.boss.id).unwrap();
        r.runner.tell_watchers(child.id);
        assert_eq!(r.store.session(child.id).unwrap().parent, Some(r.boss.id));
        assert!(r.store.open_items(r.boss.id).unwrap().iter().any(|i| i.target == Some(child.id.to_string())));
    }

    #[tokio::test]
    async fn a_turn_the_user_started_is_not_sent_for_judging() {
        let r = rig();
        r.runner.send(&r.worker, "fix the car test").unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        let before = said_to(&r, r.boss.id).len();
        crate::autopilot::mark_human(&r.store, &r.worker);
        r.runner.send(&r.worker, "here is my answer").unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        assert_eq!(said_to(&r, r.boss.id).len(), before, "{:?}", said_to(&r, r.boss.id));
    }

    #[tokio::test]
    async fn a_supervisor_message_to_a_judged_session_does_not_rearm_judging() {
        let r = rig();
        let head = crate::autopilot::head_of(&r.store, &r.worker);
        r.store.add_verdict(r.worker.id, None, head.as_deref(), "waiting_on_user", "needs the car", None, "ask", r.boss.id).unwrap();
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "carry on"});
        r.runner.api.call("send_message", &args, r.boss.id).unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        assert!(said_to(&r, r.boss.id).iter().all(|(_, f)| f != &[format!("judge {}", r.worker.id)]), "{:?}", said_to(&r, r.boss.id));
    }

    #[tokio::test]
    async fn a_new_commit_after_a_verdict_is_sent_for_judging_once() {
        let r = rig();
        let head = crate::autopilot::head_of(&r.store, &r.worker);
        r.store.add_verdict(r.worker.id, None, head.as_deref(), "waiting_on_user", "needs the car", None, "ask", r.boss.id).unwrap();
        let tree = r.store.worktree(r.worker.worktree_id).unwrap();
        let committed = std::process::Command::new("git")
            .arg("-C")
            .arg(&tree.path)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "more"])
            .status()
            .unwrap();
        assert!(committed.success());
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "carry on"});
        r.runner.api.call("send_message", &args, r.boss.id).unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        let told: Vec<_> = said_to(&r, r.boss.id).into_iter().filter(|(_, f)| f == &[format!("judge {}", r.worker.id)]).collect();
        assert_eq!(told.len(), 1, "{told:?}");
    }

    #[tokio::test]
    async fn the_supervisor_cannot_message_a_session_the_user_just_wrote_to() {
        let r = rig();
        crate::autopilot::mark_human(&r.store, &r.worker);
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "do this instead"});
        let refused = r.runner.api.call("send_message", &args, r.boss.id).unwrap_err();
        assert!(refused.contains("driving"), "{refused}");
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "Answering the user: do this"});
        r.runner.api.call("send_message", &args, r.boss.id).unwrap();
        idle(&r.runner, r.worker.id).await;
    }

    #[tokio::test]
    async fn a_judged_head_is_not_sent_for_judging_again_until_the_worker_hears_something_new() {
        let r = rig();
        let head = crate::autopilot::head_of(&r.store, &r.worker);
        r.store.add_verdict(r.worker.id, None, head.as_deref(), "concluded_pass", "ok", None, "done", r.boss.id).unwrap();
        r.store.set_status(r.worker.id, SessionStatus::Idle).unwrap();
        r.runner.tell_watchers(r.worker.id);
        idle(&r.runner, r.boss.id).await;
        assert!(said_to(&r, r.boss.id).is_empty(), "{:?}", said_to(&r, r.boss.id));
        tokio::time::sleep(Duration::from_millis(10)).await;
        r.store.add_message(r.worker.id, &Entry::user("one more thing")).unwrap();
        r.runner.tell_watchers(r.worker.id);
        idle(&r.runner, r.boss.id).await;
        assert_eq!(said_to(&r, r.boss.id).len(), 1);
    }

    #[tokio::test]
    async fn a_final_done_line_to_the_parent_is_reported_delivered_and_reaches_it_once() {
        let r = rig();
        let line = "DONE #1 branch tests:pass ok";
        let args = serde_json::json!({"id": r.boss.id.to_string(), "text": line});
        let out = r.runner.api.call("send_message", &args, r.worker.id).unwrap();
        assert_eq!(out["sent"], r.boss.id.to_string(), "{out}");
        assert!(!out.to_string().contains("not delivered"), "{out}");
        assert!(said_to(&r, r.boss.id).is_empty(), "not on top of the turn-end report");
        let filed = r.store.issues().unwrap().into_iter().filter(|i| i.labels.contains(&crate::process::LABEL.to_string())).count();
        assert_eq!(filed, 0, "a delivered message files no process report");
        r.store.set_status(r.worker.id, SessionStatus::Idle).unwrap();
        r.runner.tell_watchers(r.worker.id);
        idle(&r.runner, r.boss.id).await;
        let told = said_to(&r, r.boss.id);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0.matches(line).count(), 1, "{}", told[0].0);
        r.runner.send(&r.store.session(r.worker.id).unwrap(), "one more thing").unwrap();
        idle(&r.runner, r.worker.id).await;
        assert!(!crate::autopilot::last_reply(&r.store, r.worker.id).contains(line), "a new turn starts without the old line");
    }

    #[tokio::test]
    async fn a_child_reports_every_turn_end_to_its_parent_without_a_watch_call() {
        let r = rig();
        r.runner.send(&r.worker, "build").unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        let args = serde_json::json!({"id": r.worker.id.to_string(), "text": "more"});
        r.runner.api.call("send_message", &args, r.boss.id).unwrap();
        idle(&r.runner, r.worker.id).await;
        idle(&r.runner, r.boss.id).await;
        let told: Vec<_> = said_to(&r, r.boss.id).into_iter().filter(|(_, f)| f == &[format!("judge {}", r.worker.id)]).collect();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(r.store.watchers(r.worker.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_grandchild_reports_to_its_own_parent_and_not_the_supervisor() {
        let r = rig();
        let tree = r.store.main_worktree(r.worker.project_id).unwrap();
        let grand = r.store.add_session(tree.id, "worker", "grand", None, None).unwrap();
        r.store.set_parent(grand.id, Some(r.worker.id)).unwrap();
        r.runner.send(&grand, "build").unwrap();
        idle(&r.runner, grand.id).await;
        idle(&r.runner, r.worker.id).await;
        let to_worker = said_to(&r, r.worker.id);
        assert!(to_worker.iter().any(|(t, _)| t.contains(&grand.id.to_string()) && t.contains("changed state to idle")), "{to_worker:?}");
        assert!(said_to(&r, r.boss.id).iter().all(|(t, _)| !t.contains(&grand.id.to_string())));
    }

    #[tokio::test]
    async fn a_closed_child_stops_notifying_its_parent() {
        let r = rig();
        r.runner.send(&r.worker, "build").unwrap();
        started(&r, &r.worker_log).await;
        let args = serde_json::json!({"id": r.worker.id.to_string()});
        r.runner.api.call("close_session", &args, r.boss.id).unwrap();
        idle(&r.runner, r.worker.id).await;
        assert!(said_to(&r, r.boss.id).is_empty());
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 0);
    }

    #[tokio::test]
    async fn a_failed_child_notifies_its_parent_once() {
        let r = rig();
        r.store.set_status(r.worker.id, SessionStatus::Failed).unwrap();
        r.runner.tell_watchers(r.worker.id);
        idle(&r.runner, r.boss.id).await;
        let told = said_to(&r, r.boss.id);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.contains("changed state to failed"), "{told:?}");
    }
    #[tokio::test]
    async fn a_session_started_by_a_worker_records_the_worker_as_its_parent() {
        let r = rig();
        let args = serde_json::json!({"prompt": "go"});
        let out = r.runner.api.call("start_session", &args, r.worker.id).unwrap();
        let id: SessionId = serde_json::from_value(out["session"].clone()).unwrap();
        assert_eq!(r.store.session(id).unwrap().parent, Some(r.worker.id));
        idle(&r.runner, id).await;
        idle(&r.runner, r.worker.id).await;
        let first = r.store.messages(id, 0).unwrap();
        assert!(
            matches!(&first[0].entry, Entry::User { text, .. } if text.ends_with(&format!("PARENT={}", r.worker.id))),
            "{first:?}"
        );
        assert!(said_to(&r, r.worker.id).iter().any(|(t, _)| t.contains(&id.to_string())));
        assert!(said_to(&r, r.boss.id).iter().all(|(t, _)| !t.contains(&id.to_string())));
    }

    #[tokio::test]
    async fn a_released_child_tells_nobody_and_an_adopted_one_is_judged_again() {
        let r = rig();
        let id = r.worker.id;
        r.store.add_watch(id, r.boss.id).unwrap();
        assert!(crate::autopilot::release(&r.store, id, "user").unwrap());
        r.runner.send(&r.store.session(id).unwrap(), "build").unwrap();
        idle(&r.runner, id).await;
        assert!(said_to(&r, r.boss.id).is_empty(), "released: no report, no judge request");
        assert_eq!(r.store.deferred_count(r.boss.id).unwrap(), 0);

        crate::autopilot::adopt(&r.store, id, r.boss.id).unwrap();
        r.runner.send(&r.store.session(id).unwrap(), "build").unwrap();
        idle(&r.runner, id).await;
        idle(&r.runner, r.boss.id).await;
        let from = said_to(&r, r.boss.id).pop().unwrap().1;
        assert_eq!(from, [format!("judge {id}")]);
    }

    fn notices(r: &Rig, id: SessionId) -> Vec<String> {
        r.store
            .messages(id, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Notice { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn reopened(path: &std::path::Path) -> Rig {
        let store = Store::open(path).unwrap();
        let stale = store.reset_running().unwrap();
        let r = rig_in(tempfile::tempdir().unwrap(), store);
        r.runner.resume(&stale);
        r
    }

    #[tokio::test]
    async fn a_turn_that_finishes_within_the_drain_completes_and_is_not_interrupted() {
        let r = rig();
        r.runner.send(&r.worker, "build").unwrap();
        started(&r, &r.worker_log).await;
        let done = r.runner.drain(Duration::from_secs(5), None).await;
        assert_eq!((done.waited, done.finished, done.interrupted), (1, 1, 0), "{done:?}");
        let worker = r.store.session(r.worker.id).unwrap();
        assert_eq!(worker.status, SessionStatus::Idle);
        assert!(notices(&r, r.worker.id).iter().all(|n| !n.contains("restart")), "{:?}", notices(&r, r.worker.id));
        assert!(matches!(
            r.store.messages(r.worker.id, 0).unwrap().last().map(|m| &m.entry),
            Some(Entry::Assistant { text }) if text == "ok"
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_that_outlives_the_drain_is_interrupted_and_resumed_with_the_note() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let boss = {
            let r = rig_in(tempfile::tempdir_in(dir.path()).unwrap(), Store::open(&path).unwrap());
            r.runner.send(&r.worker, "build").unwrap();
            r.runner.send(&r.boss, "plan").unwrap();
            started(&r, &r.boss_log).await;
            let done = r.runner.drain(Duration::from_millis(500), None).await;
            assert_eq!((done.waited, done.finished, done.interrupted), (2, 1, 1), "{done:?}");
            assert_eq!(
                done.summary(),
                format!("waited for 2 running turns: 1 finished, 0 parked at a tool boundary, 1 interrupted by the restart; interrupted: {}", r.boss.id)
            );
            assert!(notices(&r, r.boss.id).iter().any(|n| n.contains("interrupted by the server restart")));
            assert_eq!(r.store.session(r.worker.id).unwrap().status, SessionStatus::Idle);
            r.boss.id
        };
        let r = reopened(&path);
        started(&r, &r.boss_log).await;
        idle(&r.runner, boss).await;
        let seen = log(&r.boss_log);
        assert!(seen[0].starts_with("turn: The server restarted at "), "{seen:?}");
        assert!(seen[0].ends_with("; continue where you left off."), "{seen:?}");
        assert!(log(&r.worker_log).is_empty(), "the finished turn is not resumed");
    }

    #[tokio::test]
    async fn a_turn_started_during_the_drain_waits_and_starts_after_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let worker = {
            let r = rig_in(tempfile::tempdir_in(dir.path()).unwrap(), Store::open(&path).unwrap());
            r.runner.send(&r.boss, "plan").unwrap();
            started(&r, &r.boss_log).await;
            let runner = r.runner.clone();
            let draining = tokio::spawn(async move { runner.drain(Duration::from_secs(5), None).await });
            for _ in agent_core::testing::polls() {
                if r.runner.draining() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            r.runner.send(&r.worker, "later").unwrap();
            assert!(!r.runner.is_running(r.worker.id), "no new turn starts while draining");
            let done = draining.await.unwrap();
            assert_eq!((done.waited, done.finished, done.interrupted), (1, 1, 0), "{done:?}");
            assert!(log(&r.worker_log).is_empty(), "{:?}", log(&r.worker_log));
            assert!(notices(&r, r.worker.id).iter().any(|n| n.contains("after the server restarts")));
            r.worker.id
        };
        let r = reopened(&path);
        started(&r, &r.worker_log).await;
        idle(&r.runner, worker).await;
        assert_eq!(log(&r.worker_log), ["turn: later"]);
    }

    #[tokio::test]
    async fn a_message_held_over_a_restart_keeps_its_client_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let worker = {
            let r = rig_in(tempfile::tempdir_in(dir.path()).unwrap(), Store::open(&path).unwrap());
            r.runner.send(&r.boss, "plan").unwrap();
            started(&r, &r.boss_log).await;
            let runner = r.runner.clone();
            let draining = tokio::spawn(async move { runner.drain(Duration::from_secs(5), None).await });
            for _ in agent_core::testing::polls() {
                if r.runner.draining() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            r.runner.send_reply(&r.worker, "later", &[], false, None, Some("held-1")).unwrap();
            draining.await.unwrap();
            r.worker.id
        };
        let r = reopened(&path);
        started(&r, &r.worker_log).await;
        idle(&r.runner, worker).await;
        let rows = r.store.messages(worker, 0).unwrap();
        let mine: Vec<Id> = rows
            .iter()
            .filter(|m| matches!(&m.entry, Entry::User { text, .. } if text == "later"))
            .map(|m| m.id)
            .collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(r.store.client_ids_of(worker, &mine).unwrap().get(&mine[0]), Some(&vec!["held-1".to_string()]));
        assert!(r.store.client_send_seen(worker, "held-1").unwrap());
    }

    #[tokio::test]
    async fn the_supervisor_cut_by_a_restart_resumes_with_its_open_items() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let boss = {
            let r = rig_in(tempfile::tempdir_in(dir.path()).unwrap(), Store::open(&path).unwrap());
            r.runner.send(&r.boss, "plan").unwrap();
            started(&r, &r.boss_log).await;
            crate::ledger::delivered(&r.store, r.boss.id, "judge", Some(r.worker.id), "judge the worker");
            r.store
                .db_for_test()
                .execute("UPDATE open_items SET delivered_at = delivered_at - 120000", [])
                .unwrap();
            r.runner.drain(Duration::from_millis(100), None).await;
            r.boss.id
        };
        let r = reopened(&path);
        started(&r, &r.boss_log).await;
        idle(&r.runner, boss).await;
        let seen = log(&r.boss_log);
        assert!(seen[0].contains("judge the worker") && seen[0].contains("<pending>"), "{seen:?}");
        assert!(seen[0].contains("The server restarted at "), "{seen:?}");
        let open = r.store.open_items(boss).unwrap();
        assert_eq!(open.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(), ["judge"], "the note is not a new user ask");
    }
}
