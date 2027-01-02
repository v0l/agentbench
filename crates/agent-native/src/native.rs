use super::{Agent, Context, Event, Io, Turn, async_trait, brief, files, media};
use crate::audio::SPEECH_RATE;
use crate::host::{Chunk, LocalHost, Place, PromptFiles, ToolHost};
use agentbench_core::{Entry, Question, SUMMARY_PREAMBLE, Said, Sent, SessionId, Usage};
use agent_core::mcp::Mcp;
use agent_core::skillset;
use agent_core::tools::{self, Spec, boolean, integer, object, string};
use agent_core::workspace::Workspace;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

/// How long the server may take to send the response headers. Servers that queue
/// requests or read a long prompt first can take a while, but not minutes.
const HEADERS: Duration = Duration::from_secs(90);
/// How long the stream may go without sending a byte. A healthy server streams
/// tokens, reasoning or keep-alive comments, so silence this long means the
/// connection is dead and the request is sent again.
const STALL: Duration = Duration::from_secs(45);
const BASH_DEFAULT: u64 = 120;
const BASH_MAX: u64 = 600;
/// The longest any one tool call may run before it is given up on.
const TOOL_LIMIT: Duration = Duration::from_secs(BASH_MAX + 30);

fn waits_for_the_user(tool: &str) -> bool {
    matches!(
        tool,
        "ask_user"
            | "request_secret"
            | "restart_server"
            | "risky_action"
            | "merge_branch"
            | "set_automation"
            | "start_session"
            | "start_children"
            | "merge_child"
            | "set_vision"
            | "main_checkout"
            | "remember"
    ) || crate::gate::required(tool).is_some()
}
const PROBE: Duration = Duration::from_secs(15);
const OUTPUT_MAX: usize = 30_000;
/// How long output is read after the shell exits. A background job that keeps the pipes open
/// (a dev server) would otherwise hold the call until it died.
const PIPE_GRACE: Duration = Duration::from_millis(500);
/// How many times a request that stalled, timed out or never connected is sent again.
const RETRIES: u32 = 3;
const TOOL_TEXT_LIMIT: u32 = 3;
const TOOL_TEXT_NOTICE: &str = "Your last reply was tool call text, so nothing ran. Call the tool with the tool interface.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    #[serde(default = "default_url")]
    pub url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub key: String,
    #[serde(default = "default_steps")]
    pub steps: usize,
    /// Compact a chat once its context is this many percent full. 0 turns it off.
    #[serde(default = "default_compact_at")]
    pub compact_at: u64,
    #[serde(default = "default_fold_idle_secs")]
    pub fold_idle_secs: u64,
    #[serde(default = "default_fold_at")]
    pub fold_at: u64,
    #[serde(default = "default_fold_keep")]
    pub fold_keep: u64,
    #[serde(default = "default_context_warn_share")]
    pub context_warn_share: u64,
    #[serde(default = "default_context_stop_share")]
    pub context_stop_share: u64,
    #[serde(default = "default_degenerate_completions")]
    pub degenerate_completions: u64,
    /// The models a chat can be switched to, by the agent or by the user.
    #[serde(default)]
    pub low: Level,
    #[serde(default)]
    pub medium: Level,
    #[serde(default)]
    pub high: Level,
    /// How hard the model thinks, sent as `reasoning_effort`. Empty leaves it to the server.
    #[serde(default)]
    pub effort: String,
    #[serde(default = "default_request_budget")]
    pub request_budget: usize,
    #[serde(default = "default_keep_pictures")]
    pub keep_pictures: usize,
    #[serde(default)]
    pub max_tokens: u64,
    #[serde(default = "default_loop_guard")]
    pub loop_guard: usize,
    #[serde(default = "default_slow_secs")]
    pub slow_secs: u64,
    #[serde(default = "default_cycle_share_pct")]
    pub cycle_share_pct: u32,
}

/// One rung of the ladder. A level with no model is not set up. One with no
/// server uses the native agent's, key and all; one with its own server never
/// sends it the native agent's key.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Level {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub key: String,
    /// Empty uses the native agent's own effort.
    #[serde(default)]
    pub effort: String,
}

fn default_compact_at() -> u64 {
    agentbench_core::DEFAULT_COMPACT_AT
}

fn default_fold_idle_secs() -> u64 {
    agentbench_core::DEFAULT_FOLD_IDLE_SECS
}

fn default_fold_at() -> u64 {
    agentbench_core::DEFAULT_FOLD_AT
}

fn default_fold_keep() -> u64 {
    agentbench_core::DEFAULT_FOLD_KEEP
}

fn default_context_warn_share() -> u64 {
    agentbench_core::DEFAULT_CONTEXT_WARN_SHARE
}

fn default_context_stop_share() -> u64 {
    agentbench_core::DEFAULT_CONTEXT_STOP_SHARE
}

fn default_degenerate_completions() -> u64 {
    agentbench_core::DEFAULT_DEGENERATE_COMPLETIONS
}

fn default_request_budget() -> usize {
    24 << 20
}

fn default_keep_pictures() -> usize {
    4
}

pub const DEFAULT_LOOP_GUARD: usize = 3;

fn default_loop_guard() -> usize {
    DEFAULT_LOOP_GUARD
}

fn default_slow_secs() -> u64 {
    agentbench_core::commands::SLOW_SECS
}

fn default_cycle_share_pct() -> u32 {
    agentbench_core::commands::CYCLE_SHARE_PCT
}

fn default_url() -> String {
    agent_core::config::DEFAULT_URL.to_string()
}

pub const DEFAULT_STEPS: usize = 1000;
const OLD_DEFAULT_STEPS: usize = 60;

fn default_steps() -> usize {
    DEFAULT_STEPS
}

impl Default for Model {
    fn default() -> Self {
        Model {
            url: default_url(),
            model: String::new(),
            key: String::new(),
            steps: default_steps(),
            compact_at: default_compact_at(),
            fold_idle_secs: default_fold_idle_secs(),
            fold_at: default_fold_at(),
            fold_keep: default_fold_keep(),
            context_warn_share: default_context_warn_share(),
            context_stop_share: default_context_stop_share(),
            low: Level::default(),
            medium: Level::default(),
            high: Level::default(),
            effort: String::new(),
            request_budget: default_request_budget(),
            keep_pictures: default_keep_pictures(),
            max_tokens: 0,
            loop_guard: default_loop_guard(),
            degenerate_completions: default_degenerate_completions(),
            slow_secs: default_slow_secs(),
            cycle_share_pct: default_cycle_share_pct(),
        }
    }
}

impl Model {
    /// The model a level names, or None when `name` is not a level or the
    /// level has no model set.
    pub fn level(&self, name: &str) -> Option<Model> {
        let level = match agentbench_core::level_word(name)? {
            "low" => &self.low,
            "medium" => &self.medium,
            _ => &self.high,
        };
        let own = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let model = own(&level.model)?;
        let mut out = self.clone();
        out.model = model;
        if let Some(effort) = own(&level.effort) {
            out.effort = effort;
        }
        if let Some(url) = own(&level.url) {
            out.url = url;
            out.key = level.key.trim().to_string();
        }
        Some(out)
    }

    /// The model for what a chat has saved: a level, else a model id on the
    /// native agent's own server. An unset level is the agent's default.
    pub fn choose(&self, choice: &str) -> Model {
        let choice = choice.trim();
        if choice.is_empty() {
            return self.clone();
        }
        if let Some(m) = self.level(choice) {
            return m;
        }
        if agentbench_core::level_word(choice).is_some() {
            return self.clone();
        }
        Model { model: choice.to_string(), ..self.clone() }
    }

    fn endpoint(&self) -> String {
        let base = self.url.trim().trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        }
    }
}

impl Model {
    fn guard_keys(&self) {
        for key in [&self.key, &self.low.key, &self.medium.key, &self.high.key] {
            crate::secrets::guard(crate::secrets::Guarded::ModelKey, key);
        }
    }
}

#[derive(Clone, Default)]
pub struct Shared(std::sync::Arc<std::sync::RwLock<Model>>);

impl Shared {
    pub fn new(model: Model) -> Shared {
        model.guard_keys();
        Shared(std::sync::Arc::new(std::sync::RwLock::new(model)))
    }

    pub fn get(&self) -> Model {
        let mut m = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        if m.steps == OLD_DEFAULT_STEPS || m.steps == 0 {
            m.steps = DEFAULT_STEPS;
        }
        m
    }

    pub fn set(&self, model: Model) {
        model.guard_keys();
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = model;
    }
}

pub struct Native {
    pub model: Shared,
    pub patience: Patience,
    /// The small model that answers `prompt` about a page for `web_fetch`.
    pub reader: Option<Arc<dyn agent_core::web::Reader>>,
    /// Commands the agents left running with `bash` and `background`.
    pub jobs: agent_core::jobs::Jobs,
    pub secrets: super::secrets::Secrets,
    /// Language servers, for the `code_*` tools and the errors shown after an edit.
    pub code: std::sync::Arc<super::code::Code>,
    /// Whisper, for a sound file `read_file` is asked for: the model gets the words, since most
    /// models behind a router take no audio and refuse the turn if they are sent some.
    pub ears: Option<Arc<dyn Ears>>,
    pub browsers: super::browser::Browsers,
    pub mcp: Arc<Mcp>,
    pub pace: Pace,
    pub scope: Scope,
    pub host: Option<Arc<dyn ToolHost>>,
    pub router: std::sync::OnceLock<crate::host::Router>,
    placed: std::sync::Mutex<std::collections::HashMap<agentbench_core::SessionId, Arc<dyn ToolHost>>>,
    watches: std::sync::Mutex<std::collections::HashMap<agentbench_core::SessionId, (Instant, agentbench_core::commands::Watch)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub tracked: bool,
    pub memory: bool,
    pub skills: bool,
    pub mcp: bool,
}

impl Default for Scope {
    fn default() -> Self {
        Scope { tracked: true, memory: true, skills: true, mcp: true }
    }
}

impl Scope {
    pub fn standalone() -> Scope {
        Scope { tracked: false, ..Scope::default() }
    }

    pub fn allows(&self, name: &str) -> bool {
        if !self.tracked
            && (AGENTBENCH_TOOLS.contains(&name) || matches!(name, "wait_for_session" | "wait_for_children" | "switch_model"))
        {
            return false;
        }
        if !self.skills && matches!(name, "load_skill" | "find_skills") {
            return false;
        }
        self.mcp || name != agent_core::mcp::NAME
    }
}

#[derive(Clone, Default)]
pub struct Pace {
    pub clock: crate::quota::Clock,
    pub prices: crate::quota::Prices,
}

/// How long the model server may stay silent before a request is given up and sent again.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    pub headers: Duration,
    pub stall: Duration,
    /// How long to ask a server what window its model has before assuming the default.
    /// Zero does not ask.
    pub probe: Duration,
    pub tool: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        // The stub servers in tests answer one request per reply, so they are not probed.
        let probe = if cfg!(any(test, feature = "testing")) { Duration::ZERO } else { PROBE };
        Patience { headers: HEADERS, stall: STALL, probe, tool: TOOL_LIMIT }
    }
}

impl Default for Native {
    fn default() -> Self {
        Native {
            model: Shared::default(),
            patience: Patience::default(),
            reader: None,
            jobs: Default::default(),
            secrets: Default::default(),
            code: std::sync::Arc::new(super::code::Code::new(super::code::unconfined(
                super::code::Settings::default(),
            ))),
            ears: None,
            browsers: Default::default(),
            mcp: Arc::new(Mcp::new(mcp_settings())),
            pace: Pace::default(),
            scope: Scope::default(),
            host: None,
            router: std::sync::OnceLock::new(),
            placed: Default::default(),
            watches: Default::default(),
        }
    }
}

pub fn mcp_settings() -> agent_core::mcp::Settings {
    agent_core::mcp::Settings {
        project_files: vec![".mcp.json".into()],
        client: "agentbench".into(),
        ..Default::default()
    }
}

impl Native {
    #[cfg(all(test, unix))]
    fn usable_languages(&self, root: &Path) -> Vec<String> {
        crate::host::usable_languages(&self.code, root)
    }

    fn local_host(&self) -> Arc<dyn ToolHost> {
        Arc::new(LocalHost {
            jobs: self.jobs.clone(),
            code: self.code.clone(),
            browsers: self.browsers.clone(),
            mcp: self.mcp.clone(),
        })
    }

    pub fn host(&self) -> Arc<dyn ToolHost> {
        match &self.host {
            Some(host) => host.clone(),
            None => self.local_host(),
        }
    }

    fn place(&self, session: agentbench_core::SessionId, root: &Path) -> Result<Arc<dyn ToolHost>, String> {
        let chosen = match (&self.host, self.router.get()) {
            (Some(host), _) => host.clone(),
            (None, Some(route)) => match route(root)? {
                Some(remote) => remote,
                None => self.local_host(),
            },
            (None, None) => self.local_host(),
        };
        self.placed.lock().unwrap_or_else(|e| e.into_inner()).insert(session, chosen.clone());
        Ok(chosen)
    }

    fn host_of(&self, session: agentbench_core::SessionId) -> Arc<dyn ToolHost> {
        let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner()).get(&session).cloned();
        placed.unwrap_or_else(|| self.host())
    }

    pub fn new(model: Model) -> Native {
        Native { model: Shared::new(model), ..Native::default() }
    }

    pub fn shared(model: Shared) -> Native {
        Native { model, ..Native::default() }
    }

    pub fn with_reader(mut self, reader: Arc<dyn agent_core::web::Reader>) -> Native {
        self.reader = Some(reader);
        self
    }

    pub fn with_ears(mut self, ears: Arc<dyn Ears>) -> Native {
        self.ears = Some(ears);
        self
    }
}

/// The tools the tracker answers, through `Api`.
pub const AGENTBENCH_TOOLS: [&str; 57] = [
    "merge_child",
    "start_children",
    "result_search",
    "result_get",
    "reply_to",
    "github_post",
    "github_outbox",
    "list_issues",
    "get_issue",
    "file_issue",
    "report_process_issue",
    "guard_rules",
    "update_issue",
    "comment_on_issue",
    "list_sessions",
    "read_session",
    "session_status",
    "user_asks",
    "watch_session",
    "unwatch_session",
    "stop_session",
    "close_session",
    "rename_session",
    "start_session",
    "send_message",
    "list_projects",
    "list_worktrees",
    "create_worktree",
    "add_project",
    "remember",
    "recall",
    "compact_memory",
    "notify_user",
    "send_file",
    "autopilot",
    "set_automation",
    "get_vision",
    "set_vision",
    "merge_branch",
    "risky_action",
    "restart_server",
    "answer_session",
    "escalate_question",
    "judge_session",
    "read_diff_part",
    "check_in",
    "groom_done",
    "pause_project",
    "resume_project",
    "list_branches",
    "drop_branch",
    "judge_issue",
    "estimate_issue",
    "list_nodes",
    "main_checkout",
    "set_model",
    "list_models",
];

/// How long `wait_for_session` waits when not told, and the longest it may.
const WAIT_DEFAULT: u64 = 300;
const WAIT_MAX: u64 = 540;
/// How long `bash_output` waits for something new when not told, and the longest it may.
const OUTPUT_WAIT: u64 = 0;
const OUTPUT_WAIT_MAX: u64 = 60;
const OUTPUT_UNTIL_MAX: u64 = 1800;
const WAIT_GRACE: Duration = Duration::from_secs(30);

fn tool_limit(name: &str, input: &Value, patience: Duration) -> Duration {
    if waits_for_the_user(name) {
        return Duration::MAX;
    }
    if name == "bash_output" {
        let until = input.get("until").and_then(Value::as_str).is_some_and(|u| !u.trim().is_empty());
        let cap = if until { OUTPUT_UNTIL_MAX } else { OUTPUT_WAIT_MAX };
        let wait = files::number(input, &["wait_s", "wait"]).map_or(OUTPUT_WAIT, |n| n as u64).min(cap);
        return patience.max(Duration::from_secs(wait) + WAIT_GRACE);
    }
    patience
}

fn agentbench_specs() -> Vec<Spec> {
    let depends_on_schema = |about: &str| json!({ "type": "array", "items": { "type": "integer" }, "description": about });
    let id = |about: &str| json!({ "type": "integer", "description": about });
    vec![
        Spec::new(
            "result_search",
            "Search a tool result that was stored instead of shown whole (its reply starts with `[result stored as rN`). Give the handle (or leave it out to search every stored result of this session) and words from what you look for; you get the best passages with their line numbers.",
            object(
                json!({ "query": string("Words to look for"), "handle": string("The handle, like r3; omit to search all"), "budget": id("Most bytes of passages to return") }),
                &["query"],
            ),
        ),
        Spec::new(
            "result_get",
            "Read an exact slice of a stored tool result by handle and line range, like 120-180. Without a range it reads from the top.",
            object(
                json!({ "handle": string("The handle, like r3"), "range": string("First and last line, like 120-180"), "budget": id("Most bytes to return") }),
                &["handle"],
            ),
        ),
        Spec::new(
            "list_issues",
            "List this project's issues as compact rows: id, title, state, goal, priority, labels, waiting_on, model, body_start (first 160 characters) and body_length. Read the whole issue with get_issue. Pass state to filter: backlog, todo, doing, review or done. Each issue says its source: internal, or github with its GitHub number, url and author. At most limit rows (default 50, max 200) are returned from offset; a final line says `showing N of M, use offset` when more exist.",
            object(
                json!({ "state": string("Only issues in this state"), "goal": string("Only issues linked to this goal id"), "project": string("Supervisor chat only: the project by name or id. Without it, list tools cover every project"), "limit": id("Most rows, default 50, max 200"), "offset": id("Rows to skip, to read the next page"), "fields": json!({ "type": "array", "items": { "type": "string" }, "description": "Only these keys of each row, like [\"id\",\"title\",\"state\"], to keep the reply short" }) }),
                &[],
            ),
        ),
        Spec::new(
            "reply_to",
            "Reply to an existing message in this chat, and close it. status is answered, logged (pass issue with the number you filed), declined or later (keeps it open). \
             Use it for each open user message, even when the reply is only that the issue is logged.",
            object(
                json!({
                    "message_id": id("The id of the message in this chat you reply to"),
                    "text": string("The reply, one or two sentences"),
                    "status": string("answered, logged, declined or later"),
                    "issue": id("For logged: the issue number"),
                }),
                &["message_id", "text", "status"],
            ),
        ),
        Spec::new(
            "get_issue",
            "Read one issue in full: its description, labels, dependencies (depends_on, waiting_on, blocks) and the last 20 comments with the total count. Read it before working on an issue you were given.",
            object(json!({ "id": id("The issue number"), "fields": json!({ "type": "array", "items": { "type": "string" }, "description": "Only these keys, like [\"title\",\"state\",\"labels\"]; leave out for the whole issue" }) }), &["id"]),
        ),
        Spec::new(
            "file_issue",
            "File a new issue in this project, for work you found that is outside what you were asked to do.",
            object(
                json!({
                    "title": string("One line"),
                    "project": string("The project to file it in, by name or id. Another project than your own needs the user's permission, as for start_session; without it the call fails"),
                    "body": string("Details, steps, what done looks like"),
                    "labels": labels_schema(),
                    "state": string("backlog (default), todo, doing, review or done"),
                    "priority": id("Higher is more urgent"),
                    "goal": string("The id of one active goal of the project's vision this serves"),
                    "off_vision": json!({ "type": "boolean", "description": "Mark the issue as outside the vision" }),
                    "model": string("low, med or high: the model level a worker starts on; leave out for low, set high only when the issue is known to be very hard"),
                    "depends_on": depends_on_schema("Issue numbers this one waits on (any project). It is not started until all are done, then it is released automatically; use this for ordered work instead of parking issues with no goal"),
                    "node": string("Pin the work to a linked worker node by name (list_nodes gives them); stored as a node:<name> label the autopilot places by"),
                }),
                &["title"],
            ),
        ),
        Spec::new(
            "report_process_issue",
            "Report a problem with the process, not the code: the harness, a tool, a brief, conflicting instructions, a missing permission, the environment, or time wasted. \
             Your session, project, issue and model are attached. A repeat of an open report bumps its count instead of filing again. At most 3 per turn.",
            object(
                json!({
                    "category": string("harness bug, tool missing or awkward, brief unclear or wrong, instruction conflict, permission or credential gap, environment (GPU, ports, restarts), wasted time, user correction, or other"),
                    "what_happened": string("What happened, as facts"),
                    "cost": string("Time or tokens lost, a rough guess such as `20 min` or `50k tokens`"),
                    "suggestion": string("How to fix it, if you know"),
                    "title": string("One line; made from what_happened when left out"),
                }),
                &["category", "what_happened"],
            ),
        ),
        Spec::new(
            "guard_rules",
            "Supervisor chat only. Read or add the guard rules, the one file every guard reads. A rule refuses (or asks the user about) a tool call whose fields match its regex. \
             With no `rule` it lists them. With `rule` it adds or replaces the rule with that id; with `remove` it deletes one.",
            object(
                json!({
                    "rule": json!({ "type": "object", "description": "{id, tools: [tool names, bash included], fields: [argument names], pattern: regex, require_field?, require?: regex the field must match for the call to pass, action: refuse or ask, message}" }),
                    "remove": string("The id of a rule to delete"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "update_issue",
            "Change an issue: move it to review when your work on it is ready, or to done once it is merged.",
            object(
                json!({
                    "id": id("The issue number"),
                    "project": string("Move the issue to this project, by name or id (goal is cleared)"),
                    "state": string("backlog, todo, doing, review or done"),
                    "title": string("A new title"),
                    "body": string("A new description"),
                    "labels": labels_schema_replacing(),
                    "priority": id("Higher is more urgent"),
                    "goal": string("A goal id of the project's vision to link it to; empty clears it"),
                    "off_vision": json!({ "type": "boolean", "description": "Mark the issue as outside the vision" }),
                    "model": string("low, med or high: the model level a worker starts on; default clears it back to low"),
                    "depends_on": depends_on_schema("Replaces the issues this one waits on; an empty list clears them. Rejected if it makes a cycle"),
                }),
                &["id"],
            ),
        ),
        Spec::new(
            "github_post",
            "Put a write to GitHub in the agentbench outbox. Nothing goes to GitHub from here directly: in draft mode the owner approves each row, in auto mode only rows from trusted input are posted, in off mode rows stay local notes. kind is comment, label_add, label_remove, assignee, issue_state, review or merge_request. Text is posted as written, so never include secrets or paths from this machine.",
            object(
                json!({
                    "kind": json!({ "type": "string", "enum": ["comment", "label_add", "label_remove", "assignee", "issue_state", "review", "merge_request"] }),
                    "number": id("The issue or pull request number on GitHub"),
                    "text": string("The comment or review body, exactly as it should be posted"),
                    "label": string("For label_add and label_remove"),
                    "login": string("For assignee"),
                    "remove": json!({ "type": "boolean", "description": "For assignee: remove instead of add" }),
                    "state": json!({ "type": "string", "enum": ["closed", "open"], "description": "For issue_state" }),
                    "reason": json!({ "type": "string", "enum": ["completed", "not_planned"], "description": "For closing" }),
                    "event": json!({ "type": "string", "enum": ["comment", "approve", "request_changes"], "description": "For review" }),
                    "comments": json!({ "type": "array", "items": { "type": "object" }, "description": "For review: line comments, each {path, line, body}" }),
                    "sha": string("For review: the head commit you read, needed to approve; refused when a newer one was pushed"),
                    "change": string("For review: one sentence when it adds a feature or changes behaviour"),
                    "project": string("Supervisor chat only: the project by name or id"),
                }),
                &["kind", "number"],
            ),
        ),
        Spec::new(
            "github_outbox",
            "Read the GitHub outbox: every comment, label change, close, review and merge that agents proposed, with its status (proposed waits for the owner, approved is queued, done is posted with its GitHub url, failed has the error, rejected, local), who asked and the exact text. Read only: the owner approves rows in the app or the CLI.",
            object(
                json!({
                    "status": string("Only rows with this status: proposed, approved, posting, done, failed, rejected or local"),
                    "number": id("Only rows for this GitHub issue or pull request number"),
                    "project": string("Supervisor chat only: the project by name or id. Without it, every project"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "comment_on_issue",
            "Leave a comment on an issue for the user or other agents.",
            object(
                json!({ "id": id("The issue number"), "body": string("The comment") }),
                &["id", "body"],
            ),
        ),
        Spec::new(
            "list_sessions",
            "List the agent sessions in this project: which agent, which worktree, which node, what they are doing. At most limit rows (default 50) from offset, with a final line when more exist.",
            object(
                json!({ "project": string("Supervisor chat only: the project by name or id. Without it, list tools cover every project"), "limit": id("Most rows, default 50, max 200"), "offset": id("Rows to skip"), "fields": json!({ "type": "array", "items": { "type": "string" }, "description": "Only these keys of each row, like [\"id\",\"title\",\"status\"]" }) }),
                &[],
            ),
        ),
        Spec::new(
            "read_session",
            "Read the last messages of another session in this project, to see what it did.",
            object(
                json!({ "id": string("The session id, as list_sessions gives it"), "last": id("How many messages, default 20"), "chars": id("Characters kept of each message, default 600; raise it to read a long message whole") }),
                &["id"],
            ),
        ),
        Spec::new(
            "read_diff_part",
            "Deliver one part of a judged worker's diff against its merge base. Use it for diff parts beyond the first, which the judge request inlines. Reading a part records it as delivered for that head; concluded_pass needs every non generated file delivered.",
            object(json!({ "id": string("The worker session id"), "path": string("A changed file path"), "part": id("Part number, 0 based") }), &["id", "path"]),
        ),
        Spec::new(
            "watch_session",
            "Be told when a running session finishes. When it does, a message with the session id and its new state (not the reply; read that with read_session) arrives in this chat as a new turn, so you do not have to poll or block. For a worker you started that went idle, the message is a judging request with its reply, diff stat and test runs; answer it with judge_session. Sessions you started (your children) are reported automatically, so use this only for sessions that are not your children, such as a user's chat. Does nothing for a session that is not running.",
            object(json!({ "id": string("The session id, as list_sessions gives it"), "adopt": json!({ "type": "boolean", "description": "Supervisor chat only: take the session over as its parent, and register it with the autopilot again, so its next turn end comes back as a judge request" }) }), &["id"]),
        ),
        Spec::new(
            "unwatch_session",
            "Stop watching a session. For a session you started, this releases it: it is no longer your child, you get no more reports or judge requests, and the autopilot drops it. Use it when the user takes control of a session. Hand it back with `watch_session` and `adopt: true`.",
            object(json!({ "id": string("The session id, as list_sessions gives it") }), &["id"]),
        ),
        Spec::new(
            "answer_session",
            "Supervisor chat only. Answer the question a worker you started asked you, returning the answer to it. Decide yourself when you can.",
            object(json!({ "id": string("The worker session id"), "answer": string("The answer") }), &["id", "answer"]),
        ),
        Spec::new(
            "escalate_question",
            "Supervisor chat only. Put a worker's question to the user instead, with your recommendation shown beside it. Use only for real user decisions.",
            object(json!({ "id": string("The worker session id"), "recommendation": string("What you would answer, and why") }), &["id"]),
        ),
        Spec::new(
            "judge_session",
            "Record your verdict on a finished session you started (only its parent can). The autopilot acts only on this: nothing is moved to review, merged or closed without it, and a new commit on the branch voids it. \
             concluded_pass: finished, verified, nothing left. concluded_fail: finished but red or incomplete, not mergeable. needs_followup: it can do more itself; `followup` is sent to it and it carries on. waiting_on_user: a real user decision or secret. blocked: stuck. Both keep the issue open with no label and put your reason to the user as a question in this chat. \
             Decide from what it actually did, not its tone: idle after \"let me know if you want X\" is needs_followup unless X is a real user decision, and a claim of passing tests with no test output in its transcript is not a pass. \
             At ship level a concluded_pass merges and pushes the branch: give no_ship true when the work is done but shipping it is the user's decision. Review issues (labelled or titled review) are not shipped unless you give no_ship false. A concluded_pass is refused until every non generated changed file of that head has been delivered, and needs a `review` naming the files. Use read_diff_part for diff parts beyond the first.",
            object(
                json!({
                    "id": string("The worker session id"),
                    "verdict": json!({ "type": "string", "enum": ["concluded_pass", "concluded_fail", "needs_followup", "waiting_on_user", "blocked"] }),
                    "reason": string("Why, in a sentence; shown on the issue and in the autopilot feed"),
                    "followup": string("For needs_followup: the message the worker gets"),
                    "no_ship": boolean("True records the verdict without merging or pushing the branch, and a held pass keeps the session open until its issue is done. Default: true for a review issue, else false"),
                    "review": string("For concluded_pass only: duplicate check, boundary check and acceptance criteria, each naming the files reviewed"),
                    "defer_until": string("Defer this judge item until the named session finishes: omit verdict and reason, and the item is left out of the open items reminders until that session is no longer running"),
                }),
                &["id"],
            ),
        ),
        Spec::new(
            "judge_issue",
            "Supervisor chat only. Record your verdict on a backlog or todo issue that has no goal, judged against its project's vision. Answer every issue of a judge_issues message with one call. serves_goal sets `goal` (an active goal id) and keeps the state: promoting to todo stays a separate decision. off_vision flags it and keeps it in backlog. needs_user keeps it open with no label and puts the reason to the user as a question in the supervisor chat. duplicate closes it as done pointing at `duplicate_of`. not_worth_doing closes it as done. The reason is written to the issue as a comment. An untrusted issue cannot be given serves_goal.",
            object(
                json!({
                    "id": id("The issue number"),
                    "verdict": json!({ "type": "string", "enum": ["serves_goal", "off_vision", "needs_user", "duplicate", "not_worth_doing"] }),
                    "goal": string("For serves_goal: the active goal id it serves"),
                    "duplicate_of": id("For duplicate: the issue it duplicates"),
                    "reason": string("Why, in a sentence; for needs_user, the decision the user must make"),
                }),
                &["id", "verdict", "reason"],
            ),
        ),
        Spec::new(
            "check_in",
            "Supervisor chat only. Answer a check_in message about a running worker on a lower model: continue (leave it), message (send `text` to it) or escalate (stop it and start a takeover in the same worktree on the autopilot's escalate_level, with `text` as the reason). A check_in marked STUCK means repeated failing runs, a test that went from passing to failing, repeated compactions, or no commit while dirty files grow: escalate a stuck worker at once.",
            object(
                json!({
                    "id": string("The worker session id"),
                    "action": json!({ "type": "string", "enum": ["continue", "message", "escalate"] }),
                    "text": string("For message: what the worker gets. For escalate: why"),
                    "waive_gate": boolean("For message: true lets the worker finish on targeted tests (and clippy) without the whole project run; set it whenever the text tells it to stop the full runs. false restores the gate"),
                }),
                &["id", "action"],
            ),
        ),
        Spec::new(
            "main_checkout",
            "Supervisor chat only, at ship or above. Deal with a dirty main checkout that blocks a merge, without raw shell. action commit: commit with your own `message` (optionally only `paths`), only on the project's main branch. action stash: git stash push -u with a named message. action reset_paths: discard the changes in `paths` only; give dry_run true first to list them; a tracked modified file is refused unless `force` is true. action ask_session: send the session `id` working in the main checkout a request (`request` commit or stash) with the file list. Every action is refused while a merge or rebase is in progress, and is logged to the issue and the autopilot feed. The autopilot retries the merge on its next tick.",
            object(
                json!({
                    "project": string("The project, by name or id"),
                    "action": json!({ "type": "string", "enum": ["commit", "stash", "reset_paths", "ask_session"] }),
                    "message": string("For commit: the commit message"),
                    "paths": json!({ "type": "array", "items": { "type": "string" }, "description": "For reset_paths: the files or folders to reset; for commit: only these" }),
                    "force": boolean("For reset_paths: also reset tracked modified files"),
                    "dry_run": boolean("For reset_paths: only list what would be reset"),
                    "id": string("For ask_session: the session working in the main checkout"),
                    "request": string("For ask_session: commit (default) or stash"),
                }),
                &["project", "action"],
            ),
        ),
        Spec::new(
            "groom_done",
            "Supervisor chat only. Close an idle message for the projects you groomed, one in `project` or many in `projects`: say what you promoted in one line. It goes to the autopilot feed. No further idle message comes for a project until something changes there: a commit, an issue, a pull request check or the vision.",
            object(
                json!({
                    "project": string("The project that was groomed, by name or id"),
                    "projects": { "type": "array", "items": { "type": "string" }, "description": "Several groomed projects at once, by name or id" },
                    "summary": string("One line: what was promoted, merged, closed or left"),
                }),
                &["summary"],
            ),
        ),
        Spec::new(
            "pause_project",
            "Supervisor chat only. Pause an idle project for enhancement when nothing is worth doing there now, with the reason. A paused project gets no idle messages; a todo issue in it still starts. Filing a todo issue there, a vision change or resume_project resumes it.",
            object(
                json!({
                    "project": string("The project, by name or id"),
                    "reason": string("Why there is nothing worth doing now, such as `no vision` or `all goals done`"),
                }),
                &["project", "reason"],
            ),
        ),
        Spec::new(
            "resume_project",
            "Supervisor chat only. Resume a paused project, so idle messages about it start again.",
            object(json!({ "project": string("The project, by name or id") }), &["project"]),
        ),
        Spec::new(
            "list_branches",
            "List the branches whose work is not in the default branch yet, node clones included: age, issue, verdict, failed merges and uncommitted files. Every branch stays here until it is merged, or dropped with a reason.",
            object(json!({ "project": string("Supervisor chat only: one project, by name or id. Without it, every project") }), &[]),
        ),
        Spec::new(
            "drop_branch",
            "Supervisor chat only. End a branch whose work is not wanted: it is deleted, its last commit is kept under refs/agentbench/dropped/, and the reason is recorded on its issue. Refused while a worktree still has it checked out.",
            object(
                json!({
                    "project": string("The project, by name or id"),
                    "branch": string("The branch"),
                    "reason": string("Why its commits are not wanted"),
                }),
                &["project", "branch", "reason"],
            ),
        ),
        Spec::new(
            "stop_session",
            "Stop the current turn of a session you started (the supervisor chat may stop any). The chat and its worktree stay.",
            object(json!({ "id": string("The session id, as list_sessions gives it") }), &["id"]),
        ),
        Spec::new(
            "close_session",
            "Stop a session, delete its chat, and tidy up its worktree. A session you started, never one the user drives (the supervisor chat may close any). When no other session is left in the worktree it is removed if it has no uncommitted changes (`force` removes it anyway), and its branch is deleted if merged; an unmerged branch or a dirty tree is kept and the result says why. The main worktree and your own are never removed. For a worktree with no session left, give `worktree` (id) or `branch` instead of `id`. Ask the user first unless they told you to.",
            object(
                json!({
                    "id": string("The session id, as list_sessions gives it"),
                    "worktree": id("Instead of a session: a worktree with no session left, as list_worktrees gives its id"),
                    "branch": string("Or that worktree's branch"),
                    "project": string("Supervisor chat only: the project by name or id"),
                    "force": boolean("Remove the worktree even with uncommitted changes, which are lost"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "rename_session",
            "Give a session a new title.",
            object(
                json!({ "id": string("The session id, as list_sessions gives it"), "title": string("The new title") }),
                &["id", "title"],
            ),
        ),
        Spec::new(
            "set_model",
            "Change the model (and optionally the effort) a session runs on: any session in this project's tree, including your own chat. A running turn is never cut; the change lands on its next turn. Refused for a session the user is driving. Takes a level name (low, med, high) or an exact model name from list_models. The answer names the model it resolved to, and says so when it is the project's most expensive model.",
            object(
                json!({
                    "id": string("The session id, as list_sessions gives it"),
                    "model": string("A level name (low, med, high) or an exact model name"),
                    "effort": string("How hard it thinks: none, minimal, low, medium, high or xhigh. Optional"),
                }),
                &["id", "model"],
            ),
        ),
        Spec::new(
            "list_models",
            "The server's model table for a project: for each level the exact model name it resolves to, whether the project sets it, its price per million input, cached and output tokens where the route reports one, its quota state and reset time, and the most expensive model this project may not use without an explicit yes.",
            object(json!({
                "project": string("The project, by name or id (supervisor chat only)"),
                "agent": string("Which agent's models to read; defaults to your own"),
            }), &[]),
        ),
        Spec::new(
            "user_asks",
            "What the user typed to each session, newest sessions first, with each session's status and issue. The record of what was asked for. In the supervisor chat it covers every project unless `project` is given.",
            object(
                json!({
                    "project": string("Only this project, by name or id (supervisor chat only)"),
                    "sessions": id("Most sessions to list, default 30"),
                    "per_session": id("Most recent asks per session, default 5"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "session_status",
            "Say whether a session in this project is busy, and what it last replied. Cheap to call; wait_for_session is better than calling it in a loop.",
            object(json!({ "id": string("The session id, as list_sessions gives it") }), &["id"]),
        ),
        Spec::new(
            "start_session",
            "Start another agent session in this project and give it work. Give an `issue` to hand it that issue (it gets its own worktree and the issue moves to doing), or a `prompt` for anything else. \
             It runs on its own while you carry on and is watched for you: a message with its id and new state arrives when it finishes, then use read_session for its full reply. \
             Defaults to your own agent and project. Give each session a job that does not overlap another's files.",
            object(
                json!({
                    "prompt": string("What to do. Optional when an issue is given, then the issue is the brief"),
                    "project": string("Another project to start it in, by name or id from list_projects. The user is asked to allow it"),
                    "issue": id("An issue of the project it starts in to work on"),
                    "agent": string("Which agent runs it; defaults to your own"),
                    "branch": string("Make a new worktree on this branch for it. Default with an issue; without one it works in the main checkout"),
                    "worktree": id("Work in this existing worktree instead, as list_worktrees gives its id"),
                    "model": string("A model or level for it; with an issue the issue's model level is used when this is left out, and an issue tagged high refuses a lower model without force"),
                    "title": string("A title for the chat"),
                    "force": json!({"type": "boolean", "description": "Start it even when the issue already has a worker session"}),
                    "node": string("Run it on this linked worker node, by name from list_nodes (an empty string is the primary). Fails when the node is offline, drained or revoked; nothing starts elsewhere. Left out with an issue, the host is chosen by load, spread round-robin over the primary and the nodes that meet the issue's needs; a prompt only session stays on the primary"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "start_children",
            "Start several child sessions in one call, each with its own brief and its own new worktree branched from your last commit. Use it to split work into parts that touch different files. They run on the low model unless told otherwise, within the worker cap and host pressure; ones with no room are listed in not_started.",
            object(
                json!({
                    "children": json!({"type": "array", "description": "One entry per child", "items": {"type": "object", "properties": {
                        "prompt": {"type": "string", "description": "The child's whole brief"},
                        "title": {"type": "string"},
                        "branch": {"type": "string", "description": "A new branch name; made up when left out"},
                        "model": {"type": "string", "description": "A model or level, default low"},
                        "node": {"type": "string", "description": "A linked node from list_nodes; this machine when left out"},
                        "agent": {"type": "string"},
                        "issue": {"type": "integer"}
                    }}}),
                    "model": string("Model or level for every child that names none, default low"),
                    "node": string("Node for every child that names none"),
                    "report": string("all (default): one report when every child has finished; next: one as each finishes"),
                }),
                &["children"],
            ),
        ),
        Spec::new(
            "send_message",
            "Send a message to another session in this project, to steer it, answer it or give it more work. It is delivered as from you.",
            object(
                json!({
                    "id": string("The session id, as list_sessions gives it"),
                    "text": string("The message"),
                    "waive_gate": json!({"type": "boolean", "description": "Parent only: true lets this session finish on targeted tests (and clippy) without the whole project run; say so when you tell it to stop rerunning everything. false restores the gate"}),
                }),
                &["id", "text"],
            ),
        ),
        Spec::new(
            "wait_for_session",
            "Wait until a session in this project stops being busy, then answer with how it ended and its last reply. Use it after start_session instead of polling. It gives up after timeout_s and says the session is still busy.",
            object(
                json!({
                    "id": string("The session id"),
                    "timeout_s": id("Seconds to wait, default 300, at most 540; call it again to keep waiting"),
                }),
                &["id"],
            ),
        ),
        Spec::new(
            "merge_child",
            "Merge a finished child's branch into your branch, then close the child and delete its worktree and branch. Conflicts are listed and nothing is changed.",
            object(json!({ "id": string("The child session id") }), &["id"]),
        ),
        Spec::new(
            "wait_for_children",
            "Wait for the sessions you started with start_children, then answer with each one's state, last reply and diff stat. until=all (default) waits for every child, until=next for the next one to finish. If you do not wait, the same report arrives as a message.",
            object(
                json!({
                    "until": string("all (default) or next"),
                    "timeout_s": id("Seconds to wait, default 300, at most 540; call it again to keep waiting"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "list_projects",
            "List the projects agentbench knows: id, name and path. start_session can start work in another one.",
            object(json!({}), &[]),
        ),
        Spec::new(
            "list_worktrees",
            "List this project's worktrees: id, branch, path and node (empty on the primary). Use the id with start_session.",
            object(
                json!({ "project": string("Supervisor chat only: the project by name or id"), }),
                &[],
            ),
        ),
        Spec::new(
            "create_worktree",
            "Make a new git worktree for a branch of this project, so work can go on in parallel without disturbing other checkouts. Agentbench keeps track of it.",
            object(
                json!({
                    "project": string("Supervisor chat only: the project by name or id"),
                    "branch": string("The branch; made if it does not exist"),
                    "base": string("What to branch from; defaults to the current HEAD"),
                }),
                &["branch"],
            ),
        ),
        Spec::new(
            "add_project",
            "Ask the user to add a project: import an existing local git checkout (`path`), create a new empty repo (`path` and `create: true`), or clone one (`clone`: github.com/owner/repo, an https or ssh git URL, with an optional `path`, default ~/git/<name>). It never adds anything itself: it files a request the user confirms on a card in the app, and you are told here when they accept or decline. Paths must be under the home folder. A path that is already a project returns that project.",
            object(
                json!({
                    "path": string("Absolute or ~ path of the checkout, the new repo, or the clone destination"),
                    "create": boolean("Make a new empty repo at `path`"),
                    "clone": string("A remote to clone: github.com/owner/repo, an https URL or an ssh URL"),
                    "name": string("Project name; defaults to the repo name"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "remember",
            "Keep a note about this project that survives across sessions: how to run the tests, a convention, a gotcha. \
             One note per topic; saving a topic again replaces it, and an empty note forgets it. Replacing needs `based_on`, the hash recall gave for the version you read; if the note changed since, the write is refused, so recall again and retry. Every version is kept. Notes are shown to every session at its start, so keep them short and true. \
             From the supervisor chat, leaving out `project` writes the supervisor's own notes; pass scope `global` for a note every project sees, which the user confirms first.",
            object(
                json!({ "project": string("Supervisor chat only: the project by name or id"), "scope": string("Supervisor chat only: `global` for a note shared by every project, confirmed by the user"), "topic": string("A short name, like `tests` or `style`"), "note": string("The note; empty to forget the topic"), "based_on": string("Hash of the note version you read, from recall; required when the topic already exists") }),
                &["topic"],
            ),
        ),
        Spec::new(
            "recall",
            "Read the notes kept for this project with remember, optionally only those matching a word. Pass scope `global` to read the global notes, which only the supervisor chat writes, with the user's yes.",
            object(
                json!({ "project": string("Supervisor chat only: the project by name or id"), "scope": string("`global` for the notes shared by all projects"), "topic": string("Only notes whose topic or text has this word") }),
                &[],
            ),
        ),
        Spec::new(
            "compact_memory",
            "Shrink this project's notes with a summarising model pass, like conversation compaction: duplicates are merged, history and finished items dropped, every current host, path, command, trap, decision and number kept, and secrets replaced by a pointer. The old version is kept and can be restored. Reports bytes before and after, and the topics merged or dropped. Notes are also compacted by themselves once they pass their size budget. Supervisor chat can pass scope `global` or `all`.",
            object(
                json!({ "project": string("Supervisor chat only: the project by name or id"), "scope": string("`project` (default), or for the supervisor `global` or `all`") }),
                &[],
            ),
        ),
        Spec::new(
            "autopilot",
            "Supervisor chat only. Read the autopilot loop (its pause switch, caps, workers and recent activity feed) or change it. The loop starts workers on todo issues by priority up to the caps in projects at autowork or above, hands each finished worker to you to judge with judge_session and acts only on your verdict, nudges stuck sessions, sends you a check_in message for workers on lower models (answer it with check_in: continue, message or escalate) and, in projects at ship or above, merges and pushes branches you judged concluded_pass. Levels are set with set_automation. Call with no arguments to read it. Activity texts are cut to 160 characters and kept worktrees are counted, not listed, unless full is true.",
            object(
                json!({
                    "full": json!({ "type": "boolean", "description": "List kept worktrees and whole activity texts" }),
                    "enabled": json!({ "type": "boolean", "description": "Run or pause the loop everywhere" }),
                    "cap": id("Most workers at once, all projects"),
                    "project_cap": id("Most workers at once in one project"),
                    "stuck_minutes": id("Minutes without output before a nudge"),
                    "max_nudges": id("Nudges before a stuck session is stopped"),
                    "check_in_minutes": id("Minutes a worker on a lower model runs between check_in messages to you; 0 turns them off"),
                    "check_in_all": json!({ "type": "boolean", "description": "Also check in on workers already on the top model (default off)" }),
                    "groom": json!({ "type": "boolean", "description": "Send you an idle message for projects at autowork or above with no todo or doing issue and no worker, so you promote, scope or pause each (default on)" }),
                    "idle_minutes": id("Minutes a project stays idle before the idle message, and between repeats while it stays idle (default 60)"),
                    "judge_unset_goals": json!({ "type": "boolean", "description": "Send you judge_issues messages listing backlog and todo issues with no goal, to judge against the vision with judge_issue (default on; a project can override it with set_automation)" }),
                    "auto_escalate": json!({ "type": "boolean", "description": "Escalate a stuck worker to the top model without waiting for you (default off)" }),
                    "escalate_after_rework": json!({ "type": "boolean", "description": "Start a takeover after a second needs_followup verdict on a session below the top model (default off)" }),
                    "escalate_level": json!({ "type": "string", "description": "Level a takeover runs on, automatic or by check_in escalate, low or med, never high (default: med)" }),
                    "stuck_failed_runs": id("Same test or build command failing this many times in a row marks a check_in stuck"),
                    "stuck_compactions": id("Compactions in one turn that mark a check_in stuck"),
                    "stuck_no_commit_minutes": id("Minutes with no commit while dirty files grow that mark a check_in stuck"),
                    "auto_close": json!({ "type": "boolean", "description": "Close a session and remove its worktree once its branch is merged and its issue done (default on)" }),
                    "pressure": json!({ "type": "boolean", "description": "Back off under sustained host RAM, swap, disk IO or CPU pressure: half the cap under pressure, no starts when critical (default on). The reading shows as `pressure` in the reply" }),
                    "pressure_intentional": json!({ "type": "array", "items": { "type": "string" }, "description": "The full list of process names (matched as a part of the name) whose load is intentional: their load never scales the cap or messages workers. An empty list clears it" }),
                }),
                &[],
            ),
        ),
        Spec::new(
            "set_automation",
            "Supervisor chat only. Read or change the automation levels: each project's level (manual, assist, delegate, autowork, ship, full_auto), the global default for projects with none, and a project's risky-action toggles and deploy command. \
             Lowering applies at once. Raising a level, switching a risky action on or setting a deploy command asks the user to confirm. When the user states a standing decision in chat (\"always merge and push here\"), set it with this tool rather than a note. Call with nothing to read every level.",
            object(
                json!({
                    "project": string("The project by name or id; without it `level` sets the global default"),
                    "level": string("manual, assist, delegate, autowork, ship or full_auto; `default` makes the project follow the global default"),
                    "risky": json!({ "type": "array", "items": { "type": "string" }, "description": "The full list of risky actions allowed at full auto: deploy, prod_data, external_messages, publish, spend_money" }),
                    "deploy": string("The command that deploys the project, run from its main checkout"),
                    "judge_unset_goals": json!({ "description": "Per project: true or false to override the autopilot's judge_unset_goals switch, or \"default\" to follow it" }),
                    "ship_remote": string("Per project: the git remote ship pushes to for pushes, branch pushes and pull requests; null clears it back to the default rule of origin, else the first remote. If the remote's repository differs from the project's remote (the upstream), the setting still points the push at that remote"),
                    "open_pull_requests": string("Per project: when the main branch is protected on ship, never, protected_only (default, opens one pull request) or always (a pull request on every ship, protected or not)"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "get_vision",
            "Read the project's vision: the summary, the goals with their ids and status, and the non-goals. Work is judged against it.",
            object(json!({ "project": string("Supervisor chat only: the project by name or id") }), &[]),
        ),
        Spec::new(
            "set_vision",
            "Supervisor chat only. Set a project's vision: summary, goals (list of {id, text, status active, done or dropped}; leave id empty for a new goal) and non_goals. Fields left out keep their value. \
             It is a proposal the user confirms in chat, unless the user typed that vision text themselves in their last message.",
            object(
                json!({
                    "project": string("The project by name or id"),
                    "summary": string("One or two sentences on what the project is for"),
                    "goals": json!({ "type": "array", "items": { "type": "object", "properties": { "id": { "type": "string" }, "text": { "type": "string" }, "status": { "type": "string" } } }, "description": "The ordered goals" }),
                    "non_goals": json!({ "type": "array", "items": { "type": "string" }, "description": "What the project is not for" }),
                }),
                &["project"],
            ),
        ),
        Spec::new(
            "list_nodes",
            "List the linked worker nodes: name, state (ok, pressure, critical or offline), reason, running sessions, free disk, version, drained and revoked. Pass a name to start_session or file_issue as `node` to place work on one.",
            object(json!({}), &[]),
        ),
        Spec::new(
            "estimate_issue",
            "Estimate an issue from the completed ones: pass `id` of an issue or a `draft` text, with optional project, labels and model. Finds completed issues of the same project and labels, nearest in body length, and returns the median and the 25 to 75 percent range of active time, elapsed time, cost and judge rounds, the number of comparable issues and their ids. It says so when fewer than 8 are comparable (too few to say) and gives no figure from fewer than 3. Quote the median with its range and sample size, and say when there is no estimate.",
            object(
                json!({
                    "id": json!({ "type": "integer", "description": "An issue to estimate" }),
                    "draft": string("The text of an issue not yet filed"),
                    "project": string("The project by name or id; default your own"),
                    "labels": json!({ "type": "array", "items": { "type": "string" }, "description": "Labels the comparable issues must have" }),
                    "model": string("Only issues done on this model"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "merge_branch",
            "At ship or above. Merge the branch of a session you started into its project's default branch in the main checkout, verify it, and push. Needs your concluded_pass verdict (judge_session) for the branch's current head. Refuses a dirty checkout. Call it once: when the whole test run has to happen first, it answers at once and the server merges and pushes by itself, then sends you the result or the failing lines. Below ship it becomes a proposal the user can approve.",
            object(json!({ "id": string("The session whose branch to merge, as list_sessions gives it") }), &["id"]),
        ),
        Spec::new(
            "risky_action",
            "Supervisor chat only. Ask before any risky action in a project: deploy, prod_data (SQL or admin API writes), external_messages (email, GitHub comments, support replies), publish (releases, store uploads), spend_money. \
             It is allowed only at full auto with that action switched on for the project; otherwise the user is asked. For deploy, the project's deploy command is run and its output returned. Call it, and only go on when it says allowed.",
            object(
                json!({
                    "project": string("The project by name or id"),
                    "action": string("deploy, prod_data, external_messages, publish or spend_money"),
                    "reason": string("What exactly you would do, for the user"),
                }),
                &["project", "action"],
            ),
        ),
        Spec::new(
            "restart_server",
            "Supervisor chat only. Restart the agentbench server, for example after installing a new build. Use it instead of systemctl restart or pkill. \
             It lets each running turn finish its current tool call, parks it there and carries it on after the restart with nothing lost. Only a tool call still running when the drain limit passes (restart_drain_secs, default 600 s) is interrupted and resumed with a restart note. \
             Off by default: the user is asked each time unless they switched it on in settings. Your own turn ends with the restart and resumes with a note saying which turns finished, were parked or were interrupted.",
            object(
                json!({
                    "reason": string("Why, for the user"),
                    "drain_secs": json!({ "type": "integer", "description": "Seconds a tool call may still run before it is interrupted; default the server's setting" }),
                }),
                &[],
            ),
        ),
        Spec::new(
            "notify_user",
            "Tell the user something now, outside the chat: a desktop notification as well as a notice in this chat. Use it when work is done or you are blocked and they may not be watching. ask_user is for questions.",
            object(json!({ "message": string("One short sentence") }), &["message"]),
        ),
        Spec::new(
            "send_file",
            "Send the user a file from this machine: it appears in the chat with a preview (pictures, text, markdown, code) and a download button, including in the mobile app. Use it for screenshots, reports, logs, builds and anything else the user should see or keep. Up to 20 MB.",
            object(
                json!({
                    "path": string("The file, relative to the worktree or absolute"),
                    "caption": string("A short line shown with it"),
                    "name": string("The name to show instead of the file's own"),
                }),
                &["path"],
            ),
        ),
        Spec::new(
            "todo_write",
            "Keep a checklist of the steps of a long task, shown to the user in the chat. Send the whole list each time: \
             each item has `text` and a `status` of pending, in_progress or done. Keep one item in progress. Use it for work of three or more steps.",
            object(
                json!({
                    "items": {
                        "type": "array",
                        "description": "The whole checklist, in order",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": string("The step"),
                                "status": { "type": "string", "enum": ["pending", "in_progress", "done"] },
                            },
                            "required": ["text"],
                        },
                    },
                }),
                &["items"],
            ),
        ),
        Spec::new(
            "switch_model",
            "Change which model you run on, from the next step on, and for the rest of this chat. Go to a higher level for hard \
             reasoning, a tricky bug or a design you keep getting wrong, and to a lower one for mechanical work like renames, \
             formatting and reading files. Only the levels listed for `level` work.",
            object(
                json!({
                    "level": { "type": "string", "enum": agentbench_core::LEVELS, "description": "low, medium or high" },
                    "reason": string("Why, in a few words"),
                }),
                &["level"],
            ),
        ),
        Spec::new(
            "request_secret",
            "Ask the user for a password, token or API key. You never see it. It is kept for this chat only, and you use it by writing {{secret:NAME}} \
             inside any tool argument (a bash command, text typed into the browser, a web_fetch header); the harness fills in the value and removes it from the output. \
             Do not try to print, encode or save it.",
            object(
                json!({
                    "name": string("A short name such as GITHUB_TOKEN: letters, digits, _ - ."),
                    "reason": string("What it is for, shown to the user"),
                }),
                &["name"],
            ),
        ),
        Spec::new(
            "ask_user",
            "Ask the user a question and wait for the answer. Give options when the answer is one of a few choices, \
             and set multiple when they may pick more than one. To ask several things at once, pass questions, a list of \
             {question, options, multiple}; the user answers them together. \
             Use it when you cannot go on without a decision, not for things you can find out yourself.",
            object(
                json!({
                    "question": string("The question, one or two sentences"),
                    "options": { "type": "array", "items": { "type": "string" }, "description": "Choices to pick from" },
                    "multiple": { "type": "boolean", "description": "The user may pick more than one option" },
                    "questions": {
                        "type": "array",
                        "description": "Several questions to ask together instead of question",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": string("The question, one or two sentences"),
                                "options": { "type": "array", "items": { "type": "string" }, "description": "Choices to pick from" },
                                "multiple": { "type": "boolean", "description": "The user may pick more than one option" },
                            },
                            "required": ["question"],
                        },
                    },
                }),
                &[],
            ),
        ),
    ]
}

fn question_of(v: &Value) -> Option<Question> {
    let text = v.get("question").and_then(Value::as_str)?.to_string();
    let options = v
        .get("options")
        .and_then(Value::as_array)
        .map(|o| o.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let multiple = v.get("multiple").and_then(Value::as_bool).unwrap_or(false);
    Some(Question { text, options, multiple, secret: false })
}

fn bash_spec() -> Spec {
    let windows = cfg!(windows);
    let intro = if windows {
        format!(
            "Runs a shell command in the worktree and reads what it prints: git, cargo, tests, scripts, anything installed. {} {} ",
            agent_core::shell::Shell::current().guide(),
            agent_core::shell::sandbox_note()
        )
    } else {
        "Runs a shell command in the worktree and reads what it prints: git, cargo, tests, scripts, anything installed. ".to_string()
    };
    Spec::new(
        "bash",
        &format!("Use write_file to create files, edit_file to change them (it also takes `then` to run a test after) and replace_in_files for a regex change across files; \
         bash is only for programs. {intro}\
         It runs as the user with their environment, in the worktree. Do not use it to read, search, list, create or edit files \
         (cat, head, sed, grep, find, ls, tee, heredocs, python or perl one-liners): read_file, search_files, list_files, write_file, \
         edit_file, replace_in_files and the code_* tools do that, and a bash command that edits a file gets a note telling you so. \
         To wait for a long job, run it with background:true and call bash_output with until; never sleep."),
        object(
            json!({
                "command": string(&format!("The command line, run by {}", if windows { agent_core::shell::Shell::current().name() } else { "bash -c" })),
                "shell": string("Windows only: powershell, cmd or gitbash; the default is the one named in this tool's description"),
                "timeout_s": { "type": "integer", "description": "Seconds before it is killed, default 120, at most 600" },
                "memory_mb": { "type": "integer", "description": "Optional memory cap in MB for the command and every process it starts; the whole tree is killed when it goes over. There is no cap unless you set one, so leave it out for builds and tests" },
                "background": { "type": "boolean", "description": "Start it and answer at once with a handle. Use it for anything that may take more than a few minutes (long builds, tests, GPU runs, remote work like `ssh host 'cd x && cmd'`, which ends when the remote command does), and for dev servers and watchers. Wait for it with bash_output `until`, which wakes the moment it finishes; read it with bash_output and stop it with bash_kill. Needs no timeout. Never sleep to wait: `sleep 30` or more is refused" },
            }),
            &["command"],
        ),
    )
}

fn job_specs() -> Vec<Spec> {
    let handle = || string("The handle bash gave, like job-1");
    vec![
        Spec::new(
            "bash_output",
            "Read what a background command has printed since you last read it, and whether it is still running or how it exited. \
             With no handle it lists your background commands. To wait for a long job run it with bash background:true and \
             call this with `until` (and wait_s up to 1800); never sleep.",
            object(
                json!({
                    "handle": handle(),
                    "wait_s": json!({ "type": "integer", "description": "Wait up to this many seconds for new output when there is none, default 0, at most 60; with `until` at most 1800" }),
                    "until": string("Wait for the end instead of any output: \"exit\" returns only when the job exits, any other value is a regex and returns when a new output line matches it (for example `test result:|error\\[|panicked|FAILED`), or when the job exits. Returns the last 32 KB with a line count. Use this instead of sleep"),
                }),
                &[],
            ),
        ),
        Spec::new(
            "bash_kill",
            "Stop a background command and everything it started.",
            object(json!({ "handle": handle() }), &["handle"]),
        ),
    ]
}

fn labels_schema() -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": "Labels like bug or ui; needs-user, needs-hardware, needs-gpu, needs-spark, needs-both-gpus, blocked and parked are refused" })
}

fn labels_schema_replacing() -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": "Replaces all the labels; send the full list" })
}

fn screenshot_spec() -> Spec {
    Spec::new(
        "screenshot",
        "A last resort: take a picture of a web page or a local HTML file and look at it, only when how something looks is the question. \
         Prefer browser, which is far cheaper and lets you act on the page. Needs Chrome, Chromium or Edge installed.",
        object(
            json!({
                "url": string("An http(s) address, localhost:PORT, or an HTML file in the worktree"),
                "width": integer("Window width in pixels, default 1280"),
                "height": integer("Window height in pixels, default 800"),
                "wait_ms": integer("Milliseconds of page script to let run before the picture, default 2000"),
                "save_to": string("Also keep the picture at this path"),
            }),
            &["url"],
        ),
    )
}

fn browser_spec() -> Spec {
    Spec::new(
        "browser",
        "Drive a real browser through compact text instead of pictures. Every action answers with the page as a text grid: \
         links are [3]text, buttons [4 label], fields [5:value] or [5:___ placeholder], checkboxes [6:X] or [6: ], selects [7:\u{25bc} choice]. \
         Act on an element by its number, or by `label` (its visible text, with `near` naming text close to the one you mean when several match). \
         Refs stay with their element, and a ref whose element has gone is refused, so snapshot again when told. Overlays and modals hide \
         what they cover, so only what a user could click is shown. Every action waits for the page to finish loading and rendering; \
         use wait for something slower. Use it first for anything about a web page: reading it, \
         filling forms, uploading and downloading files, logging in, checking UI you built. Use eval for exact data (a value, a list, a count) instead of reading the grid. \
         One browser lives for the whole chat and keeps its cookies. Take a screenshot only as a last resort, for how something looks.",
        object(
            json!({
                "action": string("goto (needs url), snapshot, click (ref or label), type (ref or label, text; submit:true presses Enter after), select (ref or label, value), press (key such as Enter, Tab, Escape, Ctrl+a), scroll (direction down, up, top or bottom; amount in pages), wait (text to wait for, or just ms), upload (ref or label of a file field or the button that opens one, files), download (ref or label of what starts it, or url fetched with the page's cookies; save_to), eval (js, an expression whose value comes back; grid:true adds the grid)"),
                "url": string("For goto: an http(s) address, a bare domain, localhost:PORT, or an HTML file in the worktree. For download: the file's address, relative to the page"),
                "ref": integer("The number in [brackets] in the latest grid"),
                "label": string("Instead of ref: the element's visible text or accessible name, such as \"No\" or \"Start declaration\""),
                "near": string("With label: text close to the element you mean, such as the question a radio answers"),
                "text": string("For type: the text to put in the field, replacing what was there. For click: the same as label. For wait: the text to wait for"),
                "value": string("For select: the option's value or visible text"),
                "key": string("For press: Enter, Tab, Escape, ArrowDown, Backspace, a letter, or a combination like Ctrl+a"),
                "direction": string("For scroll: down, up, top or bottom"),
                "files": json!({ "type": "array", "items": { "type": "string" }, "description": "For upload: paths of the files to put in the field" }),
                "save_to": string("For download: where to keep the file, default downloads/ and its own name"),
                "ms": integer("For wait: how long to wait for the text, or to sleep with no text, default 10000, at most 60000. For download: how long to wait for it to start"),
                "js": string("For eval: JavaScript run in the page; the result is returned as JSON"),
                "submit": json!({ "type": "boolean", "description": "For type: press Enter afterwards" }),
                "grid": json!({ "type": "boolean", "description": "For eval: also return the grid" }),
                "amount": json!({ "type": "number", "description": "For scroll: how many pages, default 1" }),
            }),
            &["action"],
        ),
    )
}

fn set_browser_target_spec() -> Spec {
    Spec::new(
        "set_browser_target",
        "Choose which browser the browser tool drives: headlesschrome (the default, a private headless browser started on demand) \
         or ip:port, the remote debugging address of the user's own running browser, with their logins and tabs. \
         Chromium browsers write the port to DevToolsActivePort in their profile folder. It opens its own tab and leaves the user's tabs alone. \
         The choice is kept for this chat, across restarts of agentbench.",
        object(
            json!({ "target": string("headlesschrome, or ip:port such as 127.0.0.1:35215") }),
            &["target"],
        ),
    )
}

fn file_specs() -> Vec<Spec> {
    let mut specs: Vec<Spec> = tools::builtin()
        .into_iter()
        .filter(|s| {
            !matches!(
                s.name.as_str(),
                "bash"
                    | "request_access"
                    | "workspace"
                    | "edit_file"
                    | "search_files"
                    | "read_file"
            )
        })
        .collect();
    specs.push(Spec::new(
        "read_file",
        "Read a file on this machine. Relative paths start in the worktree, absolute paths reach anywhere. A text file is read with a line budget, in pages: the answer says \
         which offset to ask for next. A picture (png, jpg, gif, webp, bmp, tiff and more) is shown to you. \
         A sound file (wav, mp3, flac, ogg, m4a and more) is transcribed with Whisper and you get the words, not the voice. A video is shown as frames \
         sampled evenly through it; `frames` sets how many, 8 by default.",
        object(
            json!({
                "path": string("A path, relative to the worktree or absolute"),
                "offset": integer("The line to start at, from 1 (text files)"),
                "limit": integer("How many lines (text files)"),
                "frames": integer("How many frames to take from a video, 1 to 16"),
            }),
            &["path"],
        ),
    ));
    specs.push(Spec::new(
        "search_files",
        "Search the text files in the worktree (or any folder on this machine) for a regular expression, like grep -rn. \
         For a function, type or constant by name use code_find instead. Case insensitive unless \
         case_sensitive is true. Narrow it with `include` globs such as \"*.rs\" or \"src/**/*.{ts,tsx}\" (a pattern \
         with no slash matches the file name at any depth) and `exclude` globs. .gitignore rules are honoured. Each \
         hit is path:line: text; context lines use a dash instead of a colon. Use output=files to list just the \
         files that match, or output=count for matches per file.",
        object(
            json!({
                "pattern": string("A regular expression, such as \"fn \\\\w+_test\" or \"TODO|FIXME\""),
                "path": string("A folder or file to search in (relative or absolute), default the whole worktree"),
                "include": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Only search files matching one of these globs, e.g. [\"*.rs\", \"crates/**/*.toml\"]",
                },
                "exclude": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Skip files matching these globs, e.g. [\"*.lock\", \"tests/**\"]",
                },
                "literal": { "type": "boolean", "description": "Match pattern as plain text, not a regex" },
                "case_sensitive": { "type": "boolean", "description": "Match case exactly (default false)" },
                "context": { "type": "integer", "description": "Lines of context to show round each hit (max 10)" },
                "output": {
                    "type": "string",
                    "enum": ["content", "files", "count"],
                    "description": "content (default) shows matching lines; files lists file names; count gives matches per file",
                },
                "limit": { "type": "integer", "description": "Most matches (or files) to return, default 100" },
            }),
            &["pattern"],
        ),
    ));
    specs.push(Spec::new(
        "edit_file",
        "Replace exact text in a file, in the worktree or anywhere else on this machine. Each edits[].oldText must match the file and appear once; \
         every edit is matched against the file as it was before this call, so do not overlap them. Put several \
         changes to one file in one call. To change several files at once pass `files`: [{path, edits}, ...] (the call is all or nothing, \
         one combined diff). Pass `then` to run a command after a successful edit, such as `cargo test -p x`; it runs like bash and \
         its output follows the diff. Read the file first. A miss shows the nearest lines, a duplicate lists every match.",
        object(
            json!({
                "path": string("A path, relative to the worktree or absolute"),
                "edits": {
                    "type": "array",
                    "items": object(
                        json!({
                            "oldText": string("The exact text to replace, with enough lines round it to be unique"),
                            "newText": string("What to put there"),
                        }),
                        &["oldText", "newText"],
                    ),
                },
                "all": { "type": "boolean", "description": "Replace every occurrence of each oldText" },
                "files": {
                    "type": "array",
                    "description": "More files to edit in the same call, each {path, edits, all?}; applied together or not at all",
                    "items": object(
                        json!({
                            "path": string("A path, relative to the worktree or absolute"),
                            "edits": {
                                "type": "array",
                                "items": object(
                                    json!({
                                        "oldText": string("The exact text to replace"),
                                        "newText": string("What to put there"),
                                    }),
                                    &["oldText", "newText"],
                                ),
                            },
                            "all": { "type": "boolean" },
                        }),
                        &["path", "edits"],
                    ),
                },
                "then": string("A command to run after the edit succeeds, for example `cargo test -p x`. Same limits as bash; not run if the edit fails"),
                "timeout_s": { "type": "integer", "description": "Seconds `then` may run, default 120, at most 600" },
            }),
            &[],
        ),
    ));
    specs.push(Spec::new(
        "replace_in_files",
        "Regex find and replace across one file or a whole folder, like sed -i or a python re.sub loop. \
         `replacement` may use capture groups ($1, ${name}); pass literal=true to match and insert text as written. \
         Scope it with path, include and exclude globs. Case insensitive unless case_sensitive is true. \
         Use dry_run=true to preview. Line endings are kept. The answer lists each file and the changed lines.",
        object(
            json!({
                "pattern": string("A regular expression, matched per line unless it contains \\n"),
                "replacement": string("The new text; an empty string deletes the matches"),
                "path": string("A file or folder, relative to the worktree or absolute; default the worktree"),
                "include": string("Only files matching these globs, e.g. \"*.rs\""),
                "exclude": string("Skip files matching these globs"),
                "literal": { "type": "boolean", "description": "Treat pattern and replacement as plain text" },
                "case_sensitive": { "type": "boolean" },
                "dot_all": { "type": "boolean", "description": "Let . match newlines" },
                "limit": { "type": "integer", "description": "Most replacements per file" },
                "dry_run": { "type": "boolean", "description": "Show the changes without writing them" },
            }),
            &["pattern", "replacement"],
        ),
    ));
    specs
}

fn web_specs() -> Vec<Spec> {
    vec![
        Spec::new(
            "web_search",
            "Search the web and get back titles, addresses and snippets. Follow up the promising results with web_fetch. \
             Use it for current facts, documentation, error messages and anything outside the worktree.",
            object(
                json!({
                    "query": string("What to search for"),
                    "limit": integer("How many results, default 8, at most 20"),
                    "domains": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Only results from these sites, e.g. [\"docs.rs\"]; prefix one with - to leave it out, e.g. [\"-pinterest.com\"]",
                    },
                }),
                &["query"],
            ),
        ),
        Spec::new(
            "web_fetch",
            "Fetch a web address. A web page comes back as readable markdown with the menus, scripts and footers removed, \
             and its links kept. Long pages are cut: the answer says which offset to ask for next, so read on only if you \
             need to. Text such as JSON or plain files comes back as it is. Pass save_to to download any file (a zip, a \
             picture, a PDF) to disk instead, then use read_file or bash on it. Pass prompt, a request such as \"list the \
             breaking changes\" or \"how do I configure auth?\", to get just that answer from the page, written by a small fast \
             model, instead of the page itself: use it to pull a fact or a summary out of a long page, and read the page when \
             you need its exact text.",
            object(
                json!({
                    "url": string("An http or https address"),
                    "offset": integer("The character to start at, to read on from a cut page"),
                    "max_chars": integer("How many characters to return, default 20000, at most 100000"),
                    "raw": { "type": "boolean", "description": "Return the HTML source instead of markdown" },
                    "prompt": string("What to extract from the page, e.g. \"summarise this\" or \"the install command\"; returns the answer, not the page"),
                    "save_to": string("Save the response body to this path (a folder ending in / keeps the file's own name) instead of showing it"),
                }),
                &["url"],
            ),
        ),
    ]
}

fn skill_specs() -> Vec<Spec> {
    vec![Spec::new(
        "find_skills",
        "Search the public skills directory (skills.sh) for a skill that covers a task you lack the know-how for, such as a file \
         format, a service or a workflow. The skills already installed are listed in your brief and read with load_skill: look there \
         first. Each result gives the skill, its install count, its page and the command that installs it. Check the page and the \
         author before trusting one, and ask the user before you install anything.",
        object(
            json!({
                "query": string("What the skill should help with, e.g. \"pdf forms\" or \"changelog\""),
                "limit": integer("How many results, default 8, at most 20"),
            }),
            &["query"],
        ),
    )]
}

pub fn specs() -> Vec<Spec> {
    let mut all = file_specs();
    all.push(bash_spec());
    all.extend(job_specs());
    all.push(browser_spec());
    all.push(set_browser_target_spec());
    all.push(screenshot_spec());
    all.extend(web_specs());
    all.extend(skill_specs());
    all.extend(super::code::specs());
    all.extend(agentbench_specs());
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<Spec> =
        all.into_iter().rev().filter(|s| seen.insert(s.name.clone())).collect();
    unique.reverse();
    unique
}

/// The levels that have a model, lowest first.
fn levels(base: &Model) -> Vec<&'static str> {
    agentbench_core::LEVELS.into_iter().filter(|l| base.level(l).is_some()).collect()
}

fn allowed_levels(base: &Model, session: agentbench_core::SessionId, io: &dyn Io) -> Vec<&'static str> {
    levels(base)
        .into_iter()
        .filter(|level| {
            let call = json!({ "tool": "switch_model", "args": { "level": level } });
            io.api().call("check_guard", &call, session).map_or(true, |found| found["hit"].is_null())
        })
        .collect()
}

fn offer_levels(tools: &mut Value, allowed: &[&str]) {
    let Some(list) = tools.as_array_mut() else { return };
    if allowed.is_empty() {
        list.retain(|t| t["function"]["name"] != "switch_model");
    }
    for tool in list.iter_mut().filter(|t| t["function"]["name"] == "switch_model") {
        let level = &mut tool["function"]["parameters"]["properties"]["level"];
        level["enum"] = json!(allowed);
        level["description"] = json!(allowed.join(", "));
    }
}

#[cfg(test)]
fn offered(base: &Model, mcp: bool, supervisor: bool) -> Vec<Spec> {
    offered_in(base, mcp, supervisor, Scope::default())
}

fn offered_in(base: &Model, mcp: bool, supervisor: bool, scope: Scope) -> Vec<Spec> {
    let any = !supervisor && !levels(base).is_empty();
    let mut all: Vec<Spec> = specs()
        .into_iter()
        .filter(|t| (any || t.name != "switch_model") && scope.allows(&t.name))
        .collect();
    if mcp && scope.mcp {
        all.push(agent_core::mcp::spec());
    }
    all
}

fn tool_list(base: &Model, mcp: bool, supervisor: bool, scope: Scope) -> Value {
    Value::Array(
        offered_in(base, mcp, supervisor, scope)
            .into_iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": { "name": t.name, "description": t.about, "parameters": t.schema },
                })
            })
            .collect(),
    )
}

const SUMMARY_CHARS: usize = 100;

fn summary(about: &str) -> String {
    let one = about.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = one.split_once(". ").map_or(one.as_str(), |(head, _)| head).trim_end_matches('.');
    match first.char_indices().nth(SUMMARY_CHARS) {
        Some((i, _)) => format!("{}...", first[..i].trim_end()),
        None => first.to_string(),
    }
}

fn tool_section(tools: &[Spec]) -> String {
    let lines: Vec<String> =
        tools.iter().map(|t| format!("- {}: {}", t.name, summary(&t.about))).collect();
    section("tools", &format!("{}\n\n{LOOP_RULE}", lines.join("\n")))
}

const SPOKEN_INPUT: &str = "A message starting with SST was recorded by speech recognition: expect misheard words and homophones, and do not quote the tag back.";

const LOOP_RULE: &str = "Repeating an identical call that returns an identical result is stopped: the third time in a row is not run, and a fourth ends the turn. Alternating calls that repeat the same call with the same result inside a short window are stopped the same way. Change the command or the approach instead.";

fn section(tag: &str, body: &str) -> String {
    format!("<{tag}>\n{}\n</{tag}>\n\n", body.trim())
}

fn instruction_file(dir: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn instructions(dir: &Path) -> Option<String> {
    instruction_file(dir, "AGENTS.md")
}

pub fn system(turn: &Turn, base: &Model, mcp: &Mcp) -> String {
    system_in(turn, base, mcp, Scope::default())
}

pub fn prompt_files_in(root: &Path, mcp: &Mcp) -> PromptFiles {
    PromptFiles {
        instructions: instructions(root),
        skills: skillset::discover(&skillset::roots(root), &[]),
        mcp: mcp.section(root),
    }
}

pub fn system_in(turn: &Turn, base: &Model, mcp: &Mcp, scope: Scope) -> String {
    system_with(turn, base, prompt_files_in(turn.cwd, mcp), scope)
}

pub fn node_section(node: &str) -> String {
    format!(
        "\n\n<worker_node>\n\
You are a worker. This session runs on the node {node}, not on the primary machine. Your files, builds and tests are on that node.\n\
- Every command, gh, ssh, docker and kubectl included, runs on this node with the node's own installation and logins. Nothing is passed on to the primary.\n\
- Never try to log in, never ask for a token or a key, and never copy credentials here. Git identity and secrets come with each call.\n\
- When a tool or a login you need is missing on this node, say so plainly in your reply. `agentbench nodes` on the primary shows how to set it up.\n\
</worker_node>"
    )
}

fn system_with(turn: &Turn, base: &Model, files: PromptFiles, scope: Scope) -> String {
    system_at(turn, base, files, scope, dirs::home_dir().map(|h| h.join(".agents")))
}

fn system_at(turn: &Turn, base: &Model, files: PromptFiles, scope: Scope, agents_dir: Option<PathBuf>) -> String {
    let servers = if scope.mcp { files.mcp } else { None };
    let skills = if scope.skills { files.skills } else { Vec::new() };
    let mut out = format!("Working directory: {}\n\n", turn.cwd.display());
    if scope.tracked {
        out.push_str(&brief(turn.context));
        if turn.context.home {
            out.push_str("\n\n");
            out.push_str(super::FILE_TOOLS);
        }
        out.push_str(if turn.context.on_node { "\n\n" } else { "\n\nPrefer the tracker tools to the REST API. " });
        out.push_str("Write markdown, and put code in fenced blocks.\n\n");
    } else {
        out.push_str(&super::standalone_brief(turn.context));
        out.push_str("\n\n");
    }
    if scope.memory && !turn.context.global_notes.is_empty() {
        let mut notes = String::new();
        for (topic, note) in &turn.context.global_notes {
            notes.push_str(&format!("- {topic}: {}\n", note.trim().replace('\n', "\n  ")));
        }
        out.push_str(&section("global_notes", &notes));
    }
    if scope.memory && !turn.context.notes.is_empty() {
        let mut notes = String::new();
        for (topic, note) in &turn.context.notes {
            notes.push_str(&format!("- {topic}: {}\n", note.trim().replace('\n', "\n  ")));
        }
        out.push_str(&section("project_notes", &notes));
    }
    let agents_dir = agents_dir.filter(|_| scope.memory);
    if let Some(text) = agents_dir.as_deref().and_then(instructions) {
        out.push_str(&section("user_instructions", &text));
    }
    if turn.context.supervisor
        && let Some(text) = agents_dir.as_deref().and_then(|d| instruction_file(d, "SUPERVISOR.md"))
    {
        out.push_str(&section("supervisor_instructions", &text));
    }
    if let Some(text) = files.instructions {
        out.push_str(&section("project_instructions", &text));
    }
    out.push_str(&section("spoken_input", SPOKEN_INPUT));
    if scope.tracked {
        out.push_str(&section("stored_results", super::ctx::STORED_RESULTS));
    }
    out.push_str(&tool_section(&offered_in(base, servers.is_some(), turn.context.supervisor, scope)));
    if !skills.is_empty() {
        out.push_str(&section("skills", &skillset::listing(&skills)));
    }
    if let Some(text) = servers {
        out.push_str(&section("mcp_servers", &text));
    }
    out
}

fn current_level(base: &Model, model: &Model) -> Option<&'static str> {
    levels(base)
        .into_iter()
        .find(|l| base.level(l).is_some_and(|m| m.model == model.model && m.url == model.url))
}

fn model_levels_section(base: &Model, model: &Model, allowed: &[&str]) -> String {
    let on = current_level(base, model);
    let set: Vec<&str> = levels(base).into_iter().filter(|l| allowed.contains(l) || Some(*l) == on).collect();
    if set.len() < 2 {
        return String::new();
    }
    let lines: Vec<String> = set
        .iter()
        .map(|l| {
            let m = base.level(l).map(|m| m.model).unwrap_or_default();
            let here = if Some(*l) == on { " (you are on this one)" } else { "" };
            format!("- {l}: {m}{here}")
        })
        .collect();
    section(
        "model_levels",
        &format!(
            "You can change the model you run on with switch_model, and the change lasts for the rest of the chat:\n{}\n\
             Pick the level the work needs and move as it changes. Go up to the highest level before designing something new, \
             planning a large change, or when the same fix has failed twice. Come down to the lowest for mechanical work: \
             renames, formatting, moving code, reading and summarising files, running builds and tests, writing docs. \
             Switch before you start a stretch of work, not after it.",
            lines.join("\n")
        ),
    )
}

fn struggling_hint(base: &Model, model: &Model, allowed: &[&str]) -> Option<String> {
    let set = levels(base);
    let rank = |level: &str| set.iter().position(|l| *l == level);
    let on = current_level(base, model)?;
    let top = allowed.last()?;
    (rank(top) > rank(on)).then(|| {
        format!(
            "hint: several tool calls in a row have failed. If you are stuck, switch_model to {top} for this."
        )
    })
}

const STRUGGLE: usize = 3;

struct Repeats {
    key: String,
    failed: usize,
    warned: bool,
}

struct Streak {
    key: String,
    count: usize,
    hash: u64,
    first_line: String,
    warned: bool,
}

const LOOP_WINDOW: usize = 20;

fn call_key(name: &str, input: &Value) -> String {
    format!("{name} {input}")
}

fn first_line_of(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output").chars().take(200).collect()
}

fn result_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn changes_files(name: &str) -> bool {
    matches!(name, "write_file" | "save_file" | "edit_file" | "replace_in_files")
}

fn waits_for_change(name: &str, input: &Value) -> bool {
    match name {
        "wait_for_session" | "wait_for_children" => true,
        "bash_output" => input.get("until").is_some() || input.get("wait_s").is_some(),
        _ => false,
    }
}

fn windowed_hit(history: &[(String, u64, String)], key: &str, guard: usize) -> Option<String> {
    let other_repeats = history.iter().filter(|(k, _, _)| k != key).count() >= 2;
    if !other_repeats {
        return None;
    }
    let mut groups: Vec<(&u64, usize, &String)> = Vec::new();
    for (k, h, f) in history {
        if k == key {
            if let Some(g) = groups.iter_mut().find(|(gh, _, _)| *gh == h) {
                g.1 += 1;
            } else {
                groups.push((h, 1, f));
            }
        }
    }
    groups.into_iter().find(|(_, n, _)| *n >= guard.saturating_sub(1).max(1)).map(|(_, _, f)| f.clone())
}

fn looping_message(name: &str, input: &Value, count: usize, first_line: &str) -> String {
    format!(
        "you are looping: you have run this exact call {count} times in a row with no thinking or other output between them and it returned the same result; stop, think about why, and change the command or the approach, or tell the user what is blocking you\ncall: {name} {input}\nresult: {first_line}"
    )
}

fn looping_ending(name: &str, input: &Value, count: usize, first_line: &str) -> String {
    format!("I stopped because I was looping: {name} {input} ran {count} times in a row with the same result: {first_line}")
}

fn last_line(error: &str) -> &str {
    error.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no message")
}

fn repeat_message(name: &str, input: &Value, count: usize, error: &str) -> String {
    format!(
        "you ran this exact {name} call {count} times and it failed each time with: {}; change the command or the approach, or tell the user what is blocking you\n{input}",
        last_line(error)
    )
}

fn code_section(languages: &[String]) -> String {
    if languages.is_empty() {
        return String::new();
    }
    section(
        "code_navigation",
        &format!(
            "Language servers are running for this project ({}). For source code, use them before grep or reading whole files:\n\
             - code_find: a function, type or constant by name, with its signature, source and every place that uses it. Use it instead of search_files or grep whenever you are looking for a symbol, and before changing one to see what depends on it.\n\
             - code_outline: what is in a file or folder, with line numbers. Use it instead of reading a file to find your way around, then read_file only the lines you need.\n\
             - code_diagnostics: the errors in a file right now. Use it to check an edit instead of running a build.\n\
             Keep search_files for text that is not a symbol (strings, comments, config, logs). Do not cat, sed -n, head or grep source files in bash.",
            languages.join(", ")
        ),
    )
}

fn symbol_looked_up(tool: &str, input: &Value) -> Option<String> {
    static GREP: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let name = NAME.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{2,}(::[A-Za-z_][A-Za-z0-9_]*)*$").unwrap()
    });
    match tool {
        "search_files" => {
            let pattern = files::text(input, &["pattern", "query"])?.trim();
            let source = input.get("path").and_then(Value::as_str).unwrap_or("");
            let text_only =
                source.ends_with(".md") || source.ends_with(".toml") || source.ends_with(".json");
            (name.is_match(pattern) && !text_only).then(|| pattern.to_string())
        }
        "bash" => {
            let command = files::text(input, &["command", "cmd"])?;
            let grep = GREP.get_or_init(|| {
                regex::Regex::new(
                    r#"^\s*(?:grep|rg)\b(?:\s+-\S+)*\s+(?:'([^']*)'|"([^"]*)"|(\S+))"#,
                )
                .unwrap()
            });
            let found = grep.captures(command)?;
            let word = found.get(1).or(found.get(2)).or(found.get(3))?.as_str();
            name.is_match(word).then(|| word.to_string())
        }
        _ => None,
    }
}

fn symbol_hint(symbol: &str) -> String {
    format!(
        "hint: if {symbol} is a function, type or constant, code_find {{\"name\": \"{symbol}\"}} gives its definition, source and every use through the language server in one call, with no grep needed."
    )
}

fn history(entries: &[Entry]) -> Vec<Value> {
    crate::fold::apply(&replay(entries), &crate::fold::sections(entries))
}

fn replay(entries: &[Entry]) -> Vec<Value> {
    let mut rows: Vec<&Vec<Sent>> = agentbench_core::since_summary(entries)
        .iter()
        .filter_map(|e| match e {
            Entry::Wire { messages } => Some(messages),
            _ => None,
        })
        .collect();
    rows.sort_by_key(|row| row.first().is_none_or(|s| s.message["role"] != "system"));
    let mut out: Vec<Value> = Vec::new();
    for message in rows.into_iter().flatten().map(|s| match &s.said {
        Said::Typed { from, .. } => agentbench_core::notice::with_source(s.message.clone(), from),
        _ => s.message.clone(),
    }) {
        let late = message["role"] == "tool"
            && out.last().is_some_and(|m| m["role"] != "tool" && m["role"] != "assistant");
        let call = out.iter().rposition(|m| {
            m["tool_calls"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["id"] == message["tool_call_id"]))
        });
        let answered = call.is_some_and(|at| {
            out[at + 1..]
                .iter()
                .take_while(|m| m["role"] == "tool")
                .any(|m| m["tool_call_id"] == message["tool_call_id"])
        });
        if message["role"] == "tool" && answered {
            continue;
        }
        match call {
            Some(at) if late => {
                let after = out[at + 1..].iter().take_while(|m| m["role"] == "tool").count();
                out.insert(at + 1 + after, message);
            }
            _ => out.push(message),
        }
    }
    out
}

/// An entry written before the transcript held what was sent, as the messages it was replayed
/// as then. Each old chat is turned into these once, so its replay never changes again.
pub fn wire_of(entry: &Entry, role: &str) -> Vec<Sent> {
    let plain = |message: Value| Sent { message, said: Said::Plain, media: Vec::new() };
    match entry {
        Entry::User { text, attachments, from } => {
            let content = if attachments.is_empty() {
                text.clone()
            } else {
                let names: Vec<&str> = attachments.iter().map(|a| a.name.as_str()).collect();
                format!("{text}\n\n(attached earlier: {})", names.join(", "))
            };
            vec![Sent {
                message: json!({ "role": "user", "content": content }),
                said: Said::Typed { attachments: attachments.clone(), from: from.clone() },
                media: Vec::new(),
            }]
        }
        Entry::Assistant { text } => vec![plain(json!({ "role": "assistant", "content": text }))],
        Entry::Tool { call_id, name, input, output, error, .. } => {
            let result = match (output, error) {
                (Some(o), false) => clip(o, 2000),
                (Some(o), true) => format!("failed: {}", clip(o, 2000)),
                (None, _) => "no result".into(),
            };
            let id = if call_id.is_empty() { "call_0".to_string() } else { call_id.clone() };
            let args = match input {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            vec![
                plain(json!({
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args },
                    }],
                })),
                plain(json!({ "role": "tool", "tool_call_id": id, "content": result })),
            ]
        }
        Entry::Question { question, answer, .. } => vec![plain(json!({
            "role": "assistant",
            "content": format!(
                "asked the user: {} and they answered: {}",
                question.text,
                answer.as_deref().unwrap_or("nothing")
            ),
        }))],
        Entry::Approval { approval, decision, .. } => vec![plain(json!({
            "role": "assistant",
            "content": match decision {
                Some(d) => format!(
                    "asked the user to approve: {} and they chose: {}{}",
                    approval.title,
                    d.choice.label,
                    if d.reason.is_empty() { String::new() } else { format!(" ({})", d.reason) }
                ),
                None => format!("asked the user to approve: {} and they had not answered", approval.title),
            },
        }))],
        Entry::Questions { questions, answers, .. } => {
            let said = questions
                .iter()
                .enumerate()
                .map(|(i, q)| {
                    let a = answers.as_ref().and_then(|a| a.get(i)).map(String::as_str);
                    format!("{} {}", q.text, a.unwrap_or("nothing"))
                })
                .collect::<Vec<_>>()
                .join("; ");
            vec![plain(json!({
                "role": "assistant",
                "content": format!("asked the user several questions and they answered: {said}"),
            }))]
        }
        Entry::Diagnostics { text, broken } => vec![Sent {
            message: json!({ "role": role, "content": text }),
            said: Said::Diagnostics { broken: broken.clone() },
            media: Vec::new(),
        }],
        _ => Vec::new(),
    }
}

fn still_broken(entries: &[Entry]) -> std::collections::HashSet<std::path::PathBuf> {
    agentbench_core::since_summary(entries)
        .iter()
        .rev()
        .flat_map(|e| match e {
            Entry::Wire { messages } => messages.iter().rev().collect(),
            _ => Vec::new(),
        })
        .find_map(|s| match &s.said {
            Said::Diagnostics { broken } => Some(broken.iter().map(Into::into).collect()),
            _ => None,
        })
        .unwrap_or_default()
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let head = text.floor_char_boundary(max / 2);
    let tail = text.ceil_char_boundary(text.len() - max / 2);
    format!("{}\n... {} bytes left out ...\n{}", &text[..head], tail - head, &text[tail..])
}

struct Log<'a> {
    messages: Vec<Value>,
    io: &'a dyn Io,
}

impl<'a> Log<'a> {
    fn new(io: &'a dyn Io, replay: Vec<Value>) -> Log<'a> {
        Log { messages: replay, io }
    }

    fn prompt(&mut self, prompt: Option<Value>) {
        let mut sent: Vec<Sent> = unanswered(&self.messages)
            .into_iter()
            .map(|id| Sent {
                message: json!({ "role": "tool", "tool_call_id": id, "content": "no result: the turn ended first" }),
                said: Said::Plain,
                media: Vec::new(),
            })
            .collect();
        sent.extend(prompt.map(|message| Sent { message, said: Said::Typed { attachments: Vec::new(), from: Vec::new() }, media: Vec::new() }));
        if sent.is_empty() {
            return;
        }
        self.messages.extend(sent.iter().map(|s| s.message.clone()));
        self.io.emit(Event::Sent(sent));
    }

    fn push(&mut self, message: Value) {
        self.say(message, Said::Plain);
    }

    fn say(&mut self, message: Value, said: Said) {
        self.io.emit(Event::Sent(vec![Sent { message: message.clone(), said, media: Vec::new() }]));
        self.messages.push(message);
    }

    fn has_pictures(&self) -> bool {
        self.messages.iter().any(|m| {
            m["content"].as_array().is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
        })
    }

    fn strip_pictures(&mut self, reason: &str) -> bool {
        let note = agentbench_core::picture_refused(reason);
        let removed = self
            .messages
            .iter_mut()
            .fold(false, |any, m| agentbench_core::remove_pictures(m, &note) | any);
        if removed {
            self.io.emit(Event::PicturesRemoved(note));
        }
        removed
    }

    fn restart(&mut self, opening: Vec<Sent>) {
        self.messages = opening.iter().map(|s| s.message.clone()).collect();
        self.io.emit(Event::Sent(opening));
    }

    fn open(&mut self, opening: Vec<Value>) {
        let sent = opening.iter().map(|m| Sent { message: m.clone(), said: Said::Plain, media: Vec::new() }).collect();
        self.io.emit(Event::Sent(sent));
        self.messages.splice(0..0, opening);
    }

    fn fit(&mut self, budget: usize, keep_pictures: usize, tools: &Value) -> Fitted {
        let mut size = request_size(&self.messages, tools);
        let mut fitted = Fitted { size, pictures: 0, results: 0 };
        if size <= budget {
            return fitted;
        }
        let mut trims = Vec::new();
        let pictures: Vec<(usize, usize)> = self
            .messages
            .iter()
            .enumerate()
            .flat_map(|(m, message)| {
                let parts = message["content"].as_array().cloned().unwrap_or_default();
                parts
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p["type"] == "image_url")
                    .map(|(p, _)| (m, p))
                    .collect::<Vec<_>>()
            })
            .collect();
        let old = pictures.len().saturating_sub(keep_pictures);
        for &(m, p) in &pictures[..old] {
            if size <= budget {
                break;
            }
            let parts = self.messages[m]["content"].as_array().cloned().unwrap_or_default();
            let url = parts[p]["image_url"]["url"].as_str().unwrap_or_default().to_string();
            let named = p
                .checked_sub(1)
                .and_then(|l| parts[l]["text"].as_str())
                .map(|t| t.trim().trim_end_matches(':').trim())
                .filter(|t| !t.is_empty() && t.len() <= 200);
            let text = match named {
                Some(name) => format!("(picture removed to fit the request: {name})"),
                None => "(picture removed to fit the request; read the file again to see it)".into(),
            };
            let trim = agentbench_core::Trim::Picture { url, text };
            let before = self.messages[m].to_string().len();
            agentbench_core::apply_trims(&mut self.messages[m], std::slice::from_ref(&trim));
            size = size + self.messages[m].to_string().len() - before;
            fitted.pictures += 1;
            trims.push(trim);
        }
        let unseen = self.messages.iter().rposition(|m| m["role"] == "assistant").unwrap_or(0);
        let results: Vec<usize> = (0..unseen)
            .filter(|&i| {
                self.messages[i]["role"] == "tool"
                    && self.messages[i]["content"].as_str().is_some_and(|c| c.len() > RESULT_KEPT * 2)
            })
            .collect();
        for i in results {
            if size <= budget {
                break;
            }
            let content = self.messages[i]["content"].as_str().unwrap_or_default().to_string();
            let trim = agentbench_core::Trim::ToolResult {
                call_id: self.messages[i]["tool_call_id"].as_str().unwrap_or_default().to_string(),
                length: content.len(),
                content: format!("(result shortened to fit the request)\n{}", clip(&content, RESULT_KEPT)),
            };
            let before = self.messages[i].to_string().len();
            agentbench_core::apply_trims(&mut self.messages[i], std::slice::from_ref(&trim));
            size = size + self.messages[i].to_string().len() - before;
            fitted.results += 1;
            trims.push(trim);
        }
        if !trims.is_empty() {
            self.io.emit(Event::Trimmed(trims));
        }
        fitted.size = size;
        fitted
    }
}

const RESULT_KEPT: usize = 2000;

struct Fitted {
    size: usize,
    pictures: usize,
    results: usize,
}

impl Fitted {
    fn dropped(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.pictures > 0 {
            parts.push(format!("{} old pictures", self.pictures));
        }
        if self.results > 0 {
            parts.push(format!("{} long old tool results", self.results));
        }
        (!parts.is_empty()).then(|| parts.join(" and "))
    }
}

fn request_size(messages: &[Value], tools: &Value) -> usize {
    messages.iter().map(size).sum::<usize>() + tools.to_string().len() + 512
}

impl std::ops::Deref for Log<'_> {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        &self.messages
    }
}

fn unanswered(messages: &[Value]) -> Vec<String> {
    let Some(at) = messages.iter().rposition(|m| m["role"] == "assistant") else {
        return Vec::new();
    };
    let answered: Vec<&Value> = messages[at + 1..]
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| &m["tool_call_id"])
        .collect();
    messages[at]["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| !answered.contains(&&c["id"]))
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect()
}

#[derive(Default, Clone)]
struct Call {
    id: String,
    name: String,
    args: String,
}

#[derive(Default)]
struct Reply {
    text: String,
    calls: Vec<Call>,
    usage: Option<Usage>,
    cache_write: u64,
    finish: Option<String>,
    refusal: String,
    thought: bool,
    shown: usize,
    markup: bool,
}

#[async_trait]
impl Agent for Native {
    fn name(&self) -> &str {
        "native"
    }

    fn route(&self, router: crate::host::Router) {
        let _ = self.router.set(router);
    }

    fn end(&self, session: agentbench_core::SessionId) {
        settled(self.host_of(session).end(session));
        self.placed.lock().unwrap_or_else(|e| e.into_inner()).remove(&session);
        self.secrets.forget(&session.to_string());
    }

    fn jobs(&self, session: agentbench_core::SessionId) -> Vec<agentbench_core::Job> {
        let key = session.to_string();
        settled(self.host_of(session).jobs(session))
            .into_iter()
            .map(|j| agentbench_core::Job {
                text: self.secrets.scrub(&key, &j.text),
                command: self.secrets.scrub(&key, &j.command),
                ..j
            })
            .collect()
    }

    async fn kill_job(
        &self,
        session: agentbench_core::SessionId,
        handle: &str,
    ) -> Result<(), String> {
        self.host_of(session).job_kill(&Place::bare(session), handle).await.map(|_| ())
    }

    fn label(&self) -> &str {
        "Native"
    }

    fn available(&self) -> bool {
        !self.model.get().model.trim().is_empty()
    }

    fn about(&self) -> String {
        let m = self.model.get();
        match m.model.trim() {
            "" => "no model set: open settings and pick a server and model".into(),
            name => format!("{name} at {}", m.url),
        }
    }

    fn resumable(&self) -> bool {
        false
    }

    async fn models(&self) -> Result<Vec<String>, String> {
        let m = self.model.get();
        models(&m.url, &m.key).await
    }

    async fn provider_answers(&self, model: Option<&str>) -> Option<bool> {
        let m = self.model.get().choose(model.unwrap_or_default());
        Some(provider_answers(&m.url, &m.key).await)
    }

    fn steerable(&self) -> bool {
        true
    }

    fn writes_log(&self) -> bool {
        true
    }

    fn rewinds(&self) -> bool {
        true
    }

    fn compact_at(&self) -> u64 {
        self.model.get().compact_at
    }

    fn folding(&self) -> Option<super::Folding> {
        let m = self.model.get();
        (m.fold_idle_secs > 0 && m.fold_at > 0).then(|| super::Folding {
            idle: Duration::from_secs(m.fold_idle_secs),
            at: m.fold_at,
        })
    }

    async fn fold(
        &self,
        session: SessionId,
        entries: &[Entry],
        model: Option<&str>,
        stop: &super::CancellationToken,
    ) -> Result<Option<super::Folded>, String> {
        let base = self.model.get();
        let model = base.choose(model.unwrap_or_default());
        if model.model.trim().is_empty() {
            return Err("pick a server and model for the native agent under settings".into());
        }
        let raw = replay(entries);
        let mut sections = crate::fold::sections(entries);
        let folded: usize = sections.iter().map(|s| s.covers).sum();
        let Some(covers) = crate::fold::plan(&raw, folded, base.fold_keep) else {
            return Ok(None);
        };
        let upto = crate::fold::head_len(&raw) + folded + covers;
        let mut ask = crate::fold::apply(&raw[..upto], &sections);
        ask.iter_mut().for_each(|m| {
            agentbench_core::remove_pictures(m, agentbench_core::PICTURE_LEFT_OUT);
        });
        ask.push(json!({ "role": "user", "content": crate::fold::FOLD_PROMPT }));
        let reply = complete(&model, session, &ask, &json!([]), self.patience, &self.pace, &Quiet(stop)).await?;
        let (topic, text) = crate::fold::split_topic(&reply.text);
        if text.is_empty() {
            return Err("the model gave no summary".into());
        }
        let before = crate::fold::size(&raw);
        let kept = crate::ctx::snapshot(&raw[..upto], crate::ctx::snapshot_budget(window_of(&model, self.patience.probe).await, agentbench_core::DEFAULT_COMPACT_AT, &crate::ctx::MEASURED));
        tracing::info!("ctx snapshot before fold: {} bytes from {} messages", kept.len(), upto);
        let text = crate::ctx::with_snapshot(&kept, &text);
        sections.push(crate::fold::Section { text: text.clone(), covers });
        let after = crate::fold::size(&crate::fold::apply(&raw, &sections));
        Ok(Some(super::Folded { covers, topic, text, before, after }))
    }

    async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
        let base = self.model.get();
        let mut model = base.choose(turn.model.unwrap_or_default());
        let chat_effort = turn.effort.map(str::trim).filter(|e| !e.is_empty());
        if let Some(effort) = chat_effort {
            model.effort = effort.to_string();
        }
        if model.model.trim().is_empty() {
            return Err("pick a server and model for the native agent under settings".into());
        }
        self.watched(turn.context, |w, _| w.begin_turn());
        let host = self.place(turn.context.session, turn.cwd)?;
        let workspace = if host.node().is_some() {
            Workspace::remote(turn.cwd)
        } else {
            open_workspace(turn.cwd)?
        };
        let at = Place::of(turn.context, workspace.root());
        let languages =
            if turn.context.home { Vec::new() } else { host.languages(workspace.root()).await };
        let prompt_files = host.prompt_files(workspace.root()).await;
        let mcp_configured = prompt_files.mcp.is_some();
        let allowed = if turn.context.supervisor {
            Vec::new()
        } else {
            allowed_levels(&base, turn.context.session, io)
        };
        let mut messages = Log::new(io, history(turn.history));
        if !messages.first().is_some_and(|m| m["role"] == "system") {
            let mut prompt = system_with(turn, &base, prompt_files, self.scope);
            prompt.push_str(&code_section(&languages));
            if let Some(node) = host.node() {
                prompt.push_str(&node_section(node));
            }
            if !turn.context.supervisor {
                prompt.push_str(&model_levels_section(&base, &model, &allowed));
            }
            let mut opening = vec![json!({ "role": "system", "content": prompt })];
            if let Some(Entry::Summary { text }) = agentbench_core::since_summary(turn.history)
                .first()
                .filter(|e| matches!(e, Entry::Summary { text } if !text.is_empty()))
            {
                opening.push(
                    json!({ "role": "user", "content": format!("{SUMMARY_PREAMBLE}\n\n{text}") }),
                );
            }
            messages.open(opening);
        }
        let mut hinted = languages.is_empty();
        let mut failures = 0usize;
        let mut nudged = false;
        let mut cut_short = 0u32;
        let mut repeats: Option<Repeats> = None;
        let mut streak: Option<Streak> = None;
        let mut history: Vec<(String, u64, String)> = Vec::new();
        let mut windowed_warned: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut last_error = String::new();
        let mut warned_context = false;
        let mut degenerate = 0usize;
        let mut empty_completions = 0usize;
        let mut last_text = String::new();
        let mut dumps = 0usize;
        let summary_asked = turn.prompt == agentbench_core::notice::COMPACT_PROMPT;
        if !turn.prompt.is_empty() || !turn.files.is_empty() {
            messages.prompt(Some(user_message(turn.prompt, turn.files).await));
        } else {
            messages.prompt(None);
            if !messages.last().is_some_and(|m| m["role"] == "user" || m["role"] == "tool") {
                messages.push(json!({ "role": "user", "content": CARRY_ON }));
            }
        }
        let mut tools = tool_list(
            &base,
            mcp_configured,
            turn.context.supervisor,
            self.scope,
        );
        offer_levels(&mut tools, &allowed);
        let mut broken = still_broken(turn.history);
        io.emit(Event::Usage(serving(&model, self.patience.probe).await));
        if !turn.context.home {
            let lsp = host.status(workspace.root()).await;
            if !lsp.is_empty() {
                io.emit(Event::Usage(Usage { lsp, ..Usage::default() }));
            }
        }
        let window = window_of(&model, self.patience.probe).await;
        let ctx_limit = {
            let at = if base.compact_at > 0 { base.compact_at } else { agentbench_core::DEFAULT_COMPACT_AT };
            super::ctx::limit_for(window, at, &super::ctx::MEASURED, "bash")
        };
        let mut crowded = Usage::default();
        let mut rolled_in_turn = false;
        for _ in 0..model.steps.max(1) {
            if io.stopped() {
                return Err("stopped".into());
            }
            if io.parking() {
                io.emit(Event::Parked);
                return Ok(());
            }
            if base.compact_at > 0 && messages.len() > ROLLING_MIN && {
                crowded.window = window;
                crowded.past(base.compact_at)
            } {
                rolled_in_turn = true;
                match roll(&model, turn.context.session, &mut messages, window, self.patience, &self.pace, io).await {
                    Ok(()) => crowded.context = 0,
                    Err(e) if io.stopped() => return Err(e),
                    Err(e) => {
                        crowded.context = 0;
                        io.emit(Event::Warning(format!("could not compact the conversation: {e}")));
                    }
                }
            }
            let budget = base.request_budget.max(1 << 20);
            let fitted = messages.fit(budget, base.keep_pictures, &tools);
            if let Some(dropped) = fitted.dropped() {
                io.emit(Event::Warning(format!(
                    "the conversation was over the {} MB request budget; replaced {dropped} with a short note",
                    budget >> 20
                )));
            }
            if fitted.size > budget && messages.len() > ROLLING_MIN {
                match roll(&model, turn.context.session, &mut messages, window, self.patience, &self.pace, io).await {
                    Ok(()) => crowded.context = 0,
                    Err(e) if io.stopped() => return Err(e),
                    Err(e) => io.emit(Event::Warning(format!("could not compact the conversation: {e}"))),
                }
            }
            let mut shrunk = false;
            let mut failed_routes = Vec::new();
            let reply = loop {
                match complete(&model, turn.context.session, &messages, &tools, self.patience, &self.pace, io).await {
                    Ok(reply) => break reply,
                    Err(e) if refused_picture(&e) && messages.strip_pictures(&e) => {
                        io.emit(Event::Warning(format!(
                            "the model server refused a picture; removed it and sending the request again: {e}"
                        )));
                    }
                    Err(e) if bare_picture_400(&e) && messages.has_pictures() && messages.strip_pictures(&e) => {
                        io.emit(Event::Warning(format!(
                            "the model server refused a request carrying a picture; removed it and sending the request again: {e}"
                        )));
                    }
                    Err(e) if too_large(&e) && !shrunk => {
                        shrunk = true;
                        let target = request_size(&messages, &tools).min(budget) / 4;
                        let Some(dropped) = messages.fit(target, base.keep_pictures, &tools).dropped()
                        else {
                            return Err(e);
                        };
                        io.emit(Event::Warning(format!(
                            "the model server refused the request as too large; replaced {dropped} with a short note and sending it again"
                        )));
                    }
                    Err(e) if agentbench_core::context_error(&e) => {
                        io.emit(Event::NeedsFreshSession);
                        return Err(format!("{CONTEXT_WINDOW_NOTE}\n{e}"));
                    }
                    Err(e) if unusable_response(&e) => {
                        let ladder = Ladder { base: &base, allowed: &allowed };
                        if !leave_route(ladder, &mut model, &mut failed_routes, chat_effort, turn.context, io, self.patience.probe).await {
                            return Err(e);
                        }
                    }
                    Err(e) => return Err(e),
                }
            };
            if let Some(mut u) = reply.usage {
                // The prompt just sent is what the conversation weighs now.
                u.context = u.input_tokens + u.cache_read_tokens;
                crowded.context = u.context;
                u.cache_write_tokens = reply.cache_write;
                io.emit(Event::Usage(Usage { model: String::new(), ..u }));
            }
            let watched_usage = Usage { context: crowded.context, window, ..Usage::default() };
            let before_compaction = if base.compact_at > 0 { base.compact_at } else { base.context_stop_share };
            if !turn.context.supervisor && base.context_warn_share > 0 && !warned_context && !(before_compaction > 0 && watched_usage.past(before_compaction)) && watched_usage.past(base.context_warn_share) {
                warned_context = true;
                let percent = watched_usage
                    .context
                    .saturating_mul(100)
                    .checked_div(window)
                    .unwrap_or(base.context_warn_share);
                let text = super::ctx::context_notice(percent, turn.context.issue.is_some());
                io.emit(Event::Notice(text.clone()));
                messages.push(json!({ "role": "user", "content": text }));
            }
            let compaction_has_run = base.compact_at > 0 && rolled_in_turn;
            if base.context_stop_share > 0 && compaction_has_run && watched_usage.past(base.context_stop_share) {
                let percent = watched_usage
                    .context
                    .saturating_mul(100)
                    .checked_div(window)
                    .unwrap_or(base.context_stop_share);
                let ask = super::ctx::context_stop_notice(percent);
                io.emit(Event::Notice(ask.clone()));
                io.emit(Event::NeedsFreshSession);
                let last = io.steer().map(|s| s.text).unwrap_or_default();
                io.emit(Event::Text { delta: format!("{}\n\n{last}", super::ctx::context_stop_ending()) });
                return Ok(());
            }
            if reply.finish.as_deref() == Some("length") {
                cut_short += 1;
                if cut_short > MAX_CONTINUES {
                    return Err(OUTPUT_LIMIT.into());
                }
                let ask = if reply.calls.is_empty() { CONTINUE } else { SPLIT_CALL };
                io.emit(Event::Warning(format!(
                    "the reply hit the output limit; asking the model to go on ({cut_short}/{MAX_CONTINUES})"
                )));
                if !reply.text.trim().is_empty() {
                    messages.push(json!({ "role": "assistant", "content": reply.text }));
                    messages.push(json!({ "role": "user", "content": ask }));
                } else {
                    messages.push(json!({ "role": "user", "content": ask }));
                }
                continue;
            }
            cut_short = 0;
            if reply.thought || !reply.text.trim().is_empty() {
                streak = None;
                history.clear();
                windowed_warned.clear();
            }
            if reply.text.trim().is_empty() && reply.calls.is_empty() {
                empty_completions += 1;
                if empty_completions >= base.degenerate_completions as usize {
                    io.emit(Event::RouteMisbehaving(format!(
                        "the model completed with an empty completion {} times in a row and the turn was ended",
                        empty_completions
                    )));
                    io.emit(Event::Text { delta: degenerate_ending(empty_completions) });
                    io.emit(Event::Done);
                    return Ok(());
                }
            } else if !reply.text.trim().is_empty() && reply.calls.is_empty() && reply.text == last_text {
                degenerate += 1;
                if degenerate >= base.degenerate_completions as usize {
                    io.emit(Event::RouteMisbehaving(format!(
                        "the model completed with the same text {} times in a row and the turn was ended",
                        degenerate
                    )));
                    io.emit(Event::Text { delta: degenerate_ending(degenerate) });
                    io.emit(Event::Done);
                    return Ok(());
                }
            } else {
                degenerate = 0;
                empty_completions = 0;
            }
            last_text = reply.text.clone();
            let mut message = json!({ "role": "assistant", "content": reply.text });
            if !reply.calls.is_empty() {
                message["tool_calls"] = Value::Array(
                    reply
                        .calls
                        .iter()
                        .map(|c| {
                            json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.args } })
                        })
                        .collect(),
                );
            }
            messages.push(message);
            let mut attached: Vec<Value> = Vec::new();
            let mut edited: Vec<std::path::PathBuf> = Vec::new();
            let mut ending: Option<String> = None;
            for call in &reply.calls {
                let attached_before = attached.len();
                let parsed = files::args(&call.args);
                let input = parsed.clone().unwrap_or(Value::String(call.args.clone()));
                io.emit(Event::ToolStart {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    input: input.clone(),
                });
                let name = files::canonical(&call.name);
                let session_key = turn.context.session.to_string();
                let limit = tool_limit(name, &input, self.patience.tool);
                let key = call_key(name, &input);
                let blocked = if io.parking() {
                    Some(PARKED_CALL.to_string())
                } else if ending.is_some() {
                    Some("not run: the turn ended because this call kept failing".to_string())
                } else if let Some(first_line) = (base.loop_guard > 0 && !waits_for_change(name, &input)).then(|| windowed_hit(&history, &key, base.loop_guard)).flatten() {
                    let count = history.iter().filter(|(k, _, _)| *k == key).count() + 1;
                    if windowed_warned.contains(&key) {
                        ending = Some(looping_ending(name, &input, count, &first_line));
                        io.emit(Event::Looping(format!(
                            "the model was looping on {name} {input}: {count} identical calls with the same result in a short window, the turn was ended"
                        )));
                    }
                    windowed_warned.insert(key.clone());
                    Some(looping_message(name, &input, count, &first_line))
                } else if let Some(s) = streak.as_mut().filter(|s| {
                    base.loop_guard > 0
                        && s.key == key
                        && s.count >= base.loop_guard.saturating_sub(1).max(1)
                }) {
                    let count = s.count + 1;
                    if s.warned {
                        ending = Some(looping_ending(name, &input, count, &s.first_line));
                        io.emit(Event::Looping(format!(
                            "the model was looping on {name} {input}: {count} identical calls with the same result, the turn was ended"
                        )));
                    }
                    s.warned = true;
                    Some(looping_message(name, &input, count, &s.first_line))
                } else {
                    match repeats.as_mut() {
                        Some(r) if base.loop_guard > 0 && r.key == key && r.failed >= base.loop_guard => {
                            let message = repeat_message(name, &input, r.failed, &last_error);
                            if r.warned {
                                ending = Some(format!(
                                    "I stopped because {name} {input} failed {} times in a row with: {}",
                                    r.failed,
                                    last_line(&last_error)
                                ));
                            }
                            r.warned = true;
                            Some(message)
                        }
                        _ => None,
                    }
                };
                let result = match parsed {
                    _ if blocked.is_some() => Ok(blocked.clone().unwrap_or_default()),
                    Err(e) => Err(e),
                    Ok(_) if !self.scope.allows(name) => {
                        Err(format!("{name} is not available in this chat"))
                    }
                    Ok(args) => tokio::time::timeout(limit, async {
                        if let Some(why) = super::secrets::logged_command_refusal(name, &args) {
                            return Err(why);
                        }
                        let args = self.secrets.fill(&session_key, &args)?;
                        match name {
                        "switch_model" if turn.context.supervisor => Err(
                            "the supervisor is pinned to the supervisor model and cannot switch; the user picks that model in settings"
                                .to_string(),
                        ),
                        "switch_model" => {
                            switch(
                                Ladder { base: &base, allowed: &allowed },
                                &mut model,
                                chat_effort,
                                &args,
                                turn.context,
                                io,
                                self.patience.probe,
                            )
                            .await
                        }
                        "read_file" if media::is_audio(&args) && self.ears.is_some() => {
                            let ears = self.ears.clone().expect("checked above");
                            transcribe(host.as_ref(), &at, &args, ears.as_ref()).await
                        }
                        "read_file" => host.file(&at, name, &args).await.map(|ran| {
                            attached.extend(ran.parts);
                            ran.text
                        }),
                        "set_browser_target" => {
                            let mut args = args.clone();
                            args["action"] = json!("connect");
                            host.browser(&at, &args, io.stop()).await.map(|ran| ran.text)
                        }
                        "browser" => match guard_save(name, &args, turn.context, io).await {
                            Ok(()) => host.browser(&at, &args, io.stop()).await.map(|ran| ran.text),
                            Err(e) => Err(e),
                        },
                        agent_core::mcp::NAME => host.mcp(&at, &args, io.stop()).await.map(|ran| {
                            attached.extend(ran.parts);
                            ran.text
                        }),
                        "screenshot" => match guard_save(name, &args, turn.context, io).await {
                            Ok(()) => host.screenshot(&at, &args, io.stop()).await.map(|ran| {
                                attached.extend(ran.parts);
                                ran.text
                            }),
                            Err(e) => Err(e),
                        },
                        "result_search" | "result_get" => {
                            let mut args = args.clone();
                            if args.get("budget").is_none_or(Value::is_null) {
                                args["budget"] = json!(ctx_limit);
                            }
                            gated(name, &args, turn.context, io).await.map(|v| super::ctx::readable(&v))
                        }
                        _ => super::live::CALL.scope((call.id.clone(), call.name.clone()), self.tool(name, &args, &workspace, turn.context, io)).await,
                    } })
                    .await
                    .unwrap_or_else(|_| {
                        Err(format!(
                            "{name} was stopped after {} minutes; run long work with bash background:true and read it with bash_output",
                            limit.as_secs() / 60
                        ))
                    }),
                };
                let result = result
                    .map(|o| self.secrets.scrub(&session_key, &o))
                    .map_err(|e| self.secrets.scrub(&session_key, &e));
                if blocked.is_none() {
                    if let Ok(out) = &result
                        && !waits_for_change(name, &input)
                    {
                        history.push((key.clone(), result_hash(out), first_line_of(out)));
                        history.drain(..history.len().saturating_sub(LOOP_WINDOW));
                    }
                    match &result {
                        Ok(out) if !waits_for_change(name, &input) => {
                            let hash = result_hash(out);
                            match streak.as_mut() {
                                Some(s) if s.key == key && s.hash == hash => s.count += 1,
                                _ => {
                                    streak = Some(Streak {
                                        key: key.clone(),
                                        count: 1,
                                        hash,
                                        first_line: first_line_of(out),
                                        warned: false,
                                    })
                                }
                            }
                        }
                        _ => streak = None,
                    }
                    match (&result, repeats.as_mut()) {
                        (Err(e), Some(r)) if r.key == key => {
                            r.failed += 1;
                            last_error = e.clone();
                        }
                        (Err(e), _) => {
                            repeats = Some(Repeats { key, failed: 1, warned: false });
                            last_error = e.clone();
                        }
                        (Ok(_), _) => repeats = None,
                    }
                }
                if blocked.is_none() && result.is_ok() && changes_files(name) {
                    history.clear();
                    streak = None;
                    repeats = None;
                    last_error.clear();
                    windowed_warned.clear();
                }
                failures = if result.is_err() && name != "switch_model" { failures + 1 } else { 0 };
                let result = match result {
                    Err(e) if failures >= STRUGGLE && !nudged && !turn.context.supervisor => {
                        match struggling_hint(&base, &model, &allowed) {
                            Some(h) => {
                                nudged = true;
                                Err(format!("{e}\n\n{h}"))
                            }
                            None => Err(e),
                        }
                    }
                    other => other,
                };
                let result = match result {
                    Ok(out) if !hinted => match symbol_looked_up(name, &input) {
                        Some(symbol) => {
                            hinted = true;
                            Ok(format!("{out}\n\n{}", symbol_hint(&symbol)))
                        }
                        None => Ok(out),
                    },
                    other => other,
                };
                if result.is_ok()
                    && matches!(name, "write_file" | "edit_file")
                {
                    for p in files::edit_paths(&input) {
                        if let Ok(p) = workspace.resolve(&p) {
                            edited.push(p);
                        }
                    }
                }
                let (output, error) = match &result {
                    Ok(o) => (o.clone(), false),
                    Err(e) => (agent_core::fds::explain(e), true),
                };
                if !error {
                    let media = seen_media(host.as_ref(), &at, name, &input, &attached[attached_before..]).await;
                    if !media.is_empty() {
                        io.emit(Event::ToolMedia { call_id: call.id.clone(), media });
                    }
                }
                io.emit(Event::ToolEnd {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    output: output.clone(),
                    error,
                });
                let content = if error { json!({ "error": output }).to_string() } else { output };
                let content = if error || super::ctx::exempt(name) || content.len() <= ctx_limit {
                    content
                } else {
                    keep_out(io, turn.context, name, content, ctx_limit)
                };
                messages
                    .push(json!({ "role": "tool", "tool_call_id": call.id, "content": content }));
                if io.stopped() {
                    return Err("stopped".into());
                }
            }
            if let Some(text) = ending {
                io.emit(Event::Text { delta: text });
                io.emit(Event::Done);
                return Ok(());
            }
            // A tool result is text only, so what read_file saw goes in the next user message.
            if !attached.is_empty() {
                let mut content = vec![json!({
                    "type": "text",
                    "text": media_note(),
                })];
                content.extend(attached);
                messages.push(json!({ "role": "user", "content": content }));
            }
            // What the language server makes of the files just changed goes in as a message from
            // the harness, so the model sees its own errors without asking.
            if !edited.is_empty() {
                let out = lsp_out(io);
                let note = host
                    .after_edit(&at, &edited, &mut broken, &out, io.stop())
                    .await;
                if let Some(note) = note {
                    let mut files: Vec<String> =
                        broken.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    files.sort();
                    messages.say(
                        json!({ "role": host.role(), "content": note }),
                        Said::Diagnostics { broken: files.clone() },
                    );
                    io.emit(Event::Diagnostics { text: note, broken: files });
                }
            }
            let mut steered = false;
            while let Some(steer) = io.steer() {
                io.emit(Event::Steered { text: steer.text.clone() });
                messages.say(
                    user_message(&steer.text, &steer.files).await,
                    Said::Typed { attachments: Vec::new(), from: Vec::new() },
                );
                steered = true;
            }
            if reply.calls.is_empty() && !steered && !summary_asked && agentbench_core::notice::compaction_dump(&last_text) {
                dumps += 1;
                if dumps >= base.degenerate_completions as usize {
                    return Err(agentbench_core::notice::SUMMARY_NOT_A_REPLY.into());
                }
                let ask = agentbench_core::notice::SUMMARY_AS_REPLY;
                io.emit(Event::Warning("the reply was a summary of the conversation; asking the model to carry on".into()));
                messages.push(json!({ "role": "user", "content": ask }));
                continue;
            }
            if reply.calls.is_empty() && !steered {
                io.emit(Event::Done);
                return Ok(());
            }
        }
        io.emit(Event::Notice(format!(
            "paused after {} steps, the limit set under agent settings; say continue to carry on",
            model.steps
        )));
        io.emit(Event::Done);
        Ok(())
    }
}

use super::ctx::ROLLING_MIN;

const CARRY_ON: &str = "Continue where you left off.";

const PARKED_CALL: &str = "not run: the server restarted before this call started; run it again if you still need it";

fn keep_out(io: &dyn Io, cx: &Context, tool: &str, content: String, limit: usize) -> String {
    let args = json!({ "tool": tool, "text": content, "chunk": super::ctx::chunk_bytes(limit) });
    let stored = match io.api().call("ctx_store", &args, cx.session) {
        Ok(v) => v,
        Err(_) => return content,
    };
    let Some(handle) = stored["handle"].as_str() else { return content };
    let stub = super::ctx::stub(tool, &content, handle, limit);
    if stub.len() >= content.len() {
        return content;
    }
    let _ = io.api().call("ctx_shown", &json!({ "handle": handle, "shown": stub.len() }), cx.session);
    stub
}

const ROLLING_PROMPT: &str = "The conversation is nearly out of room, so the older part is being folded into a summary; the most recent messages are kept as they are. Summarise everything above, including any earlier summary, so you can carry on from the summary and the recent messages. \
Keep: what the user asked for, decisions made and why, what is done, what is left, the state of any work in progress, \
the results you still need, and what you were about to do next. Be specific with names, ids and paths. \
Reply with the summary only, as markdown, no preamble.";

pub(crate) const ROLLING_CARRY_ON: &str =
    "That was a summary of the earlier conversation. Carry on with what you were doing.";

struct Silent<'a>(&'a dyn Io);

#[async_trait]
impl Io for Silent<'_> {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Usage(_) | Event::Notice(_) | Event::Warning(_) | Event::Outage(_) | Event::Paused { .. } | Event::Resumed) {
            self.0.emit(event);
        }
    }
    fn stop(&self) -> &tokio_util::sync::CancellationToken {
        self.0.stop()
    }
    fn model_waiting(&self, waiting: bool) {
        self.0.model_waiting(waiting);
    }
    fn steer(&self) -> Option<super::Steer> {
        None
    }
    async fn ask(&self, question: Question) -> Result<String, String> {
        self.0.ask(question).await
    }
    async fn approve(&self, approval: agentbench_core::Approval) -> Result<agentbench_core::ApprovalDecision, String> {
        self.0.approve(approval).await
    }
    async fn permit(&self, question: Question) -> Result<String, String> {
        self.0.permit(question).await
    }
    async fn approve_then(&self, approval: agentbench_core::Approval, tool: &str, args: Value) -> Result<agentbench_core::ApprovalDecision, String> {
        self.0.approve_then(approval, tool, args).await
    }
    async fn ask_many(&self, questions: Vec<Question>) -> Result<Vec<String>, String> {
        self.0.ask_many(questions).await
    }
    fn api(&self) -> &dyn super::Api {
        self.0.api()
    }
}

struct Quiet<'a>(&'a super::CancellationToken);

struct NoApi;

impl super::Api for NoApi {
    fn call(&self, _tool: &str, _args: &Value, _session: agentbench_core::SessionId) -> Result<Value, String> {
        Err("not available while folding".into())
    }
}

#[async_trait]
impl Io for Quiet<'_> {
    fn emit(&self, _event: Event) {}
    fn stop(&self) -> &super::CancellationToken {
        self.0
    }
    fn steer(&self) -> Option<super::Steer> {
        None
    }
    async fn ask(&self, _question: Question) -> Result<String, String> {
        Err("not available while folding".into())
    }
    async fn ask_many(&self, _questions: Vec<Question>) -> Result<Vec<String>, String> {
        Err("not available while folding".into())
    }
    fn api(&self) -> &dyn super::Api {
        &NoApi
    }
}

fn size(message: &Value) -> usize {
    message.to_string().len()
}

/// Where the recent part of the conversation starts, which stays as it was while everything
/// before it is folded into the summary. It starts on something other than a tool result, so no
/// call is cut from its answer. None when nothing recent fits.
fn tail_start(messages: &[Value], window: u64) -> Option<usize> {
    let from = usize::from(messages.first().is_some_and(|m| m["role"] == "system"));
    let total: usize = messages[from..].iter().map(size).sum();
    let budget = (window as usize * 4 / 5).min(total / 2);
    let mut kept = 0;
    let mut start = None;
    for i in (from + 1..messages.len()).rev() {
        kept += size(&messages[i]);
        if kept > budget {
            break;
        }
        if messages[i]["role"] != "tool" {
            start = Some(i);
        }
    }
    start
}

/// Fold the older part of the conversation into a summary, and carry on from that and the recent
/// part left as it was, in the middle of a turn. Each time the last summary is folded into the next,
/// and both are kept in the transcript, so the next turn starts from them as well.
async fn roll(
    model: &Model,
    session: SessionId,
    messages: &mut Log<'_>,
    window: u64,
    patience: Patience,
    pace: &Pace,
    io: &dyn Io,
) -> Result<(), String> {
    let cut = tail_start(messages, window).unwrap_or(messages.len());
    let mut ask: Vec<Value> = messages[..cut].to_vec();
    ask.iter_mut().for_each(|m| {
        agentbench_core::remove_pictures(m, agentbench_core::PICTURE_LEFT_OUT);
    });
    ask.push(json!({ "role": "user", "content": ROLLING_PROMPT }));
    let reply = complete(model, session, &ask, &json!([]), patience, pace, &Silent(io)).await?;
    let text = reply.text.trim().to_string();
    if text.is_empty() {
        return Err("the model gave no summary".into());
    }
    let kept = super::ctx::snapshot(&messages[..cut], super::ctx::snapshot_budget(window, agentbench_core::DEFAULT_COMPACT_AT, &super::ctx::MEASURED));
    io.emit(Event::Usage(Usage { ctx_resumed_bytes: kept.len() as u64, ..Usage::default() }));
    tracing::info!("ctx snapshot before compaction: {} bytes from {} messages", kept.len(), cut);
    let text = super::ctx::with_snapshot(&kept, &text);
    let system = messages.first().filter(|m| m["role"] == "system").cloned();
    let tail: Vec<Value> = messages[cut..].to_vec();
    io.emit(Event::Summary(text.clone()));
    let plain = |message: Value| Sent { message, said: Said::Plain, media: Vec::new() };
    let mut opening: Vec<Sent> = system.into_iter().map(plain).collect();
    opening
        .push(plain(json!({ "role": "user", "content": format!("{SUMMARY_PREAMBLE}\n\n{text}") })));
    let carry_on = tail.is_empty();
    opening.extend(tail.into_iter().map(|message| Sent { message, said: Said::Kept, media: Vec::new() }));
    if carry_on {
        opening.push(plain(json!({ "role": "user", "content": ROLLING_CARRY_ON })));
    }
    messages.restart(opening);
    Ok(())
}

/// The model and server a request goes to, for the status line, with the window the server
/// says the model has, or a default when it does not say.
async fn serving(model: &Model, probe: Duration) -> Usage {
    let window = window_of(model, probe).await;
    Usage::serving(
        model.model.trim(),
        &agentbench_core::host_of(&model.url),
        window,
        model.effort.trim(),
    )
    .with_max_tokens(model.max_tokens)
}

/// The windows already found, by server and model.
fn windows() -> &'static std::sync::Mutex<std::collections::HashMap<(String, String), u64>> {
    static WINDOWS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String), u64>>,
    > = std::sync::OnceLock::new();
    WINDOWS.get_or_init(Default::default)
}

/// How many tokens the model holds at once: what its server says, else the default.
/// An answer is kept for the model, but a server that could not be reached is asked again.
async fn window_of(model: &Model, probe: Duration) -> u64 {
    if probe.is_zero() {
        return agentbench_core::DEFAULT_CONTEXT;
    }
    let key = (model.url.trim().to_string(), model.model.trim().to_string());
    if let Some(n) = windows().lock().ok().and_then(|w| w.get(&key).copied()) {
        return n;
    }
    match tokio::time::timeout(probe, ask_window(&model.url, &model.key, &model.model)).await {
        Ok(Some(n)) => {
            if let Ok(mut w) = windows().lock() {
                w.insert(key, n);
            }
            n
        }
        _ => agentbench_core::DEFAULT_CONTEXT,
    }
}

/// The first number found under any of these names, which the servers spell differently.
fn window_in(v: &Value) -> Option<u64> {
    const NAMES: [&str; 6] = [
        "max_model_len",
        "context_length",
        "context_window",
        "max_context_length",
        "n_ctx",
        "num_ctx",
    ];
    match v {
        Value::Object(o) => NAMES
            .iter()
            .find_map(|n| o.get(*n).and_then(Value::as_u64).filter(|n| *n > 0))
            .or_else(|| o.values().find_map(window_in)),
        Value::Array(a) => a.iter().find_map(window_in),
        _ => None,
    }
}

fn output_in(v: &Value) -> Option<u64> {
    const NAMES: [&str; 2] = ["max_output_tokens", "max_completion_tokens"];
    match v {
        Value::Object(o) => NAMES
            .iter()
            .find_map(|n| o.get(*n).and_then(Value::as_u64).filter(|n| *n > 0))
            .or_else(|| o.values().find_map(output_in)),
        Value::Array(a) => a.iter().find_map(output_in),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub window: Option<u64>,
    pub output: Option<u64>,
}

pub async fn model_limits(url: &str, key: &str, model: &str) -> Limits {
    tokio::time::timeout(PROBE, ask_limits(url, key, model))
        .await
        .unwrap_or_default()
}

/// Ollama spells it `<architecture>.context_length` in `model_info`.
fn ollama_window(v: &Value) -> Option<u64> {
    v.get("model_info")?
        .as_object()?
        .iter()
        .find(|(k, n)| k.ends_with(".context_length") && n.as_u64().is_some_and(|n| n > 0))
        .and_then(|(_, n)| n.as_u64())
}

fn served_entry<'a>(entries: &'a [Value], model: &str) -> Option<&'a Value> {
    fn id(m: &Value) -> Option<&str> {
        m.get("id").or_else(|| m.get("name")).and_then(Value::as_str)
    }
    let last = |s: &str| s.rsplit('/').next().unwrap_or(s).to_lowercase();
    entries
        .iter()
        .find(|m| id(m) == Some(model))
        .or_else(|| entries.iter().find(|m| id(m).is_some_and(|i| i.eq_ignore_ascii_case(model))))
        .or_else(|| entries.iter().find(|m| id(m).is_some_and(|i| last(i) == last(model))))
        .or(match entries {
            [only] => Some(only),
            _ => None,
        })
}

/// Ask the server how big the model's window is. Servers that follow the OpenAI listing say
/// so in `/models`; llama.cpp says it in `/props` and Ollama in `/api/show`.
async fn ask_window(url: &str, key: &str, model: &str) -> Option<u64> {
    ask_limits(url, key, model).await.window
}

async fn ask_limits(url: &str, key: &str, model: &str) -> Limits {
    let url = url.trim().trim_end_matches('/');
    let base = url.trim_end_matches("/chat/completions");
    let root = base.strip_suffix("/v1").unwrap_or(base);
    let model = model.trim();
    let get = |u: String| {
        let mut req = crate::http::client().get(u);
        if !key.trim().is_empty() {
            req = req.bearer_auth(key.trim());
        }
        async move {
            let resp = req.send().await.ok()?.error_for_status().ok()?;
            let html = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().contains("html"));
            if html {
                return None;
            }
            resp.json::<Value>().await.ok()
        }
    };
    let mut output = None;
    if let Some(list) = get(format!("{base}/models")).await {
        let entries = list.get("data").or_else(|| list.get("models")).and_then(Value::as_array);
        let mine = entries.and_then(|a| served_entry(a, model));
        // Only the model's own entry: another model's window is not this one's.
        let found = Limits { window: mine.and_then(window_in), output: mine.and_then(output_in) };
        if found.window.is_some() {
            return found;
        }
        output = found.output;
    }
    if let Some(n) = get(format!("{root}/props"))
        .await
        .and_then(|v| v.pointer("/default_generation_settings/n_ctx")?.as_u64())
        .filter(|n| *n > 0)
    {
        return Limits { window: Some(n), output };
    }
    let mut req = crate::http::client()
        .post(format!("{root}/api/show"))
        .json(&json!({ "model": model, "name": model }));
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim());
    }
    let shown = async { req.send().await.ok()?.error_for_status().ok()?.json::<Value>().await.ok() };
    Limits { window: shown.await.as_ref().and_then(ollama_window), output }
}

#[async_trait]
pub trait Ears: Send + Sync {
    fn pick(&self, asked: &str) -> String;
    async fn read(&self, id: &str, pcm: Vec<f32>) -> Result<(String, String, &'static str), String>;
}

/// A sound file read as the words in it, with Whisper. The model is told it is a transcript, so it
/// knows it has the words and not the voice.
async fn transcribe(
    host: &dyn ToolHost,
    at: &Place,
    args: &Value,
    speech: &dyn Ears,
) -> Result<String, String> {
    let (shown, pcm) = host.samples(at, args).await?;
    let seconds = pcm.len() as f32 / SPEECH_RATE as f32;
    let (text, model, on) = speech.read(&speech.pick(""), pcm).await?;
    let text = text.trim();
    let words = if text.is_empty() { "(no speech heard)" } else { text };
    Ok(format!(
        "{shown}: {seconds:.1}s of audio, transcribed by {model} on the {on}. These are the words \
         spoken, not the sound itself: you cannot hear the voice, its tone or its timing.\n\n{words}"
    ))
}

async fn seen_media(
    host: &dyn ToolHost,
    at: &Place,
    name: &str,
    args: &Value,
    parts: &[Value],
) -> Vec<media::SeenMedia> {
    let path = files::text(args, &["path"]).filter(|_| name == "read_file");
    let source = path.unwrap_or(name);
    let mut shown = media::seen(parts, source);
    let whole = match path.and_then(media::kind) {
        Some(media::Kind::Video) => true,
        Some(media::Kind::Audio) => shown.is_empty(),
        _ => false,
    };
    let full = match path.filter(|_| whole) {
        Some(path) => host
            .file(at, "file_bytes", &json!({ "path": path }))
            .await
            .ok()
            .and_then(|ran| media::original(path, &ran.text)),
        None => None,
    };
    match (path.and_then(media::kind), full) {
        (Some(media::Kind::Video), Some(full)) => {
            shown.truncate(1);
            shown.into_iter().map(|file| media::SeenMedia { file, full: Some(full.clone()) }).collect()
        }
        (Some(media::Kind::Audio), Some(file)) => vec![media::SeenMedia { file, full: None }],
        _ => shown.into_iter().map(|file| media::SeenMedia { file, full: None }).collect(),
    }
}

/// What the user said, with any pictures, sound or video they attached shown to the model.
/// Anything that cannot be shown is named with its path so the model can read it.
async fn user_message(text: &str, files: &[super::Attached]) -> Value {
    if files.is_empty() {
        return json!({ "role": "user", "content": text });
    }
    let files = files.to_vec();
    let read = tokio::task::spawn_blocking(move || {
        files.iter().map(|f| (f.clone(), media::attachment(&f.path, &f.name))).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let mut parts = vec![json!({ "type": "text", "text": text })];
    let mut unread = Vec::new();
    for (file, media) in read {
        match media {
            Ok(m) => parts.extend(m.parts),
            Err(_) => unread.push(file),
        }
    }
    if !unread.is_empty() {
        parts[0] = json!({ "type": "text", "text": super::with_files(text, &unread) });
    }
    json!({ "role": "user", "content": parts })
}

/// Move the rest of this turn, and the chat after it, to another level.
pub fn set_model_args(session: agentbench_core::SessionId, level: &str) -> Value {
    json!({ "id": session.to_string(), "model": level })
}

fn other_routes(base: &Model, model: &Model, allowed: &[&'static str], failed: &[(String, String)]) -> Vec<&'static str> {
    let set = levels(base);
    let Some(on) = current_level(base, model).and_then(|on| set.iter().position(|l| *l == on)) else {
        return Vec::new();
    };
    set[on + 1..]
        .iter()
        .chain(set[..on].iter().rev())
        .copied()
        .filter(|l| allowed.contains(l))
        .filter(|l| base.level(l).is_some_and(|m| !failed.contains(&(m.model, m.url))))
        .collect()
}

async fn leave_route(
    ladder: Ladder<'_>,
    model: &mut Model,
    failed: &mut Vec<(String, String)>,
    chat_effort: Option<&str>,
    cx: &Context,
    io: &dyn Io,
    probe: Duration,
) -> bool {
    failed.push((model.model.clone(), model.url.clone()));
    for level in other_routes(ladder.base, model, ladder.allowed, failed) {
        let args = json!({ "level": level, "reason": format!("{} kept giving unusable responses", model.model.trim()) });
        match switch(ladder, model, chat_effort, &args, cx, io, probe).await {
            Ok(_) => return true,
            Err(e) => tracing::warn!(level, error = %e, "could not move to another model route"),
        }
    }
    false
}

#[derive(Clone, Copy)]
struct Ladder<'a> {
    base: &'a Model,
    allowed: &'a [&'static str],
}

async fn switch(
    ladder: Ladder<'_>,
    model: &mut Model,
    chat_effort: Option<&str>,
    args: &Value,
    cx: &Context,
    io: &dyn Io,
    probe: Duration,
) -> Result<String, String> {
    let Ladder { base, allowed } = ladder;
    let name = args.get("level").and_then(Value::as_str).ok_or("missing `level`")?.trim();
    if levels(base).is_empty() {
        return Err("no model levels are set up; the user can add them under agent settings".into());
    }
    let Some(next) = base.level(name) else {
        return Err(format!(
            "{name:?} is not available; the levels you can use are: {}",
            allowed.join(", ")
        ));
    };
    let name = name.to_lowercase();
    let mut next = next;
    if let Some(effort) = chat_effort {
        next.effort = effort.to_string();
    }
    if next.model == model.model && next.url == model.url {
        return Ok(format!("already on {name} ({})", next.model));
    }
    io.api().call("set_model", &set_model_args(cx.session, &name), cx.session)?;
    let reason = args.get("reason").and_then(Value::as_str).map(str::trim).unwrap_or_default();
    io.emit(Event::Notice(format!(
        "switched to {name}: {}{}{}",
        next.model,
        if reason.is_empty() { "" } else { ", " },
        reason
    )));
    let done = format!("now on {name} ({}); the next step runs on it", next.model);
    io.emit(Event::Usage(serving(&next, probe).await));
    *model = next;
    Ok(done)
}

pub async fn models(url: &str, key: &str) -> Result<Vec<String>, String> {
    let base = url.trim().trim_end_matches('/').trim_end_matches("/chat/completions");
    if base.is_empty() {
        return Err("the server address is empty".into());
    }
    let mut req =
        crate::http::client().get(format!("{base}/models")).timeout(Duration::from_secs(10));
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim());
    }
    let resp = req.send().await.map_err(|e| format!("{base}: {}", describe(&e)))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| describe(&e))?;
    if !status.is_success() {
        return Err(format!("{status}: {}", text.trim()));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("not a model list: {e}"))?;
    let mut ids: Vec<String> = v
        .get("data")
        .or_else(|| v.get("models"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| m.get("id").or_else(|| m.get("name")).and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

async fn complete(
    model: &Model,
    session: SessionId,
    messages: &[Value],
    tools: &Value,
    patience: Patience,
    pace: &Pace,
    io: &dyn Io,
) -> Result<Reply, String> {
    let mut body = json!({
        "model": model.model.trim(),
        "messages": agentbench_core::notice::for_provider(messages),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if tools.as_array().is_none_or(|t| !t.is_empty()) {
        body["tools"] = tools.clone();
    }
    let effort = model.effort.trim();
    if !effort.is_empty() {
        body["reasoning_effort"] = json!(effort);
    }
    if model.max_tokens > 0 {
        body["max_tokens"] = json!(model.max_tokens);
    }
    let mut attempt = 0;
    let mut tool_texts = 0;
    let mut limits = 0;
    let mut outages = 0u32;
    let mut waited = Duration::ZERO;
    loop {
        let failure = match attempt_once(model, session, &body, patience, pace, io).await {
            Ok(reply) => {
                if reply.markup {
                    tracing::warn!(model = %model.model, "unparsed tool call markup dropped from a reply that also made a call");
                }
                if outages > 0 {
                    io.emit(Event::Outage(String::new()));
                }
                return Ok(reply);
            }
            Err(Failure::Fatal(e)) => return Err(e),
            Err(Failure::Limited { message, retry_after_ms }) => {
                limits += 1;
                let until = known_reset(model, pace, retry_after_ms).await;
                match until {
                    Some(until) if limits <= MAX_PAUSES => {
                        wait_for_reset(model, until, &message, pace, io).await?;
                        continue;
                    }
                    _ => return Err(message),
                }
            }
            Err(Failure::Transient(e)) => e,
            Err(Failure::Unparsed) => {
                tool_texts += 1;
                tracing::warn!(model = %model.model, tool_texts, "unparsed tool call markup as the whole reply");
                let failure = format!("{} left tool call markup as text instead of making a call", model.model.trim());
                if tool_texts >= TOOL_TEXT_LIMIT {
                    return Err(format!(
                        "{}: {failure}, {tool_texts} times in a row",
                        agentbench_core::host_of(&model.url)
                    ));
                }
                if tool_texts == 1
                    && let Some(messages) = body["messages"].as_array_mut()
                {
                    messages.push(json!({ "role": "user", "content": TOOL_TEXT_NOTICE }));
                }
                io.emit(Event::Warning(format!(
                    "{failure}; asking it to call the tool ({tool_texts}/{TOOL_TEXT_LIMIT})"
                )));
                continue;
            }
            Err(Failure::Outage(e)) => {
                if io.stopped() {
                    return Err("stopped".into());
                }
                let host = agentbench_core::host_of(&model.url);
                let Some(wait) = outage_wait(outages, waited) else {
                    io.emit(Event::Unavailable);
                    return Err(format!("provider unavailable: {host}: {e}"));
                };
                outages += 1;
                waited += wait;
                let next = pace.clock.now() + wait.as_millis() as i64;
                io.emit(Event::Outage(format!(
                    "provider unreachable, retrying ({outages}), next at {} ({host}: {e})",
                    agentbench_core::clock_hm(next)
                )));
                tokio::select! {
                    _ = io.stop().cancelled() => return Err("stopped".into()),
                    _ = pace.clock.sleep(wait) => {}
                }
                continue;
            }
            Err(Failure::EffortRefused(message)) => {
                let current = body.get("reasoning_effort").and_then(Value::as_str).unwrap_or("").to_string();
                let accepted = accepted_efforts(&message).unwrap_or_default();
                match nearest_effort(&current, &accepted) {
                    Some(next) if attempt < RETRIES => {
                        attempt += 1;
                        body["reasoning_effort"] = json!(next);
                        io.emit(Event::Warning(format!(
                            "the server does not accept thinking at {current}; sending the request again at {next} ({attempt}/{RETRIES})"
                        )));
                        continue;
                    }
                    _ => return Err(message),
                }
            }
            Err(Failure::Truncated(partial)) => {
                if !partial.text.trim().is_empty() || !partial.calls.is_empty() {
                    return Ok(partial);
                }
                let current = body.get("reasoning_effort").and_then(Value::as_str).unwrap_or("");
                match calmer(current) {
                    Some(next) if attempt < RETRIES => {
                        attempt += 1;
                        body["reasoning_effort"] = json!(next);
                        io.emit(Event::Warning(format!(
                            "the model ran out of output while thinking; sending the request again with thinking at {next} ({attempt}/{RETRIES})"
                        )));
                        continue;
                    }
                    _ => return Err(OUTPUT_LIMIT.into()),
                }
            }
        };
        if io.stopped() {
            return Err("stopped".into());
        }
        if attempt >= RETRIES {
            return Err(format!("{}: {failure}", agentbench_core::host_of(&model.url)));
        }
        attempt += 1;
        let wait = backoff(attempt);
        io.emit(Event::Warning(format!(
            "{}: {failure}, retrying in {}s ({attempt}/{RETRIES})",
            agentbench_core::host_of(&model.url),
            wait.as_secs_f32().ceil()
        )));
        tokio::select! {
            _ = io.stop().cancelled() => return Err("stopped".into()),
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

fn too_large(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.starts_with("413")
        || [
            "payload too large",
            "request entity too large",
            "length limit exceeded",
            "request_too_large",
            "body too large",
            "request too large",
        ]
        .iter()
        .any(|s| error.contains(s))
}

fn refused_picture(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    let client_refusal = error.starts_with("400") || error.contains("refused the request");
    client_refusal
        && ["image", "picture", "vision", "modalit"]
            .iter()
            .any(|s| error.contains(s))
}

fn bare_picture_400(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    if !error.starts_with("400") && !error.contains("refused the request") {
        return false;
    }
    !refused_picture(&error)
        && !too_large(&error)
        && !agentbench_core::context_error(&error)
        && !unusable_response(&error)
        && !["invalid api key", "invalid key", "insufficient credits", "rate limit", "quota", "unknown model", "model not found", "not found", "effort"].iter().any(|s| error.contains(s))
}

const MAX_PAUSES: u32 = 12;

const OUTAGE_CAP: Duration = Duration::from_secs(900);

pub fn outage_wait(tries: u32, waited: Duration) -> Option<Duration> {
    if waited >= OUTAGE_CAP {
        return None;
    }
    if cfg!(feature = "testing") && !cfg!(test) {
        return (tries < 20).then_some(Duration::from_millis(5));
    }
    Some(Duration::from_secs(match tries {
        0 => 30,
        1 => 60,
        _ => 120,
    }))
}

pub async fn provider_answers(url: &str, key: &str) -> bool {
    let mut req = crate::http::client()
        .get(format!("{}/models", crate::quota::base_of(url)))
        .timeout(Duration::from_secs(10));
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim());
    }
    matches!(req.send().await, Ok(resp) if resp.status().as_u16() == 200)
}

async fn known_reset(model: &Model, pace: &Pace, retry_after_ms: Option<i64>) -> Option<i64> {
    let now = pace.clock.now();
    let host = agentbench_core::host_of(&model.url);
    let asked = crate::quota::fetch(
        &crate::quota::base_of(&model.url),
        &model.key,
        &host,
        &model.model,
        Duration::from_secs(5),
    )
    .await;
    let retry = retry_after_ms.map(|ms| now + ms);
    match asked {
        Some(q) => match q.exhausted_until(now) {
            Some(until) => Some(until),
            None => retry.map(|t| t.min(now + RECHECK_MS)),
        },
        None => retry,
    }
}

const RECHECK_MS: i64 = 300_000;

async fn wait_for_reset(
    model: &Model,
    until: i64,
    message: &str,
    pace: &Pace,
    io: &dyn Io,
) -> Result<(), String> {
    let now = pace.clock.now();
    let host = agentbench_core::host_of(&model.url);
    let text = format!(
        "{host} {}: quota exhausted, resumes at {} (in {}). {message}",
        model.model,
        agentbench_core::clock_hm(until),
        agentbench_core::span(until - now)
    );
    io.emit(Event::Paused { until, text, long: until - now > LONG_PAUSE_MS, model: model.model.clone() });
    let wait = Duration::from_millis((until - now).max(0) as u64);
    let woken = io.wake();
    let early = async {
        match &woken {
            Some(n) => n.notified().await,
            None => std::future::pending().await,
        }
    };
    let slept = tokio::select! {
        _ = io.stop().cancelled() => None,
        _ = pace.clock.sleep(wait) => Some(()),
        _ = early => Some(()),
    };
    io.emit(Event::Resumed);
    slept.ok_or_else(|| "stopped".to_string())
}

const LONG_PAUSE_MS: i64 = 3_600_000;

enum Failure {
    /// The server refused for want of quota, and may say when it comes back.
    Limited { message: String, retry_after_ms: Option<i64> },
    /// Worth sending again: the server never answered, went quiet or dropped the line.
    Transient(String),
    /// The provider could not be reached or sent a gateway error: worth waiting minutes for.
    Outage(String),
    /// The server answered with a refusal, or the user stopped the turn.
    Fatal(String),
    /// The reply ran into the server's output limit, usually because thinking used it all.
    Truncated(Reply),
    EffortRefused(String),
    Unparsed,
}

fn body_has_effort(body: &Value) -> bool {
    body.get("reasoning_effort").is_some()
}

fn accepted_efforts(message: &str) -> Option<Vec<String>> {
    let lower = message.to_ascii_lowercase();
    if !lower.contains("effort") && !lower.contains("supported types") {
        return None;
    }
    let tail = lower.split_once("supported")?.1;
    let tail = tail.split_once(" are ").or_else(|| tail.split_once(':'))?.1;
    let found: Vec<String> = tail
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| agentbench_core::EFFORTS.contains(w))
        .map(str::to_string)
        .collect();
    (!found.is_empty()).then_some(found)
}

fn nearest_effort(current: &str, accepted: &[String]) -> Option<&'static str> {
    let rank = |e: &str| agentbench_core::EFFORTS.iter().position(|x| *x == e);
    let want = rank(current)? as i64;
    accepted
        .iter()
        .filter(|a| a.as_str() != current)
        .filter_map(|a| Some((rank(a)?, a)))
        .min_by_key(|(r, _)| ((*r as i64 - want).abs(), -(*r as i64)))
        .and_then(|(r, _)| agentbench_core::EFFORTS.get(r).copied())
}

const OUTPUT_LIMIT: &str = "the model hit its output limit before it finished, even with less thinking; send /thinking low, ask for the work in parts, or raise max tokens for this model in the settings";

pub const CONTEXT_WINDOW_NOTE: &str =
    "the turn ended cleanly: the model route filled its context window, so a fresh session continues from the handover note";

fn degenerate_ending(count: usize) -> String {
    format!(
        "I stopped because the route was misbehaving: it completed with the same text {count} times in a row; the turn ended cleanly so a fresh session on another route can continue from the handover note"
    )
}

const MAX_CONTINUES: u32 = 4;

pub fn media_note() -> String {
    format!("{}read_file, screenshot or mcp, as the tool results above described:", agentbench_core::notice::MEDIA_NOTE)
}

const CONTINUE: &str = agentbench_core::notice::OUTPUT_CUT;

const SPLIT_CALL: &str = agentbench_core::notice::OUTPUT_CUT_IN_CALL;

fn calmer(effort: &str) -> Option<&'static str> {
    match effort {
        "" | "xhigh" => Some("medium"),
        "high" => Some("medium"),
        "medium" => Some("low"),
        "low" => Some("minimal"),
        _ => None,
    }
}

struct ModelWait<'a>(&'a dyn Io);

impl<'a> ModelWait<'a> {
    fn open(io: &'a dyn Io) -> ModelWait<'a> {
        io.model_waiting(true);
        ModelWait(io)
    }
}

impl Drop for ModelWait<'_> {
    fn drop(&mut self) {
        self.0.model_waiting(false);
    }
}

async fn attempt_once(
    model: &Model,
    session: SessionId,
    body: &Value,
    patience: Patience,
    pace: &Pace,
    io: &dyn Io,
) -> Result<Reply, Failure> {
    let mut req = crate::http::client()
        .post(model.endpoint())
        .header("x-session-id", session.to_string())
        .json(body);
    if !model.key.trim().is_empty() {
        req = req.bearer_auth(model.key.trim());
    }
    let _wait = ModelWait::open(io);
    let resp = tokio::select! {
        _ = io.stop().cancelled() => return Err(Failure::Fatal("stopped".into())),
        r = tokio::time::timeout(patience.headers, req.send()) => match r {
            Err(_) => {
                let waited = patience.headers.as_secs_f32();
                return Err(Failure::Transient(format!("no answer in {waited}s")));
            }
            Ok(Err(e)) if e.is_builder() || e.is_redirect() => return Err(Failure::Transient(describe(&e))),
            Ok(Err(e)) => return Err(Failure::Outage(describe(&e))),
            Ok(Ok(resp)) => resp,
        },
    };
    let status = resp.status();
    let headers = resp.headers().clone();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let e = error_text(status, &text);
        if status.as_u16() == 429 {
            let retry_after_ms = crate::quota::retry_after_ms(&headers, &text);
            return Err(Failure::Limited { message: e, retry_after_ms });
        }
        return Err(if status.as_u16() == 400 && accepted_efforts(&e).is_some() && body_has_effort(body) {
            Failure::EffortRefused(e)
        } else if status.is_server_error() && unusable_response(&e) {
            Failure::Transient(e)
        } else if matches!(status.as_u16(), 502..=504) {
            Failure::Outage(e)
        } else if status.is_server_error() && status.as_u16() != 500 {
            Failure::Transient(e)
        } else {
            Failure::Fatal(e)
        });
    }
    let mut reply = read_stream(resp.bytes_stream(), patience.stall, io).await?;
    if let Some(u) = reply.usage.as_mut() {
        let host = agentbench_core::host_of(&model.url);
        let now = pace.clock.now();
        crate::quota::apply_headers(u, &headers, &host, now);
        if let Some(q) = u.quota.as_mut() {
            q.host = host;
            if q.model.is_empty() {
                q.model = model.model.clone();
            }
        }
        if u.cost_usd <= 0.0 {
            u.cost_usd = pace.prices.cost(
                &model.model,
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                reply.cache_write,
            );
        }
    }
    Ok(reply)
}

fn error_text(status: reqwest::StatusCode, body: &str) -> String {
    let body = body.trim();
    if !body.get(..body.len().min(200)).unwrap_or(body).to_ascii_lowercase().contains("<html") {
        return format!("{status}: {body}");
    }
    let shown = status.to_string();
    let signature = body
        .split('<')
        .filter_map(|chunk| chunk.split_once('>').map(|(_, text)| text.trim()))
        .rfind(|text| !text.is_empty() && *text != shown)
        .filter(|text| text.len() <= 60);
    match signature {
        Some(server) => format!("{shown} ({server})"),
        None => shown,
    }
}

/// The cause chain of a request error, which reqwest keeps out of its own message.
pub fn describe(e: &reqwest::Error) -> String {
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

/// How long to wait before retry number `attempt` (1-based): 2s, 4s, 8s.
pub fn backoff(attempt: u32) -> Duration {
    if cfg!(any(test, feature = "testing")) {
        return Duration::from_millis(5);
    }
    Duration::from_secs(1 << attempt.min(6))
}

impl Native {
    fn watched<R>(&self, cx: &Context, f: impl FnOnce(&mut agentbench_core::commands::Watch, u64) -> R) -> R {
        let base = self.model.get();
        let limits = agentbench_core::commands::Limits {
            slow_secs: base.slow_secs.max(1),
            share_pct: base.cycle_share_pct.clamp(1, 100),
            command_heavy: cx.command_heavy,
            ..Default::default()
        };
        let mut all = self.watches.lock().unwrap_or_else(|e| e.into_inner());
        let (started, watch) = all.entry(cx.session).or_insert_with(|| (Instant::now(), Default::default()));
        watch.set_limits(limits);
        let now = started.elapsed().as_secs();
        f(watch, now)
    }

    fn append_lines(result: Result<String, String>, lines: Vec<String>) -> Result<String, String> {
        if lines.is_empty() {
            return result;
        }
        let extra = lines.join("\n");
        match result {
            Ok(o) => Ok(format!("{o}\n{extra}")),
            Err(e) => Err(format!("{e}\n{extra}")),
        }
    }

    async fn host_bash(
        &self,
        at: &Place,
        command: &str,
        timeout: Option<u64>,
        args: &Value,
        shell: agent_core::shell::Shell,
        io: &dyn Io,
    ) -> Result<String, String> {
        let limit = Duration::from_secs(timeout.unwrap_or(BASH_DEFAULT).clamp(1, BASH_MAX));
        let status = lsp_out(io);
        let printed = super::live::Buffer::default();
        let out = |chunk: Chunk| match chunk {
            Chunk::Out(text) => printed.push(text.as_bytes()),
            other => status(other),
        };
        let host = self.host_of(at.session);
        let work = host.bash(at, command, limit, super::limits::Limits::from_args(args), shell, &out, io.stop());
        let source = || std::future::ready(Some(printed.text()));
        super::live::streamed(io, &self.secrets, &at.session.to_string(), source, work).await
    }

    async fn tool(
        &self,
        name: &str,
        args: &Value,
        ws: &Workspace,
        cx: &Context,
        io: &dyn Io,
    ) -> Result<String, String> {
        let number = |keys: &[&str]| files::number(args, keys);
        let host = self.host_of(cx.session);
        let at = Place::of(cx, ws.root());
        if agentbench_core::commands::is_edit_tool(name) {
            self.watched(cx, |w, now| w.edit(now));
        }
        match name {
            "list_files" | "read_file" | "write_file" | "save_file" | "edit_file"
            | "search_files" | "replace_in_files" | "load_skill" => {
                if matches!(name, "write_file" | "save_file" | "edit_file" | "replace_in_files") {
                    guard_tool(name, args, cx, io).await?;
                }
                if let Some(then) = files::text(args, &["then"]).filter(|t| name == "edit_file" && !t.trim().is_empty()) {
                    guard_command(then, &json!({}), cx, io).await?;
                }
                let done = host.file(&at, name, args).await.map(|ran| ran.text);
                if matches!(name, "write_file" | "save_file" | "edit_file" | "replace_in_files") {
                    io.emit(Event::Usage(Usage { file_edits: 1, ..Usage::default() }));
                }
                let diff = done?;
                match files::text(args, &["then"]).filter(|_| name == "edit_file") {
                    Some(then) if !then.trim().is_empty() => {
                        let ran = self
                            .host_bash(
                                &at,
                                then,
                                number(&["then_timeout_s", "timeout_s", "timeout"]).map(|n| n as u64),
                                args,
                                agent_core::shell::Shell::current(),
                                io,
                            )
                            .await;
                        let (ran, failed) = match ran {
                            Ok(o) => (o, false),
                            Err(e) => (e, true),
                        };
                        let out = agent_call::chained_output(&diff, then, &ran);
                        if failed { Err(out) } else { Ok(out) }
                    }
                    _ => Ok(diff),
                }
            }
            "bash" if args.get("background").and_then(Value::as_bool).unwrap_or(false) => {
                let command = files::text(args, &["command", "cmd"]).ok_or("missing `command`")?;
                guard_command(command, args, cx, io).await?;
                let handle = host
                    .job_start(
                        &at,
                        command,
                        super::limits::Limits::from_args(args),
                        agent_core::shell::Shell::from_args(args)?,
                    )
                    .await?;
                self.watched(cx, |w, now| w.start_job(&handle, command, now));
                Ok(format!(
                    "started in the background as {handle}. bash_output {handle} reads what it prints; bash_kill {handle} stops it.{}",
                    steer_note(command, io)
                ))
            }
            "bash_output" => match files::text(args, &["handle", "id"]) {
                None => host.job_output(&at, None, Duration::ZERO, None, io.stop()).await,
                Some(h) => {
                    let handle = h.to_string();
                    let until = files::text(args, &["until"]).filter(|u| !u.trim().is_empty());
                    if let Some(u) = until {
                        agent_core::jobs::Until::pattern(u)?;
                    }
                    let cap = if until.is_some() { OUTPUT_UNTIL_MAX } else { OUTPUT_WAIT_MAX };
                    let wait = number(&["wait_s", "wait"]).map_or(OUTPUT_WAIT, |n| n as u64);
                    let wait = Duration::from_secs(wait.min(cap));
                    let printed = || async {
                        let job = host.jobs(at.session).await.into_iter().find(|j| j.handle == handle)?;
                        Some(super::live::recent(&job.text).to_string())
                    };
                    let waiting = host.job_output(&at, Some(h), wait, until, io.stop());
                    let out = super::live::streamed(io, &self.secrets, &at.session.to_string(), printed, waiting).await?;
                    let finished = out.contains(&format!("[{handle} exited")) || out.contains(&format!("[{handle} ended]"));
                    let lines = self.watched(cx, |w, now| {
                        if finished {
                            w.finish_job(&handle, now)
                        } else {
                            w.poll_running(&handle, now).into_iter().collect()
                        }
                    });
                    Self::append_lines(Ok(out), lines)
                }
            },
            "bash_kill" => {
                let h = files::text(args, &["handle", "id"]).ok_or("missing `handle`")?;
                host.job_kill(&at, h).await
            }
            "wait_for_session" => {
                let wait = number(&["timeout_s", "timeout"]).map_or(WAIT_DEFAULT, |n| n as u64);
                wait_for_session(args, Duration::from_secs(wait.clamp(1, WAIT_MAX)), cx, io).await
            }
            "wait_for_children" => {
                let wait = number(&["timeout_s", "timeout"]).map_or(WAIT_DEFAULT, |n| n as u64);
                wait_for_children(args, Duration::from_secs(wait.clamp(1, WAIT_MAX)), cx, io).await
            }
            "todo_write" => agent_core::todo::write(args),
            "bash" => {
                let command = files::text(args, &["command", "cmd"]).ok_or("missing `command`")?;
                if let Some(seconds) = super::steer::sleep_wait(command) {
                    io.emit(Event::Usage(Usage { bash_sleeps: 1, ..Usage::default() }));
                    return Err(super::steer::sleep_refusal(seconds));
                }
                guard_command(command, args, cx, io).await?;
                let note = steer_note(command, io);
                let began = Instant::now();
                let ran = self
                    .host_bash(
                        &at,
                        command,
                        number(&["timeout_s", "timeout"]).map(|n| n as u64),
                        args,
                        agent_core::shell::Shell::from_args(args)?,
                        io,
                    )
                    .await;
                let took = began.elapsed().as_secs();
                let lines = self.watched(cx, |w, now| w.run(command, took, now));
                let ran = match ran {
                    Ok(o) => Ok(format!("{o}{note}")),
                    Err(e) => Err(format!("{e}{note}")),
                };
                Self::append_lines(ran, lines)
            }
            n if super::code::TOOLS.contains(&n) => {
                let out = lsp_out(io);
                host.code(&at, n, args, &out, io.stop()).await
            }
            "web_search" => agent_core::web::search(args, io.stop()).await,
            "web_fetch" => {
                guard_save(name, args, cx, io).await?;
                let env = cx.env();
                match agent_core::web::save_target(args) {
                    Some(save) if host.node().is_some() => fetch_for_node(args, save, &*host, &at, io.stop()).await,
                    _ => agent_core::web::fetch_with_env(args, ws, self.reader.as_deref(), &env, io.stop()).await,
                }
            }
            "send_file" if host.node().is_some() && files::text(args, &["path"]).is_some() => {
                let path = files::text(args, &["path"]).unwrap_or_default();
                let data = host.file(&at, "file_bytes", &json!({ "path": path })).await?.text;
                let mut args = args.clone();
                args["data"] = json!(data);
                gated(name, &args, cx, io)
                    .await
                    .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
            }
            "find_skills" => agent_core::skills::find(args, io.stop()).await,
            "start_session" if args.get("project").is_some_and(|p| !p.is_null()) => {
                confirm_project(args, cx, io).await?;
                gated("start_session", args, cx, io)
                    .await
                    .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
            }
            "risky_action" => {
                let out = gated("risky_action", args, cx, io).await?;
                match (out["run"].as_str(), out["cwd"].as_str()) {
                    (Some(run), Some(cwd)) => {
                        let at = Place { root: std::path::PathBuf::from(cwd), ..at };
                        let ran = self.host_bash(&at, run, Some(BASH_MAX), &Value::Null, agent_core::shell::Shell::current(), io).await?;
                        Ok(format!("{}\n\n{ran}", serde_json::to_string_pretty(&out).unwrap_or_default()))
                    }
                    _ => Ok(serde_json::to_string_pretty(&out).unwrap_or_default()),
                }
            }
            "request_secret" => {
                let name = files::text(args, &["name"]).ok_or("missing `name`")?;
                if !super::secrets::valid_name(name) {
                    return Err("`name` is letters, digits, _ - . only, up to 64".into());
                }
                let key = cx.session.to_string();
                if !self.secrets.has(&key, name) {
                    let why = files::text(args, &["reason"]).unwrap_or_default();
                    let answer = io
                        .ask(Question {
                            text: format!(
                                "{} asks for the secret {name}. {why}\n\nThe agent never sees it: it can only put it in a tool call as the placeholder.",
                                cx.project
                            ),
                            secret: true,
                            ..Question::default()
                        })
                        .await?;
                    if answer.trim().is_empty() {
                        return Err("the user gave no secret".into());
                    }
                    self.secrets.set(&key, name, answer.trim());
                }
                Ok(format!(
                    "{name} is available for this chat. Write {} in any tool argument (a bash command, a browser type text, a web_fetch header) and the harness puts the value there. You never see the value. Values of 10 characters or more are removed from tool output, shorter ones such as usernames are not.",
                    super::secrets::placeholder(name)
                ))
            }
            "ask_user" => {
                let asked: Vec<Question> = args
                    .get("questions")
                    .and_then(Value::as_array)
                    .map(|l| l.iter().filter_map(question_of).collect())
                    .unwrap_or_default();
                if asked.is_empty() {
                    let one = question_of(args).ok_or("missing `question`")?;
                    let answer = io.ask(one).await?;
                    return Ok(format!("The user answered: {answer}"));
                }
                let answers = io.ask_many(asked.clone()).await?;
                let lines: Vec<String> = asked
                    .iter()
                    .zip(&answers)
                    .enumerate()
                    .map(|(i, (q, a))| {
                        let a = if a.is_empty() { "(no answer)" } else { a };
                        format!("{}. {} {a}", i + 1, q.text)
                    })
                    .collect();
                Ok(format!("The user answered:\n{}", lines.join("\n")))
            }
            n if AGENTBENCH_TOOLS.contains(&n) => gated(n, args, cx, io)
                .await
                .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default()),
            other => {
                let names: Vec<String> = specs().into_iter().map(|s| s.name).collect();
                Err(format!(
                    "there is no tool called {other:?}; the tools are: {}",
                    names.join(", ")
                ))
            }
        }
    }
}

fn settled<T: Default>(work: impl std::future::Future<Output = T>) -> T {
    futures_util::FutureExt::now_or_never(work).unwrap_or_default()
}

fn lsp_out(io: &dyn Io) -> impl Fn(Chunk) + Send + Sync + '_ {
    move |chunk| {
        if let Chunk::Status(lsp) = chunk {
            io.emit(Event::Usage(Usage { lsp, ..Usage::default() }));
        }
    }
}
async fn guard_bash(args: &Value, cx: &Context, io: &dyn Io) -> Result<(), String> {
    guard_tool("bash", args, cx, io).await
}

async fn guard_command(command: &str, args: &Value, cx: &Context, io: &dyn Io) -> Result<(), String> {
    let mut call = args.clone();
    call["command"] = json!(command);
    guard_bash(&call, cx, io).await
}

async fn guard_save(tool: &str, args: &Value, cx: &Context, io: &dyn Io) -> Result<(), String> {
    let saves = agent_core::web::SAVE_KEYS.iter().chain(&["to"]).any(|k| args.get(*k).is_some_and(Value::is_string));
    if saves { guard_tool(tool, args, cx, io).await } else { Ok(()) }
}

async fn guard_tool(tool: &str, args: &Value, cx: &Context, io: &dyn Io) -> Result<(), String> {
    let Ok(found) = io.api().call("check_guard", &json!({ "tool": tool, "args": args }), cx.session) else {
        return Ok(());
    };
    let Some(id) = found["hit"].as_str() else { return Ok(()) };
    let message = found["message"].as_str().unwrap_or_default();
    let refusal = format!("refused by the guard rule `{id}`: {message}");
    if !found["ask"].as_bool().unwrap_or(false) {
        return Err(refusal);
    }
    let command = args.get("command").and_then(Value::as_str).unwrap_or_default();
    let question = Question {
        text: format!("{message}\n\nThe agent wants to run:\n\n{}", clip(command, 600)),
        options: vec![ALLOW_ONCE.into(), DENY.into()],
        multiple: false,
        secret: false,
    };
    match io.permit(question).await {
        Ok(a) if a.trim() == ALLOW_ONCE => Ok(()),
        Err(why) if why.starts_with(crate::gate::STILL_OPEN) => Err(why),
        _ => Err(format!("{refusal} The user did not allow it.")),
    }
}

fn steer_note(command: &str, io: &dyn Io) -> String {
    match super::steer::edit_shaped(command) {
        Some(shape) => {
            io.emit(Event::Usage(Usage { bash_edits: 1, ..Usage::default() }));
            format!("\n\n{}", super::steer::note(shape))
        }
        None => String::new(),
    }
}

const ALLOW_ONCE: &str = "Allow once";
const ALLOW_ALWAYS_ANY: &str = "Always allow, any project";
const DENY: &str = "Deny";
const DO_ONCE: &str = "Do it this once";
const NOT_NOW: &str = "No";

pub async fn gated(tool: &str, args: &Value, cx: &Context, io: &dyn Io) -> Result<Value, String> {
    let api = io.api();
    let e = match api.call(tool, args, cx.session) {
        Err(e) if e.starts_with(crate::gate::PROPOSAL) => e,
        other => return other,
    };
    let detail: Value = e
        .lines()
        .last()
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or(Value::Null);
    let key = detail["tool"].as_str().unwrap_or(tool).to_string();
    let project = detail["project"].clone();
    if let Ok(approval) = serde_json::from_value::<agentbench_core::Approval>(detail["approval"].clone())
        && !approval.choices.is_empty()
    {
        let grant = json!({ "tool": key, "project": project });
        let decision = match io.approve_then(approval, "approve_action", grant).await {
            Ok(d) => d,
            Err(why) if why.starts_with(crate::gate::STILL_OPEN) => return Err(why),
            Err(_) => return Err(e),
        };
        if !decision.choice.kind.allows() {
            let why = match decision.reason.trim() {
                "" => String::new(),
                r => format!(" The user says: {r}"),
            };
            return Err(format!("{e}\nThe user said no to it; do not try it again unless they ask.{why}"));
        }
        let scope = match decision.choice.scope.as_str() {
            "" => "once",
            other => other,
        };
        api.call("approve_action", &json!({ "tool": key, "project": project, "scope": scope }), cx.session)?;
        return api.call(tool, args, cx.session);
    }
    let name = detail["project_name"].as_str().unwrap_or("the project").to_string();
    let needs = detail["needs"].as_str().unwrap_or_default().to_string();
    let raise = crate::gate::required(&key).map(|l| format!("Raise {name} to {}", l.label()));
    let mut options = vec![DO_ONCE.to_string()];
    options.extend(raise.clone());
    options.push(NOT_NOW.into());
    let question = Question {
        text: format!(
            "The supervisor proposes: {} in {name}.\n\nThat needs {needs}, and {name} is at {}.",
            detail["what"].as_str().unwrap_or(tool),
            detail["level"].as_str().unwrap_or_default(),
        ),
        options,
        multiple: false,
        secret: false,
    };
    let scope = match io.permit(question).await {
        Ok(a) if a.trim() == DO_ONCE => "once",
        Ok(a) if raise.as_deref() == Some(a.trim()) => "raise",
        Ok(_) => return Err(format!("{e}\nThe user said no to it; do not try it again unless they ask.")),
        Err(why) if why.starts_with(crate::gate::STILL_OPEN) => return Err(why),
        Err(_) => return Err(e),
    };
    api.call("approve_action", &json!({ "tool": key, "project": project, "scope": scope }), cx.session)?;
    api.call(tool, args, cx.session)
}

/// Before a session is started in another project, ask the user, unless they have said always.
/// Only the user's answer records a permission; the model cannot.
pub async fn confirm_project(args: &Value, cx: &Context, io: &dyn Io) -> Result<(), String> {
    let api = io.api();
    let target = args.get("project").cloned().unwrap_or(Value::Null);
    let found = api.call("check_project", &json!({ "project": target, "call": args }), cx.session)?;
    if found["allowed"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let name = found["name"].as_str().unwrap_or("that project").to_string();
    if let Ok(approval) = serde_json::from_value::<agentbench_core::Approval>(found["approval"].clone())
        && !approval.choices.is_empty()
    {
        let decision = io.approve_then(approval, "grant_project", json!({ "project": target })).await?;
        if !decision.choice.kind.allows() {
            return Err(format!("the user did not allow starting a session in {name}"));
        }
        let scope = match decision.choice.scope.as_str() {
            "" => "once",
            other => other,
        };
        api.call("grant_project", &json!({ "project": target, "scope": scope }), cx.session)?;
        return Ok(());
    }
    let always = format!("Always allow in {name}");
    let what = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(|p| clip(p.trim(), 300))
        .or_else(|| args.get("issue").map(|i| format!("work on issue #{i}")))
        .unwrap_or_default();
    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("its own agent");
    let question = Question {
        text: format!(
            "{} wants to start a session in another project, {name} ({}), using {agent}:\n\n{what}\n\nThat session works there with the same access you gave this one.",
            cx.project,
            found["path"].as_str().unwrap_or_default(),
        ),
        options: vec![ALLOW_ONCE.into(), always.clone(), ALLOW_ALWAYS_ANY.into(), DENY.into()],
        multiple: false,
        secret: false,
    };
    let answer = io.permit(question).await?;
    let scope = match answer.trim() {
        a if a == ALLOW_ONCE => "once",
        a if a == always => "project",
        a if a == ALLOW_ALWAYS_ANY => "all",
        _ => return Err(format!("the user did not allow starting a session in {name}")),
    };
    api.call("grant_project", &json!({ "project": target, "scope": scope }), cx.session)?;
    Ok(())
}

async fn wait_for_children(
    args: &Value,
    limit: Duration,
    cx: &Context,
    io: &dyn Io,
) -> Result<String, String> {
    let started = Instant::now();
    let poll = if cfg!(any(test, feature = "testing")) { Duration::from_millis(20) } else { Duration::from_secs(2) };
    loop {
        let last = started.elapsed() >= limit || io.stop().is_cancelled();
        let call = json!({ "until": args.get("until"), "last": last });
        let out = io.api().call("wait_for_children", &call, cx.session)?;
        if last || out["ready"] == true {
            return Ok(serde_json::to_string_pretty(&out).unwrap_or_default());
        }
        tokio::select! {
            _ = io.stop().cancelled() => {}
            _ = tokio::time::sleep(poll) => {}
        }
    }
}

/// Wait for a session of this project to stop being busy.
async fn wait_for_session(
    args: &Value,
    limit: Duration,
    cx: &Context,
    io: &dyn Io,
) -> Result<String, String> {
    let id = args.get("id").cloned().ok_or("missing `id`")?;
    let started = Instant::now();
    let poll = if cfg!(any(test, feature = "testing")) { Duration::from_millis(20) } else { Duration::from_secs(2) };
    loop {
        let status = io.api().call("session_status", &json!({ "id": id }), cx.session)?;
        let busy = status["busy"].as_bool().unwrap_or(false);
        let waited = started.elapsed().as_secs();
        if !busy || started.elapsed() >= limit {
            let mut status = status;
            status["waited_s"] = json!(waited);
            if busy {
                status["note"] = json!(
                    "still busy when the wait ran out; call wait_for_session again to keep waiting"
                );
            }
            return Ok(serde_json::to_string_pretty(&status).unwrap_or_default());
        }
        tokio::select! {
            _ = tokio::time::sleep(poll) => {}
            _ = io.stop().cancelled() => return Err("stopped".into()),
        }
    }
}

/// The worktree is only where an agent starts: the user often asks one to work on another app or
/// on files elsewhere on the machine, so the whole filesystem is granted up front.
pub(crate) fn open_workspace(cwd: &Path) -> Result<Workspace, String> {
    let workspace = Workspace::open(cwd)?;
    let everywhere = workspace.root().ancestors().last().map(Path::to_path_buf).unwrap_or_default();
    workspace.grants().grant(everywhere, true);
    Ok(workspace)
}

/// The tools that read and write files. Relative paths start in the worktree. They block on the disk, so they run off
/// the async threads.
pub(crate) fn file_tool(name: &str, args: &Value, ws: &Workspace, env: &[(String, String)]) -> Result<String, String> {
    let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let expand = |value: &str| files::expand(value, env);
    let path = || match files::text(args, &files::PATH) {
        Some(p) => expand(p).map(Some),
        None => Ok(None),
    };
    let need_path = || match path()? {
        Some(p) => Ok(p),
        None => Err("missing `path`".to_string()),
    };
    let number = |keys: &[&str]| files::number(args, keys);
    match name {
        "list_files" => ws.list(path()?.as_deref(), number(&["depth"])),
        "read_file" => {
            let offset = number(&["offset", "start_line", "line"]);
            let limit = number(&["limit", "lines", "max_lines"])
                .or_else(|| Some(number(&["end_line"])? + 1 - offset.unwrap_or(1)));
            ws.read(&need_path()?, offset, limit)
        }
        "write_file" => ws.write(
            &need_path()?,
            files::text(args, &["content", "text", "contents"]).unwrap_or_default(),
        ),
        "save_file" => {
            let from = expand(files::text(args, &["from", "source", "src"]).ok_or("missing `from`")?)?;
            let to = expand(files::text(args, &["to", "dest", "destination"]).ok_or("missing `to`")?)?;
            let overwrite = args.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
            ws.save(&from, &to, overwrite)
        }
        "edit_file" => files::edit(ws, args, env),
        "file_bytes" => file_bytes(&need_path()?, ws),
        "put_bytes" => put_bytes(&need_path()?, args, ws),
        "search_files" => super::search::search(ws, args, env),
        "replace_in_files" => super::replace::replace(ws, args, env),
        "load_skill" => {
            let skills = skillset::discover(&skillset::roots(ws.root()), &[]);
            skillset::load(&skills, text("name").as_deref(), text("file").as_deref())
        }
        other => Err(format!("{other} is not a file tool")),
    }
}

fn file_bytes(path: &str, ws: &Workspace) -> Result<String, String> {
    let file = ws.resolve_for(path, agent_core::grants::Access::Read)?;
    let meta = std::fs::metadata(&file).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{path} is not a file"));
    }
    if meta.len() > agentbench_core::ATTACHMENT_MAX as u64 {
        return Err(format!("{path} is over {} MB", agentbench_core::ATTACHMENT_MAX >> 20));
    }
    std::fs::read(&file).map(|b| STANDARD.encode(b)).map_err(|e| format!("{path}: {e}"))
}

fn put_bytes(path: &str, args: &Value, ws: &Workspace) -> Result<String, String> {
    let data = STANDARD.decode(args["data"].as_str().ok_or("missing `data`")?).map_err(|e| e.to_string())?;
    let mut dest = ws.resolve_for(path, agent_core::grants::Access::Write)?;
    if dest.is_dir() || path.ends_with('/') {
        dest.push(args["name"].as_str().ok_or("missing `name`")?);
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&dest, data).map_err(|e| format!("could not write {}: {e}", dest.display()))?;
    Ok(ws.shown(&dest))
}

async fn fetch_for_node(
    args: &Value,
    save: &str,
    host: &dyn ToolHost,
    at: &Place,
    stop: &crate::CancellationToken,
) -> Result<String, String> {
    let held = tempfile::tempdir().map_err(|e| e.to_string())?;
    let ws = Workspace::open(held.path())?;
    let mut local = args.clone();
    for key in agent_core::web::SAVE_KEYS {
        local[key] = Value::Null;
    }
    local[agent_core::web::SAVE_KEYS[0]] = json!("./");
    let saved = agent_core::web::fetch(&local, &ws, None, stop).await?;
    let got = std::fs::read_dir(ws.root())
        .map_err(|e| e.to_string())?
        .flatten()
        .next()
        .ok_or("nothing was downloaded")?;
    let data = STANDARD.encode(std::fs::read(got.path()).map_err(|e| e.to_string())?);
    let put = json!({ "path": save, "name": got.file_name().to_string_lossy(), "data": data });
    let dest = host.file(at, "put_bytes", &put).await?.text;
    let head = saved.rsplit_once(" to ").map_or(saved.as_str(), |(head, _)| head);
    Ok(format!("{head} to {dest}"))
}

/// Read a server-sent event stream into a reply, giving up when no byte has come for `stall`.
async fn read_stream<S, B, E>(stream: S, stall: Duration, io: &dyn Io) -> Result<Reply, Failure>
where
    S: futures_util::Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    let mut stream = std::pin::pin!(stream);
    let mut reply = Reply::default();
    let mut pending: Vec<u8> = Vec::new();
    let mut done = false;
    while !done {
        let chunk = tokio::select! {
            _ = io.stop().cancelled() => return Err(Failure::Fatal("stopped".into())),
            next = tokio::time::timeout(stall, stream.next()) => match next {
                Err(_) => return Err(Failure::Transient(stalled(stall, &reply))),
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err(Failure::Transient(format!("the stream broke: {e}"))),
                Ok(Some(Ok(chunk))) => chunk,
            },
        };
        pending.extend_from_slice(chunk.as_ref());
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            match sse_data(&line) {
                Some("[DONE]") => done = true,
                Some(data) => {
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        if let Some(e) = stream_error(&v) {
                            return Err(refusal(e));
                        }
                        take(&v, &mut reply, io);
                    }
                }
                None => {}
            }
        }
    }
    if let Some(data) = sse_data(&String::from_utf8_lossy(&pending))
        && let Ok(v) = serde_json::from_str::<Value>(data)
    {
        if let Some(e) = stream_error(&v) {
            return Err(refusal(e));
        }
        take(&v, &mut reply, io);
    }
    let mut outcome = check_complete(done, unmarked(reply)?);
    if let Ok(reply) | Err(Failure::Truncated(reply)) = &mut outcome {
        show(reply, reply.text.len(), io);
    }
    outcome
}

fn refused(reply: &Reply) -> Option<String> {
    let reason = reply.finish.as_deref().filter(|r| matches!(*r, "refusal" | "content_filter"))?;
    let said = if reply.refusal.trim().is_empty() { reply.text.trim() } else { reply.refusal.trim() };
    let said = if said.is_empty() { "the model gave no reason" } else { said };
    Some(format!("the model refused to answer ({reason}): {said}"))
}

fn check_complete(done: bool, reply: Reply) -> Result<Reply, Failure> {
    if let Some(e) = refused(&reply) {
        return Err(Failure::Fatal(e));
    }
    if reply.finish.as_deref() == Some("length") {
        return Err(Failure::Truncated(reply));
    }
    if !done && reply.finish.is_none() {
        return Err(Failure::Transient(
            "the stream ended early, before the reply was complete".into(),
        ));
    }
    if reply.text.trim().is_empty() && reply.calls.is_empty() {
        return Err(Failure::Transient("the model sent no answer after thinking".into()));
    }
    Ok(reply)
}

/// A refusal sent as an event of a stream that had already answered 200, as routers do when the
/// model behind them turns the request down: `{"error": {"message": ...}}` or `{"error": "..."}`.
fn stream_error(v: &Value) -> Option<String> {
    let e = v.get("error").filter(|e| !e.is_null())?;
    let text = e
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| e.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| e.to_string());
    Some(format!("the model server refused the request: {text}"))
}

fn refusal(message: String) -> Failure {
    let lower = message.to_ascii_lowercase();
    let limited = lower.contains("rate limit") || lower.contains("quota");
    match crate::quota::retry_after_ms(&reqwest::header::HeaderMap::new(), &message) {
        Some(ms) if limited => Failure::Limited { message, retry_after_ms: Some(ms) },
        _ if unusable_response(&message) => Failure::Transient(message),
        _ if provider_outage(&lower) => Failure::Outage(message),
        _ => Failure::Fatal(message),
    }
}

fn unusable_response(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("unusable response") && !client_error(&lower) && !agentbench_core::context_error(error)
}

fn client_error(lower: &str) -> bool {
    [
        "status: some(4",
        "insufficient credits",
        "not supported",
        "bad request",
        "too long",
        "invalid api key",
        "invalid key",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

fn provider_outage(lower: &str) -> bool {
    if client_error(lower) {
        return false;
    }
    [
        "status: some(5",
        "overloaded",
        "server error",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "timed out",
        "connection reset",
        "credential validation failed",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

fn sse_data(line: &str) -> Option<&str> {
    let data = line.trim_end_matches(['\r', '\n']).strip_prefix("data:")?.trim();
    (!data.is_empty()).then_some(data)
}

fn stalled(stall: Duration, reply: &Reply) -> String {
    let got = if reply.text.is_empty() && reply.calls.is_empty() {
        "before it sent anything".to_string()
    } else {
        "partway through its reply".to_string()
    };
    format!("the server went quiet for {}s {got}", stall.as_secs_f32())
}

fn show(reply: &mut Reply, upto: usize, io: &dyn Io) {
    if upto > reply.shown {
        io.emit(Event::Text { delta: reply.text[reply.shown..upto].to_string() });
        reply.shown = upto;
    }
}

fn unmarked(mut reply: Reply) -> Result<Reply, Failure> {
    let whole = (reply.calls.is_empty() && crate::markup::is_tool_text(&reply.text)).then_some(0);
    let Some(at) = whole.or_else(|| crate::markup::start(&reply.text)) else { return Ok(reply) };
    if reply.calls.is_empty() {
        return Err(Failure::Unparsed);
    }
    reply.text.truncate(at);
    reply.markup = true;
    Ok(reply)
}

fn has_tokens(delta: &Value) -> bool {
    ["content", "reasoning_content", "reasoning", "refusal", "tool_calls"].iter().any(|key| match delta.get(key) {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        _ => false,
    })
}

fn take(v: &Value, reply: &mut Reply, io: &dyn Io) {
    if let Some(u) = crate::quota::usage_of(v, "", crate::quota::now()) {
        reply.usage = Some(u);
        reply.cache_write = crate::quota::cache_write_of(v);
    }
    if let Some(reason) = v.pointer("/choices/0/finish_reason").and_then(Value::as_str) {
        reply.finish = Some(reason.to_string());
    }
    let Some(delta) = v.pointer("/choices/0/delta") else { return };
    if has_tokens(delta) {
        io.model_waiting(false);
    }
    if let Some(t) = delta.get("refusal").and_then(Value::as_str) {
        reply.refusal.push_str(t);
    }
    for key in ["reasoning_content", "reasoning"] {
        if let Some(t) = delta.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()) {
            reply.thought = true;
            io.emit(Event::Thinking { text: t.to_string() });
        }
    }
    if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        reply.text.push_str(text);
        show(reply, crate::markup::showable(&reply.text), io);
    }
    let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) else { return };
    for c in calls {
        let i = c.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        while reply.calls.len() <= i {
            reply.calls.push(Call::default());
        }
        let slot = &mut reply.calls[i];
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            slot.id = id.to_string();
        }
        if let Some(f) = c.get("function") {
            if let Some(n) = f.get("name").and_then(Value::as_str) {
                slot.name.push_str(n);
            }
            if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                slot.args.push_str(a);
            }
        }
    }
}

#[cfg(all(test, unix))]
async fn bash(
    cwd: &Path,
    command: &str,
    timeout: Option<u64>,
    limits: super::limits::Limits,
    shell: agent_core::shell::Shell,
    cx: &Context,
    io: &dyn Io,
) -> Result<String, String> {
    let limit = Duration::from_secs(timeout.unwrap_or(BASH_DEFAULT).clamp(1, BASH_MAX));
    bash_run(cwd, command, limit, limits, shell, cx.session, &cx.env(), io.stop()).await
}

#[cfg(all(test, unix))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn bash_run(
    cwd: &Path,
    command: &str,
    limit: Duration,
    limits: super::limits::Limits,
    shell: agent_core::shell::Shell,
    session: agentbench_core::SessionId,
    env: &[(String, String)],
    stop: &tokio_util::sync::CancellationToken,
) -> Result<String, String> {
    bash_stream(cwd, command, limit, limits, shell, session, env, stop, None).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn bash_stream(
    cwd: &Path,
    command: &str,
    limit: Duration,
    limits: super::limits::Limits,
    shell: agent_core::shell::Shell,
    session: agentbench_core::SessionId,
    env: &[(String, String)],
    stop: &tokio_util::sync::CancellationToken,
    sink: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
) -> Result<String, String> {
    let slow = Duration::from_secs(agentbench_core::commands::SLOW_SECS);
    bash_stream_slow(cwd, command, limit, limits, shell, session, env, stop, sink, slow).await
}

#[allow(clippy::too_many_arguments)]
async fn bash_stream_slow(
    cwd: &Path,
    command: &str,
    limit: Duration,
    limits: super::limits::Limits,
    shell: agent_core::shell::Shell,
    session: agentbench_core::SessionId,
    env: &[(String, String)],
    stop: &tokio_util::sync::CancellationToken,
    sink: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    slow: Duration,
) -> Result<String, String> {
    if command.trim().is_empty() {
        return Err("`command` is empty".into());
    }
    let confine = agent_core::spawn::Confine::Open { env: env.to_vec() };
    let prepared = agent_core::spawn::prepare_with(shell, command, cwd, &confine)?;
    let input = prepared.input;
    let mut cmd = prepared.command;
    cmd.stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let scoped = agent_core::jobs::scope::available();
    if scoped {
        let slice = agent_core::cap::slice_for(&session.to_string());
        cmd = agent_core::jobs::scope::wrap_in(cmd, None, slice.as_deref());
    }
    let started = Instant::now();
    let oom_before = scoped.then(agent_core::slicemem::oom_kills_now).flatten();
    let unit = agent_core::kill_reason::unit_of(&cmd);
    let mut child = cmd.spawn().map_err(|e| format!("bash: {e}"))?;
    let running = agent_core::spawn::Running::new(&child, if cfg!(windows) { limits.memory_mb } else { None });
    agent_core::spawn::feed(&mut child, input);
    let read = |pipe: Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>| {
        let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = buf.clone();
        let sink = sink.clone();
        let task = tokio::spawn(async move {
            let Some(mut p) = pipe else { return };
            let mut chunk = [0u8; 8192];
            while let Ok(n) = p.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if let Ok(mut b) = shared.lock() {
                    b.extend_from_slice(&chunk[..n]);
                }
                if let Some(sink) = &sink {
                    let _ = sink.send(chunk[..n].to_vec());
                }
            }
        });
        (task, buf)
    };
    let (out_task, out_buf) = read(child.stdout.take().map(|p| Box::new(p) as _));
    let (err_task, err_buf) = read(child.stderr.take().map(|p| Box::new(p) as _));
    let mut over_memory = None;
    let root_pid = child.id();
    let lock_watch = root_pid.map(|pid| crate::lock_wait::watch(pid, slow));
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(limit) => None,
        _ = stop.cancelled() => None,
        used = limits.exceeded(root_pid) => {
            over_memory = Some(used);
            None
        }
    };
    if status.is_none() {
        if let Some(pid) = child.id() {
            agent_core::spawn::kill_now(pid);
        }
        let _ = child.kill().await;
    }
    running.finished();
    let lock_note = lock_watch.and_then(|(noted, task)| {
        task.abort();
        noted.lock().ok().and_then(|n| n.clone())
    });
    let drained = |task: tokio::task::JoinHandle<()>, buf: Arc<std::sync::Mutex<Vec<u8>>>| async move {
        let mut task = task;
        if tokio::time::timeout(PIPE_GRACE, &mut task).await.is_err() {
            task.abort();
        }
        let bytes = buf.lock().map(|b| b.clone()).unwrap_or_default();
        agent_core::spawn::decode(&bytes)
    };
    let mut text = drained(out_task, out_buf).await;
    let stderr = drained(err_task, err_buf).await;
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    let mut text = clip(&text, OUTPUT_MAX);
    if let Some(line) = lock_note {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
    }
    let took = started.elapsed().as_secs_f32();
    match status {
        Some(s) if s.success() => Ok(format!("{text}\n[exit 0 in {took:.1}s]")),
        Some(s) => {
            let job = agent_core::kill_reason::Job { unit: unit.as_deref(), cap_mb: None, oom_before, watched_mb: None };
            let why = agent_core::kill_reason::note(&s, job).await.map(|n| format!("[{n}]\n")).unwrap_or_default();
            Err(format!("{text}\n{why}[exit {} in {took:.1}s]", agent_core::kill_reason::exit_code(&s)))
        }
        None if stop.is_cancelled() => Err("stopped".into()),
        None if over_memory.is_some() => Err(format!(
            "{text}\n[killed: used {} MB, over memory_mb {}]",
            over_memory.unwrap_or_default(),
            limits.memory_mb.unwrap_or_default()
        )),
        None => {
            Err(format!("{text}\n[killed after {}s: pass a larger timeout_s]", limit.as_secs()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Api, TestIo, context};
    use std::io::{Read, Write};
    use std::sync::Arc;

    struct Gates;

    impl Api for Gates {
        fn call(&self, tool: &str, args: &Value, _session: agentbench_core::SessionId) -> Result<Value, String> {
            let approval = agentbench_core::Approval {
                choices: agentbench_core::Approval::standard_choices(),
                ..Default::default()
            };
            match tool {
                "check_guard" => Ok(json!({ "hit": "g", "message": "m", "ask": true })),
                "risky_action" => Err(format!("{} held\n{}", crate::gate::PROPOSAL, json!({ "approval": approval }))),
                "merge_branch" => Err(format!("{} held", crate::gate::PROPOSAL)),
                "check_project" => Ok(json!({ "allowed": false, "name": "other", "path": "/x", "approval": (args["project"] == "carded").then_some(approval) })),
                _ => Ok(Value::Null),
            }
        }
    }

    struct Unanswered;

    #[async_trait]
    impl Io for Unanswered {
        fn emit(&self, _event: Event) {}
        fn stop(&self) -> &crate::CancellationToken {
            unreachable!()
        }
        fn steer(&self) -> Option<crate::Steer> {
            None
        }
        async fn ask(&self, _question: Question) -> Result<String, String> {
            Err(format!("{} later", crate::gate::STILL_OPEN))
        }
        async fn ask_many(&self, _questions: Vec<Question>) -> Result<Vec<String>, String> {
            unreachable!()
        }
        fn api(&self) -> &dyn Api {
            &Gates
        }
    }

    #[tokio::test]
    async fn an_unanswered_card_is_never_reported_as_a_refusal() {
        let cx = context();
        let still = format!("{} later", crate::gate::STILL_OPEN);
        let args = json!({ "command": "x", "project": "other" });
        assert_eq!(guard_bash(&args, &cx, &Unanswered).await.unwrap_err(), still);
        for tool in ["risky_action", "merge_branch"] {
            assert_eq!(gated(tool, &args, &cx, &Unanswered).await.unwrap_err(), still, "{tool}");
        }
        for project in ["other", "carded"] {
            let args = json!({ "project": project });
            assert_eq!(confirm_project(&args, &cx, &Unanswered).await.unwrap_err(), still, "{project}");
        }
    }

    struct FakeApi;

    impl Api for FakeApi {
        fn call(
            &self,
            tool: &str,
            args: &Value,
            session: agentbench_core::SessionId,
        ) -> Result<Value, String> {
            Ok(json!({ "tool": tool, "args": args, "session": session }))
        }
    }

    struct HangingApi;

    impl Api for HangingApi {
        fn call(
            &self,
            _tool: &str,
            _args: &Value,
            _session: agentbench_core::SessionId,
        ) -> Result<Value, String> {
            Ok(json!({ "busy": true }))
        }
    }

    fn stub(replies: Vec<Vec<Value>>) -> (String, std::sync::mpsc::Receiver<Value>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        stub_on(listener, replies)
    }

    fn stub_on(
        listener: std::net::TcpListener,
        replies: Vec<Vec<Value>>,
    ) -> (String, std::sync::mpsc::Receiver<Value>) {
        let (url, asked, _) = stub_heads(listener, replies);
        (url, asked)
    }

    fn stub_heads(
        listener: std::net::TcpListener,
        replies: Vec<Vec<Value>>,
    ) -> (String, std::sync::mpsc::Receiver<Value>, std::sync::mpsc::Receiver<String>) {
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (seen, asked) = std::sync::mpsc::channel();
        let (head_seen, heads) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (stream, events) in listener.incoming().zip(replies) {
                let Ok(mut s) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).unwrap_or(0) != 1 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).to_lowercase();
                let len = text
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                let _ = s.read_exact(&mut body);
                if text.starts_with("post ") {
                    let _ = head_seen.send(text.clone());
                }
                let _ = seen.send(serde_json::from_slice(&body).unwrap_or(Value::Null));
                if events.iter().any(|e| e.get("__status").is_some()) {
                    let body = events[0]["__body"].as_str().unwrap_or("").to_string();
                    let _ = s.write_all(format!("HTTP/1.1 {} \r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", events[0]["__status"], body.len()).as_bytes());
                    continue;
                }
                let mut sse = String::new();
                for e in events {
                    sse.push_str(&format!("data: {e}\n\n"));
                }
                sse.push_str("data: [DONE]\n\n");
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (url, asked, heads)
    }

    fn status(code: u16, body: &str) -> Vec<Value> {
        vec![json!({"__status": code, "__body": body})]
    }

    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{"name":name,"arguments":args.to_string()}}]}}]})
    }

    fn say(text: &str) -> Value {
        json!({"choices":[{"delta":{"content":text}}]})
    }

    #[tokio::test]
    async fn a_request_with_no_tokens_yet_is_reported_as_waiting_until_the_first_one() {
        for delta in [say("hi"), call("c1", "list_files", json!({})), json!({"choices":[{"delta":{"reasoning_content":"hm"}}]})] {
            let io = TestIo::new(Arc::new(HangingApi));
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, String>>();
            let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
            io.model_waiting(true);
            let reading = read_stream(stream, Duration::from_secs(30), &io);
            let feeding = async {
                tx.send(Ok(b": keep-alive\n\ndata: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n".to_vec())).unwrap();
                tokio::task::yield_now().await;
                assert_eq!(*io.waits.lock().unwrap(), [true], "{delta}");
                tx.send(Ok(format!("data: {delta}\n\ndata: [DONE]\n\n").into_bytes())).unwrap();
                drop(tx);
            };
            let (reply, ()) = tokio::join!(reading, feeding);
            let _ = reply;
            assert_eq!(*io.waits.lock().unwrap(), [true, false], "{delta}");
        }
    }

    #[tokio::test]
    async fn every_way_a_request_ends_closes_its_wait() {
        let (url, _asked) = stub(vec![vec![say("done")]]);
        for url in [url, "http://127.0.0.1:9/v1".to_string()] {
            let io = TestIo::new(Arc::new(HangingApi));
            let model = Model { url, model: "m".into(), ..Default::default() };
            let body = json!({"model":"m","messages":[]});
            let _ = attempt_once(&model, crate::test_session(), &body, Patience::default(), &Pace::default(), &io).await;
            assert_eq!(*io.waits.lock().unwrap(), [true, false]);
        }
    }

    const DUMP: &str = "<analysis>\nthe user asked for a fix\n</analysis>\n\n<summary>\n1. fixed login\n</summary>";

    #[tokio::test]
    async fn a_reply_that_is_compaction_text_does_not_finish_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say(DUMP)], vec![say("the login is fixed")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "fix it", &io).await.unwrap();
        let requests: Vec<Value> = asked.try_iter().collect();
        assert_eq!(requests.len(), 2, "the turn ended on the dump");
        let last = requests[1]["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last, json!({"role": "user", "content": agentbench_core::notice::SUMMARY_AS_REPLY}));
    }

    #[tokio::test]
    async fn a_turn_that_keeps_replying_with_compaction_text_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _asked) = stub(vec![vec![say(DUMP)], vec![say(DUMP)], vec![say(DUMP)]]);
        let model = Model { url, model: "m".into(), degenerate_completions: 3, ..Model::default() };
        let io = TestIo::new(Arc::new(FakeApi));
        let err = run(&Native::new(model), dir.path(), "fix it", &io).await.unwrap_err();
        assert_eq!(err, agentbench_core::notice::SUMMARY_NOT_A_REPLY);
    }

    async fn carried_on(history: &[Entry]) -> Vec<Value> {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("done")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn { prompt: "", files: &[], cwd: dir.path(), model: None, effort: None, resume: None, history, context: &c };
        native.run(&turn, &io).await.unwrap();
        asked.recv().unwrap()["messages"].as_array().unwrap().clone()
    }

    fn wired(messages: Vec<Value>) -> Entry {
        Entry::Wire { messages: messages.into_iter().map(|message| Sent { message, said: Said::Plain, media: Vec::new() }).collect() }
    }

    #[tokio::test]
    async fn a_carried_on_turn_never_asks_the_model_to_prefill_a_reply() {
        let asked = wired(vec![json!({"role": "system", "content": "s"}), json!({"role": "user", "content": "go"})]);
        let call = json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]});
        let answer = json!({"role": "tool", "tool_call_id": "c1", "content": "ok"});
        let report = json!({"role": "assistant", "content": "the report"});
        let endings = [
            ("a finished reply", vec![wired(vec![report.clone()])]),
            ("a reply after a call", vec![wired(vec![call.clone(), answer.clone(), report.clone()])]),
            ("a tool result", vec![wired(vec![call.clone(), answer])]),
            ("an unanswered call", vec![wired(vec![call])]),
            ("nothing but the prompt", vec![]),
        ];
        for (name, ending) in endings {
            let history: Vec<Entry> = std::iter::once(asked.clone()).chain(ending).collect();
            let messages = carried_on(&history).await;
            let role = messages.last().unwrap()["role"].clone();
            assert!(role == "user" || role == "tool", "{name}: {messages:?}");
        }
    }

    async fn run(native: &Native, dir: &Path, prompt: &str, io: &TestIo) -> Result<(), String> {
        run_as(&context(), native, dir, prompt, io).await
    }

    async fn run_as(c: &Context, native: &Native, dir: &Path, prompt: &str, io: &TestIo) -> Result<(), String> {
        let turn = Turn {
            prompt,
            files: &[],
            cwd: dir,
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: c,
        };
        native.run(&turn, io).await
    }

    fn three_levels() -> Model {
        Model {
            model: "mid".into(),
            low: Level { model: "tiny".into(), ..Level::default() },
            medium: Level { model: "mid".into(), ..Level::default() },
            high: Level { model: "huge".into(), ..Level::default() },
            ..Model::default()
        }
    }

    fn scoped_prompt(scope: Scope, dir: &Path) -> String {
        let mut c = context();
        c.notes = vec![("style".into(), "plain words".into())];
        c.global_notes = vec![("rules".into(), "no dashes".into())];
        let turn = Turn {
            prompt: "",
            files: &[],
            cwd: dir,
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        let mcp = Mcp::new(agent_core::mcp::Settings { files: Vec::new(), ..mcp_settings() });
        system_in(&turn, &Model::default(), &mcp, scope)
    }

    #[test]
    fn standalone_chats_offer_no_tracker_tools_and_a_brief_without_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope::standalone();
        let names: Vec<String> =
            offered_in(&Model::default(), false, false, scope).into_iter().map(|t| t.name).collect();
        for tracker in ["list_issues", "remember", "recall", "start_session", "autopilot", "wait_for_session"] {
            assert!(!names.contains(&tracker.to_string()), "{tracker}");
        }
        for tool in ["bash", "read_file", "edit_file", "web_fetch", "browser", "ask_user", "todo_write"] {
            assert!(names.contains(&tool.to_string()), "{tool}");
        }
        let prompt = scoped_prompt(scope, dir.path());
        assert!(!prompt.contains("agentbench REST API is at") && !prompt.contains("Prefer the tracker tools"), "{prompt}");
        assert!(prompt.contains("not tracked"), "{prompt}");
        assert!(scoped_prompt(Scope::default(), dir.path()).contains("agentbench REST API is at"));
    }

    #[test]
    fn memory_and_skills_are_left_out_of_the_prompt_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join(".agents/skills/zebra");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: zebra\ndescription: stripes\n---\nbody").unwrap();
        let full = scoped_prompt(Scope::standalone(), dir.path());
        assert!(full.contains("plain words") && full.contains("no dashes"), "{full}");
        assert!(full.contains("zebra") && full.contains("load_skill"), "{full}");
        let bare = Scope { memory: false, skills: false, mcp: false, ..Scope::standalone() };
        let prompt = scoped_prompt(bare, dir.path());
        assert!(!prompt.contains("plain words") && !prompt.contains("no dashes"), "{prompt}");
        assert!(!prompt.contains("<project_notes>") && !prompt.contains("<global_notes>"));
        assert!(!prompt.contains("zebra") && !prompt.contains("load_skill"), "{prompt}");
        assert!(!prompt.contains("<user_instructions>"));
        assert!(!bare.allows("load_skill") && !bare.allows("find_skills") && !bare.allows("mcp"));
    }

    #[test]
    fn the_browser_is_offered_ahead_of_screenshots_which_are_a_last_resort() {
        let all = specs();
        let browser = all.iter().find(|s| s.name == "browser").unwrap();
        let shot = all.iter().find(|s| s.name == "screenshot").unwrap();
        assert!(browser.about.contains("last resort"), "{}", browser.about);
        assert!(shot.about.starts_with("A last resort"), "{}", shot.about);
        assert!(shot.about.contains("Prefer browser"), "{}", shot.about);
        let listing = tool_section(&all);
        assert!(
            listing.contains("- browser: Drive a real browser through compact text"),
            "{listing}"
        );
    }

    #[test]
    fn the_prompt_lists_the_levels_and_says_which_one_the_chat_is_on() {
        let base = three_levels();
        let text = model_levels_section(&base, &base.choose("low"), &levels(&base));
        assert!(text.starts_with("<model_levels>"), "{text}");
        assert!(text.contains("- low: tiny (you are on this one)"), "{text}");
        assert!(text.contains("- high: huge\n") || text.contains("- high: huge"), "{text}");
        assert!(!text.contains("medium: mid (you are on"), "{text}");
        assert!(text.contains("switch_model"));
        assert_eq!(model_levels_section(&Model::default(), &Model::default(), &[]), "");
        let one =
            Model { low: Level { model: "tiny".into(), ..Level::default() }, ..Model::default() };
        assert_eq!(model_levels_section(&one, &one, &levels(&one)), "", "one level has nothing to switch to");
    }

    #[test]
    fn a_run_of_failures_points_at_the_top_level_unless_already_there() {
        let base = three_levels();
        let hint = struggling_hint(&base, &base.choose("low"), &levels(&base)).unwrap();
        assert!(hint.contains("switch_model to high"), "{hint}");
        assert!(struggling_hint(&base, &base.choose("high"), &levels(&base)).is_none());
        assert!(struggling_hint(&base, &base.choose("high"), &["low", "medium"]).is_none(), "never down");
    }

    struct NoHigh;

    impl Api for NoHigh {
        fn call(
            &self,
            tool: &str,
            args: &Value,
            _session: agentbench_core::SessionId,
        ) -> Result<Value, String> {
            let high = tool == "check_guard" && args["tool"] == "switch_model" && args["args"]["level"] == "high";
            Ok(if high { json!({ "hit": "no-high", "message": "m", "ask": false }) } else { json!({ "hit": null }) })
        }
    }

    #[tokio::test]
    async fn a_level_the_project_bars_is_never_offered_or_suggested() {
        for on in ["low", "medium"] {
            let dir = tempfile::tempdir().unwrap();
            let bad = |id: &str| call(id, "read_file", json!({"path": "missing.txt"}));
            let (url, asked) = stub(vec![vec![bad("c1")], vec![bad("c2")], vec![bad("c3")], vec![say("giving up")]]);
            let mut base = three_levels();
            base.url = url;
            let native = Native::new(base);
            let io = TestIo::new(Arc::new(NoHigh));
            let c = context();
            let turn = Turn {
                prompt: "go",
                files: &[],
                cwd: dir.path(),
                model: Some(on),
                effort: None,
                resume: None,
                history: &[],
                context: &c,
            };
            native.run(&turn, &io).await.unwrap();
            let first = asked.recv().unwrap();
            let system = first["messages"][0]["content"].as_str().unwrap();
            assert!(system.contains("- medium: mid"), "{system}");
            assert!(!system.contains("- high: huge"), "{system}");
            let switch = first["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["function"]["name"] == "switch_model")
                .unwrap();
            assert_eq!(switch["function"]["parameters"]["properties"]["level"]["enum"], json!(["low", "medium"]));
            assert!(!switch["function"]["description"].as_str().unwrap().contains("`high`"));
            let third = io
                .events()
                .iter()
                .filter_map(|e| match e {
                    Event::ToolEnd { output, .. } => Some(output.clone()),
                    _ => None,
                })
                .nth(2)
                .unwrap();
            assert!(!third.contains("switch_model to high"), "{third}");
            assert_eq!(third.contains("switch_model to medium"), on == "low", "{on}: {third}");
        }
    }

    #[tokio::test]
    async fn three_failed_calls_in_a_row_tell_the_agent_it_can_switch_up_once() {
        let dir = tempfile::tempdir().unwrap();
        let bad = |id: &str| call(id, "read_file", json!({"path": "missing.txt"}));
        let (url, asked) = stub(vec![
            vec![bad("c1")],
            vec![bad("c2")],
            vec![bad("c3")],
            vec![bad("c4")],
            vec![say("giving up")],
        ]);
        let mut base = three_levels();
        base.url = url;
        base.model = "tiny".into();
        base.low.model = "tiny".into();
        let native = Native::new(base);
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn {
            prompt: "go",
            files: &[],
            cwd: dir.path(),
            model: Some("low"),
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let first = asked.recv().unwrap();
        let system = first["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("<model_levels>") && system.contains("(you are on this one)"),
            "{system}"
        );
        let outputs: Vec<String> = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { output, .. } => Some(output.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs.len(), 4);
        assert!(!outputs[1].contains("switch_model"), "{}", outputs[1]);
        assert!(outputs[2].contains("switch_model to high"), "{}", outputs[2]);
        assert!(!outputs[3].contains("switch_model"), "{}", outputs[3]);
    }

    #[test]
    fn code_navigation_is_only_described_when_a_language_server_can_answer() {
        assert_eq!(code_section(&[]), "");
        let text = code_section(&["rust".into(), "typescript".into()]);
        assert!(text.starts_with("<code_navigation>"), "{text}");
        for tool in ["code_find", "code_outline", "code_diagnostics"] {
            assert!(text.contains(tool), "{tool} missing: {text}");
        }
        assert!(text.contains("rust, typescript"));
    }

    #[test]
    fn a_grep_for_a_name_is_taken_as_a_symbol_lookup() {
        let bash = |c: &str| symbol_looked_up("bash", &json!({"command": c}));
        assert_eq!(bash("grep -rn fn_name crates/").as_deref(), Some("fn_name"));
        assert_eq!(bash("cd x && grep -n \"Session\" src/lib.rs").as_deref(), None);
        assert_eq!(bash("rg -n parse_slash").as_deref(), Some("parse_slash"));
        assert_eq!(bash("cargo test").as_deref(), None);
        assert_eq!(bash("grep -rn 'two words' .").as_deref(), None);
        let search = |p: &str| symbol_looked_up("search_files", &json!({"pattern": p}));
        assert_eq!(search("parse_slash").as_deref(), Some("parse_slash"));
        assert_eq!(search("TODO|FIXME").as_deref(), None);
        assert_eq!(search("fn \\w+_test").as_deref(), None);
        assert_eq!(symbol_looked_up("read_file", &json!({"path": "x"})), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_first_symbol_search_points_at_code_find_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"d\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn parse_slash() {}\n").unwrap();
        let (url, asked) = stub(vec![
            vec![call("c1", "search_files", json!({"pattern": "parse_slash"}))],
            vec![call("c2", "search_files", json!({"pattern": "parse_slash"}))],
            vec![say("done")],
        ]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.code = Arc::new(crate::code::Code::new(crate::code::unconfined(
            Default::default(),
        )));
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "where is parse_slash", &io).await.unwrap();
        let first = asked.recv().unwrap();
        let system = first["messages"][0]["content"].as_str().unwrap().to_string();
        if native.usable_languages(dir.path()).is_empty() {
            assert!(
                crate::resolve(Path::new("rust-analyzer")).is_none(),
                "rust-analyzer is installed but no language was found"
            );
            assert!(!system.contains("<code_navigation>"));
            return;
        }
        assert!(system.contains("<code_navigation>"), "{system}");
        let outputs: Vec<String> = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { output, .. } => Some(output.clone()),
                _ => None,
            })
            .collect();
        assert!(outputs[0].contains("code_find"), "{}", outputs[0]);
        assert!(!outputs[1].contains("code_find"), "{}", outputs[1]);
    }

    #[cfg(unix)]
    fn own_pool(settings: crate::code::Settings) -> Arc<crate::code::Code> {
        let pool = agent_core::pool::Pool::new(agent_core::pool::Config::default());
        Arc::new(crate::code::Code::new(crate::code::unconfined(settings)).with_pool(pool))
    }

    /// Needs rust-analyzer; skipped where it is not installed.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn errors_from_the_language_server_follow_an_edit_in_the_configured_role() {
        if crate::resolve(Path::new("rust-analyzer")).is_none() {
            eprintln!("rust-analyzer is not installed; skipping");
            return;
        }
        for role in ["user", "developer"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(
                dir.path().join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), "pub fn one() -> u32 {\n    1\n}\n")
                .unwrap();
            let (url, asked) = stub(vec![
                vec![call("c0", "code_outline", json!({"path": "src/lib.rs"}))],
                vec![call(
                    "c1",
                    "edit_file",
                    json!({"path": "src/lib.rs", "old": "    1\n", "new": "    \"one\"\n"}),
                )],
                vec![say("fixing")],
            ]);
            let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            native.code = own_pool(crate::code::Settings { role: role.into(), ..Default::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, dir.path(), "break it", &io).await.unwrap();
            let _first = asked.recv().unwrap();
            let _outlined = asked.recv().unwrap();
            let second = asked.recv().unwrap();
            let last = second["messages"].as_array().unwrap().last().unwrap().clone();
            assert_eq!(last["role"], role, "{last}");
            let text = last["content"].as_str().unwrap();
            assert!(
                text.contains("<language-server-diagnostics>")
                    && text.contains("src/lib.rs:2:5")
                    && text.contains("E0308"),
                "{text}"
            );
            let saved = io.events().into_iter().find_map(|e| match e {
                Event::Diagnostics { text, broken } => Some((text, broken)),
                _ => None,
            });
            let (saved_text, broken) = saved.expect("the note is saved to the transcript");
            assert_eq!(saved_text, text);
            assert!(broken.len() == 1 && broken[0].ends_with("src/lib.rs"), "{broken:?}");
        }
    }

    /// Needs rust-analyzer; skipped where it is not installed.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn diagnostics_from_an_earlier_turn_are_replayed_and_a_fix_in_a_later_one_is_reported() {
        if crate::resolve(Path::new("rust-analyzer")).is_none() {
            eprintln!("rust-analyzer is not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn one() -> u32 {\n    1\n}\n").unwrap();
        let (url, asked) = stub(vec![
            vec![call("c0", "code_outline", json!({"path": "src/lib.rs"}))],
            vec![call(
                "c1",
                "edit_file",
                json!({"path": "src/lib.rs", "old": "    1\n", "new": "    \"one\"\n"}),
            )],
            vec![say("left it broken")],
            vec![call(
                "c2",
                "edit_file",
                json!({"path": "src/lib.rs", "old": "    \"one\"\n", "new": "    1\n"}),
            )],
            vec![say("fixed")],
        ]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.code = own_pool(crate::code::Settings { role: "developer".into(), ..Default::default() });
        let first = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "break it", &first).await.unwrap();
        let (_, _, _) = (asked.recv().unwrap(), asked.recv().unwrap(), asked.recv().unwrap());
        let entries = rows_from(&first);
        let c = context();
        let turn = Turn {
            prompt: "now fix it",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &entries,
            context: &c,
        };
        let second = TestIo::new(Arc::new(FakeApi));
        native.run(&turn, &second).await.unwrap();
        let opening = asked.recv().unwrap();
        let replayed: Vec<&Value> = opening["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| {
                m["content"].as_str().is_some_and(|t| t.contains("<language-server-diagnostics>"))
            })
            .collect();
        assert_eq!(replayed.len(), 1, "{opening}");
        assert_eq!(replayed[0]["role"], "developer");
        assert!(replayed[0]["content"].as_str().unwrap().contains("E0308"));
        let after_fix = asked.recv().unwrap();
        let last = after_fix["messages"].as_array().unwrap().last().unwrap().clone();
        let note = last["content"].as_str().unwrap_or_default();
        assert!(note.contains("src/lib.rs: no errors now"), "{last}");
    }

    #[tokio::test]
    async fn it_edits_files_and_reaches_the_tracker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world\n").unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "edit_file",
                json!({"path": "a.txt", "old": "world", "new": "agentbench"}),
            )],
            vec![call("c2", "file_issue", json!({"title": "Follow up"}))],
            vec![
                say("All "),
                say("done."),
                json!({"choices": [], "usage": {"prompt_tokens": 50, "completion_tokens": 4}}),
            ],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "change world", &io).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello agentbench\n"
        );
        let events = io.events();
        assert!(events.iter().any(
            |e| matches!(e, Event::ToolEnd { name, error: false, .. } if name == "edit_file")
        ));
        assert!(events.iter().any(|e| matches!(e, Event::ToolEnd { name, output, .. } if name == "file_issue" && output.contains("Follow up"))));
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "All done.");
        assert!(events.iter().any(|e| matches!(e, Event::Usage(u) if u.input_tokens == 50)));
        assert_eq!(events.last(), Some(&Event::Done));

        let first = asked.recv().unwrap();
        let system = first["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("inside agentbench"), "{system}");
        let names: Vec<&str> = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for n in ["read_file", "edit_file", "bash", "list_issues", "file_issue", "ask_user"] {
            assert!(names.contains(&n), "{n} missing from {names:?}");
        }
        assert!(!names.contains(&"request_access"));
    }

    #[test]
    fn files_outside_the_worktree_can_be_read_and_written() {
        let (work, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let target = other.path().join("note.txt");
        let ws = open_workspace(work.path()).unwrap();
        file_tool("write_file", &json!({"path": target.to_str().unwrap(), "content": "hi\n"}), &ws, &[])
            .unwrap();
        let back = file_tool("read_file", &json!({"path": target.to_str().unwrap()}), &ws, &[]).unwrap();
        assert!(back.contains("hi"), "{back}");
        let up = format!("../{}/note.txt", other.path().file_name().unwrap().to_str().unwrap());
        if other.path().parent() == work.path().parent() {
            assert!(file_tool("read_file", &json!({"path": up}), &ws, &[]).is_ok());
        }
    }

    fn tmp_env(tmp: &Path) -> Vec<(String, String)> {
        vec![("TMPDIR".into(), tmp.to_string_lossy().into_owned())]
    }

    #[test]
    fn every_path_taking_file_tool_reads_tmpdir_from_the_session_env() {
        let (work, tmp) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = open_workspace(work.path()).unwrap();
        let env = tmp_env(tmp.path());
        let in_tmp = |name: &str| tmp.path().join(name);

        let out = file_tool("write_file", &json!({"path": "$TMPDIR/script.sh", "content": "echo hi\n"}), &ws, &env)
            .unwrap();
        assert!(out.starts_with("created "), "{out}");
        assert_eq!(std::fs::read_to_string(in_tmp("script.sh")).unwrap(), "echo hi\n");
        assert!(!work.path().join("$TMPDIR").exists(), "a literal $TMPDIR folder was made");

        let back = file_tool("read_file", &json!({"path": "${TMPDIR}/script.sh"}), &ws, &env).unwrap();
        assert_eq!(back, "echo hi\n", "{back}");

        let edited = file_tool(
            "edit_file",
            &json!({"path": "$TMPDIR/script.sh", "old": "hi", "new": "hello"}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(edited.contains("edited "), "{edited}");
        assert_eq!(std::fs::read_to_string(in_tmp("script.sh")).unwrap(), "echo hello\n");

        std::fs::write(in_tmp("from.txt"), "x\n").unwrap();
        let saved = file_tool(
            "save_file",
            &json!({"from": "$TMPDIR/from.txt", "to": "$TMPDIR/copy.txt"}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(saved.contains("saved "), "{saved}");
        assert_eq!(std::fs::read_to_string(in_tmp("copy.txt")).unwrap(), "x\n");

        let listed = file_tool("list_files", &json!({"path": "$TMPDIR"}), &ws, &env).unwrap();
        assert!(listed.contains("script.sh"), "{listed}");

        let hits = file_tool(
            "search_files",
            &json!({"pattern": "hello", "path": "$TMPDIR"}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(hits.contains("script.sh"), "{hits}");

        let replaced = file_tool(
            "replace_in_files",
            &json!({"pattern": "hello", "replacement": "bye", "path": "$TMPDIR"}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(replaced.contains("replaced "), "{replaced}");
        assert_eq!(std::fs::read_to_string(in_tmp("script.sh")).unwrap(), "echo bye\n");

        let bytes = file_tool("file_bytes", &json!({"path": "$TMPDIR/script.sh"}), &ws, &env).unwrap();
        assert!(!bytes.is_empty(), "{bytes}");

        let put = file_tool(
            "put_bytes",
            &json!({"path": "$TMPDIR/put.txt", "data": "aGk="}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(put.contains("put.txt"), "{put}");
        assert_eq!(std::fs::read_to_string(in_tmp("put.txt")).unwrap(), "hi");

        assert!(!work.path().join("$TMPDIR").exists(), "a literal $TMPDIR folder was made");
    }

    #[test]
    fn a_leading_tmpdir_or_home_that_is_unset_is_refused_with_the_full_path() {
        let work = tempfile::tempdir().unwrap();
        let ws = open_workspace(work.path()).unwrap();
        for (tool, args) in [
            ("write_file", json!({"path": "$TMPDIR/x.txt", "content": "x"})),
            ("read_file", json!({"path": "$TMPDIR/x.txt"})),
            ("edit_file", json!({"path": "$TMPDIR/x.txt", "old": "a", "new": "b"})),
            ("save_file", json!({"from": "$TMPDIR/a.txt", "to": "b.txt"})),
            ("list_files", json!({"path": "$TMPDIR"})),
            ("search_files", json!({"pattern": "x", "path": "$TMPDIR"})),
            ("replace_in_files", json!({"pattern": "x", "replacement": "y", "path": "$TMPDIR"})),
            ("file_bytes", json!({"path": "$TMPDIR/x.txt"})),
            ("put_bytes", json!({"path": "$TMPDIR/x.txt", "data": "aGk="})),
            ("write_file", json!({"path": "$HOME/x.txt", "content": "x"})),
            ("write_file", json!({"path": "${HOME}/x.txt", "content": "x"})),
        ] {
            let e = file_tool(tool, &args, &ws, &[]).unwrap_err();
            assert!(e.contains("not set"), "{tool}: {e}");
        }
        assert!(!work.path().join("$TMPDIR").exists(), "a literal $TMPDIR folder was made");
    }

    #[test]
    fn a_file_name_with_a_dollar_is_written_read_and_searched_unchanged() {
        let work = tempfile::tempdir().unwrap();
        let ws = open_workspace(work.path()).unwrap();
        let env = tmp_env(work.path());
        let out = file_tool(
            "write_file",
            &json!({"path": "app/routes/posts.$slug.tsx", "content": "export default 1\n"}),
            &ws,
            &env,
        )
        .unwrap();
        assert!(out.contains("app/routes/posts.$slug.tsx"), "{out}");
        assert_eq!(
            std::fs::read_to_string(work.path().join("app/routes/posts.$slug.tsx")).unwrap(),
            "export default 1\n"
        );
        file_tool("write_file", &json!({"path": "$id.tsx", "content": "export default $id\n"}), &ws, &env)
            .unwrap();
        let back = file_tool("read_file", &json!({"path": "$id.tsx"}), &ws, &env).unwrap();
        assert_eq!(back, "export default $id\n", "{back}");
        let hits = file_tool("search_files", &json!({"pattern": "export default"}), &ws, &env).unwrap();
        assert!(hits.contains("posts.$slug.tsx") && hits.contains("$id.tsx"), "{hits}");
    }

    #[tokio::test]
    async fn write_file_sends_a_tmpdir_path_to_the_session_temp_folder_and_never_a_literal_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let c = crate::Context { scratch_home: Some(home.path().to_path_buf()), ..context() };
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let out = native
            .tool("write_file", &json!({"path": "$TMPDIR/run.sh", "content": "#!/bin/sh\n"}), &ws, &c, &io)
            .await
            .unwrap();
        assert!(out.starts_with("created "), "{out}");
        let tmp = crate::node_area::tmp_for(home.path(), &c.session.to_string());
        assert_eq!(std::fs::read_to_string(tmp.join("run.sh")).unwrap(), "#!/bin/sh\n");
        assert!(!dir.path().join("$TMPDIR").exists(), "a literal $TMPDIR folder was made");
        let route = native
            .tool("write_file", &json!({"path": "app/routes/posts.$slug.tsx", "content": "x\n"}), &ws, &c, &io)
            .await
            .unwrap();
        assert!(route.contains("app/routes/posts.$slug.tsx"), "{route}");
        assert!(dir.path().join("app/routes/posts.$slug.tsx").exists());
    }

    #[tokio::test]
    async fn a_steer_lands_between_steps() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) =
            stub(vec![vec![call("c1", "list_files", json!({}))], vec![say("ok, stopping")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        io.inbox.lock().unwrap().push("actually stop".into());
        run(&native, dir.path(), "look around", &io).await.unwrap();
        assert!(io.events().contains(&Event::Steered { text: "actually stop".into() }));
        let _ = asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let last = second["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last, json!({"role": "user", "content": "actually stop"}));
    }

    #[tokio::test]
    async fn ask_user_waits_for_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "ask_user",
                json!({"question": "red or blue?", "options": ["red", "blue"]}),
            )],
            vec![say("blue it is")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        io.answers.lock().unwrap().push("blue".into());
        run(&native, dir.path(), "pick", &io).await.unwrap();
        let _ = asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let tool = second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap()
            .clone();
        assert_eq!(tool["content"], "The user answered: blue");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_secret_is_used_by_the_command_and_never_reaches_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call("c1", "request_secret", json!({"name": "TOKEN", "reason": "deploy"}))],
            vec![call(
                "c2",
                "bash",
                json!({"command": "echo got {{secret:TOKEN}}; echo {{secret:TOKEN}} | base64"}),
            )],
            vec![call("c3", "bash", json!({"command": "echo {{secret:NOPE}}"}))],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        io.answers.lock().unwrap().push("s3cr3t-value".into());
        run(&native, dir.path(), "deploy", &io).await.unwrap();
        let mut last = Vec::new();
        while let Ok(req) = asked.try_recv() {
            assert!(!req.to_string().contains("s3cr3t-value"), "the model saw the value");
            assert!(!req.to_string().contains("czNjcjN0LXZhbHVl"), "the model saw it encoded");
            last = tool_results(&req);
        }
        assert!(last[0].contains("TOKEN is available"), "{last:?}");
        assert!(last[1].contains("got {{secret:TOKEN}}"), "{last:?}");
        assert!(last[2].contains("no secret called"), "{last:?}");
        assert!(!format!("{:?}", io.events()).contains("s3cr3t-value"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_nine_character_secret_is_masked_in_a_later_call_that_prints_it() {
        let dir = tempfile::tempdir().unwrap();
        let mask = super::super::secrets::placeholder("PW");
        let (url, asked) = stub(vec![
            vec![call("c1", "request_secret", json!({"name": "PW", "reason": "login"}))],
            vec![call("c2", "bash", json!({"command": format!("true {mask}")}))],
            vec![call("c3", "bash", json!({"command": "echo Started /p:Zq7nT4kLp"}))],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        io.answers.lock().unwrap().push("Zq7nT4kLp".into());
        run(&native, dir.path(), "login", &io).await.unwrap();
        let mut last = Vec::new();
        while let Ok(req) = asked.try_recv() {
            last = tool_results(&req);
        }
        assert!(last.iter().all(|r| !r.contains("Zq7nT4kLp")), "{last:?}");
        assert!(last[2].contains(&format!("Started /p:{mask}")), "{last:?}");
    }

    #[tokio::test]
    async fn ask_user_puts_several_questions_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "ask_user",
                json!({"questions": [
                    {"question": "which licence?", "options": ["MIT", "Apache-2.0"]},
                    {"question": "which targets?", "options": ["linux", "mac"], "multiple": true},
                ]}),
            )],
            vec![say("noted")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        io.answers.lock().unwrap().extend(["MIT".to_string(), "linux, mac".to_string()]);
        run(&native, dir.path(), "pick", &io).await.unwrap();
        let first = asked.recv().unwrap();
        let spec = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "ask_user")
            .unwrap()
            .clone();
        assert!(spec["function"]["parameters"]["properties"]["multiple"].is_object());
        assert!(spec["function"]["parameters"]["properties"]["questions"].is_object());
        let second = asked.recv().unwrap();
        let tool = second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap()
            .clone();
        assert_eq!(
            tool["content"],
            "The user answered:\n1. which licence? MIT\n2. which targets? linux, mac"
        );
    }

    fn tool_results(sent: &Value) -> Vec<String> {
        sent["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bash_result_ends_with_the_cargo_lock_holder_while_it_waits() {
        use crate::lock_wait::tests::{flock_missing, hold, held};
        if flock_missing() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join(".cargo-build-lock");
        let mut holder = hold(&lock);
        let holder_pid = holder.id();
        assert!(held(&lock).await, "the holder never took the lock");
        let c = context();
        let ran = bash_stream_slow(
            dir.path(),
            &format!("flock {} true", lock.display()),
            Duration::from_secs(3),
            crate::limits::Limits::default(),
            agent_core::shell::Shell::current(),
            c.session,
            &[],
            &tokio_util::sync::CancellationToken::new(),
            None,
            Duration::from_millis(100),
        )
        .await;
        let _ = holder.kill();
        let _ = holder.wait();
        let text = ran.unwrap_err();
        let line = format!("[waiting for the cargo lock held by pid {holder_pid} (cmd ");
        assert!(text.contains(&line), "{text}");
        assert!(text.contains("sleep 30)]"), "{text}");
        assert!(!text.contains("(cmd \n"), "{text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_kills_a_command_that_goes_over_its_memory_limit() {
        let _units = agent_core::jobs::scope::tracked_units();
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let limits = crate::limits::Limits { memory_mb: Some(100) };
        let ran = bash(
            dir.path(),
            "python3 -c 'b = bytearray(300 << 20); import time; time.sleep(30)'",
            Some(20),
            limits,
            agent_core::shell::Shell::current(),
            &c,
            &io,
        )
        .await
        .unwrap_err();
        assert!(ran.contains("over memory_mb 100"), "{ran}");
    }

    struct Keeper(std::sync::Mutex<Vec<(String, Value)>>);

    impl Api for Keeper {
        fn call(&self, tool: &str, args: &Value, _s: agentbench_core::SessionId) -> Result<Value, String> {
            self.0.lock().unwrap().push((tool.to_string(), args.clone()));
            Ok(json!({ "handle": "r1", "bytes": 0, "lines": 0 }))
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_result_over_the_derived_limit_is_stored_and_the_model_gets_a_short_stub() {
        let dir = tempfile::tempdir().unwrap();
        let limit = crate::ctx::limit_for(agentbench_core::DEFAULT_CONTEXT, 3, &crate::ctx::MEASURED, "bash");
        let lines = limit / 8 + 50;
        let command = format!("seq 1 {lines} | sed 's/^/row /'; echo needle_end");
        let (url, asked) = stub(vec![
            vec![call("c1", "bash", json!({"command": command}))],
            vec![call("c2", "bash", json!({"command": "echo small"}))],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), compact_at: 3, ..Model::default() });
        let keeper = Arc::new(Keeper(Default::default()));
        let io = TestIo::new(keeper.clone());
        run(&native, dir.path(), "go", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert!(first["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "result_search"));
        let second = asked.recv().unwrap();
        let third = asked.recv().unwrap();
        let sent = tool_results(&third);
        assert!(sent[0].starts_with("[result stored as r1: "), "{}", &sent[0][..80.min(sent[0].len())]);
        assert!(sent[0].contains("needle_end"));
        assert!(sent[0].len() < limit, "{} {limit}", sent[0].len());
        assert!(sent[1].starts_with("small"));
        assert_eq!(tool_results(&second).len(), 1);
        let calls = keeper.0.lock().unwrap();
        let stored: Vec<_> = calls.iter().filter(|(t, _)| t == "ctx_store").collect();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].1["text"].as_str().unwrap().contains(&format!("row {lines}")));
        assert!(calls.iter().any(|(t, a)| t == "ctx_shown" && a["handle"] == "r1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_can_run_in_the_background_and_be_read_and_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "bash",
                json!({"command": "echo serving; sleep 60", "background": true}),
            )],
            vec![call("c2", "bash_output", json!({"handle": "job-1", "wait_s": 5}))],
            vec![call("c3", "bash_kill", json!({"handle": "job-1"}))],
            vec![call("c4", "bash_output", json!({}))],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "serve", &io).await.unwrap();
        let first = asked.recv().unwrap();
        for n in [
            "bash_output",
            "bash_kill",
            "screenshot",
            "browser",
            "set_browser_target",
            "todo_write",
            "start_session",
            "wait_for_session",
            "remember",
        ] {
            assert!(first["tools"].to_string().contains(&format!("\"{n}\"")), "{n} not offered");
        }
        let _ = asked.recv().unwrap();
        // Each request carries every tool result so far.
        let after_output = tool_results(&asked.recv().unwrap());
        assert!(after_output[0].contains("started in the background as job-1"), "{after_output:?}");
        assert!(
            after_output[1].contains("serving") && after_output[1].contains("still running"),
            "{after_output:?}"
        );
        let after_kill = tool_results(&asked.recv().unwrap());
        assert!(after_kill[2].contains("job-1 stopped"), "{after_kill:?}");
        let after_list = tool_results(&asked.recv().unwrap());
        assert!(after_list[3].contains("job-1:"), "{after_list:?}");
        assert!(!io.events().iter().any(|e| matches!(e, Event::ToolEnd { error: true, .. })));
    }

    #[tokio::test]
    async fn a_checklist_is_answered_back_with_its_progress() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "todo_write",
                json!({"items": [
                    {"text": "read", "status": "done"},
                    {"text": "write", "status": "in_progress"},
                    {"text": "test"},
                ]}),
            )],
            vec![call("c2", "todo_write", json!({"items": [{"text": "x", "status": "weird"}]}))],
            vec![say("ok")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "plan", &io).await.unwrap();
        let _ = asked.recv().unwrap();
        assert_eq!(tool_results(&asked.recv().unwrap())[0], "[x] read\n[~] write\n[ ] test");
        let _ = asked.recv().unwrap();
        assert!(io.events().iter().any(|e| matches!(e, Event::ToolEnd { error: true, output, .. } if output.contains("not a status"))));
    }

    #[tokio::test]
    async fn waiting_for_a_session_returns_when_it_stops_being_busy() {
        struct Busy(std::sync::atomic::AtomicUsize);
        impl Api for Busy {
            fn call(
                &self,
                tool: &str,
                _: &Value,
                _: agentbench_core::SessionId,
            ) -> Result<Value, String> {
                assert_eq!(tool, "session_status");
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(
                    json!({"busy": n < 2, "status": if n < 2 { "running" } else { "idle" }, "last_reply": "built it"}),
                )
            }
        }
        let io = TestIo::new(Arc::new(Busy(Default::default())));
        let out = wait_for_session(&json!({"id": "x"}), Duration::from_secs(30), &context(), &io)
            .await
            .unwrap();
        assert!(
            out.contains("built it") && out.contains("idle") && !out.contains("still busy"),
            "{out}"
        );

        let io = TestIo::new(Arc::new(Busy(std::sync::atomic::AtomicUsize::new(0))));
        let out =
            wait_for_session(&json!({"id": "x"}), Duration::ZERO, &context(), &io).await.unwrap();
        assert!(out.contains("still busy"), "{out}");
        assert!(wait_for_session(&json!({}), Duration::ZERO, &context(), &io).await.is_err());
    }

    #[tokio::test]
    async fn waiting_for_children_polls_until_ready_and_says_when_time_is_up() {
        struct Kids(std::sync::Mutex<Vec<bool>>);
        impl Api for Kids {
            fn call(&self, tool: &str, args: &Value, _: agentbench_core::SessionId) -> Result<Value, String> {
                assert_eq!(tool, "wait_for_children");
                let mut lasts = self.0.lock().unwrap();
                lasts.push(args["last"] == true);
                Ok(json!({"ready": lasts.len() > 2, "children": []}))
            }
        }
        let io = TestIo::new(Arc::new(Kids(Default::default())));
        let out = wait_for_children(&json!({}), Duration::from_secs(30), &context(), &io).await.unwrap();
        assert!(out.contains("\"ready\": true"), "{out}");

        let io = TestIo::new(Arc::new(Kids(Default::default())));
        let out = wait_for_children(&json!({}), Duration::ZERO, &context(), &io).await.unwrap();
        assert!(out.contains("\"ready\": false"), "{out}");
    }

    #[tokio::test]
    async fn global_notes_open_every_session_before_the_project_notes() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let mut c = context();
        c.global_notes = vec![("style".into(), "no em dashes".into())];
        let turn = Turn {
            prompt: "x",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let system = asked.recv().unwrap()["messages"][0]["content"].as_str().unwrap().to_string();
        assert!(system.contains("<global_notes>"), "{system}");
        assert!(system.contains("- style: no em dashes"), "{system}");
    }

    #[tokio::test]
    async fn the_notes_kept_for_a_project_open_every_session() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let mut c = context();
        c.notes = vec![("tests".into(), "run cargo test".into())];
        let turn = Turn {
            prompt: "x",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let system = asked.recv().unwrap()["messages"][0]["content"].as_str().unwrap().to_string();
        assert!(system.contains("<project_notes>"), "{system}");
        assert!(system.contains("- tests: run cargo test"), "{system}");
    }

    #[tokio::test]
    async fn the_system_prompt_wraps_the_tools_and_the_project_instructions_in_tags() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Use tabs here.\n").unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn {
            prompt: "x",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let system = asked.recv().unwrap()["messages"][0]["content"].as_str().unwrap().to_string();
        assert!(
            system.contains("<project_instructions>\nUse tabs here.\n</project_instructions>"),
            "{system}"
        );
        assert!(system.contains("- read_file: Read a file on this machine\n"), "{system}");
        assert!(!system.contains("<arg "), "{system}");
    }

    async fn system_prompt_for(host: Option<Arc<dyn ToolHost>>) -> String {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.host = host;
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn { prompt: "x", files: &[], cwd: dir.path(), model: None, effort: None, resume: None, history: &[], context: &c };
        native.run(&turn, &io).await.unwrap();
        asked.recv().unwrap()["messages"][0]["content"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn the_worker_section_is_in_the_prompt_of_a_node_session_only_and_names_the_node() {
        let (primary, far) = crate::remote::loopback();
        tokio::spawn(crate::remote::Node::default().serve(far));
        let remote: Arc<dyn ToolHost> = Arc::new(crate::remote::RemoteHost::new("i9box", primary));
        let on_node = system_prompt_for(Some(remote)).await;
        assert!(on_node.contains("<worker_node>") && on_node.contains("runs on the node i9box"), "{on_node}");
        for needed in ["the node's own installation and logins", "Never try to log in", "say so plainly in your reply"] {
            assert!(on_node.contains(needed), "{needed}");
        }
        let section = node_section("i9box");
        let far = scoped_on_node();
        assert!(!far.contains("REST API.") && far.contains("Write markdown"), "{far}");
        assert!(!section.contains('\u{2014}') && !section.contains('\u{2013}'), "no dashes in prompt text");
        let here = system_prompt_for(None).await;
        assert!(!here.contains("<worker_node>"), "{here}");
    }

    fn scoped_on_node() -> String {
        let dir = tempfile::tempdir().unwrap();
        let c = crate::Context { on_node: true, ..context() };
        let turn = Turn { prompt: "x", files: &[], cwd: dir.path(), model: None, effort: None, resume: None, history: &[], context: &c };
        system_with(&turn, &Model::default(), PromptFiles::default(), Scope::default())
    }

    fn rows_from(io: &TestIo) -> Vec<Entry> {
        io.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Sent(messages) => Some(Entry::Wire { messages }),
                _ => None,
            })
            .collect()
    }

    fn sent_by(io: &TestIo) -> Vec<Value> {
        rows_from(io)
            .into_iter()
            .flat_map(|e| match e {
                Entry::Wire { messages } => messages.into_iter().map(|s| s.message).collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn the_supervisor_prompt_carries_supervisor_md_after_the_user_instructions_and_a_worker_does_not() {
        let cwd = tempfile::tempdir().unwrap();
        let agents = tempfile::tempdir().unwrap();
        std::fs::write(agents.path().join("AGENTS.md"), "Plain words.\n").unwrap();
        std::fs::write(agents.path().join("SUPERVISOR.md"), "Judge before merge.\n").unwrap();
        let build = |supervisor: bool| {
            let c = Context { supervisor, ..context() };
            let turn = Turn { prompt: "x", files: &[], cwd: cwd.path(), model: None, effort: None, resume: None, history: &[], context: &c };
            system_at(&turn, &Model::default(), PromptFiles::default(), Scope::default(), Some(agents.path().to_path_buf()))
        };
        let sup = build(true);
        assert!(sup.contains("<supervisor_instructions>\nJudge before merge.\n</supervisor_instructions>"), "{sup}");
        assert!(sup.find("</user_instructions>").unwrap() < sup.find("<supervisor_instructions>").unwrap());
        let worker = build(false);
        assert!(!worker.contains("supervisor_instructions") && !worker.contains("Judge before merge."), "{worker}");
        assert!(worker.contains("<user_instructions>"));
    }

    #[test]
    fn an_edit_to_supervisor_md_shows_in_the_next_prompt_built_and_a_missing_file_gives_no_tag() {
        let cwd = tempfile::tempdir().unwrap();
        let agents = tempfile::tempdir().unwrap();
        let c = Context { supervisor: true, ..context() };
        let build = || {
            let turn = Turn { prompt: "x", files: &[], cwd: cwd.path(), model: None, effort: None, resume: None, history: &[], context: &c };
            system_at(&turn, &Model::default(), PromptFiles::default(), Scope::default(), Some(agents.path().to_path_buf()))
        };
        assert!(!build().contains("supervisor_instructions"));
        std::fs::write(agents.path().join("SUPERVISOR.md"), "alpha-marker").unwrap();
        assert!(build().contains("<supervisor_instructions>\nalpha-marker\n"));
        std::fs::write(agents.path().join("SUPERVISOR.md"), "second").unwrap();
        let now = build();
        assert!(now.contains("<supervisor_instructions>\nsecond\n") && !now.contains("alpha-marker"), "{now}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_later_turn_resends_the_first_turn_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Use tabs here.\n").unwrap();
        let long = "x".repeat(5000);
        let (url, asked) = stub(vec![
            vec![json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"c1","function":{"name":"bash","arguments":json!({"command": format!("echo {long}")}).to_string()}},
                {"index":1,"id":"c2","function":{"name":"bash","arguments":json!({"command": "false"}).to_string()}},
            ]}}]})],
            vec![say("done")],
            vec![say("again")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let first = TestIo::new(Arc::new(FakeApi));
        let turn = |prompt, history| Turn {
            prompt,
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history,
            context: &c,
        };
        native.run(&turn("one", &[]), &first).await.unwrap();
        let (_, last_of_first) = (asked.recv().unwrap(), asked.recv().unwrap());
        assert_eq!(sent_by(&first).last(), Some(&json!({"role": "assistant", "content": "done"})));
        let rows = rows_from(&first);
        std::fs::write(dir.path().join("AGENTS.md"), "Use spaces now.\n").unwrap();
        let second = TestIo::new(Arc::new(FakeApi));
        native.run(&turn("two", &rows), &second).await.unwrap();
        let opening = asked.recv().unwrap();
        let before = last_of_first["messages"].as_array().unwrap();
        let now = opening["messages"].as_array().unwrap();
        assert_eq!(now[..before.len()], before[..], "the prefix changed");
        assert!(now[0]["content"].as_str().unwrap().contains("Use tabs here."));
        assert!(now.iter().any(|m| m["content"].as_str().is_some_and(|t| t.contains(&long))));
        assert_eq!(now[before.len()], json!({"role": "assistant", "content": "done"}));
        assert_eq!(now[before.len() + 1], json!({"role": "user", "content": "two"}));
    }

    #[tokio::test]
    async fn a_turn_cut_off_mid_call_is_answered_before_the_next_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("ok")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let log = [
            json!({"role": "system", "content": "s"}),
            json!({"role": "user", "content": "one"}),
            json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "a", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
                {"id": "b", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
            ]}),
            json!({"role": "tool", "tool_call_id": "a", "content": "fine"}),
        ];
        let io = TestIo::new(Arc::new(FakeApi));
        let rows = vec![Entry::Wire {
            messages: log.iter().map(|m| Sent { message: m.clone(), said: Said::Plain, media: Vec::new() }).collect(),
        }];
        let turn = Turn {
            prompt: "two",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &rows,
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let now = asked.recv().unwrap()["messages"].as_array().unwrap().clone();
        assert_eq!(now[..4], log[..]);
        assert_eq!(now[4]["tool_call_id"], "b");
        assert_eq!(now[5], json!({"role": "user", "content": "two"}));
        let sent = sent_by(&io);
        assert_eq!(sent[0]["tool_call_id"], "b", "the answer is kept for the turn after");
    }

    #[test]
    fn a_stored_slash_command_row_is_never_replayed_to_the_model() {
        let wire = |text: &str| Entry::Wire {
            messages: vec![Sent { message: json!({"role": "user", "content": text}), said: Said::Plain, media: Vec::new() }],
        };
        let entries = [wire("one"), Entry::user("/model high"), Entry::Notice { text: "this chat now uses high".into() }, wire("two")];
        assert_eq!(
            history(&entries),
            [json!({"role": "user", "content": "one"}), json!({"role": "user", "content": "two"})]
        );
    }

    #[test]
    fn a_tool_result_saved_after_the_next_prompt_is_replayed_before_it() {
        let row =
            |message: Value| Entry::Wire { messages: vec![Sent { message, said: Said::Plain, media: Vec::new() }] };
        let call = json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "a", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
        ]});
        let prompt = json!({"role": "user", "content": "carry on"});
        let answer = json!({"role": "tool", "tool_call_id": "a", "content": "no result"});
        let entries = [row(call.clone()), row(prompt.clone()), row(answer.clone())];
        assert_eq!(history(&entries), [call, answer, prompt]);
    }

    #[test]
    fn a_call_answered_for_a_cut_off_turn_and_again_when_it_finishes_is_replayed_once() {
        let row = |messages: Vec<Value>| Entry::Wire {
            messages: messages
                .into_iter()
                .map(|message| Sent { message, said: Said::Plain, media: Vec::new() })
                .collect(),
        };
        let call = json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "a", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
        ]});
        let cut = json!({"role": "tool", "tool_call_id": "a", "content": "no result: the turn ended first"});
        let prompt = json!({"role": "user", "content": "carry on"});
        let finished = json!({"role": "tool", "tool_call_id": "a", "content": "done"});
        let entries =
            [row(vec![call.clone()]), row(vec![cut.clone(), prompt.clone()]), row(vec![finished])];
        assert_eq!(history(&entries), [call, cut, prompt]);
    }

    #[test]
    fn standing_instructions_come_from_agents_md_when_it_has_text() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(instructions(dir.path()), None);
        std::fs::write(dir.path().join("AGENTS.md"), "  \n").unwrap();
        assert_eq!(instructions(dir.path()), None);
        std::fs::write(dir.path().join("AGENTS.md"), "\nTest on the Mac.\n").unwrap();
        assert_eq!(instructions(dir.path()).as_deref(), Some("Test on the Mac."));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_mcp_server_in_the_worktree_is_offered_called_and_its_picture_shown() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake_mcp.py"), FAKE_MCP).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"board": {"command": "python3", "args": ["fake_mcp.py"]}}}"#,
        )
        .unwrap();
        let render = json!({"server": "board", "tool": "render", "args": {"layer": "F.Cu"}});
        let (url, asked) = stub(vec![
            vec![call("c1", "mcp", json!({"server": "board"}))],
            vec![call("c2", "mcp", render)],
            vec![say("a board")],
        ]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.mcp = Arc::new(Mcp::new(agent_core::mcp::Settings {
            files: Vec::new(),
            ..mcp_settings()
        }));
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "draw it", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert!(first["tools"].to_string().contains("\"mcp\""), "the mcp tool is offered");
        let prompt = first["messages"][0]["content"].as_str().unwrap();
        assert!(
            prompt.contains("<mcp_servers>\nMCP servers are set up for you: board."),
            "{prompt}"
        );
        let listed = tool_results(&asked.recv().unwrap());
        assert!(listed[0].contains("- render(layer?: string): Draw the board."), "{listed:?}");
        let third = asked.recv().unwrap();
        assert_eq!(tool_results(&third)[1], "layer F.Cu\n[a image/png picture, 1 KB, attached]");
        let last = third["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"][1]["image_url"]["url"], "data:image/png;base64,iVBORw0KGgo=");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_fake_mcp_server_runs_on_a_node_and_its_picture_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake_mcp.py"), FAKE_MCP).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"board": {"command": "python3", "args": ["fake_mcp.py"]}}}"#,
        )
        .unwrap();
        let render = json!({"server": "board", "tool": "render", "args": {"layer": "F.Cu"}});
        let (url, asked) = stub(vec![
            vec![call("c1", "mcp", json!({"server": "board"}))],
            vec![call("c2", "mcp", render)],
            vec![say("a board")],
        ]);
        let (primary, far) = crate::remote::loopback();
        let host = crate::host::LocalHost {
            mcp: Arc::new(Mcp::new(agent_core::mcp::Settings { files: Vec::new(), ..mcp_settings() })),
            ..crate::host::LocalHost::default()
        };
        tokio::spawn(crate::remote::Node::with_host(host).serve(far));
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.host = Some(Arc::new(crate::remote::RemoteHost::new("loopback", primary)));
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "draw it", &io).await.unwrap();
        let first = asked.recv().unwrap();
        let prompt = first["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("<mcp_servers>\nMCP servers are set up for you: board."), "{prompt}");
        let listed = tool_results(&asked.recv().unwrap());
        assert!(listed[0].contains("- render(layer?: string): Draw the board."), "{listed:?}");
        let third = asked.recv().unwrap();
        assert_eq!(tool_results(&third)[1], "layer F.Cu\n[a image/png picture, 1 KB, attached]");
        let last = third["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["content"][1]["image_url"]["url"], "data:image/png;base64,iVBORw0KGgo=");
        let kept = io.events().into_iter().find_map(|e| match e {
            Event::ToolMedia { media, .. } => Some(media),
            _ => None,
        });
        let file = kept.expect("the picture of an MCP tool on a node is kept").remove(0).file;
        assert_eq!((file.name.as_str(), file.mime.as_str()), ("mcp.png", "image/png"));
    }

    #[cfg(unix)]
    const FAKE_MCP: &str = r#"import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    r = {}
    if m["method"] == "initialize":
        r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "board", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "render", "description": "Draw the board.", "inputSchema": {"type": "object", "properties": {"layer": {"type": "string"}}}}]}
    elif m["method"] == "tools/call":
        r = {"content": [{"type": "text", "text": "layer " + m["params"]["arguments"]["layer"]}, {"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo="}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

    #[test]
    fn without_mcp_servers_the_mcp_tool_is_not_offered() {
        let base = Model::default();
        assert!(!offered(&base, false, false).iter().any(|t| t.name == "mcp"));
        assert!(offered(&base, true, false).iter().any(|t| t.name == "mcp"));
    }

    #[tokio::test]
    async fn what_read_file_shows_is_handed_on_to_be_kept() {
        let dir = tempfile::tempdir().unwrap();
        let png = STANDARD.decode(crate::media::tests::TINY_PNG).unwrap();
        std::fs::write(dir.path().join("shot.png"), &png).unwrap();
        let (url, _asked) = stub(vec![
            vec![call("c1", "read_file", json!({"path": "shot.png"}))],
            vec![say("a red box")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "look", &io).await.unwrap();
        let kept: Vec<_> = io
            .events()
            .into_iter()
            .filter_map(|e| match e {
                Event::ToolMedia { call_id, media } => Some((call_id, media)),
                _ => None,
            })
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0, "c1");
        let file = &kept[0].1[0].file;
        assert_eq!((file.name.as_str(), file.mime.as_str(), &file.data), ("shot.png", "image/png", &png));
    }

    #[tokio::test]
    async fn read_file_shows_a_picture_to_the_model() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), STANDARD.decode(crate::media::tests::TINY_PNG).unwrap()).unwrap();
        std::fs::write(dir.path().join("a.txt"), "plain\n").unwrap();
        let mut second_call = call("c2", "read_file", json!({"path": "a.txt"}));
        second_call["choices"][0]["delta"]["tool_calls"][0]["index"] = json!(1);
        let (url, asked) = stub(vec![
            vec![call("c1", "read_file", json!({"path": "shot.png"})), second_call],
            vec![say("a red box")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "look", &io).await.unwrap();
        let _ = asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let messages = second["messages"].as_array().unwrap();
        let tools: Vec<&Value> = messages.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(tools.len(), 2);
        assert!(tools[0]["content"].as_str().unwrap().contains("shot.png: image"));
        assert!(tools[1]["content"].as_str().unwrap().contains("plain"));
        let last = messages.last().unwrap();
        assert_eq!(last["role"], "user");
        let url = last["content"][2]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,"), "{url}");
        let tool_at = messages.iter().rposition(|m| m["role"] == "tool").unwrap();
        assert!(tool_at < messages.len() - 1, "media must follow every tool result");
    }

    struct FixedEars;

    #[async_trait]
    impl Ears for FixedEars {
        fn pick(&self, _asked: &str) -> String {
            "whisper-base.en".into()
        }

        async fn read(&self, id: &str, pcm: Vec<f32>) -> Result<(String, String, &'static str), String> {
            assert_eq!(pcm.len(), 1600);
            Ok(("hello from agentbench".into(), id.into(), "CPU"))
        }
    }

    #[tokio::test]
    async fn read_file_on_a_sound_gives_the_model_the_words_and_no_audio() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("said.wav"), crate::audio::wav(&[1000; 1600], 16_000)).unwrap();
        let (url, asked) = stub(vec![
            vec![call("c1", "read_file", json!({"path": "said.wav"}))],
            vec![say("it matches")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() })
            .with_ears(Arc::new(FixedEars));
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "check it", &io).await.unwrap();
        let _ = asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let sent = second.to_string();
        assert!(!sent.contains("input_audio"), "no sound goes to the model");
        let messages = second["messages"].as_array().unwrap();
        let tool = messages.iter().find(|m| m["role"] == "tool").unwrap();
        let text = tool["content"].as_str().unwrap().to_lowercase();
        assert!(text.contains("transcribed by whisper-base.en"), "{text}");
        assert!(text.contains("not the sound itself"), "{text}");
        assert!(text.contains("hello from agentbench"), "the words: {text}");
        let kept = io.events().into_iter().find_map(|e| match e {
            Event::ToolMedia { media, .. } => Some(media),
            _ => None,
        });
        let file = kept.expect("the sound is kept to play").remove(0).file;
        assert_eq!((file.name.as_str(), file.mime.as_str()), ("said.wav", "audio/wav"));
        assert_eq!(file.data, std::fs::read(dir.path().join("said.wav")).unwrap());
    }

    #[test]
    fn an_oversized_picture_refusal_is_recognised() {
        let e = "the model server refused the request: Provider error: messages.42.content.2.image.source.base64.data: At least one of the image dimensions exceed max allowed size for many-image requests: 3000 pixels";
        assert!(refused_picture(e));
        assert!(!refused_picture("the model server refused the request: bad api key"));
        assert!(refused_picture("400 Bad Request: {\"error\": {\"message\": \"This model does not support image input\"}}"));
        assert!(refused_picture("400: {\"error\": {\"message\": \"input_modalities [\"text\"] do not include image\"}}"));
        assert!(!refused_picture("400 Bad Request: {\"error\": {\"message\": \"unknown model\"}}"));
        assert!(!refused_picture("500: image service unavailable"));
    }

    #[tokio::test]
    async fn a_http_400_rejecting_image_input_strips_the_picture_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("1.png");
        std::fs::write(&shot, STANDARD.decode(crate::media::tests::TINY_PNG).unwrap()).unwrap();
        let (url, asked) = stub(vec![
            status(400, r#"{"error":{"message":"This model does not support image input"}}"#),
            vec![say("seen")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let files = [crate::Attached { name: "screen.png".into(), mime: "image/png".into(), path: shot }];
        let turn = Turn { prompt: "look", files: &files, cwd: dir.path(), model: None, effort: None, resume: None, history: &[], context: &c };
        native.run(&turn, &io).await.unwrap();
        let (refused, retry) = (asked.recv().unwrap(), asked.recv().unwrap());
        assert!(refused.to_string().contains("image_url"), "{refused}");
        assert!(!retry.to_string().contains("image_url"), "{retry}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Warning(w) if w.contains("refused a picture"))));
    }

    #[tokio::test]
    async fn a_bare_upstream_400_with_a_picture_strips_it_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("1.png");
        std::fs::write(&shot, STANDARD.decode(crate::media::tests::TINY_PNG).unwrap()).unwrap();
        let refusal = json!({"error": {"message": "Provider error: Server error: upstream returned HTTP 400 (status: Some(400))"}});
        let (url, asked) = stub(vec![vec![refusal], vec![say("seen")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let files = [crate::Attached { name: "screen.png".into(), mime: "image/png".into(), path: shot }];
        let turn = Turn { prompt: "look", files: &files, cwd: dir.path(), model: None, effort: None, resume: None, history: &[], context: &c };
        native.run(&turn, &io).await.unwrap();
        let (refused, retry) = (asked.recv().unwrap(), asked.recv().unwrap());
        assert!(refused.to_string().contains("image_url"), "{refused}");
        assert!(!retry.to_string().contains("image_url"), "{retry}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Warning(w) if w.contains("refused a request carrying a picture"))));
    }

    #[tokio::test]
    async fn an_attached_picture_is_shown_to_the_model_with_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("1.png");
        std::fs::write(&shot, STANDARD.decode(crate::media::tests::TINY_PNG).unwrap()).unwrap();
        let (url, asked) = stub(vec![vec![say("a red box")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let files = [crate::Attached {
            name: "screen.png".into(),
            mime: "image/png".into(),
            path: shot,
        }];
        let turn = Turn {
            prompt: "what is this",
            files: &files,
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let sent = asked.recv().unwrap();
        let last = sent["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"][0]["text"], "what is this");
        let url = last["content"][2]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,"), "{last}");
    }

    fn stored(io: &TestIo) -> Vec<Entry> {
        let mut rows: Vec<Entry> = Vec::new();
        for e in io.events() {
            match e {
                Event::Sent(messages) => rows.push(Entry::Wire { messages }),
                Event::PicturesRemoved(note) => {
                    rows.iter_mut().for_each(|r| {
                        agentbench_core::remove_pictures_from(r, &note);
                    });
                }
                Event::Trimmed(trims) => {
                    rows.iter_mut().for_each(|r| {
                        agentbench_core::apply_trims_to(r, &trims);
                    });
                }
                _ => {}
            }
        }
        rows
    }

    const TOO_LARGE: &str = "Failed to buffer the request body: length limit exceeded";

    fn limited(limit: usize, replies: Vec<Vec<Value>>) -> (String, std::sync::mpsc::Receiver<(u16, Value)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (seen, asked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).unwrap_or(0) != 1 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).to_lowercase();
                let len = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                let _ = s.read_exact(&mut body);
                let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if len > limit {
                    let _ = seen.send((413, parsed));
                    let _ = s.write_all(
                        format!(
                            "HTTP/1.1 413 Payload Too Large\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{TOO_LARGE}",
                            TOO_LARGE.len()
                        )
                        .as_bytes(),
                    );
                    continue;
                }
                let _ = seen.send((200, parsed));
                let Some(events) = replies.next() else { return };
                let mut sse: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
                sse.push_str("data: [DONE]\n\n");
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (url, asked)
    }

    fn picture_url(i: usize) -> String {
        format!("data:image/png;base64,{i:04}{}", "A".repeat(100_000))
    }

    fn screenshots(count: usize) -> Vec<Entry> {
        let plain = |message: Value| Sent { message, said: Said::Plain, media: Vec::new() };
        (0..count)
            .map(|i| Entry::Wire {
                messages: vec![
                    plain(json!({"role": "user", "content": [
                        {"type": "text", "text": format!("/tmp/kgshots/shot{i}.png:")},
                        {"type": "image_url", "image_url": {"url": picture_url(i)}},
                    ]})),
                    plain(json!({"role": "assistant", "content": format!("looked at shot {i}")})),
                ],
            })
            .collect()
    }

    fn pictures_in(body: &Value) -> Vec<String> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
            .filter_map(|p| p["image_url"]["url"].as_str().map(String::from))
            .collect()
    }

    fn history_turn<'a>(dir: &'a Path, c: &'a crate::Context, prompt: &'a str, history: &'a [Entry]) -> Turn<'a> {
        Turn { prompt, files: &[], cwd: dir, model: None, effort: None, resume: None, history, context: c }
    }

    #[tokio::test]
    async fn a_history_of_screenshots_past_the_limit_is_trimmed_to_the_budget_on_the_next_message() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = limited(2_000_000, vec![vec![say("back")], vec![say("again")]]);
        let native = Native::new(Model { url, model: "m".into(), request_budget: 1 << 20, ..Model::default() });
        let c = context();
        let history = screenshots(40);
        let first = TestIo::new(Arc::new(FakeApi));
        native.run(&history_turn(dir.path(), &c, "stopped", &history), &first).await.unwrap();
        let (status, sent) = asked.recv().unwrap();
        assert_eq!(status, 200);
        assert!(sent.to_string().len() <= 1 << 20, "{} bytes", sent.to_string().len());
        let kept = pictures_in(&sent);
        assert_eq!(kept[kept.len() - 4..], (36..40).map(picture_url).collect::<Vec<_>>()[..]);
        assert!(!kept.contains(&picture_url(0)), "the oldest picture was kept");
        assert!(sent.to_string().contains("(picture removed to fit the request: /tmp/kgshots/shot0.png)"));
        assert!(first.events().iter().any(|e| matches!(e, Event::Warning(w) if w.contains("old pictures"))));

        let mut rows = history.clone();
        rows.iter_mut().for_each(|r| {
            for e in first.events() {
                if let Event::Trimmed(t) = e {
                    agentbench_core::apply_trims_to(r, &t);
                }
            }
        });
        rows.extend(stored(&first));
        let second = TestIo::new(Arc::new(FakeApi));
        native.run(&history_turn(dir.path(), &c, "more", &rows), &second).await.unwrap();
        let (status, next) = asked.recv().unwrap();
        assert_eq!(status, 200);
        let before = sent["messages"].as_array().unwrap();
        let now = next["messages"].as_array().unwrap();
        assert_eq!(now[..before.len()], before[..], "the prefix changed");
        assert!(!second.events().iter().any(|e| matches!(e, Event::Trimmed(_))));
    }

    #[tokio::test]
    async fn a_request_refused_as_too_large_is_trimmed_and_sent_once_more() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = limited(2_000_000, vec![vec![say("back")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let history = screenshots(40);
        let io = TestIo::new(Arc::new(FakeApi));
        native.run(&history_turn(dir.path(), &c, "stopped", &history), &io).await.unwrap();
        let statuses: Vec<u16> = asked.try_iter().map(|(s, _)| s).collect();
        assert_eq!(statuses, vec![413, 200]);
        let warning = io
            .events()
            .into_iter()
            .find_map(|e| match e {
                Event::Warning(w) if w.contains("too large") => Some(w),
                _ => None,
            })
            .expect("a warning about the refusal");
        assert!(warning.contains("old pictures"), "{warning}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Trimmed(_))));
    }

    #[tokio::test]
    async fn a_second_too_large_refusal_fails_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = limited(1000, vec![]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let history = screenshots(40);
        let io = TestIo::new(Arc::new(FakeApi));
        let e = native.run(&history_turn(dir.path(), &c, "stopped", &history), &io).await.unwrap_err();
        assert!(e.contains("413"), "{e}");
        assert!(asked.try_iter().count() <= 3);
    }

    #[test]
    fn old_tool_results_are_shortened_when_pictures_are_not_enough() {
        let io = TestIo::new(Arc::new(FakeApi));
        let mut messages = vec![json!({"role": "system", "content": "s"})];
        for i in 0..30 {
            let id = format!("c{i}");
            messages.push(json!({"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function", "function": {"name": "bash", "arguments": "{}"}}]}));
            messages.push(json!({"role": "tool", "tool_call_id": id, "content": "x".repeat(50_000)}));
        }
        let mut log = Log::new(&io, messages);
        let fitted = log.fit(600_000, 4, &json!([]));
        assert!(fitted.size <= 600_000, "{}", fitted.size);
        assert_eq!(fitted.pictures, 0);
        assert!(fitted.results > 0);
        assert!(log[2]["content"].as_str().unwrap().len() < 5000);
        assert_eq!(log[log.len() - 1]["content"].as_str().unwrap().len(), 50_000);
    }

    #[tokio::test]
    async fn a_refused_picture_is_stripped_once_and_the_next_turn_resends_the_same_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("1.png");
        std::fs::write(&shot, STANDARD.decode(crate::media::tests::TINY_PNG).unwrap()).unwrap();
        let refusal = json!({"error": {"message": "image dimensions exceed max allowed size"}});
        let (url, asked) = stub(vec![vec![refusal], vec![say("seen")], vec![say("again")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let files = [crate::Attached {
            name: "screen.png".into(),
            mime: "image/png".into(),
            path: shot,
        }];
        let turn = |prompt, files, history| Turn {
            prompt,
            files,
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history,
            context: &c,
        };
        let first = TestIo::new(Arc::new(FakeApi));
        native.run(&turn("look", &files, &[]), &first).await.unwrap();
        let (refused, retry) = (asked.recv().unwrap(), asked.recv().unwrap());
        assert!(refused.to_string().contains("image_url"));
        assert!(!retry.to_string().contains("image_url"));
        assert!(retry.to_string().contains("the model server refused it: ") && retry.to_string().contains("image dimensions exceed max allowed size"), "{retry}");
        let rows = stored(&first);
        let second = TestIo::new(Arc::new(FakeApi));
        native.run(&turn("more", &[], &rows), &second).await.unwrap();
        let next = asked.recv().unwrap();
        assert!(!next.to_string().contains("image_url"), "the picture came back");
        assert!(asked.try_recv().is_err(), "one refusal in total, not one per turn");
        let before = retry["messages"].as_array().unwrap();
        let now = next["messages"].as_array().unwrap();
        assert_eq!(now[..before.len()], before[..], "the prefix changed");
        assert!(first.events().iter().any(|e| matches!(e, Event::Warning(w) if w.contains("refused a picture"))));
        assert!(!second.events().iter().any(|e| matches!(e, Event::Warning(_))));
    }

    fn wire(entries: &[Entry]) -> Vec<Entry> {
        entries
            .iter()
            .map(|e| match wire_of(e, "user") {
                messages if messages.is_empty() => e.clone(),
                messages => Entry::Wire { messages },
            })
            .collect()
    }

    fn crowded(call: Value) -> Value {
        let mut v = call;
        v["usage"] = json!({"prompt_tokens": 900_000, "completion_tokens": 5});
        v
    }

    #[tokio::test]
    async fn two_requests_past_the_warn_share_get_one_notice() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let at = |call: Value| {
            let mut v = call;
            v["usage"] = json!({"prompt_tokens": 700_000, "completion_tokens": 5});
            v
        };
        let read = |id: &str| at(call(id, "read_file", json!({"path": "a.txt"})));
        let (url, asked) = stub(vec![vec![read("c1")], vec![read("c2")], vec![read("c3")], vec![say("done")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let notices = io.events().iter().filter(|e| matches!(e, Event::Notice(n) if n.contains("context at"))).count();
        assert_eq!(notices, 1);
        let last = asked.try_iter().last().unwrap();
        let in_transcript = last["messages"].as_array().unwrap().iter().filter(|m| m["content"].as_str().is_some_and(|c| c.contains("context at"))).count();
        assert_eq!(in_transcript, 1);
    }

    #[tokio::test]
    async fn the_supervisor_is_not_asked_to_commit_or_write_a_handover_when_its_context_fills() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let at = |call: Value| {
            let mut v = call;
            v["usage"] = json!({"prompt_tokens": 700_000, "completion_tokens": 5});
            v
        };
        let (url, asked) = stub(vec![vec![at(call("c1", "read_file", json!({"path": "a.txt"})))], vec![say("done")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = Context { supervisor: true, issue: None, ..context() };
        run_as(&c, &native, dir.path(), "go", &io).await.unwrap();
        assert!(!io.events().iter().any(|e| matches!(e, Event::Notice(n) if n.contains("context at"))));
        let last = asked.try_iter().last().unwrap();
        assert!(!last["messages"].to_string().contains("write a handover"), "{last}");
    }

    #[test]
    fn only_a_session_with_an_issue_is_told_to_hand_over_on_it() {
        assert!(crate::ctx::context_notice(61, true).contains("to the issue as a comment"));
        let chat = crate::ctx::context_notice(61, false);
        assert!(chat.contains("in your reply") && !chat.contains("issue"), "{chat}");
        for ending in [crate::ctx::context_stop_ending(), CONTEXT_WINDOW_NOTE.to_string(), degenerate_ending(3)] {
            assert!(!ending.contains("issue"), "{ending}");
        }
    }

    #[tokio::test]
    async fn a_turn_that_fills_the_window_is_summarised_and_carries_on_from_the_summary() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let read = |id: &str| crowded(call(id, "read_file", json!({"path": "a.txt"})));
        let (url, asked) = stub(vec![
            vec![read("c1")],
            vec![read("c2")],
            vec![say("The user wants a.txt read. Done twice.")],
            vec![say("all done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "read a.txt", &io).await.unwrap();

        let requests: Vec<Value> = asked.try_iter().collect();
        assert_eq!(requests.len(), 4);
        let summarising = requests[2]["messages"].as_array().unwrap();
        assert!(
            summarising.last().unwrap()["content"].as_str().unwrap().contains("nearly out of room")
        );
        assert!(requests[2].get("tools").is_none(), "the summary needs no tools");

        let after = requests[3]["messages"].as_array().unwrap();
        assert_eq!(after.len(), 4, "{after:?}");
        assert_eq!(after[0]["role"], "system");
        assert!(after[1]["content"].as_str().unwrap().contains("The user wants a.txt read"));
        assert_eq!(after[2]["tool_calls"][0]["id"], "c2", "the latest exchange is kept as it was");
        assert_eq!(after[3]["tool_call_id"], "c2");
        let summarised = requests[2]["messages"].as_array().unwrap();
        assert!(
            !summarised
                .iter()
                .any(|m| m["tool_call_id"] == "c2" || m["tool_calls"][0]["id"] == "c2"),
            "the part that is kept is not folded into the summary"
        );

        let events = io.events();
        assert!(events.iter().any(|e| matches!(e, Event::Summary(t) if t.contains("a.txt"))));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::Text { delta } if delta.contains("The user wants")))
        );
    }

    fn session_header(head: &str) -> Option<&str> {
        head.lines().find_map(|l| l.strip_prefix("x-session-id:")).map(str::trim)
    }

    #[tokio::test]
    async fn every_model_request_of_a_session_carries_its_id_in_x_session_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let read = |id: &str| crowded(call(id, "read_file", json!({"path": "a.txt"})));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, _asked, heads) = stub_heads(
            listener,
            vec![
                vec![read("c1")],
                vec![read("c2")],
                vec![say("Summary one.")],
                vec![say("done")],
                vec![say("again")],
                vec![say("other")],
            ],
        );
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let first = context();
        let second = crate::Context { session: "00000000-0000-4000-8000-000000000002".parse().unwrap(), ..context() };
        for (c, prompt) in [(&first, "read a.txt"), (&first, "and again"), (&second, "hello")] {
            let io = TestIo::new(Arc::new(FakeApi));
            native.run(&history_turn(dir.path(), c, prompt, &[]), &io).await.unwrap();
        }
        let sent: Vec<String> = heads.try_iter().collect();
        let ids: Vec<Option<&str>> = sent.iter().map(|h| session_header(h)).collect();
        let (a, b) = (first.session.to_string(), second.session.to_string());
        let (a, b) = (Some(a.as_str()), Some(b.as_str()));
        assert_eq!(ids, [a, a, a, a, a, b], "two tool steps, the compaction, the reply, the next turn, the other chat");
    }

    #[tokio::test]
    async fn the_next_turn_replays_the_summary_and_the_part_kept_word_for_word() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let read = |id: &str| crowded(call(id, "read_file", json!({"path": "a.txt"})));
        let (url, asked) = stub(vec![
            vec![read("c1")],
            vec![read("c2")],
            vec![say("Summary one.")],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "read a.txt", &io).await.unwrap();
        asked.try_iter().for_each(drop);

        let mut entries = vec![Entry::user("read a.txt")];
        for e in io.events() {
            match e {
                Event::Sent(sent) => entries.push(Entry::Wire { messages: sent }),
                Event::Summary(text) => entries.push(Entry::Summary { text }),
                _ => {}
            }
        }
        let replayed = history(&entries);
        let roles: Vec<_> = replayed.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant"], "{replayed:?}");
        assert!(replayed[1]["content"].as_str().unwrap().contains("Summary one."));
        assert_eq!(replayed[2]["tool_calls"][0]["id"], "c2");
        assert_eq!(replayed[3]["tool_call_id"], "c2");
        let shown: Vec<_> = agentbench_core::shown(
            &entries
                .iter()
                .enumerate()
                .map(|(i, e)| agentbench_core::Message {
                    id: i as i64,
                    session_id: context().session,
                    entry: e.clone(),
                    created_at: 0,
                    rewound: None, reply: None, client_ids: Vec::new(),
                })
                .collect::<Vec<_>>(),
        );
        let c2_rows = shown
            .iter()
            .filter(|m| matches!(&m.entry, Entry::Tool { call_id, .. } if call_id == "c2"))
            .count();
        assert_eq!(c2_rows, 1, "a kept message is not shown a second time");
    }

    #[tokio::test]
    async fn the_oldest_section_is_folded_and_replayed_ahead_of_the_rest() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, asked, heads) = stub_heads(listener, vec![vec![say("Topic: login\n\nWe fixed login.")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let plain = |message: Value| Sent { message, said: Said::Plain, media: Vec::new() };
        let filler = "x".repeat(400);
        let mut entries = vec![Entry::Wire {
            messages: vec![plain(json!({ "role": "system", "content": "sys" }))],
        }];
        for name in ["login", "billing", "deploys"] {
            entries.push(Entry::Wire {
                messages: vec![
                    plain(json!({ "role": "user", "content": format!("about {name} {filler}") })),
                    plain(json!({ "role": "assistant", "content": format!("{name} done") })),
                ],
            });
        }
        let stop = crate::CancellationToken::new();
        let folded = native.fold(context().session, &entries, None, &stop).await.unwrap().unwrap();
        assert_eq!((folded.covers, folded.topic.as_str()), (2, "login"));
        assert!(folded.text.ends_with("We fixed login."));
        assert!(folded.text.starts_with("What the user asked:\n- about login"));
        assert!(folded.after < folded.before);
        assert_eq!(session_header(&heads.recv().unwrap()), Some(context().session.to_string().as_str()));
        let sent = asked.recv().unwrap();
        let ask = sent["messages"].as_array().unwrap();
        assert_eq!(ask.len(), 4, "system, the oldest section, the prompt: {ask:?}");
        assert_eq!(ask[3]["content"], crate::fold::FOLD_PROMPT);
        assert!(ask[1]["content"].as_str().unwrap().contains("about login"));
        entries.push(Entry::Section {
            text: folded.text,
            covers: folded.covers,
            topic: folded.topic,
        });
        let replayed = history(&entries);
        assert_eq!(replayed.len(), 6);
        assert!(replayed[1]["content"].as_str().unwrap().contains("We fixed login."));
        assert!(replayed[2]["content"].as_str().unwrap().contains("about billing"));
    }

    #[tokio::test]
    async fn rolling_compaction_stays_off_when_compact_at_is_zero() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let read = |id: &str| crowded(call(id, "read_file", json!({"path": "a.txt"})));
        let (url, asked) = stub(vec![vec![read("c1")], vec![read("c2")], vec![say("ok")]]);
        let native =
            Native::new(Model { url, model: "m".into(), compact_at: 0, ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "read a.txt", &io).await.unwrap();
        assert_eq!(asked.try_iter().count(), 3);
        assert!(!io.events().iter().any(|e| matches!(e, Event::Summary(_))));
    }

    #[tokio::test]
    async fn the_request_body_carries_role_and_content_without_the_stored_source() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("ok")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let history = vec![Entry::Wire {
            messages: vec![Sent {
                message: json!({"role": "user", "content": "judge it"}),
                said: Said::Typed { attachments: Vec::new(), from: vec!["judge ab12".into()] },
                media: Vec::new(),
            }],
        }];
        assert_eq!(
            super::history(&history)[0][agentbench_core::notice::SOURCE_KEY],
            json!(["judge ab12"])
        );
        let io = TestIo::new(Arc::new(FakeApi));
        native.run(&history_turn(dir.path(), &c, "go", &history), &io).await.unwrap();
        let body = asked.recv().unwrap();
        for m in body["messages"].as_array().unwrap() {
            assert!(m.get(agentbench_core::notice::SOURCE_KEY).is_none(), "{m}");
        }
        assert!(body.to_string().contains("judge it"));
    }

    #[test]
    fn a_summary_replaces_what_came_before_it() {
        let entries = wire(&[
            Entry::user("old"),
            Entry::Summary { text: "we fixed login".into() },
            Entry::user("next"),
        ]);
        assert_eq!(history(&entries), [json!({"role": "user", "content": "next"})]);
    }

    #[tokio::test]
    async fn a_fresh_log_after_a_summary_opens_with_it_as_the_first_user_message() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("ok")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let entries = vec![Entry::user("old"), Entry::Summary { text: "we fixed login".into() }];
        let io = TestIo::new(Arc::new(FakeApi));
        let turn = Turn {
            prompt: "next",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &entries,
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let sent = asked.recv().unwrap()["messages"].as_array().unwrap().clone();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0]["role"], "system");
        assert_eq!(
            sent[1],
            json!({"role": "user", "content": format!("{SUMMARY_PREAMBLE}\n\nwe fixed login")})
        );
        assert_eq!(sent[2], json!({"role": "user", "content": "next"}));
        assert_eq!(sent_by(&io)[..3], sent[..], "the opening is kept for the turn after");
    }

    #[test]
    fn old_entries_become_the_messages_they_were_replayed_as() {
        let entries = wire(&[
            Entry::user("hi"),
            Entry::Thinking { text: "hmm".into() },
            Entry::Tool {
                call_id: "c".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
                output: Some("a".into()),
                error: false, live: None, media: Vec::new()
            },
            Entry::Assistant { text: "there is a".into() },
        ]);
        let h = history(&entries);
        assert_eq!(h.len(), 4);
        assert_eq!(h[0], json!({"role": "user", "content": "hi"}));
        let call = &h[1]["tool_calls"][0];
        assert_eq!(call["id"], "c");
        assert_eq!(call["function"]["name"], "bash");
        assert_eq!(call["function"]["arguments"], r#"{"command":"ls"}"#);
        assert_eq!(h[2], json!({"role": "tool", "tool_call_id": "c", "content": "a"}));
        assert!(
            !h.iter().any(|m| m["content"].as_str().is_some_and(|c| c.contains("called bash"))),
            "a past call is not written out as prose the model would copy"
        );
    }

    #[tokio::test]
    async fn a_migrated_chat_gets_its_system_prompt_first_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("ok")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let c = context();
        let entries = wire(&[Entry::user("hi"), Entry::Assistant { text: "hello".into() }]);
        let io = TestIo::new(Arc::new(FakeApi));
        let turn = Turn {
            prompt: "again",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: None,
            resume: None,
            history: &entries,
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let sent = asked.recv().unwrap()["messages"].as_array().unwrap().clone();
        assert_eq!(sent[0]["role"], "system");
        assert_eq!(sent[1], json!({"role": "user", "content": "hi"}));
        let mut all = entries.clone();
        all.extend(rows_from(&io));
        assert_eq!(history(&all)[..sent.len()], sent[..], "the system row comes first on replay");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_edit_shaped_bash_command_still_runs_and_gets_a_note() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "old\n").unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let out = native
            .tool("bash", &json!({"command": "sed -i 's/old/new/' a.rs && echo ran"}), &ws, &c, &io)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("a.rs")).unwrap(), "new\n");
        assert!(out.contains("ran") && out.contains("[exit 0"), "{out}");
        assert!(out.contains("edit_file") && out.contains("It ran as usual"), "{out}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Usage(u) if u.bash_edits == 1)));
        let plain = native
            .tool("bash", &json!({"command": "echo hi > /tmp/agentbench-steer-test.txt"}), &ws, &c, &io)
            .await
            .unwrap();
        assert!(!plain.contains("[note"), "{plain}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_long_sleep_is_refused_and_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let err = native
            .tool("bash", &json!({"command": "touch ran; sleep 300; cat x"}), &ws, &c, &io)
            .await
            .unwrap_err();
        assert!(err.contains("Don't sleep to wait for work") && err.contains("until"), "{err}");
        assert!(!dir.path().join("ran").exists());
        assert!(io.events().iter().any(|e| matches!(e, Event::Usage(u) if u.bash_sleeps == 1)));
        let ok = native.tool("bash", &json!({"command": "sleep 2; echo ok"}), &ws, &c, &io).await.unwrap();
        assert!(ok.contains("ok"), "{ok}");
        std::fs::write(dir.path().join("w.sh"), "sleep 0.1\necho scripted\n").unwrap();
        let ok = native.tool("bash", &json!({"command": "bash w.sh"}), &ws, &c, &io).await.unwrap();
        assert!(ok.contains("scripted"), "{ok}");
    }

    #[cfg(unix)]
    struct Refuses;

    #[cfg(unix)]
    impl Api for Refuses {
        fn call(&self, tool: &str, args: &Value, _session: agentbench_core::SessionId) -> Result<Value, String> {
            let guards = args["args"].to_string().contains("guards.toml");
            if tool == "check_guard" && guards {
                return Ok(json!({ "hit": "no-guard-file-edits", "message": "ask the supervisor", "ask": false }));
            }
            Ok(json!({ "hit": null }))
        }
    }

    #[cfg(unix)]
    struct RefusesShellWrites;

    #[cfg(unix)]
    impl Api for RefusesShellWrites {
        fn call(&self, tool: &str, args: &Value, _session: agentbench_core::SessionId) -> Result<Value, String> {
            if tool == "check_guard" && args["args"]["command"].as_str().is_some_and(|c| c.contains("ran")) {
                return Ok(json!({ "hit": "own-worktree", "message": "use your worktree", "ask": false }));
            }
            Ok(json!({ "hit": null }))
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_way_of_running_a_command_asks_the_guard_first() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(RefusesShellWrites));
        let native = Native::new(Model::default());
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "one").unwrap();
        let edit = json!({"path": file.to_str().unwrap(), "edits": [{"oldText": "one", "newText": "two"}], "then": "touch ran"});
        for (name, args) in [
            ("bash", json!({"command": "touch ran"})),
            ("bash", json!({"cmd": "touch ran"})),
            ("bash", json!({"command": "touch ran", "background": true})),
            ("edit_file", edit),
        ] {
            let out = native.tool(name, &args, &ws, &c, &io).await;
            assert!(out.as_ref().is_err_and(|e| e.contains("own-worktree")), "{name} {args}: {out:?}");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!dir.path().join("ran").exists(), "a refused command never ran");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one", "a refused `then` leaves the file alone");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_guard_rule_refuses_a_file_tool_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(Refuses));
        let native = Native::new(Model::default());
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let path = dir.path().join("guards.toml");
        let args = json!({"path": path.to_str().unwrap(), "content": "x"});
        let e = native.tool("write_file", &args, &ws, &c, &io).await.unwrap_err();
        assert!(e.contains("refused by the guard rule `no-guard-file-edits`"), "{e}");
        assert!(!path.exists(), "the refused write never touched the file");
        native.tool("write_file", &json!({"path": dir.path().join("a.txt").to_str().unwrap(), "content": "x"}), &ws, &c, &io).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_check_rerun_after_an_edit_is_warned_and_a_fast_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.sh"), "sleep 2\n").unwrap();
        std::fs::write(dir.path().join("ls.sh"), "true\n").unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::new(Model { slow_secs: 1, ..Model::default() });
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let bash = |cmd: &'static str| json!({"command": cmd});
        let first = native.tool("bash", &bash("bash check.sh"), &ws, &c, &io).await.unwrap();
        assert!(first.contains("[slow: this took ") && !first.contains("after each change"), "{first}");
        let quick = native.tool("bash", &bash("bash ls.sh"), &ws, &c, &io).await.unwrap();
        assert!(!quick.contains("[slow"), "{quick}");
        native.tool("write_file", &json!({"path": "a.txt", "content": "x"}), &ws, &c, &io).await.unwrap();
        let again = native.tool("bash", &bash("bash check.sh"), &ws, &c, &io).await.unwrap();
        assert!(again.contains("[slow: this took ") && again.contains("s. Do the rest of the edits first and run this once at the end, not after each change.]"), "{again}");
        let exit_then_line = again.find("[exit 0").unwrap() < again.find("[slow").unwrap();
        assert!(exit_then_line, "{again}");
        let mut heavy = c.clone();
        heavy.command_heavy = true;
        let tool = native.tool("bash", &json!({"command": "bash ls.sh"}), &ws, &heavy, &io).await.unwrap();
        assert!(tool.contains("[exit 0"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_background_check_is_warned_once_while_running_and_once_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.sh"), "sleep 3\n").unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::new(Model { slow_secs: 1, ..Model::default() });
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        native.tool("bash", &json!({"command": "bash check.sh", "background": true}), &ws, &c, &io).await.unwrap();
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let args = json!({"handle": "job-1", "wait_s": 0});
        let running = native.tool("bash_output", &args, &ws, &c, &io).await.unwrap();
        assert!(running.contains("still running") && running.contains("[slow: job-1 is still running after"), "{running}");
        let again = native.tool("bash_output", &args, &ws, &c, &io).await.unwrap();
        assert!(!again.contains("[slow"), "{again}");
        let done = native.tool("bash_output", &json!({"handle": "job-1", "until": "exit", "wait_s": 30}), &ws, &c, &io).await.unwrap();
        assert!(done.contains("exited 0") && !done.contains("[slow"), "{done}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_long_bash_output_wait_is_not_cut_off_by_the_plain_tool_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            vec![call("c1", "bash", json!({"command": "sleep 1; echo b", "background": true}))],
            vec![call("c2", "bash_output", json!({"handle": "job-1", "until": "exit", "wait_s": 1800}))],
            vec![say("moved on")],
        ]);
        let native = Native {
            patience: Patience {
                tool: Duration::from_millis(300),
                ..impatient(url.clone()).patience
            },
            ..Native::new(Model { url, model: "m".into(), ..Model::default() })
        };
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let ended: Vec<(String, bool)> = io
            .events()
            .into_iter()
            .filter_map(|e| match e {
                Event::ToolEnd { name, output, error, .. } if name == "bash_output" => Some((output, error)),
                _ => None,
            })
            .collect();
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert!(!ended[0].1 && ended[0].0.contains("exited 0"), "{}", ended[0].0);
    }

    #[test]
    fn a_bash_output_wait_sets_the_tool_limit() {
        let plain = Duration::from_secs(630);
        assert_eq!(tool_limit("bash", &json!({"command": "x"}), plain), plain);
        assert_eq!(tool_limit("bash_output", &json!({"handle": "job-1"}), plain), plain);
        assert_eq!(
            tool_limit("bash_output", &json!({"handle": "job-1", "wait_s": 30}), plain),
            plain
        );
        assert_eq!(
            tool_limit("bash_output", &json!({"handle": "job-1", "until": "exit", "wait_s": 1800}), plain),
            Duration::from_secs(OUTPUT_UNTIL_MAX) + WAIT_GRACE
        );
        assert_eq!(
            tool_limit("bash_output", &json!({"handle": "job-1", "wait_s": 1800}), plain),
            plain
        );
        assert_eq!(tool_limit("ask_user", &json!({"question": "?"}), plain), Duration::MAX);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_output_until_exit_waits_past_the_plain_cap_and_wakes_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        native
            .tool("bash", &json!({"command": "echo a; sleep 1; echo b", "background": true}), &ws, &c, &io)
            .await
            .unwrap();
        let began = std::time::Instant::now();
        let out = native
            .tool("bash_output", &json!({"handle": "job-1", "until": "exit", "wait_s": 600}), &ws, &c, &io)
            .await
            .unwrap();
        assert!(out.contains("exited 0") && out.contains('b'), "{out}");
        assert!(began.elapsed() < agent_core::testing::LOADED_CEILING);
        let bad = native
            .tool("bash_output", &json!({"handle": "job-1", "until": "("}), &ws, &c, &io)
            .await
            .unwrap_err();
        assert!(bad.contains("until"), "{bad}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_bash_tool_lets_a_memory_hungry_command_finish_when_no_memory_mb_is_given() {
        let _units = agent_core::jobs::scope::tracked_units();
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let grab = "python3 -c 'b = bytearray(1536 << 20); b[::4096] = bytes(len(b[::4096])); import time; time.sleep(3); print(len(b) >> 20)'";
        let out = native.tool("bash", &json!({"command": grab}), &ws, &c, &io).await.unwrap();
        assert!(out.contains("1536") && out.contains("[exit 0"), "{out}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_bash_tool_caps_background_jobs_by_memory_mb() {
        let _units = agent_core::jobs::scope::tracked_units();
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let cap_mb = 64u64;
        let grab_over_cap_factor = 5u64;
        let grab = format!(
            "python3 -c 'b = bytearray({} << 20); import time; time.sleep(30)'",
            cap_mb * grab_over_cap_factor
        );
        native
            .tool("bash", &json!({"command": grab, "background": true, "memory_mb": cap_mb}), &ws, &c, &io)
            .await
            .unwrap();
        let out = native
            .tool("bash_output", &json!({"handle": "job-1", "until": "exit", "wait_s": 30}), &ws, &c, &io)
            .await
            .unwrap();
        let own = out.contains("killed: used") && out.contains("over memory_mb 64");
        let kernel = out.contains(agent_core::jobs::KERNEL_KILL_PREFIX);
        assert!(own || kernel, "{out}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn edit_file_runs_then_only_after_a_good_edit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world\n").unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let native = Native::default();
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let ok = native
            .tool(
                "edit_file",
                &json!({"path": "a.txt", "edits": [{"oldText": "world", "newText": "there"}], "then": "cat a.txt"}),
                &ws,
                &c,
                &io,
            )
            .await
            .unwrap();
        assert!(ok.contains("+there") && ok.contains("$ cat a.txt"), "{ok}");
        assert!(ok.contains("hello there\n\n[exit 0"), "{ok}");
        let bad = native
            .tool(
                "edit_file",
                &json!({"path": "a.txt", "edits": [{"oldText": "nope", "newText": "x"}], "then": "touch ran"}),
                &ws,
                &c,
                &io,
            )
            .await
            .unwrap_err();
        assert!(bad.contains("not in a.txt"), "{bad}");
        assert!(!dir.path().join("ran").exists());
        assert!(io.events().iter().any(|e| matches!(e, Event::Usage(u) if u.file_edits == 1)));
    }

    #[cfg(unix)]
    fn tails(io: &TestIo) -> Vec<String> {
        io.events()
            .iter()
            .filter_map(|e| match e {
                Event::ToolOutput { call_id, tail, .. } if call_id == "live" => Some(tail.clone()),
                _ => None,
            })
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_way_of_running_a_command_streams_its_last_lines_while_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "world").unwrap();
        std::fs::write(
            dir.path().join("say.sh"),
            "for i in 1 2 3 4 5 6; do printf '\\033[32mline %s\\033[0m\\n' $i; done\nsleep 0.1\necho oops >&2\nsleep 1.6\n",
        )
        .unwrap();
        let native = Native::new(Model::default());
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let cases = [
            ("bash", json!({"command": "bash say.sh"})),
            ("edit_file", json!({"path": "a.txt", "edits": [{"oldText": "world", "newText": "there"}], "then": "bash say.sh"})),
            ("bash_output", json!({"handle": "job-1", "until": "exit", "wait_s": 30})),
        ];
        for (name, args) in cases {
            let io = TestIo::new(Arc::new(FakeApi));
            if name == "bash_output" {
                native.tool("bash", &json!({"command": "bash say.sh", "background": true}), &ws, &c, &io).await.unwrap();
            }
            let call = ("live".to_string(), name.to_string());
            crate::live::CALL.scope(call, native.tool(name, &args, &ws, &c, &io)).await.unwrap();
            let seen = tails(&io);
            assert_eq!(seen.last().map(String::as_str), Some("line 4\nline 5\nline 6\noops"), "{name}: {seen:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_secret_printed_in_two_pieces_never_shows_in_the_live_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("say.sh"), "printf 'key hunter2-very'; sleep 1.2; echo '-private-value'; sleep 1.2\n").unwrap();
        let native = Native::new(Model::default());
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        native.secrets.set(&c.session.to_string(), "KEY", "hunter2-very-private-value");
        let io = TestIo::new(Arc::new(FakeApi));
        let call = ("live".to_string(), "bash".to_string());
        crate::live::CALL.scope(call, native.tool("bash", &json!({"command": "bash say.sh"}), &ws, &c, &io)).await.unwrap();
        let seen = tails(&io);
        let masked = format!("key {}", crate::secrets::placeholder("KEY"));
        assert_eq!(seen.last(), Some(&masked), "{seen:?}");
        assert!(seen.iter().all(|t| !t.contains("hunter")), "{seen:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "records the stream the app stills use and measures a flood"]
    async fn record_a_bash_stream_and_measure_a_flood() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"billing\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "#[test]\nfn adds() {}\n#[test]\nfn credit_is_recorded() { assert_eq!(1, 2, \"no ledger row for the credit that was just applied to the balance of this user account, so the billing page shows the wrong total\") }\n",
        )
        .unwrap();
        let native = Native::new(Model::default());
        let ws = Workspace::open(dir.path()).unwrap();
        let c = context();
        let run = |command: String| {
            let (native, ws, c) = (&native, &ws, &c);
            async move {
                let io = TestIo::new(Arc::new(FakeApi));
                let call = ("live".to_string(), "bash".to_string());
                let began = Instant::now();
                let ran = crate::live::CALL.scope(call, native.tool("bash", &json!({"command": command}), ws, c, &io)).await;
                (tails(&io), ran.unwrap_or_else(|e| e), began.elapsed())
            }
        };
        let (seen, ran, _) = run("export CARGO_TARGET_DIR=$PWD/t; cargo test --color always --no-run; sleep 1.2; cargo test --color always 2>&1".into()).await;
        let scrubbed = |text: &str| text.replace(&dir.path().display().to_string(), "/work/billing");
        let recorded = json!({"tails": seen.iter().map(|t| scrubbed(t)).collect::<Vec<_>>(), "output": scrubbed(&ran)});
        let to = std::env::var("RECORD_BASH_STREAM").expect("set RECORD_BASH_STREAM to the fixture to write");
        std::fs::write(to, serde_json::to_string_pretty(&recorded).unwrap() + "\n").unwrap();
        let (seen, ran, took) = run("end=$((SECONDS+5)); while [ $SECONDS -lt $end ]; do n=$((n+1)); echo \"compiling unit $n of a very large workspace\"; done".into()).await;
        let bytes: usize = seen.iter().map(String::len).sum();
        eprintln!("flood: {} updates, {bytes} bytes of tails in {took:?}, result {} bytes", seen.len(), ran.len());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_runs_in_the_worktree_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let ok = bash(dir.path(), "pwd; echo $AGENTBENCH_SESSION", None, Default::default(), agent_core::shell::Shell::current(), &c, &io).await.unwrap();
        assert!(
            ok.contains(&dunce::canonicalize(dir.path()).unwrap().display().to_string())
                || ok.contains(&dir.path().display().to_string())
        );
        assert!(ok.contains(&format!("\n{}\n", crate::test_session())));
        let bad = bash(dir.path(), "echo oops >&2; exit 3", None, Default::default(), agent_core::shell::Shell::current(), &c, &io).await.unwrap_err();
        assert!(bad.contains("oops") && bad.contains("exit 3"), "{bad}");
        let slow = bash(dir.path(), "sleep 5", Some(1), Default::default(), agent_core::shell::Shell::current(), &c, &io).await.unwrap_err();
        assert!(slow.contains("killed after 1s"), "{slow}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_calls_ended_normally_timed_out_or_with_a_background_job_leave_no_descriptor() {
        if std::env::var("AGENTBENCH_BASH_FD_CHILD").is_err() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "native::tests::bash_calls_ended_normally_timed_out_or_with_a_background_job_leave_no_descriptor", "--nocapture"])
                .env("AGENTBENCH_BASH_FD_CHILD", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
        let sh = agent_core::shell::Shell::current;
        let _ = bash(dir.path(), "true", None, Default::default(), sh(), &c, &io).await;
        let before = count();
        for i in 0..200 {
            let command = match i % 10 {
                0 => "sleep 30 &\necho started",
                1..=4 => "sleep 30",
                _ => "echo hi",
            };
            let stop = tokio_util::sync::CancellationToken::new();
            if (1..=4).contains(&(i % 10)) {
                let later = stop.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    later.cancel();
                });
            }
            let _ = bash_run(dir.path(), command, Duration::from_secs(30), Default::default(), sh(), c.session, &c.env(), &stop).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let after = count();
        assert!(after <= before + 2, "200 bash calls, 80 of them cancelled and 20 with a background job, left {} descriptors", after.saturating_sub(before));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_returns_when_a_background_job_keeps_the_pipes_open() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let ran = bash(dir.path(), "echo before; cd . && exec sleep 600 & echo $! > job; echo after", None, Default::default(), agent_core::shell::Shell::current(), &c, &io)
            .await
            .unwrap();
        assert!(ran.contains("before") && ran.contains("after"), "{ran}");
        let job = std::fs::read_to_string(dir.path().join("job")).unwrap();
        let kill = |signal: &str| std::process::Command::new("kill").args([signal, job.trim()]).status().unwrap().success();
        assert!(kill("-0"), "the job was over by the time bash returned");
        kill("-KILL");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_signals_its_group_keeps_its_output_and_a_nonzero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let err = bash(dir.path(), "echo before; kill -TERM 0; sleep 1; echo after", None, Default::default(), agent_core::shell::Shell::current(), &c, &io)
            .await
            .unwrap_err();
        assert!(err.contains("before") && !err.contains("after"), "{err}");
        assert!(err.contains("[exit 143 "), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_kills_its_own_group_by_pid_reports_the_signal() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let err = bash(dir.path(), "echo before; kill -TERM -$(ps -o pgid= $$ | tr -d ' '); sleep 1", None, Default::default(), agent_core::shell::Shell::current(), &c, &io)
            .await
            .unwrap_err();
        assert!(err.contains("before") && err.contains("[exit 143 "), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pkill_f_matching_its_own_command_line_reports_the_signal() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let err = bash(dir.path(), "echo trying; pkill -f 'vite preview t1824'; echo after", None, Default::default(), agent_core::shell::Shell::current(), &c, &io)
            .await
            .unwrap_err();
        assert!(err.contains("trying") && !err.contains("after") && err.contains("[exit 143 "), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_command_is_killed_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let marker = dir.path().join("child");
        let cmd = format!("(sleep 3; touch {}) & sleep 30", marker.display());
        let err = bash(dir.path(), &cmd, Some(1), Default::default(), agent_core::shell::Shell::current(), &c, &io).await.unwrap_err();
        assert!(err.contains("killed after 1s"), "{err}");
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!marker.exists());
    }

    #[test]
    fn the_window_is_found_under_whatever_name_a_server_uses() {
        assert_eq!(window_in(&json!({"id": "m", "max_model_len": 32768})), Some(32768));
        assert_eq!(window_in(&json!({"id": "m", "context_length": 200000})), Some(200000));
        assert_eq!(window_in(&json!({"id": "m", "meta": {"n_ctx": 4096}})), Some(4096));
        assert_eq!(window_in(&json!({"id": "m"})), None);
        let shown = json!({"model_info": {"general.name": "x", "llama.context_length": 8192}});
        assert_eq!(ollama_window(&shown), Some(8192));
    }

    /// Serves one canned JSON body per path; anything else is a 404.
    fn json_server(routes: Vec<(&'static str, &'static str)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                let (status, body) = routes
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map_or(("404 Not Found", "{}"), |(_, b)| ("200 OK", *b));
                let kind = if body.starts_with('<') { "text/html" } else { "application/json" };
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        url
    }

    fn serving_at(url: String, name: &str) -> Model {
        Model { url, model: name.into(), ..Model::default() }
    }

    #[tokio::test]
    async fn the_window_is_what_the_server_says_for_that_model() {
        let probe = Duration::from_secs(5);
        let url = json_server(vec![(
            "/v1/models",
            r#"{"data":[{"id":"other","max_model_len":1000},{"id":"mine","max_model_len":65536}]}"#,
        )]);
        assert_eq!(window_of(&serving_at(url, "mine"), probe).await, 65536);
    }

    #[tokio::test]
    async fn llama_cpp_and_ollama_say_it_elsewhere() {
        let probe = Duration::from_secs(5);
        let url = json_server(vec![
            ("/v1/models", r#"{"data":[{"id":"gguf"}]}"#),
            ("/props", r#"{"default_generation_settings":{"n_ctx":16384}}"#),
        ]);
        assert_eq!(window_of(&serving_at(url, "gguf"), probe).await, 16384);
        let url =
            json_server(vec![("/api/show", r#"{"model_info":{"qwen2.context_length":40960}}"#)]);
        assert_eq!(window_of(&serving_at(url, "qwen"), probe).await, 40960);
    }

    #[tokio::test]
    async fn a_server_that_does_not_say_gets_the_default() {
        let url = json_server(vec![("/v1/models", r#"{"data":[{"id":"quiet"}]}"#)]);
        let got = window_of(&serving_at(url, "quiet"), Duration::from_secs(5)).await;
        assert_eq!(got, agentbench_core::DEFAULT_CONTEXT);
        let got =
            window_of(&serving_at("http://127.0.0.1:1/v1".into(), "gone"), Duration::from_secs(5))
                .await;
        assert_eq!(got, agentbench_core::DEFAULT_CONTEXT);
    }

    #[tokio::test]
    async fn a_slow_model_list_is_still_read() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                std::thread::sleep(Duration::from_millis(4500));
                let body = r#"{"data":[{"id":"code","context_length":1048576}]}"#;
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        assert_eq!(window_of(&serving_at(url, "code"), PROBE).await, 1048576);
    }

    #[test]
    fn the_default_window_is_a_million() {
        assert_eq!(agentbench_core::DEFAULT_CONTEXT, 1_000_000);
    }

    #[tokio::test]
    async fn a_server_serving_one_model_under_another_name_gives_its_window() {
        let url = json_server(vec![(
            "/v1/models",
            r#"{"data":[{"id":"orcarouter/Qwen3.8-27B-Uncensored-NVFP4","context_length":512000}]}"#,
        )]);
        let got = window_of(&serving_at(url, "qwen3.8-27b"), Duration::from_secs(5)).await;
        assert_eq!(got, 512000);
    }

    #[tokio::test]
    async fn the_model_is_matched_ignoring_case_and_its_provider_prefix() {
        let probe = Duration::from_secs(5);
        let list = r#"{"data":[{"id":"other","context_length":1000},{"id":"orcarouter/Qwen3-32B","context_length":262144}]}"#;
        let url = json_server(vec![("/v1/models", list)]);
        assert_eq!(window_of(&serving_at(url, "ORCAROUTER/qwen3-32b"), probe).await, 262144);
        let url = json_server(vec![("/v1/models", list)]);
        assert_eq!(window_of(&serving_at(url, "qwen3-32b"), probe).await, 262144);
        let url = json_server(vec![("/v1/models", list)]);
        let got = window_of(&serving_at(url, "qwen"), probe).await;
        assert_eq!(got, agentbench_core::DEFAULT_CONTEXT);
    }

    #[tokio::test]
    async fn a_web_page_at_props_is_not_engine_properties() {
        let url = json_server(vec![
            ("/v1/models", r#"{"data":[{"id":"a"},{"id":"b"}]}"#),
            ("/props", "<!doctype html><html><body>app</body></html>"),
            ("/api/show", "<!doctype html><html><body>app</body></html>"),
        ]);
        let got = window_of(&serving_at(url, "c"), Duration::from_secs(5)).await;
        assert_eq!(got, agentbench_core::DEFAULT_CONTEXT);
    }

    #[tokio::test]
    async fn the_model_list_is_read_from_the_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Some(Ok(mut s)) = listener.incoming().next() {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                assert!(head.starts_with("get /v1/models"), "{head}");
                assert!(head.contains("authorization: bearer k"), "{head}");
                let body = r#"{"data":[{"id":"b"},{"id":"a"},{"id":"a"}]}"#;
                let _ = s.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            }
        });
        assert_eq!(models(&url, "k").await.unwrap(), ["a", "b"]);
    }

    #[tokio::test]
    async fn pi_shaped_calls_and_bad_json_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello world\n").unwrap();
        let (url, asked) = stub(vec![
            vec![call(
                "c1",
                "edit",
                json!({"path": "a.txt", "edits": [{"oldText": "world", "newText": "agentbench"}]}),
            )],
            vec![
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c2","function":{"name":"read_file","arguments":"{\"path\": "}}]}}]}),
            ],
            vec![call("c3", "frobnicate", json!({}))],
            vec![say("done")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello agentbench\n"
        );
        let ends: Vec<(String, bool, String)> = io
            .events()
            .into_iter()
            .filter_map(|e| match e {
                Event::ToolEnd { name, error, output, .. } => Some((name, error, output)),
                _ => None,
            })
            .collect();
        assert!(!ends[0].1, "pi's edit shape works: {}", ends[0].2);
        assert!(ends[0].2.contains("+agentbench"), "{}", ends[0].2);
        assert!(ends[1].1 && ends[1].2.contains("not valid JSON"), "{}", ends[1].2);
        assert!(ends[2].1 && ends[2].2.contains("the tools are:"), "{}", ends[2].2);
        let _ = asked.recv();
    }

    /// A server that hangs up on its first `drops` connections, then answers.
    fn flaky(drops: usize, events: Vec<Value>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..drops {
                let Ok((s, _)) = listener.accept() else { return };
                drop(s);
            }
            let _ = tx.send(listener);
        });
        std::thread::spawn(move || {
            if let Ok(listener) = rx.recv() {
                stub_on(listener, vec![events]);
            }
        });
        url
    }

    #[tokio::test]
    async fn a_dropped_connection_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let url = flaky(2, vec![say("hello")]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(1_900_000_000_000);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let events = io.events();
        let notices = events
            .iter()
            .filter(|e| matches!(e, Event::Outage(n) if n.contains("provider unreachable")))
            .count();
        assert_eq!(notices, 2);
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "hello")));
    }

    /// The real trigger: a router answers 200 and then sends its refusal as the first event of
    /// the stream, as yalr does for audio sent to a model that takes none ("Anthropic does not
    /// accept audio input"). It used to read as an empty reply, so the turn ended in silence.
    #[tokio::test]
    async fn an_error_sent_inside_the_stream_fails_the_turn_with_its_words() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = json!({"error": {
            "message": "Provider error: Unsupported by provider: Anthropic does not accept audio input",
            "type": "router_error"
        }});
        let (url, _) = stub(vec![vec![refusal]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "listen to this", &io).await.unwrap_err();
        assert!(e.contains("does not accept audio input"), "{e}");
    }

    #[tokio::test]
    async fn a_refusal_finish_fails_the_turn_with_the_models_words() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![
            say("I can't help with that request."),
            finished("refusal"),
        ]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "do it", &io).await.unwrap_err();
        assert!(e.contains("refus") && e.contains("I can't help with that request."), "{e}");
    }

    #[tokio::test]
    async fn a_refusal_field_is_shown_when_there_is_no_text() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![
            json!({"choices":[{"delta":{"refusal":"Policy says no."}}]}),
            finished("content_filter"),
        ]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "do it", &io).await.unwrap_err();
        assert!(e.contains("content_filter") && e.contains("Policy says no."), "{e}");
    }

    #[tokio::test]
    async fn retries_give_up_and_report_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![]; 1 + RETRIES as usize]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(!e.is_empty());
        let notices = io
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Warning(n) if n.contains("retrying")))
            .count();
        assert_eq!(notices, RETRIES as usize);
    }

    /// A server that, for its first `hangs` connections, sends the headers and the start
    /// of a reply and then goes silent without closing, as a dropped network does. After
    /// that it answers normally.
    fn hangs_midway(hangs: usize, events: Vec<Value>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for _ in 0..hangs {
                let Ok((mut s, _)) = listener.accept() else { return };
                let mut buf = [0u8; 65536];
                let _ = s.read(&mut buf);
                let first = format!("data: {}\n\n", say("thinking about it"));
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n",
                    first.len()
                );
                let _ = s.flush();
                held.push(s);
            }
            let _ = tx.send(listener);
            std::thread::sleep(Duration::from_secs(600));
            drop(held);
        });
        std::thread::spawn(move || {
            if let Ok(listener) = rx.recv() {
                stub_on(listener, vec![events]);
            }
        });
        url
    }

    /// A server that accepts the connection and never answers at all.
    fn never_answers() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in listener.incoming().flatten() {
                held.push(s);
            }
        });
        url
    }

    fn impatient(url: String) -> Native {
        Native {
            patience: Patience {
                headers: Duration::from_millis(400),
                stall: Duration::from_millis(400),
                probe: Duration::ZERO,
                tool: Duration::from_secs(600),
            },
            ..Native::new(Model { url, model: "m".into(), ..Model::default() })
        }
    }

    #[tokio::test]
    async fn a_stream_that_goes_silent_is_dropped_and_sent_again() {
        let dir = tempfile::tempdir().unwrap();
        let native = impatient(hangs_midway(1, vec![say("hello")]));
        let io = TestIo::new(Arc::new(FakeApi));
        let started = Instant::now();
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert!(started.elapsed() < agent_core::testing::LOADED_CEILING, "took {:?}", started.elapsed());
        let events = io.events();
        assert!(
            events.iter().any(|e| matches!(e, Event::Warning(n) if n.contains("went quiet") && n.contains("retrying"))),
            "{events:?}"
        );
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "hello")));
    }

    fn thought(text: &str) -> Value {
        json!({"choices":[{"delta":{"reasoning_content":text}}]})
    }

    fn finished(reason: &str) -> Value {
        json!({"choices":[{"delta":{},"finish_reason":reason}]})
    }

    /// A server that streams `events` and then closes the connection without `[DONE]`, as a
    /// proxy does when it cuts a request that thought for too long.
    fn cuts_off_after(cuts: usize, events: Vec<Value>, then: Vec<Value>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..cuts {
                let Ok((mut s, _)) = listener.accept() else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).unwrap_or(0) != 1 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let length = String::from_utf8_lossy(&head)
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                let _ = s.read_exact(&mut body);
                let mut sse = String::new();
                for e in &events {
                    sse.push_str(&format!("data: {e}\n\n"));
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
            }
            stub_on(listener, vec![then]);
        });
        url
    }

    #[tokio::test]
    async fn a_stream_cut_off_while_thinking_is_sent_again_not_taken_as_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let url =
            cuts_off_after(1, vec![thought("planning the whole hotel")], vec![say("built it")]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let events = io.events();
        assert!(
            events.iter().any(|e| matches!(e, Event::Warning(n) if n.contains("ended early") && n.contains("retrying"))),
            "{events:?}"
        );
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "built it")));
    }

    const UNPARSED: [&str; 4] = [
        "\n\n<｜DSML｜ invoke name=\"bash\">\n<｜DSML｜ parameter name=\"command\" string=\"true\">ls</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>",
        "<<DSMLL｜tool▁ool▁_call｜>",
        "</think>｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>",
        "I will look.\n<｜DSML｜<｜DSML｜ invoke name=\"bash\">",
    ];

    fn in_pieces(text: &str) -> Vec<Value> {
        text.chars().map(|c| say(&c.to_string())).collect()
    }

    fn streamed(io: &TestIo) -> String {
        io.events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn tool_markup_left_as_text_is_sent_again_not_shown_as_the_reply() {
        for shape in UNPARSED {
            let dir = tempfile::tempdir().unwrap();
            let (url, _) = stub(vec![in_pieces(shape), vec![say("built it")]]);
            let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, dir.path(), "go", &io).await.unwrap();
            let said = streamed(&io);
            assert!(said.ends_with("built it") && !said.contains('｜'), "{shape}: {said}");
            assert!(
                io.events().iter().any(|e| matches!(e, Event::Warning(n) if n.contains("tool call markup"))),
                "{shape}"
            );
        }
    }

    #[tokio::test]
    async fn a_reply_of_tool_call_text_gets_a_notice_and_the_turn_goes_on() {
        for shape in crate::markup::tests::TOOL_TEXT {
            let dir = tempfile::tempdir().unwrap();
            let (url, asked) = stub(vec![in_pieces(shape), vec![say("built it")]]);
            let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, dir.path(), "go", &io).await.unwrap();
            assert_eq!(streamed(&io), "built it", "{shape}");
            let asked: Vec<Value> = asked.try_iter().collect();
            let last = asked[1]["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last, &json!({ "role": "user", "content": TOOL_TEXT_NOTICE }), "{shape}");
        }
    }

    #[tokio::test]
    async fn a_reply_that_mentions_a_tool_tag_ends_the_turn() {
        for text in ["I ran it through <bash> and it passed.", "```\n<bash>ls</bash>\n```", "<bash>ls</bash> did not run."] {
            let dir = tempfile::tempdir().unwrap();
            let (url, asked) = stub(vec![in_pieces(text)]);
            let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, dir.path(), "go", &io).await.unwrap();
            assert_eq!(streamed(&io), text);
            assert_eq!(asked.try_iter().count(), 1, "{text}");
        }
    }

    #[tokio::test]
    async fn a_model_that_keeps_leaving_tool_markup_fails_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say(UNPARSED[1])]; 1 + RETRIES as usize]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("tool call markup"), "{e}");
        assert_eq!(streamed(&io), "");
        assert_eq!(asked.try_iter().count(), TOOL_TEXT_LIMIT as usize);
    }

    #[tokio::test]
    async fn markup_beside_a_real_call_is_dropped_and_the_call_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            vec![say("Listing.\n<｜DSML｜ oops"), call("c1", "bash", json!({"command": "true"}))],
            vec![say("built it")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(streamed(&io), "Listing.\nbuilt it");
        assert!(io.events().iter().any(|e| matches!(e, Event::ToolEnd { error: false, .. })));
    }

    #[tokio::test]
    async fn a_model_that_only_thinks_is_asked_again_then_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![thought("hmm")]; 1 + RETRIES as usize]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("no answer"), "{e}");
    }

    #[tokio::test]
    async fn a_reply_that_thinks_past_the_output_limit_is_sent_again_with_less_thinking() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![thought("a very long plan"), finished("length")],
            vec![thought("a shorter plan"), finished("length")],
            vec![say("done")],
        ]);
        let native = Native::new(Model {
            url,
            model: "m".into(),
            effort: "high".into(),
            ..Model::default()
        });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.recv().unwrap()["reasoning_effort"], "high");
        assert_eq!(asked.recv().unwrap()["reasoning_effort"], "medium");
        assert_eq!(asked.recv().unwrap()["reasoning_effort"], "low");
        assert!(io.events().iter().any(|e| matches!(e, Event::Text { delta } if delta == "done")));
    }

    #[tokio::test]
    async fn a_reply_cut_off_by_the_output_limit_is_asked_to_go_on_and_both_parts_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![say("first half, "), finished("length")],
            vec![say("second half")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let messages = second["messages"].as_array().unwrap();
        let n = messages.len();
        assert_eq!(messages[n - 2]["role"], "assistant");
        assert_eq!(messages[n - 2]["content"], "first half, ");
        assert!(messages[n - 1]["content"].as_str().unwrap().contains("Continue"));
        let said: String = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(said, "first half, second half");
    }

    #[tokio::test]
    async fn a_tool_call_cut_off_by_the_output_limit_asks_for_smaller_pieces() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![
            vec![call("c1", "write_file", json!({"path": "a"})), finished("length")],
            vec![say("ok")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        asked.recv().unwrap();
        let second = asked.recv().unwrap();
        let last = second["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(last["content"].as_str().unwrap().contains("smaller pieces"), "{last}");
        assert!(!dir.path().join("a").exists());
    }

    #[tokio::test]
    async fn a_max_tokens_setting_is_sent_with_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native =
            Native::new(Model { url, model: "m".into(), max_tokens: 4096, ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.recv().unwrap()["max_tokens"], 4096);
    }

    #[tokio::test]
    async fn running_out_of_output_tokens_is_an_error_not_a_quiet_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![thought("a very long plan"), finished("length")]; 4]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("output limit") && e.contains("/thinking low"), "{e}");
    }

    #[tokio::test]
    async fn endless_cut_off_replies_stop_with_advice() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![vec![say("more "), finished("length")]; 8]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("/thinking low"), "{e}");
    }

    #[tokio::test]
    async fn a_server_that_never_answers_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let native = impatient(never_answers());
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("no answer"), "{e}");
    }

    #[tokio::test]
    async fn stop_ends_a_silent_stream_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let native = Native {
            patience: Patience { headers: agent_core::testing::LOADED_CEILING * 2, stall: agent_core::testing::LOADED_CEILING * 2, ..Patience::default() },
            ..Native::new(Model {
                url: hangs_midway(1, vec![]),
                model: "m".into(),
                ..Model::default()
            })
        };
        let io = Arc::new(TestIo::new(Arc::new(FakeApi)));
        let stop = io.stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.cancel();
        });
        let started = Instant::now();
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert_eq!(e, "stopped");
        assert!(started.elapsed() < agent_core::testing::LOADED_CEILING, "took {:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_tool_call_that_runs_past_the_limit_is_stopped_and_the_turn_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            vec![call("c1", "wait_for_session", json!({"id": "nobody", "timeout_s": 540}))],
            vec![say("moved on")],
        ]);
        let native = Native {
            patience: Patience {
                tool: Duration::from_millis(300),
                ..impatient(url.clone()).patience
            },
            ..Native::new(Model { url, model: "m".into(), ..Model::default() })
        };
        let io = TestIo::new(Arc::new(HangingApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let events = io.events();
        let ended = events.iter().find_map(|e| match e {
            Event::ToolEnd { output, error, .. } => Some((output.clone(), *error)),
            _ => None,
        });
        let (output, error) = ended.expect("the call ended");
        assert!(error && output.contains("was stopped after"), "{output}");
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "moved on")));
    }

    #[test]
    fn a_tool_that_asks_the_user_is_not_cut_off_by_the_tool_limit() {
        for tool in ["ask_user", "request_secret", "restart_server", "risky_action", "merge_branch", "set_automation", "start_session", "set_vision"] {
            assert!(waits_for_the_user(tool), "{tool}");
        }
        assert!(!waits_for_the_user("bash"));
        assert!(!waits_for_the_user("list_issues"));
    }

    #[test]
    fn no_wait_can_outlast_the_tool_limit() {
        assert!(Duration::from_secs(WAIT_MAX) < TOOL_LIMIT);
        assert!(Duration::from_secs(BASH_MAX) < TOOL_LIMIT);
        assert_eq!(Patience::default().tool, TOOL_LIMIT);
    }

    #[test]
    fn the_default_patience_is_well_under_ten_minutes() {
        let p = Patience::default();
        assert!(p.stall <= Duration::from_secs(60), "{p:?}");
        assert!(p.headers <= Duration::from_secs(120), "{p:?}");
    }

    #[test]
    fn an_html_error_page_reads_as_one_line() {
        let page = "<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body>\r\n<center><h1>502 Bad Gateway</h1></center>\r\n<hr><center>nginx</center>\r\n</body>\r\n</html>\r\n";
        let line = error_text(reqwest::StatusCode::BAD_GATEWAY, page);
        assert_eq!(line, "502 Bad Gateway (nginx)");
        let json = r#"{"error":{"message":"bad key"}}"#;
        assert_eq!(error_text(reqwest::StatusCode::UNAUTHORIZED, json), format!("401 Unauthorized: {json}"));
    }

    #[tokio::test]
    async fn a_bad_gateway_page_is_a_short_retry_warning() {
        let page = "<html><head><title>502 Bad Gateway</title></head><body><center><h1>502 Bad Gateway</h1></center><hr><center>nginx</center></body></html>";
        let (url, _) = crate::testing::titles::server(vec![
            (502, page.into()),
            (200, format!("data: {}\n\ndata: [DONE]\n\n", say("ok"))),
        ]);
        let host = agentbench_core::host_of(&url);
        let dir = tempfile::tempdir().unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let outages: Vec<String> = io
            .events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Outage(w) if !w.is_empty() => Some(w),
                _ => None,
            })
            .collect();
        assert_eq!(outages.len(), 1, "{outages:?}");
        assert!(outages[0].contains(&host) && outages[0].contains("502 Bad Gateway (nginx)"), "{outages:?}");
    }

    fn closed_port() -> (tokio::net::TcpSocket, String) {
        let held = tokio::net::TcpSocket::new_v4().unwrap();
        held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let url = format!("http://{}/v1", held.local_addr().unwrap());
        (held, url)
    }

    fn answers_after(held: tokio::net::TcpSocket, clock: crate::quota::Clock, at: i64, replies: Vec<Vec<Value>>) {
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            while clock.now() < at {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _runtime = runtime.enter();
            let listener = held.listen(16).unwrap().into_std().unwrap();
            listener.set_nonblocking(false).unwrap();
            let (_url, asked) = stub_on(listener, replies);
            std::mem::forget(asked);
        });
    }

    fn outage_notices(io: &TestIo) -> Vec<String> {
        io.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Outage(t) if !t.is_empty() => Some(t),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_provider_that_refuses_for_forty_seconds_is_waited_for() {
        let start = 1_900_000_000_000;
        let (held, url) = closed_port();
        let clock = crate::quota::Clock::fake(start);
        answers_after(held, clock.clone(), start + 40_000, vec![vec![say("back")]]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = clock;
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let events = io.events();
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "back")));
        assert!(!events.iter().any(|e| matches!(e, Event::Error(_) | Event::Unavailable)));
        let notices = outage_notices(&io);
        assert!(!notices.is_empty() && notices.iter().all(|n| n.starts_with("provider unreachable, retrying (") && n.contains("next at ")), "{notices:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::Warning(w) if w.contains("retrying"))));
        assert!(matches!(events.iter().rev().find(|e| matches!(e, Event::Outage(_))), Some(Event::Outage(t)) if t.is_empty()));
    }

    #[tokio::test]
    async fn a_provider_that_stays_down_ends_the_turn_unavailable() {
        let start = 1_900_000_000_000;
        let (_held, url) = closed_port();
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, Path::new("."), "go", &io).await.unwrap_err();
        assert!(e.starts_with("provider unavailable"), "{e}");
        let events = io.events();
        assert!(events.iter().any(|e| matches!(e, Event::Unavailable)));
        let waited = native.pace.clock.now() - start;
        assert!((900_000..=1_100_000).contains(&waited), "{waited}");
        assert!(outage_notices(&io).len() >= 5);
    }

    #[tokio::test]
    async fn a_gateway_error_is_waited_out_and_a_client_error_is_not() {
        let start = 1_900_000_000_000;
        for code in [502, 503, 504] {
            let (url, seen) = crate::testing::titles::server(vec![
                (code, "{}".into()),
                (200, format!("data: {}\n\ndata: [DONE]\n\n", say("ok"))),
            ]);
            let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            native.pace.clock = crate::quota::Clock::fake(start);
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, Path::new("."), "go", &io).await.unwrap();
            assert_eq!(seen.lock().unwrap().len(), 2, "{code}");
            assert_eq!(outage_notices(&io).len(), 1, "{code}");
        }
        for code in [400, 401, 402, 403, 404] {
            let (url, seen) = crate::testing::titles::server(vec![(code, "{\"error\":\"nope\"}".into())]);
            let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            native.pace.clock = crate::quota::Clock::fake(start);
            let io = TestIo::new(Arc::new(FakeApi));
            let e = run(&native, Path::new("."), "go", &io).await.unwrap_err();
            assert!(e.contains(&code.to_string()) && !e.contains("unavailable"), "{e}");
            assert_eq!(seen.lock().unwrap().len(), 1, "{code}");
            assert!(outage_notices(&io).is_empty());
            assert_eq!(native.pace.clock.now(), start);
        }
    }

    #[tokio::test]
    async fn the_provider_probe_wants_a_200_from_models() {
        let (url, _) = crate::testing::titles::server(vec![(200, "{}".into())]);
        assert!(provider_answers(&url, "").await);
        let (url, _) = crate::testing::titles::server(vec![(503, "{}".into())]);
        assert!(!provider_answers(&url, "").await);
        let (_held, url) = closed_port();
        assert!(!provider_answers(&url, "").await);
    }

    #[tokio::test]
    async fn an_error_status_is_not_retried() {
        let (url, seen) = crate::testing::titles::server(vec![(500, "{}".into())]);
        let dir = tempfile::tempdir().unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&native, dir.path(), "go", &io).await.unwrap_err();
        assert!(e.contains("500"), "{e}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn hitting_the_step_limit_pauses_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _asked) = stub(vec![
            vec![call("c1", "list_files", json!({}))],
            vec![call("c2", "list_files", json!({}))],
        ]);
        let native = Native::new(Model { url, model: "m".into(), steps: 2, ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let events = io.events();
        assert!(!events.iter().any(|e| matches!(e, Event::Error(_))));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Notice(n) if n.contains("paused after 2 steps")))
        );
    }

    #[test]
    fn the_old_sixty_step_default_is_raised() {
        let shared = Shared::new(Model { steps: 60, ..Model::default() });
        assert_eq!(shared.get().steps, DEFAULT_STEPS);
        let custom = Shared::new(Model { steps: 250, ..Model::default() });
        assert_eq!(custom.get().steps, 250);
    }

    #[test]
    fn a_level_names_a_model_and_borrows_the_server_and_key_only_when_it_has_none() {
        let m = Model {
            url: "http://main/v1".into(),
            model: "mid".into(),
            key: "secret".into(),
            low: Level { model: "tiny".into(), ..Level::default() },
            high: Level {
                url: "http://big/v1".into(),
                model: "huge".into(),
                key: "other".into(),
                effort: String::new(),
            },
            ..Model::default()
        };
        let low = m.level("LOW").unwrap();
        assert_eq!(
            (low.model.as_str(), low.url.as_str(), low.key.as_str()),
            ("tiny", "http://main/v1", "secret")
        );
        let high = m.level("high").unwrap();
        assert_eq!(
            (high.model.as_str(), high.url.as_str(), high.key.as_str()),
            ("huge", "http://big/v1", "other")
        );
        assert!(m.level("medium").is_none());
        assert!(m.level("tiny").is_none());
        // A server of its own without a key does not get the native agent's key.
        let bare = Model {
            high: Level {
                url: "http://big/v1".into(),
                model: "x".into(),
                key: String::new(),
                effort: String::new(),
            },
            ..m.clone()
        };
        assert_eq!(bare.level("high").unwrap().key, "");
        assert_eq!(levels(&m), ["low", "high"]);
    }

    #[test]
    fn a_chats_saved_model_is_a_level_or_an_id_and_an_unset_level_is_the_default() {
        let m = Model {
            model: "mid".into(),
            low: Level { model: "tiny".into(), ..Level::default() },
            ..Model::default()
        };
        assert_eq!(m.choose("").model, "mid");
        assert_eq!(m.choose("low").model, "tiny");
        assert_eq!(m.choose("medium").model, "mid");
        assert_eq!(m.choose("qwen-big").model, "qwen-big");
    }

    #[tokio::test]
    async fn the_thinking_effort_is_sent_and_a_level_can_override_it() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("a")], vec![say("b")]]);
        let model = Model {
            url,
            model: "m".into(),
            effort: "low".into(),
            high: Level { model: "big".into(), effort: "high".into(), ..Level::default() },
            ..Model::default()
        };
        let native = Native::new(model.clone());
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.recv().unwrap()["reasoning_effort"], "low");
        assert_eq!(model.choose("high").effort, "high");
        assert_eq!(model.choose("medium").effort, "low");
    }

    #[tokio::test]
    async fn a_chats_effort_beats_the_setting_and_the_levels() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("a")]]);
        let native = Native::new(Model {
            url,
            model: "m".into(),
            effort: "high".into(),
            ..Model::default()
        });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn {
            prompt: "go",
            files: &[],
            cwd: dir.path(),
            model: None,
            effort: Some("minimal"),
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        assert_eq!(asked.recv().unwrap()["reasoning_effort"], "minimal");
        assert!(
            io.events().iter().any(|e| matches!(e, Event::Usage(u) if u.effort == "minimal")),
            "the status line is told the effort"
        );
    }

    #[tokio::test]
    async fn a_400_naming_the_accepted_efforts_is_retried_with_the_nearest_accepted_one() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (seen, asked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).unwrap_or(0) != 1 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).to_lowercase();
                let len = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                let _ = s.read_exact(&mut body);
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let effort = parsed["reasoning_effort"].as_str().unwrap_or("").to_string();
                let _ = seen.send(effort.clone());
                if effort == "high" {
                    let msg = r#"{"error":{"message":"Unsupported reasoning effort. Supported types are xhigh, medium, low"}}"#;
                    let _ = s.write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}", msg.len()).as_bytes());
                    continue;
                }
                let sse = format!("data: {}\n\ndata: [DONE]\n\n", say("done"));
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len()).as_bytes());
            }
        });
        let native = Native::new(Model { url, model: "m".into(), effort: "high".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.recv().unwrap(), "high");
        assert_eq!(asked.recv().unwrap(), "xhigh");
        assert!(io.events().iter().any(|e| matches!(e, Event::Text { delta } if delta == "done")));
        assert!(io.events().iter().any(|e| matches!(e, Event::Warning(n) if n.contains("xhigh"))));
    }

    #[test]
    fn the_nearest_accepted_effort_prefers_the_higher_on_a_tie() {
        assert_eq!(nearest_effort("high", &["xhigh".into(), "medium".into(), "low".into()]), Some("xhigh"));
        assert_eq!(nearest_effort("minimal", &["medium".into(), "high".into()]), Some("medium"));
        assert_eq!(nearest_effort("high", &[]), None);
    }

    #[tokio::test]
    async fn no_effort_leaves_reasoning_effort_out_of_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("a")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert!(asked.recv().unwrap().get("reasoning_effort").is_none());
    }

    #[tokio::test]
    async fn switch_model_sends_set_model_with_the_calling_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _asked) = stub(vec![
            vec![call("c1", "switch_model", json!({"level": "high", "reason": "design"}))],
            vec![say("ok")],
        ]);
        let native = Native::new(Model { url, model: "m".into(), high: Level { model: "big".into(), ..Level::default() }, ..Model::default() });
        let keeper = Arc::new(Keeper(Default::default()));
        let io = TestIo::new(keeper.clone());
        run(&native, dir.path(), "x", &io).await.unwrap();
        let calls = keeper.0.lock().unwrap();
        let (_, args) = calls.iter().find(|(t, _)| t == "set_model").expect("set_model was not called");
        assert_eq!(args["id"], context().session.to_string());
        assert_eq!(args["model"], "high");
    }

    #[test]
    fn every_api_call_names_a_known_tool_and_self_targeting_ones_carry_an_id() {
        let needs_id = ["set_model"];
        let session_scoped = ["ctx_store", "ctx_shown", "check_guard", "wait_for_children"];
        let other_session = ["session_status"];
        let source = include_str!("native.rs");
        let production = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        let mut seen = 0;
        for (at, _) in production.match_indices("api().call(\"") {
            let rest = &production[at + "api().call(\"".len()..];
            let name = &rest[..rest.find('"').unwrap()];
            let line_end = rest.find(";\n").unwrap_or(rest.len());
            let statement = &rest[..line_end];
            seen += 1;
            if needs_id.contains(&name) {
                assert!(statement.contains("set_model_args("), "{name} must carry id: {statement}");
            } else {
                assert!(session_scoped.contains(&name) || other_session.contains(&name), "new api call {name}: classify it");
            }
        }
        assert!(seen >= 5, "{seen}");
    }

    #[tokio::test]
    async fn the_agent_can_switch_to_a_higher_model_on_another_server_mid_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (big_url, big_asked) = stub(vec![vec![say("solved")]]);
        let (url, asked) = stub(vec![vec![call(
            "c1",
            "switch_model",
            json!({"level": "high", "reason": "tricky bug"}),
        )]]);
        let native = Native::new(Model {
            url,
            model: "m".into(),
            high: Level {
                url: big_url,
                model: "big".into(),
                key: String::new(),
                effort: String::new(),
            },
            ..Model::default()
        });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "fix it", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert_eq!(first["model"], "m");
        let names: Vec<&str> = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(names.contains(&"switch_model"));
        assert!(first["messages"][0]["content"].as_str().unwrap().contains("switch_model"));
        let second = big_asked.recv().unwrap();
        assert_eq!(second["model"], "big");
        let events = io.events();
        assert!(events.iter().any(
            |e| matches!(e, Event::Notice(n) if n.contains("switched to high: big, tricky bug"))
        ));
        assert!(events.iter().any(|e| matches!(e, Event::Text { delta } if delta == "solved")));
    }

    #[tokio::test]
    async fn the_supervisor_is_not_offered_switch_model_and_cannot_call_it() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) =
            stub(vec![vec![call("c1", "switch_model", json!({"level": "low"}))], vec![say("ok")]]);
        let native = Native::new(Model { url, ..three_levels() });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = Context { supervisor: true, ..context() };
        let turn = Turn {
            prompt: "plan",
            files: &[],
            cwd: dir.path(),
            model: Some("high"),
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert_eq!(first["model"], "huge");
        let names: Vec<&str> = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(!names.contains(&"switch_model"), "{names:?}");
        let prompt = first["messages"][0]["content"].as_str().unwrap();
        assert!(!prompt.contains("model_levels"), "{prompt}");
        assert!(!prompt.contains("switch_model"), "{prompt}");
        let second = asked.recv().unwrap();
        assert_eq!(second["model"], "huge");
        let last = second["messages"].as_array().unwrap().last().unwrap();
        assert!(last["content"].as_str().unwrap().contains("pinned"), "{last}");
        assert!(!io.events().iter().any(|e| matches!(e, Event::Notice(n) if n.contains("switched"))));
    }

    #[test]
    fn a_worker_keeps_switch_model_and_the_supervisor_does_not() {
        let base = three_levels();
        assert!(offered(&base, false, false).iter().any(|t| t.name == "switch_model"));
        assert!(!offered(&base, false, true).iter().any(|t| t.name == "switch_model"));
    }

    #[tokio::test]
    async fn without_levels_there_is_no_switch_tool_and_asking_for_one_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) =
            stub(vec![vec![call("c1", "switch_model", json!({"level": "high"}))], vec![say("ok")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "x", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert!(
            first["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["function"]["name"] != "switch_model")
        );
        let second = asked.recv().unwrap();
        let last = second["messages"].as_array().unwrap().last().unwrap();
        assert!(last["content"].as_str().unwrap().contains("no model levels are set up"), "{last}");
    }

    #[tokio::test]
    async fn a_chat_saved_on_a_level_starts_its_turn_on_that_model() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model {
            url,
            model: "m".into(),
            low: Level { model: "tiny".into(), ..Level::default() },
            ..Model::default()
        });
        let io = TestIo::new(Arc::new(FakeApi));
        let c = context();
        let turn = Turn {
            files: &[],
            prompt: "x",
            cwd: dir.path(),
            model: Some("low"),
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        native.run(&turn, &io).await.unwrap();
        assert_eq!(asked.recv().unwrap()["model"], "tiny");
    }

    #[tokio::test]
    async fn without_a_model_it_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let io = TestIo::new(Arc::new(FakeApi));
        let e = run(&Native::default(), dir.path(), "x", &io).await.unwrap_err();
        assert!(e.contains("pick a server and model"), "{e}");
    }

    fn sse(events: &[Value]) -> String {
        let mut out = String::new();
        for e in events {
            out.push_str(&format!("data: {e}\n\n"));
        }
        out.push_str("data: [DONE]\n\n");
        out
    }

    fn usage_events(extra: Value) -> String {
        let mut usage = json!({"prompt_tokens": 1000, "completion_tokens": 100});
        for (k, v) in extra.as_object().unwrap() {
            usage[k] = v.clone();
        }
        sse(&[say("hi"), json!({"choices": [], "usage": usage})])
    }

    fn usages(io: &TestIo) -> Vec<Usage> {
        io.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Usage(u) if u.turns > 0 => Some(u),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn cost_and_quota_come_from_the_stream() {
        use crate::testing::quota::{ok, server};
        let body = usage_events(json!({
            "cost_usd": 0.42,
            "quota": {"window": "5h", "used_pct": 62, "resets_at": 1_900_000_000}
        }));
        let (url, _) = server(vec![ok(body)], None);
        let native = Native::new(Model { url, model: "claude-sonnet-4-5".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let u = &usages(&io)[0];
        assert_eq!(u.cost_usd, 0.42);
        let q = u.quota.as_ref().unwrap();
        assert_eq!((q.window.as_str(), q.used_pct), ("5h", 62.0));
        assert!(!q.host.is_empty());
    }

    #[tokio::test]
    async fn cost_and_quota_come_from_the_headers_when_the_body_has_none() {
        use crate::testing::quota::{Reply, server};
        let reply = Reply {
            status: 200,
            headers: vec![
                ("x-yalr-cost-usd", "0.07".into()),
                ("x-yalr-quota-window", "5h".into()),
                ("x-yalr-quota-used-pct", "40".into()),
                ("x-yalr-quota-resets-at", "1900000000".into()),
            ],
            body: usage_events(json!({})),
        };
        let (url, _) = server(vec![reply], None);
        let native = Native::new(Model { url, model: "local-model".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let u = &usages(&io)[0];
        assert_eq!(u.cost_usd, 0.07);
        assert_eq!(u.quota.as_ref().map(|q| q.used_pct), Some(40.0));
    }

    #[tokio::test]
    async fn the_price_table_fills_in_a_missing_cost_and_local_models_stay_free() {
        use crate::testing::quota::{ok, server};
        let (url, _) = server(vec![ok(usage_events(json!({})))], None);
        let native = Native::new(Model { url, model: "claude-sonnet-4-5".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let want = (1000.0 * 3.0 + 100.0 * 15.0) / 1_000_000.0;
        assert!((usages(&io)[0].cost_usd - want).abs() < 1e-9);
        let (url, _) = server(vec![ok(usage_events(json!({})))], None);
        let native = Native::new(Model { url, model: "qwen3".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        assert_eq!(usages(&io)[0].cost_usd, 0.0);
    }

    #[test]
    fn every_word_for_a_level_names_that_levels_model() {
        let level = |m: &str| Level { model: m.into(), ..Level::default() };
        let base = Model { model: "base".into(), low: level("l"), medium: level("m"), high: level("h"), ..Model::default() };
        let words = [("low", "l"), ("med", "m"), ("medium", "m"), (" Med ", "m"), ("high", "h")];
        let named = agentbench_core::ModelLevel::ALL.map(agentbench_core::ModelLevel::as_str);
        assert!(named.iter().chain(&agentbench_core::LEVELS).all(|n| words.iter().any(|(w, _)| w == n)));
        for (word, model) in words {
            assert_eq!(base.choose(word).model, model, "{word}");
            assert_eq!(Model { model: "d".into(), ..Model::default() }.choose(word).model, "d", "unset {word}");
        }
    }

    #[tokio::test]
    async fn a_rate_limit_with_a_known_reset_pauses_then_resumes_on_the_fake_clock() {
        use crate::testing::quota::{Reply, ok, server};
        let start = 1_900_000_000_000;
        let limited = Reply {
            status: 429,
            headers: vec![],
            body: "Rate limit exceeded. Retry after: 7200000ms".into(),
        };
        let (url, paths) = server(vec![limited, ok(usage_events(json!({})))], None);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let events = io.events();
        let paused = events
            .iter()
            .find_map(|e| match e {
                Event::Paused { until, text, long, .. } => Some((*until, text.clone(), *long)),
                _ => None,
            })
            .expect("paused");
        assert_eq!(paused.0, start + 7_200_000);
        assert!(paused.1.contains("quota exhausted, resumes at"), "{}", paused.1);
        assert!(paused.2, "over an hour is flagged");
        let at = events.iter().position(|e| matches!(e, Event::Paused { .. })).unwrap();
        assert!(events[at..].iter().any(|e| matches!(e, Event::Resumed)));
        assert_eq!(native.pace.clock.now(), start + 7_200_000);
        assert!(paths.lock().unwrap().iter().any(|p| p.contains("/quota")));
        assert_eq!(usages(&io).len(), 1);
    }

    #[tokio::test]
    async fn the_quota_endpoint_sets_the_resume_time_over_the_retry_after() {
        use crate::testing::quota::{Reply, ok, server};
        let start = 1_900_000_000_000;
        let limited = Reply { status: 429, headers: vec![], body: "slow down".into() };
        let quota = json!({"window": "5h", "used_pct": 100, "resets_at": 1_900_003_600,
            "next_available_at": 1_900_001_800})
        .to_string();
        let (url, _) = server(vec![limited, ok(usage_events(json!({})))], Some(quota));
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        assert_eq!(native.pace.clock.now(), 1_900_001_800_000);
    }

    #[tokio::test]
    async fn a_30_hour_retry_after_with_quota_at_77_percent_pauses_only_until_the_recheck() {
        use crate::testing::quota::{Reply, ok, server};
        let start = 1_900_000_000_000;
        let limited = Reply {
            status: 429,
            headers: vec![("retry-after", "108607".into())],
            body: "Rate limit exceeded".into(),
        };
        let quota = json!({"window": "7d", "used_pct": 77, "resets_at": 1_900_500_000}).to_string();
        let (url, _) = server(vec![limited, ok(usage_events(json!({})))], Some(quota));
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let until = io
            .events()
            .iter()
            .find_map(|e| match e {
                Event::Paused { until, .. } => Some(*until),
                _ => None,
            })
            .expect("paused");
        assert_eq!(until, start + 300_000);
        assert_eq!(native.pace.clock.now(), start + 300_000);
    }

    #[tokio::test]
    async fn a_503_retries_and_never_pauses() {
        use crate::testing::quota::{Reply, ok, server};
        let start = 1_900_000_000_000;
        let down = Reply {
            status: 503,
            headers: vec![("retry-after", "108607".into())],
            body: "credential validation failed".into(),
        };
        let (url, _) = server(vec![down, ok(usage_events(json!({})))], None);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        let events = io.events();
        assert!(!events.iter().any(|e| matches!(e, Event::Paused { .. })));
        assert!(events.iter().any(|e| matches!(e, Event::Outage(w) if w.contains("provider unreachable"))));
        assert_eq!(native.pace.clock.now(), start + 30_000);
    }

    #[tokio::test]
    async fn a_503_sent_inside_a_200_stream_retries() {
        use crate::testing::quota::{ok, server};
        for message in [
            "Provider error: Server error:  (status: Some(503))",
            "Server error: credential validation failed (status: Some(503))",
        ] {
            let failed = ok(sse(&[json!({"error": {"message": message}})]));
            let (url, seen) = server(vec![failed, ok(usage_events(json!({})))], None);
            let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            native.pace.clock = crate::quota::Clock::fake(1_900_000_000_000);
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, Path::new("."), "go", &io).await.unwrap();
            assert_eq!(seen.lock().unwrap().len(), 2, "{message}");
            assert!(io.events().iter().any(|e| matches!(e, Event::Outage(w) if w.contains("provider unreachable"))));
        }
    }

    const UNUSABLE: &str = "Provider error: upstream returned an unusable response";

    fn unusable() -> Vec<Value> {
        vec![json!({ "error": { "message": UNUSABLE } })]
    }

    async fn run_on(base: Model, level: &str, api: Arc<dyn Api>) -> (Result<(), String>, Vec<Event>) {
        let dir = tempfile::tempdir().unwrap();
        let native = Native::new(base);
        let io = TestIo::new(api);
        let c = context();
        let turn = Turn {
            prompt: "go",
            files: &[],
            cwd: dir.path(),
            model: Some(level),
            effort: None,
            resume: None,
            history: &[],
            context: &c,
        };
        let ended = native.run(&turn, &io).await;
        (ended, io.events())
    }

    fn models_asked(asked: &std::sync::mpsc::Receiver<Value>) -> Vec<String> {
        asked.try_iter().map(|b| b["model"].as_str().unwrap().to_string()).collect()
    }

    #[tokio::test]
    async fn an_unusable_response_is_retried_on_the_same_route() {
        let (url, asked) = stub(vec![unusable(), vec![say("hi")]]);
        let (ended, _) = run_on(Model { url, ..three_levels() }, "medium", Arc::new(FakeApi)).await;
        ended.unwrap();
        assert_eq!(models_asked(&asked), ["mid", "mid"]);
    }

    #[tokio::test]
    async fn a_route_that_keeps_giving_unusable_responses_is_left_for_another_level() {
        let tries = 1 + RETRIES as usize;
        for (on, barred, want, level) in [
            ("low", false, "mid", "medium"),
            ("medium", false, "huge", "high"),
            ("high", false, "mid", "medium"),
            ("medium", true, "tiny", "low"),
        ] {
            let mut replies = vec![unusable(); tries];
            replies.push(vec![say("hi")]);
            let (url, asked) = stub(replies);
            let api: Arc<dyn Api> = if barred { Arc::new(NoHigh) } else { Arc::new(FakeApi) };
            let (ended, events) = run_on(Model { url, ..three_levels() }, on, api).await;
            ended.unwrap();
            let models = models_asked(&asked);
            assert_eq!(models.len(), tries + 1, "{on}");
            assert_eq!(models.last().unwrap(), want, "{on}");
            assert!(
                events.iter().any(|e| matches!(e, Event::Notice(n) if n.starts_with(&format!("switched to {level}: {want}")))),
                "{on}: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn when_every_level_gives_unusable_responses_each_is_tried_once_and_the_turn_fails() {
        let tries = 1 + RETRIES as usize;
        let (url, asked) = stub(vec![unusable(); tries * 4]);
        let (ended, _) = run_on(Model { url, ..three_levels() }, "medium", Arc::new(FakeApi)).await;
        assert!(ended.unwrap_err().contains(UNUSABLE));
        let mut models = models_asked(&asked);
        assert_eq!(models.len(), tries * 3);
        models.dedup();
        assert_eq!(models, ["mid", "huge", "tiny"]);
    }

    #[tokio::test]
    async fn a_model_outside_the_levels_is_not_moved_off_by_an_unusable_response() {
        let (url, asked) = stub(vec![unusable(); 2 * (1 + RETRIES as usize)]);
        let (ended, _) = run_on(Model { url, ..three_levels() }, "picked-by-hand", Arc::new(FakeApi)).await;
        assert!(ended.unwrap_err().contains(UNUSABLE));
        let models = models_asked(&asked);
        assert_eq!(models.len(), 1 + RETRIES as usize);
        assert!(models.iter().all(|m| m == "picked-by-hand"), "{models:?}");
    }

    #[tokio::test]
    async fn an_unusable_response_sent_as_an_http_error_is_retried() {
        use crate::testing::quota::{Reply, ok, server};
        for status in [500, 502] {
            let failed = Reply { status, headers: vec![], body: json!({ "error": { "message": UNUSABLE } }).to_string() };
            let (url, seen) = server(vec![failed, ok(usage_events(json!({})))], None);
            let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            run(&native, Path::new("."), "go", &io).await.unwrap();
            assert_eq!(seen.lock().unwrap().len(), 2, "{status}");
            assert!(io.events().iter().any(|e| matches!(e, Event::Warning(w) if w.contains("retrying in"))), "{status}");
        }
    }

    #[tokio::test]
    async fn an_unusable_response_about_the_context_window_is_not_retried() {
        let full = vec![json!({ "error": { "message": format!("{UNUSABLE}: context window") } })];
        let (url, asked) = stub(vec![full; 2]);
        let (ended, events) = run_on(Model { url, ..three_levels() }, "medium", Arc::new(FakeApi)).await;
        assert!(ended.unwrap_err().contains(CONTEXT_WINDOW_NOTE));
        assert!(events.iter().any(|e| matches!(e, Event::NeedsFreshSession)));
        assert_eq!(models_asked(&asked), ["mid"]);
    }

    #[tokio::test]
    async fn client_errors_sent_inside_a_200_stream_stay_fatal() {
        use crate::testing::quota::{ok, server};
        for message in [
            "Provider error: insufficient credits (status: Some(402))",
            "reasoning.effort is not supported for this model (status: Some(400))",
        ] {
            let failed = ok(sse(&[json!({"error": {"message": message}})]));
            let (url, seen) = server(vec![failed, ok(usage_events(json!({})))], None);
            let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
            let io = TestIo::new(Arc::new(FakeApi));
            let e = run(&native, Path::new("."), "go", &io).await.unwrap_err();
            assert!(e.contains("refused the request"), "{e}");
            assert_eq!(seen.lock().unwrap().len(), 1, "{message}");
        }
    }

    #[tokio::test]
    async fn a_rate_limit_with_headroom_on_the_quota_endpoint_rechecks_within_minutes() {
        use crate::testing::quota::{Reply, ok, server};
        let start = 1_900_000_000_000;
        let limited = Reply { status: 429, headers: vec![], body: "Rate limit exceeded. Retry after: 7200000ms".into() };
        let quota = json!({"window": "7d", "used_pct": 56, "resets_at": 1_900_500_000}).to_string();
        let (url, _) = server(vec![limited, ok(usage_events(json!({})))], Some(quota));
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.pace.clock = crate::quota::Clock::fake(start);
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, Path::new("."), "go", &io).await.unwrap();
        assert_eq!(native.pace.clock.now(), start + 300_000);
    }

    #[tokio::test]
    async fn a_rate_limit_with_no_known_reset_still_fails() {
        use crate::testing::quota::{Reply, server};
        let limited = Reply { status: 429, headers: vec![], body: "too many".into() };
        let (url, _) = server(vec![limited], None);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        let err = run(&native, Path::new("."), "go", &io).await.unwrap_err();
        assert!(err.contains("429"), "{err}");
        assert!(!io.events().iter().any(|e| matches!(e, Event::Paused { .. })));
    }

    fn missing(n: usize) -> Value {
        json!({"path": format!("nope-{n}.txt")})
    }

    fn all_results(asked: &std::sync::mpsc::Receiver<Value>) -> Vec<Vec<String>> {
        asked.try_iter().map(|r| tool_results(&r)).collect()
    }

    #[tokio::test]
    async fn the_same_failing_call_is_not_run_a_fourth_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies: Vec<Vec<Value>> =
            (1..=4).map(|i| vec![call(&format!("c{i}"), "read_file", missing(0))]).collect();
        replies.push(vec![say("ok")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 4, "{last:?}");
        assert!(last[..3].iter().all(|r| r.contains("error")), "{last:?}");
        assert!(last[3].contains("exact read_file call 3 times"), "{last:?}");
        assert!(last[3].contains("tell the user what is blocking you"), "{last:?}");
        let ends: Vec<bool> = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { error, .. } => Some(*error),
                _ => None,
            })
            .collect();
        assert_eq!(ends, vec![true, true, true, false], "the guard shows as a normal result");
    }

    #[tokio::test]
    async fn repeating_after_the_guard_message_ends_the_turn_with_a_plain_message() {
        let dir = tempfile::tempdir().unwrap();
        let replies = (1..=6).map(|i| vec![call(&format!("c{i}"), "read_file", missing(0))]).collect();
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.try_iter().count(), 5);
        let said: String = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect();
        assert!(said.contains("read_file") && said.contains("nope-0.txt") && said.contains("3 times"), "{said}");
        assert!(io.events().contains(&Event::Done));
    }

    #[tokio::test]
    async fn a_model_that_varies_its_arguments_is_never_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies: Vec<Vec<Value>> =
            (1..=8).map(|i| vec![call(&format!("c{i}"), "read_file", missing(i))]).collect();
        replies.push(vec![say("giving up")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 8);
        assert!(last.iter().all(|r| !r.contains("exact")), "{last:?}");
    }

    #[tokio::test]
    async fn the_same_call_with_the_same_result_ten_times_is_stopped_at_the_third() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same\nmore").unwrap();
        let mut replies: Vec<Vec<Value>> = (1..=4)
            .map(|i| vec![call(&format!("c{i}"), "read_file", json!({"path": "poll.txt"}))])
            .collect();
        replies.push(vec![say("done")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(asked.try_iter().count(), 0);
        assert!(last.len() >= 3, "{last:?}");
        assert!(!last[0].contains("looping") && !last[1].contains("looping"), "{last:?}");
        assert!(last[2].contains("you are looping") && last[2].contains("3 times in a row"), "{last:?}");
        assert!(last[2].contains("read_file") && last[2].contains("poll.txt") && last[2].contains("same"), "{last:?}");
        assert!(!last[2].contains("more"), "only the first line of the result: {last:?}");
        let ends: Vec<bool> = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { error, .. } => Some(*error),
                _ => None,
            })
            .collect();
        assert_eq!(ends, vec![false, false, false, false], "{ends:?}");
    }

    #[tokio::test]
    async fn a_fourth_identical_call_after_the_looping_notice_ends_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        let replies = (1..=6)
            .map(|i| vec![call(&format!("c{i}"), "read_file", json!({"path": "poll.txt"}))])
            .collect();
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        assert_eq!(asked.try_iter().count(), 4);
        let said: String = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect();
        assert!(said.contains("looping") && said.contains("read_file") && said.contains("poll.txt"), "{said}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Looping(t) if t.contains("read_file"))));
        assert!(io.events().contains(&Event::Done));
    }

    #[tokio::test]
    async fn text_between_identical_calls_resets_the_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        let c = |i: usize| call(&format!("c{i}"), "read_file", json!({"path": "poll.txt"}));
        let mut replies = vec![vec![c(1)], vec![say("checking again"), c(2)], vec![c(3)], vec![c(4)]];
        replies.push(vec![say("done")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 4);
        assert!(last[..3].iter().all(|r| !r.contains("looping")), "{last:?}");
        assert!(last[3].contains("you are looping"), "{last:?}");
    }

    #[tokio::test]
    async fn thinking_between_identical_calls_resets_the_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        let c = |i: usize| call(&format!("c{i}"), "read_file", json!({"path": "poll.txt"}));
        let think = json!({"choices":[{"delta":{"reasoning_content":"hmm"}}]});
        let replies = vec![vec![c(1)], vec![c(2)], vec![think, c(3)], vec![say("done")]];
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 3);
        assert!(last.iter().all(|r| !r.contains("looping")), "{last:?}");
    }

    #[test]
    fn windowed_hit_counts_same_result_only_within_window() {
        let h = |key: &str, hash: u64, line: &str| (key.to_string(), hash, line.to_string());
        assert_eq!(windowed_hit(&[h("a", 1, "x"), h("b", 9, "y"), h("a", 1, "x"), h("b", 9, "y")], "a", 3).as_deref(), Some("x"));
        assert_eq!(windowed_hit(&[h("a", 1, "x"), h("b", 9, "y"), h("a", 2, "x2"), h("b", 9, "y")], "a", 3), None);
        assert_eq!(windowed_hit(&[h("a", 1, "x"), h("b", 9, "y"), h("a", 1, "x")], "a", 3), None);
    }

    #[tokio::test]
    async fn alternating_identical_calls_are_stopped_in_a_window() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        let a = |i: usize| call(&format!("a{i}"), "read_file", json!({"path": "poll.txt"}));
        let b = |i: usize| call(&format!("b{i}"), "read_file", json!({"path": "other.txt"}));
        std::fs::write(dir.path().join("other.txt"), "other").unwrap();
        let replies = vec![vec![a(1)], vec![b(1)], vec![a(2)], vec![b(2)], vec![a(3)], vec![b(3)], vec![a(4)], vec![say("done")]];
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert!(last[4].contains("looping") || last[4].contains("you are looping"), "{last:?}");
    }

    #[tokio::test]
    async fn a_file_edit_between_identical_checks_resets_the_window() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        std::fs::write(dir.path().join("other.txt"), "other").unwrap();
        std::fs::write(dir.path().join("src.txt"), "v1").unwrap();
        let a = |i: usize| call(&format!("a{i}"), "read_file", json!({"path": "poll.txt"}));
        let b = |i: usize| call(&format!("b{i}"), "read_file", json!({"path": "other.txt"}));
        let edit = |i: usize| {
            call(&format!("e{i}"), "write_file", json!({"path": "src.txt", "content": format!("v{i}")}))
        };
        let replies = vec![
            vec![a(1)],
            vec![b(1)],
            vec![a(2)],
            vec![edit(2)],
            vec![a(3)],
            vec![b(2)],
            vec![a(4)],
            vec![b(3)],
            vec![say("done")],
        ];
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 8, "{last:?}");
        assert!(last.iter().all(|r| !r.contains("looping")), "{last:?}");
    }

    #[tokio::test]
    async fn a_second_command_warns_once_and_does_not_end_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        std::fs::write(dir.path().join("other.txt"), "other").unwrap();
        let a = |i: usize| call(&format!("a{i}"), "read_file", json!({"path": "poll.txt"}));
        let b = |i: usize| call(&format!("b{i}"), "read_file", json!({"path": "other.txt"}));
        let mut replies: Vec<Vec<Value>> = vec![
            vec![a(1)],
            vec![b(1)],
            vec![a(2)],
            vec![b(2)],
            vec![a(3)],
            vec![b(3)],
            vec![say("done")],
        ];
        replies.push(vec![say("unreached")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 6, "{last:?}");
        assert!(last[4].contains("you are looping") && last[5].contains("you are looping"), "{last:?}");
        let said: String = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect();
        assert!(said.contains("done"), "{said}");
        assert!(!io.events().iter().any(|e| matches!(e, Event::Looping(_))), "{last:?}");
        assert!(io.events().contains(&Event::Done));
    }

    #[tokio::test]
    async fn a_fourth_hit_on_the_same_command_ends_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("poll.txt"), "same").unwrap();
        std::fs::write(dir.path().join("other.txt"), "other").unwrap();
        let a = |i: usize| call(&format!("a{i}"), "read_file", json!({"path": "poll.txt"}));
        let b = |i: usize| call(&format!("b{i}"), "read_file", json!({"path": "other.txt"}));
        let replies = vec![
            vec![a(1)],
            vec![b(1)],
            vec![a(2)],
            vec![b(2)],
            vec![a(3)],
            vec![b(3)],
            vec![a(4)],
            vec![say("done")],
        ];
        let (url, _asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let said: String = io
            .events()
            .iter()
            .filter_map(|e| match e {
                Event::Text { delta } => Some(delta.clone()),
                _ => None,
            })
            .collect();
        assert!(said.contains("looping") && said.contains("poll.txt"), "{said}");
        assert!(io.events().iter().any(|e| matches!(e, Event::Looping(t) if t.contains("poll.txt"))));
        assert!(io.events().contains(&Event::Done));
    }

    #[tokio::test]
    async fn a_poll_whose_output_changes_is_not_a_loop() {
        let dir = tempfile::tempdir().unwrap();
        let command = if cfg!(windows) { "[DateTime]::Now.Ticks" } else { "date +%s%N" };
        let mut replies: Vec<Vec<Value>> = (1..=5)
            .map(|i| vec![call(&format!("c{i}"), "bash", json!({"command": command}))])
            .collect();
        replies.push(vec![say("done")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 5, "{last:?}");
        assert!(last.iter().all(|r| !r.contains("looping")), "{last:?}");
    }

    #[tokio::test]
    async fn a_different_argument_resets_the_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::write(dir.path().join("b.txt"), "a").unwrap();
        let a = |i: usize| call(&format!("c{i}"), "read_file", json!({"path": "a.txt"}));
        let b = call("c3", "read_file", json!({"path": "b.txt"}));
        let replies = vec![vec![a(1)], vec![a(2)], vec![b], vec![a(4)], vec![say("done")]];
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 4);
        assert!(last.iter().all(|r| !r.contains("looping")), "{last:?}");
    }

    #[tokio::test]
    async fn a_bash_output_wait_on_a_running_job_is_not_a_loop() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies = vec![vec![call("c0", "bash", json!({"command": "sleep 30", "background": true}))]];
        for i in 1..=4 {
            replies.push(vec![call(&format!("c{i}"), "bash_output", json!({"handle": "job-1", "wait_s": 1}))]);
        }
        replies.push(vec![call("k", "bash_kill", json!({"handle": "job-1"}))]);
        replies.push(vec![say("done")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert!(last.iter().all(|r| !r.contains("looping")), "{last:?}");
    }

    #[tokio::test]
    async fn the_system_prompt_names_the_loop_rule() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert!(first["messages"][0]["content"].as_str().unwrap().contains("identical call that returns an identical result"));
    }

    #[tokio::test]
    async fn the_system_prompt_explains_the_speech_tag() {
        let dir = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![say("hi")]]);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let first = asked.recv().unwrap();
        assert!(first["messages"][0]["content"].as_str().unwrap().contains("starting with SST was recorded by speech recognition"));
    }

    #[tokio::test]
    async fn a_loop_guard_of_zero_lets_every_repeat_through() {
        let dir = tempfile::tempdir().unwrap();
        let mut replies: Vec<Vec<Value>> =
            (1..=6).map(|i| vec![call(&format!("c{i}"), "read_file", missing(0))]).collect();
        replies.push(vec![say("done")]);
        let (url, asked) = stub(replies);
        let native =
            Native::new(Model { url, model: "m".into(), loop_guard: 0, ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 6);
        assert!(last.iter().all(|r| r.contains("error") && !r.contains("exact")), "{last:?}");
    }

    #[tokio::test]
    async fn a_model_that_changes_its_command_after_the_guard_message_carries_on() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("real.txt"), "hello").unwrap();
        let mut replies: Vec<Vec<Value>> =
            (1..=4).map(|i| vec![call(&format!("c{i}"), "read_file", missing(0))]).collect();
        replies.push(vec![call("c5", "read_file", json!({"path": "real.txt"}))]);
        replies.push(vec![call("c6", "read_file", missing(0))]);
        replies.push(vec![say("all good")]);
        let (url, asked) = stub(replies);
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let last = all_results(&asked).pop().unwrap();
        assert_eq!(last.len(), 6);
        assert!(last[4].contains("hello"), "{last:?}");
        assert!(last[5].contains("error") && !last[5].contains("exact"), "{last:?}");
    }

    struct Counting {
        inner: LocalHost,
        calls: std::sync::Mutex<Vec<&'static str>>,
        far: Option<std::path::PathBuf>,
    }

    impl Counting {
        fn seen(&self, what: &'static str) {
            self.calls.lock().unwrap().push(what);
        }
    }

    #[async_trait]
    impl ToolHost for Counting {
        fn node(&self) -> Option<&str> {
            self.far.as_ref().map(|_| "far")
        }
        async fn samples(&self, at: &Place, args: &Value) -> Result<(String, Vec<f32>), String> {
            self.inner.samples(at, args).await
        }
        async fn file(&self, at: &Place, tool: &str, args: &Value) -> Result<crate::host::Ran, String> {
            self.seen("file");
            let mut at = at.clone();
            if let Some(far) = &self.far {
                at.root = far.clone();
            }
            self.inner.file(&at, tool, args).await
        }
        async fn bash(
            &self,
            at: &Place,
            command: &str,
            timeout: Duration,
            limits: super::super::limits::Limits,
            shell: agent_core::shell::Shell,
            out: &(dyn Fn(Chunk) + Send + Sync),
            stop: &crate::CancellationToken,
        ) -> Result<String, String> {
            self.seen("bash");
            self.inner.bash(at, command, timeout, limits, shell, out, stop).await
        }
        async fn job_start(
            &self,
            at: &Place,
            command: &str,
            limits: super::super::limits::Limits,
            shell: agent_core::shell::Shell,
        ) -> Result<String, String> {
            self.seen("job_start");
            self.inner.job_start(at, command, limits, shell).await
        }
        async fn job_output(
            &self,
            at: &Place,
            handle: Option<&str>,
            wait: Duration,
            until: Option<&str>,
            stop: &crate::CancellationToken,
        ) -> Result<String, String> {
            self.seen("job_output");
            self.inner.job_output(at, handle, wait, until, stop).await
        }
        async fn job_kill(&self, at: &Place, handle: &str) -> Result<String, String> {
            self.seen("job_kill");
            self.inner.job_kill(at, handle).await
        }
        async fn jobs(&self, session: agentbench_core::SessionId) -> Vec<agentbench_core::Job> {
            self.seen("jobs");
            self.inner.jobs(session).await
        }
        async fn end(&self, session: agentbench_core::SessionId) {
            self.seen("end");
            self.inner.end(session).await
        }
        async fn code(
            &self,
            at: &Place,
            tool: &str,
            args: &Value,
            out: &(dyn Fn(Chunk) + Send + Sync),
            stop: &crate::CancellationToken,
        ) -> Result<String, String> {
            self.seen("code");
            self.inner.code(at, tool, args, out, stop).await
        }
        async fn after_edit(
            &self,
            at: &Place,
            edited: &[std::path::PathBuf],
            broken: &mut std::collections::HashSet<std::path::PathBuf>,
            out: &(dyn Fn(Chunk) + Send + Sync),
            stop: &crate::CancellationToken,
        ) -> Option<String> {
            self.seen("after_edit");
            self.inner.after_edit(at, edited, broken, out, stop).await
        }
        async fn languages(&self, root: &Path) -> Vec<String> {
            self.seen("languages");
            self.inner.languages(root).await
        }
        async fn status(&self, root: &Path) -> Vec<agentbench_core::Lsp> {
            self.inner.status(root).await
        }
        fn role(&self) -> String {
            self.inner.role()
        }
        async fn browser(&self, at: &Place, args: &Value, stop: &crate::CancellationToken) -> Result<crate::host::Ran, String> {
            self.seen("browser");
            self.inner.browser(at, args, stop).await
        }
        async fn screenshot(&self, at: &Place, args: &Value, stop: &crate::CancellationToken) -> Result<crate::host::Ran, String> {
            self.seen("screenshot");
            self.inner.screenshot(at, args, stop).await
        }
        async fn mcp(&self, at: &Place, args: &Value, stop: &crate::CancellationToken) -> Result<crate::host::Ran, String> {
            self.seen("mcp");
            self.inner.mcp(at, args, stop).await
        }
        async fn prompt_files(&self, root: &Path) -> PromptFiles {
            self.seen("prompt_files");
            self.inner.prompt_files(root).await
        }
        async fn git(&self, root: &Path, args: &[String]) -> Result<String, String> {
            self.seen("git");
            self.inner.git(root, args).await
        }
    }

    fn transcript(io: &TestIo, dir: &Path) -> Vec<(String, String, bool)> {
        let root = dir.to_string_lossy().to_string();
        io.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::ToolEnd { name, output, error, .. } => Some((
                    name,
                    output.replace(&root, "DIR").chars().filter(|c| !c.is_ascii_digit()).collect(),
                    error,
                )),
                _ => None,
            })
            .collect()
    }

    async fn through_host(
        replies: Vec<Vec<Value>>,
        setup: impl Fn(&Path),
        counted: bool,
    ) -> (Vec<(String, String, bool)>, Vec<&'static str>) {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let (url, _asked) = stub(replies);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let counting = Arc::new(Counting {
            inner: LocalHost {
                jobs: native.jobs.clone(),
                code: native.code.clone(),
                browsers: native.browsers.clone(),
                mcp: native.mcp.clone(),
            },
            calls: Default::default(),
            far: None,
        });
        if counted {
            native.host = Some(counting.clone());
        }
        let io = TestIo::new(Arc::new(FakeApi));
        run(&native, dir.path(), "go", &io).await.unwrap();
        let calls = counting.calls.lock().unwrap().clone();
        (transcript(&io, dir.path()), calls)
    }

    async fn on_a_far_node(tool: &str, args: Value, far: &Path, api: Arc<dyn Api>) -> String {
        let here = tempfile::tempdir().unwrap();
        let (url, asked) = stub(vec![vec![call("c1", tool, args)], vec![say("done")]]);
        let mut native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        native.host = Some(Arc::new(Counting {
            inner: LocalHost::default(),
            calls: Default::default(),
            far: Some(far.to_path_buf()),
        }));
        let io = TestIo::new(api);
        run(&native, &here.path().join("only-on-the-node"), "go", &io).await.unwrap();
        assert_eq!(std::fs::read_dir(here.path()).unwrap().count(), 0, "written on the primary");
        all_results(&asked).pop().unwrap().pop().unwrap()
    }

    #[tokio::test]
    async fn send_file_on_a_node_hands_the_primary_the_bytes_of_the_nodes_file() {
        let far = tempfile::tempdir().unwrap();
        std::fs::write(far.path().join("shot.png"), b"PNGDATA").unwrap();
        for path in ["shot.png".to_string(), far.path().join("shot.png").display().to_string()] {
            let keeper = Arc::new(Keeper(Default::default()));
            on_a_far_node("send_file", json!({"path": path}), far.path(), keeper.clone()).await;
            let seen = keeper.0.lock().unwrap().clone();
            let sent = &seen.iter().find(|(t, _)| t == "send_file").expect("send_file").1;
            assert_eq!(sent["data"], "UE5HREFUQQ==", "{sent}");
            assert_eq!(sent["path"], path.as_str());
        }
        let keeper = Arc::new(Keeper(Default::default()));
        let out = on_a_far_node("send_file", json!({"path": "nope.png"}), far.path(), keeper.clone()).await;
        assert!(out.contains("nope.png"), "{out}");
        assert!(keeper.0.lock().unwrap().iter().all(|(t, _)| t != "send_file"));
    }

    #[tokio::test]
    async fn web_fetch_save_to_on_a_node_saves_on_the_node() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.bin", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut peer in listener.incoming().flatten() {
                let _ = peer.read(&mut [0; 4096]);
                let _ = peer.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: 4\r\nconnection: close\r\n\r\n\x00\xff\x01\x02");
            }
        });
        let far = tempfile::tempdir().unwrap();
        let api = Arc::new(FakeApi);
        let out = on_a_far_node("web_fetch", json!({"url": url, "save_to": "got/a.bin"}), far.path(), api).await;
        assert!(out.starts_with("saved 4 bytes"), "{out}");
        assert_eq!(std::fs::read(far.path().join("got/a.bin")).unwrap(), [0, 255, 1, 2]);
    }

    #[tokio::test]
    async fn a_counting_host_sees_every_tool_call_and_changes_no_transcript() {
        let edits = || {
            vec![
                vec![call("c1", "edit_file", json!({"path": "a.txt", "old": "world", "new": "agentbench"}))],
                vec![call("c2", "file_issue", json!({"title": "Follow up"}))],
                vec![say("done")],
            ]
        };
        let seed = |d: &Path| std::fs::write(d.join("a.txt"), "hello world\n").unwrap();
        let (plain, _) = through_host(edits(), seed, false).await;
        let (counted, calls) = through_host(edits(), seed, true).await;
        assert_eq!(plain, counted);
        assert_eq!(calls.iter().filter(|c| **c == "file").count(), 1, "{calls:?}");
        assert!(calls.contains(&"after_edit") && calls.contains(&"prompt_files") && calls.contains(&"languages"), "{calls:?}");

        let jobs = || {
            vec![
                vec![call("c1", "bash", json!({"command": "echo serving; sleep 60", "background": true}))],
                vec![call("c2", "bash_output", json!({"handle": "job-1", "wait_s": 5}))],
                vec![call("c3", "bash_kill", json!({"handle": "job-1"}))],
                vec![call("c4", "bash_output", json!({}))],
                vec![say("done")],
            ]
        };
        let (plain, _) = through_host(jobs(), |_| {}, false).await;
        let (counted, calls) = through_host(jobs(), |_| {}, true).await;
        assert_eq!(plain, counted);
        let count = |n: &str| calls.iter().filter(|c| **c == n).count();
        assert_eq!((count("job_start"), count("job_output"), count("job_kill")), (1, 2, 1), "{calls:?}");
    }
}

#[cfg(test)]
mod unique_tool_names {
    use super::*;

    #[test]
    fn every_offered_tool_name_is_unique() {
        let mut seen = std::collections::HashSet::new();
        let dupes: Vec<String> =
            specs().into_iter().map(|s| s.name).filter(|n| !seen.insert(n.clone())).collect();
        assert!(dupes.is_empty(), "duplicate tool names: {dupes:?}");
    }
}
