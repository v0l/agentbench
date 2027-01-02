use crate::client::{Reply, Server};
use crate::hub::{Hub, Remote};
use crate::fonts::{self, Installed, Typeface};
use agent_ui::form::{field, field_then, prose, secret};
use crate::picker::ModelPicker;
use crate::scan::Scan;
use agentbench_core::{
    Comment, Entry, Id, Issue, IssuePatch, IssueState, Lsp, LspHealth, MergePhase, Message, NewComment,
    NewIssue, NewProject, NewSession, NewWorktree, Overview, Place, Project, ProjectPatch,
    Question, Session, SessionId, SessionStatus, Worktree,
};
use egui::{Align, Layout, Margin, Sense, Stroke, Ui, Vec2};
use agent_ui::key::Key;
use egui_bench::markdown;
use egui_bench::prelude::*;
use std::collections::{HashMap, HashSet};
use web_time::{Duration, Instant};

mod bar;
mod chat;
mod composer;
mod delivery;
mod find;
mod github;
mod header;
mod issue_store;
mod modals;
mod nodes;
mod onboarding;
mod pairing;
mod projects;
mod questions;
mod pressure_bars;
mod settings;
mod side;
mod transcript;
mod trust;
mod viewer;
mod widgets;
mod work;

use self::settings::{model_input, pairing_of};
pub use self::github::{GhTab, GithubView};
pub use self::widgets::{status_counts, usage_labels};
use self::widgets::*;
use agent_ui::widgets::{code_block, spinner};

const SIDE_W: f32 = 320.0;
const RETRY: Duration = Duration::from_secs(3);
const IGNORED_SHOWN: Duration = Duration::from_secs(3);
/// The most tiles any grid has.
const SLOTS: usize = Grid::MAX_SIDE * Grid::MAX_SIDE;
/// The space between tiles of the grid.
const TILE_GAP: f32 = 8.0;

pub(crate) enum Icon {
    Loading,
    Missing,
    Ready(egui::TextureHandle),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Chat,
    Issues,
    Projects,
    Nodes,
}

/// How the chat area is tiled: columns across and rows down. One tile is focused; opening a chat replaces what it shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Grid {
    cols: usize,
    rows: usize,
}

#[allow(non_upper_case_globals)]
impl Grid {
    pub const Single: Grid = Grid { cols: 1, rows: 1 };
    pub const Columns: Grid = Grid { cols: 2, rows: 1 };
    pub const Rows: Grid = Grid { cols: 1, rows: 2 };
    pub const Quad: Grid = Grid { cols: 2, rows: 2 };
    pub const Six: Grid = Grid { cols: 3, rows: 2 };
    pub const MAX_SIDE: usize = 6;

    pub fn new(cols: usize, rows: usize) -> Grid {
        Grid { cols: cols.clamp(1, Grid::MAX_SIDE), rows: rows.clamp(1, Grid::MAX_SIDE) }
    }

    pub fn dims(self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    pub fn slots(self) -> usize {
        self.cols * self.rows
    }

    fn key(self) -> String {
        format!("{}x{}", self.cols, self.rows)
    }

    fn from_key(key: &str) -> Option<Grid> {
        let (c, r) = key.split_once('x')?;
        let (c, r) = (c.parse::<usize>().ok()?, r.parse::<usize>().ok()?);
        ((1..=Grid::MAX_SIDE).contains(&c) && (1..=Grid::MAX_SIDE).contains(&r))
            .then_some(Grid { cols: c, rows: r })
    }
}

/// What fills one tile of the grid.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tile {
    /// The form for starting a chat, in the focused tile when it has no chat.
    New,
    Chat(SessionId),
    /// A tile with nothing in it.
    Empty,
}

/// What is typed into a chat but not yet sent, kept per chat so each tile has its own.
struct Pane {
    draft: String,
    follow: bool,
}

impl Default for Pane {
    fn default() -> Self {
        Pane { draft: String::new(), follow: true }
    }
}

/// Opens `sid` in the grid: a chat already on screen is only focused, and any other
/// replaces what the focused tile shows. Returns the tile that ends up focused.
fn place(slots: &mut [Option<SessionId>], shown: usize, focus: usize, sid: SessionId) -> usize {
    if let Some(at) = slots.iter().take(shown).position(|x| *x == Some(sid)) {
        return at;
    }
    // The chat may sit in a hidden tile; it lives in one place only.
    for x in slots.iter_mut().filter(|x| **x == Some(sid)) {
        *x = None;
    }
    slots[focus] = Some(sid);
    focus
}

#[derive(Clone, PartialEq)]
struct Fresh {
    project: Id,
    place: PlaceChoice,
    branch: String,
    agent: String,
    model: String,
}

impl Fresh {
    fn new(project: Id, place: PlaceChoice, agent: String) -> Self {
        Fresh { project, place, branch: String::new(), agent, model: String::new() }
    }
}

fn chat_key(s: &Session) -> std::cmp::Reverse<(i64, String)> {
    std::cmp::Reverse((s.created_at, s.id.to_string()))
}

fn list_key(s: &Session) -> (bool, std::cmp::Reverse<(i64, String)>) {
    (s.status != SessionStatus::Waiting, chat_key(s))
}

pub const INSTALL_COMMAND: &str = "cargo install --git https://github.com/v0l/agentbench agentbench";
pub const RELEASES_URL: &str = "https://github.com/v0l/agentbench/releases/latest";

fn header_top_margin(above: f32) -> i8 {
    let extra = above.max(0.0).min(i8::MAX as f32) as i32;
    (8 + extra).min(i8::MAX as i32) as i8
}

pub fn waiting_on_you(sessions: &[Session]) -> usize {
    sessions.iter().filter(|s| s.status == SessionStatus::Waiting).count()
}

pub fn window_title(waiting: usize) -> String {
    match waiting {
        0 => "agentbench".into(),
        n => format!("({n}) agentbench: needs you"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Priority,
    Updated,
    Newest,
}

impl Sort {
    const ALL: [Sort; 3] = [Sort::Priority, Sort::Updated, Sort::Newest];

    fn label(self) -> &'static str {
        match self {
            Sort::Priority => "priority",
            Sort::Updated => "recently updated",
            Sort::Newest => "newest",
        }
    }
}

pub fn issue_matches(
    issue: &Issue,
    project: &str,
    sessions: &[Session],
    query: &str,
    label: &str,
) -> bool {
    if !label.is_empty() && !issue.labels.iter().any(|l| l == label) {
        return false;
    }
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let hay = format!(
        "#{} {} {} {} {} {}",
        crate::hub::untag(issue.id),
        project,
        issue.title,
        issue.body,
        issue.labels.join(" "),
        sessions
            .iter()
            .filter(|s| s.issue_id == Some(issue.id))
            .map(|s| s.agent.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    )
    .to_lowercase();
    query.split_whitespace().all(|word| hay.contains(word))
}

const BACKLOG_SHOWN: usize = 12;

fn goal_columns<'a>(
    shown: &[&'a Issue],
    visions: &[agentbench_core::Vision],
    names: &HashMap<Id, String>,
    everything: bool,
) -> Vec<(String, Option<IssueState>, Vec<&'a Issue>)> {
    let mut out: Vec<(String, Option<IssueState>, Vec<&'a Issue>)> = Vec::new();
    for v in visions {
        let prefix = if everything {
            names.get(&v.project_id).map(|n| format!("{n} ")).unwrap_or_default()
        } else {
            String::new()
        };
        for g in v.active_goals() {
            let mine: Vec<&Issue> = shown
                .iter()
                .copied()
                .filter(|i| i.project_id == v.project_id && i.goal.as_deref() == Some(g.id.as_str()))
                .collect();
            if everything && mine.is_empty() {
                continue;
            }
            out.push((format!("{prefix}{}", g.id), None, mine));
        }
    }
    let linked = |i: &&&Issue| {
        i.goal.as_deref().is_some_and(|g| {
            visions
                .iter()
                .any(|v| v.project_id == i.project_id && v.active_goals().any(|a| a.id == g))
        })
    };
    let rest: Vec<&Issue> = shown.iter().filter(|i| !linked(i)).copied().collect();
    let (off, none): (Vec<&Issue>, Vec<&Issue>) = rest.into_iter().partition(|i| i.off_vision);
    out.push(("no goal".to_string(), None, none));
    out.push(("off vision".to_string(), None, off));
    out
}

fn sort_issues(issues: &mut [&Issue], by: Sort) {
    match by {
        Sort::Priority => {
            issues.sort_by(|a, b| b.priority.cmp(&a.priority).then(b.updated_at.cmp(&a.updated_at)))
        }
        Sort::Updated => issues.sort_by_key(|i| std::cmp::Reverse(i.updated_at)),
        Sort::Newest => issues.sort_by_key(|i| std::cmp::Reverse(i.id)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Project,
    Everything,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectSort {
    Name,
    Open,
    Recent,
}

impl ProjectSort {
    const ALL: [ProjectSort; 3] = [ProjectSort::Name, ProjectSort::Open, ProjectSort::Recent];

    fn label(self) -> &'static str {
        match self {
            ProjectSort::Name => "name",
            ProjectSort::Open => "most open issues",
            ProjectSort::Recent => "recent activity",
        }
    }
}

pub fn project_matches(project: &Project, query: &str) -> bool {
    let hay = format!(
        "{} {} {}",
        project.name,
        project.path,
        project.remote.as_deref().unwrap_or_default()
    ) + " "
        + &project.tags.join(" ").to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| hay.contains(word))
}

fn sort_projects(
    projects: &mut [&Project],
    issues: &[Issue],
    sessions: &[Session],
    by: ProjectSort,
) {
    let open =
        |p: &Project| issues.iter().filter(|i| i.project_id == p.id && i.state.is_open()).count();
    let touched = |p: &Project| {
        let issue = issues.iter().filter(|i| i.project_id == p.id).map(|i| i.updated_at).max();
        let session = sessions.iter().filter(|s| s.project_id == p.id).map(|s| s.updated_at).max();
        issue.max(session).unwrap_or(p.created_at)
    };
    let name = |a: &Project, b: &Project| a.name.to_lowercase().cmp(&b.name.to_lowercase());
    let head =
        |a: &Project, b: &Project| b.builtin().cmp(&a.builtin()).then(b.pinned.cmp(&a.pinned));
    match by {
        ProjectSort::Name => projects.sort_by(|a, b| head(a, b).then_with(|| name(a, b))),
        ProjectSort::Open => projects.sort_by(|a, b| {
            head(a, b).then_with(|| open(b).cmp(&open(a))).then_with(|| name(a, b))
        }),
        ProjectSort::Recent => projects.sort_by(|a, b| {
            head(a, b).then_with(|| touched(b).cmp(&touched(a))).then_with(|| name(a, b))
        }),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    State,
    Goal,
}

impl Group {
    const ALL: [Group; 2] = [Group::State, Group::Goal];

    fn label(self) -> &'static str {
        match self {
            Group::State => "group by state",
            Group::Goal => "group by goal",
        }
    }
}

struct VisionEdit {
    project: Id,
    summary: String,
    goals: Vec<agentbench_core::Goal>,
    non_goals: String,
    versions: Vec<agentbench_core::Vision>,
}

impl VisionEdit {
    fn body(&self) -> agentbench_core::VisionBody {
        agentbench_core::VisionBody {
            summary: self.summary.trim().to_string(),
            goals: self.goals.clone(),
            non_goals: self
                .non_goals
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    Open,
    All,
    Process,
}

fn is_process(issue: &Issue) -> bool {
    issue.labels.iter().any(|l| l.eq_ignore_ascii_case("process"))
}

fn process_count(issue: &Issue) -> u32 {
    issue
        .title
        .trim_end()
        .strip_suffix(')')
        .and_then(|t| t.rsplit_once("(x"))
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(1)
}

fn filter_keeps(filter: Filter, issue: &Issue) -> bool {
    match filter {
        Filter::Open => issue.state.is_open(),
        Filter::All => true,
        Filter::Process => issue.state.is_open() && is_process(issue),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Where {
    Local,
    Remote,
}

pub struct LocalServer {
    pub start: Box<dyn Fn() -> Result<Server, String> + Send + Sync>,
}

struct AddProject {
    slot: u32,
    path: String,
    name: String,
    create: bool,
    folder: bool,
}

struct FileIssue {
    project: Id,
    title: String,
    body: String,
    level: Option<agentbench_core::ModelLevel>,
}

#[derive(Clone, PartialEq)]
enum PlaceChoice {
    Main,
    Existing(Id),
    New,
}

struct Start {
    project: Id,
    issue: Option<Id>,
    agent: String,
    model: String,
    place: PlaceChoice,
    branch: String,
    prompt: String,
}

/// The pages of the settings dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Speech,
    Autopilot,
    Disk,
    Branches,
    Agent,
    Titles,
}

struct Settings {
    page: Page,
    speech: crate::voice::Settings,
    place: Where,
    url: String,
    token: String,
    pin: String,
    servers: Vec<Remote>,
    server_name: String,
    server_status: Vec<(u32, bool, String)>,
    retrust: HashMap<u32, String>,
    /// The address a phone reaches this server at, for the pairing code.
    external: String,
    /// Whether the model's thinking is shown in chats.
    thinking: bool,
    /// Whether a phone tells you in the background when a chat needs you or finishes.
    alerts: bool,
    alerts_managed: bool,
    issues_first: bool,
    frame_stats: bool,
    /// Set by the scan key, for the window to open the camera.
    scan: bool,
    /// The token of the server this window is connected to, which the code carries.
    pair_token: String,
    /// The address of the connected server, used for the code when no other is given.
    pair_url: String,
    face: Typeface,
    agent_error: Option<String>,
    asking_agent: bool,
    ask_again: bool,
    model: agentbench_core::ModelSettings,
    loaded: bool,
    models: Option<Result<Vec<String>, String>>,
    asking: bool,
    title: agentbench_core::TitleSettings,
    title_loaded: bool,
    title_models: Option<Result<Vec<String>, String>>,
    title_asking: bool,
    supervisor_model: String,
    supervisor_loaded: bool,
    restart: Option<agentbench_core::RestartSettings>,
    tool_media: Option<agentbench_core::ToolMediaSettings>,
    shell: Option<agentbench_core::ShellSettings>,
    restart_asked: bool,
    disk: Option<agentbench_core::disk::DiskReport>,
    disk_asked: bool,
    disk_polled: i64,
    branches: Option<agentbench_core::branches::BranchReport>,
    branches_polled: i64,
    web_search: Option<agentbench_core::WebSearchStatus>,
    web_test: Option<Result<agentbench_core::WebSearchTestResult, String>>,
    web_testing: bool,
    /// Where the server runs speech: `None` until it answers, `Some(None)` when it cannot say.
    audio: Option<Option<agentbench_core::AudioStatus>>,
    /// The voices the server reads aloud in: `None` until it answers.
    voices: Option<Option<Vec<(String, String)>>>,
    /// The models the server reads speech with: `None` until it answers.
    speech_models: Option<Option<Vec<(String, String)>>>,
}

struct TerminalView {
    session: SessionId,
    screen: Option<agentbench_core::Screen>,
    asked: Option<web_time::Instant>,
    size: (u16, u16),
    jobs: Vec<agentbench_core::Job>,
    jobs_asked: Option<web_time::Instant>,
    job: Option<String>,
}

impl TerminalView {
    fn new(session: SessionId) -> TerminalView {
        TerminalView {
            session,
            screen: None,
            asked: None,
            size: (0, 0),
            jobs: Vec::new(),
            jobs_asked: None,
            job: None,
        }
    }
}

fn terminal_bytes(events: &[egui::Event]) -> String {
    let mut out = String::new();
    for e in events {
        match e {
            egui::Event::Text(t) | egui::Event::Paste(t) => {
                out.push_str(&t.replace("\r\n", "\r").replace('\n', "\r"))
            }
            egui::Event::Copy => out.push('\x03'),
            egui::Event::Cut => out.push('\x18'),
            egui::Event::Key { key, pressed: true, modifiers, .. } => {
                use egui::Key as K;
                if modifiers.ctrl && !modifiers.shift {
                    if let Some(c) = key.name().chars().next().filter(|_| key.name().len() == 1) {
                        let c = c.to_ascii_lowercase();
                        if c.is_ascii_lowercase() && !matches!(c, 'c' | 'x' | 'v') {
                            out.push((c as u8 - b'a' + 1) as char);
                        }
                    }
                    continue;
                }
                out.push_str(match key {
                    K::Enter => "\r",
                    K::Backspace => "\x7f",
                    K::Tab if modifiers.shift => "\x1b[Z",
                    K::Tab => "\t",
                    K::Escape => "\x1b",
                    K::ArrowUp => "\x1b[A",
                    K::ArrowDown => "\x1b[B",
                    K::ArrowRight => "\x1b[C",
                    K::ArrowLeft => "\x1b[D",
                    K::Home => "\x1b[H",
                    K::End => "\x1b[F",
                    K::Delete => "\x1b[3~",
                    K::PageUp => "\x1b[5~",
                    K::PageDown => "\x1b[6~",
                    _ => "",
                });
            }
            _ => {}
        }
    }
    out
}

const CONSOLE_EVERY: Duration = Duration::from_secs(1);
const TERMINAL_EVERY: Duration = Duration::from_millis(150);

fn job_state(j: &agentbench_core::Job) -> String {
    match (j.running, j.exit) {
        (true, _) => "running".into(),
        (false, Some(c)) => format!("exited {c}"),
        (false, None) => "ended".into(),
    }
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\x07' || (n == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => out.push('\n'),
            c => out.push(c),
        }
    }
    out
}

const HARU_GAP: Duration = Duration::from_secs(2);

struct HaruWords {
    at: i64,
    last: Instant,
    text: String,
}

#[derive(Default)]
struct HandsFree {
    paused: Option<SessionId>,
    asking: bool,
    sink: Option<crate::voice::Sink>,
    fake: bool,
    mic: Option<crate::voice::Mic>,
    clip_dir: Option<std::path::PathBuf>,
}

enum Confirm {
    Session(SessionId, String),
    Issue(Id, String),
    Merge(Id, i64, String),
    Node(Id, String),
    Rewind(SessionId, Id),
}

#[derive(Default)]
struct Transcript {
    rows: Vec<Message>,
    messages: Vec<Message>,
    last: Id,
    loading: bool,
    older_loading: bool,
    loaded_at: i64,
    load_error: Option<String>,
    load_failures: u32,
    retry_at: Option<Instant>,
    cached: bool,
    pulled: f32,
    complete: bool,
    rebuilds: u32,
    anchor: Option<f32>,
    content_h: f32,
    view_h: f32,
    view_bottom: f32,
    scroll_y: f32,
    shift: Option<f32>,
    place: agent_ui::anchor::Anchor,
    seek: Option<i64>,
    sought: Option<Id>,
    history_rev: Option<u32>,
    last_you: Option<Id>,
    open: Vec<agentbench_core::OpenMessage>,
    /// How tall each message was when last laid out, so the ones scrolled out of sight are not
    /// laid out again, only given their room. Thrown away when the width or the look changes.
    heights: Heights,
}

/// Heights of transcript entries. `of` holds what was measured for the current width and look.
/// When those change, the old heights (scaled to the new width) become `guess`: good enough to
/// leave room for entries out of sight, so a resize lays out only what is on screen.
#[derive(Default)]
struct Heights {
    key: (u32, u32, u32),
    width: f32,
    of: HashMap<Id, f32>,
    guess: HashMap<Id, f32>,
}

impl Heights {
    /// Move to a new width and look: measured heights turn into guesses.
    fn keep_for(&mut self, key: (u32, u32, u32), width: f32) -> bool {
        if self.key == key {
            return false;
        }
        // Text wraps about in proportion to the width; a different text size or font changes
        // heights in ways not worth guessing, but a stale guess is still better than none.
        let scale = if self.width > 0.0 && width > 0.0 { self.width / width } else { 1.0 };
        let old = std::mem::take(&mut self.of);
        for h in self.guess.values_mut() {
            *h *= scale;
        }
        for (id, h) in old {
            self.guess.insert(id, h * scale);
        }
        self.key = key;
        self.width = width;
        true
    }

    /// The height of an entry, measured if possible, else guessed.
    fn known(&self, id: Id) -> Option<f32> {
        self.of.get(&id).or_else(|| self.guess.get(&id)).copied()
    }

    fn measured(&mut self, id: Id, h: f32) {
        self.of.insert(id, h);
        self.guess.remove(&id);
    }

    fn forget(&mut self, id: Id) {
        self.of.remove(&id);
        self.guess.remove(&id);
    }
}

/// How far past the visible part of the transcript entries are still laid out, so a scroll
/// of a few lines never shows a gap.
const OVERSCAN: f32 = 300.0;
const FIRST_PAGE: usize = if cfg!(target_os = "android") { 40 } else { 150 };
const CACHED_ROWS: usize = 40;
const OLDER_PAGE: usize = 150;

pub struct App {
    client: Option<Hub>,
    view: Option<u32>,
    home_supervisor: u32,
    server_icons: HashMap<u32, (String, Option<egui::TextureHandle>)>,
    add_workspace: Option<Remote>,
    add_trust: Option<trust::Trust>,
    servers: Vec<Remote>,
    server_name: String,
    face: Typeface,
    installed: std::sync::Arc<Installed>,
    font_scan: Option<std::sync::mpsc::Receiver<Installed>>,
    font_load: Option<std::sync::mpsc::Receiver<egui::FontDefinitions>>,
    local: Option<std::sync::Arc<LocalServer>>,
    remote: bool,
    /// The address a phone reaches the server at, for the pairing code. Kept on this device.
    external: String,
    starting: Option<std::sync::mpsc::Receiver<Result<Server, String>>>,
    own: Option<Server>,
    own_tried: bool,
    own_starting: Option<std::sync::mpsc::Receiver<Result<Server, String>>>,
    overview: Option<Overview>,
    cursor: Option<Id>,
    watching: bool,
    offline: Option<(String, Instant)>,
    stall_block: Option<(crate::stall::Phase, Duration)>,
    notice: Option<(bool, String)>,
    tab: Tab,
    fresh: Option<Fresh>,
    filter: Filter,
    query: String,
    label: String,
    sort: Sort,
    scope: Scope,
    project_query: String,
    project_sort: ProjectSort,
    project_view: Option<Id>,
    project_notes: HashMap<Id, Vec<agentbench_core::NoteHistory>>,
    prompts: HashMap<Id, Vec<agentbench_core::prompts::Template>>,
    prompts_asked: HashMap<Id, Instant>,
    nodes: Option<Vec<agentbench_core::nodes::Node>>,
    nodes_asked: Option<Instant>,
    memory: Vec<agentbench_core::SessionMemory>,
    memory_asked: Option<Instant>,
    node_link: Option<nodes::NodeLink>,
    tag_filter: String,
    edit_tags: Option<(Id, String)>,
    notes_view: Option<(Id, Vec<agentbench_core::NoteHistory>)>,
    work: HashMap<Id, agentbench_core::work::IssueWork>,
    work_summaries: HashMap<Id, agentbench_core::work::WorkSummary>,
    work_view: Option<work::WorkView>,
    vision_edit: Option<VisionEdit>,
    group: Group,
    rename_chat: Option<(SessionId, String)>,
    rename_project: Option<(Id, String)>,
    viewer: Option<viewer::Viewer>,
    gpu: Option<eframe::egui_wgpu::RenderState>,
    project: Option<Id>,
    session: Option<SessionId>,
    grid: Grid,
    narrow: bool,
    /// Whether the project list is open over a narrow window, where it has no panel of its own.
    drawer: bool,
    quota_sheet: bool,
    /// The last link the app was opened with, so it is paired with once.
    last_link: Option<String>,
    /// A chat a tapped notification asked for, shown once the overview is loaded.
    open_pending: Option<SessionId>,
    /// The camera, while a pairing code is being scanned.
    scanner: Option<crate::scan::Scanner>,
    scan_view: Option<egui::TextureHandle>,
    /// How tall the on screen keyboard is, which the window is not resized for.
    keyboard: f32,
    link_checked: Instant,
    /// The chat in each tile. Tiles past the grid's size are hidden but remembered.
    slots: [Option<SessionId>; SLOTS],
    /// The focused tile: the one a chat opened from the list replaces.
    focus_at: usize,
    panes: HashMap<SessionId, Pane>,
    /// The form for a new chat has its own draft, as it has no session to key one by.
    new_pane: Pane,
    /// Set while a tile is drawn: it is small, and it is the one the keyboard and files go to.
    compact: bool,
    focused: bool,
    issue: Option<Id>,
    opened: HashSet<Id>,
    side_filter: String,
    folded_families: HashSet<SessionId>,
    transcripts: HashMap<SessionId, Transcript>,
    comments: HashMap<Id, Vec<Comment>>,
    issue_store: issue_store::IssueStore,
    draft: String,
    reply_target: HashMap<SessionId, (Id, String)>,
    open_list: Option<SessionId>,
    comment: String,
    add_project: Option<AddProject>,
    file_issue: Option<FileIssue>,
    model_drafts: HashMap<Id, [String; 3]>,
    start: Option<Start>,
    help: bool,
    new_worktree: Option<(Id, String)>,
    confirm: Option<Confirm>,
    terminal: Option<TerminalView>,
    onboard: Option<onboarding::Onboard>,
    onboard_opening: bool,
    onboard_dismissed: bool,
    onboard_checked: bool,
    preferred_agent: String,
    settings: Option<Settings>,
    save_requested: bool,
    tray: crate::attach::Tray,
    icons: HashMap<Id, Icon>,
    icon_tx: std::sync::mpsc::Sender<(Id, Option<egui::ColorImage>)>,
    icon_rx: std::sync::mpsc::Receiver<(Id, Option<egui::ColorImage>)>,
    voice: crate::voice::Voice,
    hold: crate::voice::Hold,
    hint: Option<(f64, &'static str)>,
    speech: crate::voice::Settings,
    #[cfg(not(target_arch = "wasm32"))]
    speech_watch: Option<crate::voice::settings::Watch>,
    /// Reading a reply aloud, and the message being read.
    reader: crate::voice::Reader,
    reading: Option<Id>,
    converse: crate::voice::Converse,
    talk_key: crate::voice::TalkKey,
    test_take: Option<Vec<u8>>,
    last_talk: Option<crate::voice::Talk>,
    conversing: Option<SessionId>,
    talk_turn: bool,
    focus: crate::voice::Focus,
    phone_keys: bool,    ignored_at: Option<Instant>,
    ignored_count: usize,
    hands_free: HandsFree,
    bridge: crate::voice::Bridge,
    haru: HashMap<SessionId, Vec<HaruWords>>,
    engine: crate::voice::engine::Engine,
    auto: Option<(Tile, crate::voice::autosend::Countdown)>,
    clock: Option<f64>,
    /// Models on the server the native agent is saved to use. None until asked.
    agent_models: HashMap<String, Result<Vec<String>, String>>,
    asking_models: HashSet<String>,
    markdown: markdown::Cache,
    follow: bool,
    jump: Option<Tile>,
    awaiting: Vec<(Id, Option<Id>, Instant)>,
    unconfirmed: Vec<Session>,
    consumed: agentbench_core::Consumed,
    outbox: agentbench_core::Outbox,
    cache_boot: Option<String>,
    title_sent: String,
    thinking: bool,
    frame_stats: bool,
    views: HashMap<SessionId, find::View>,
    found: Option<agentbench_core::SearchResults>,
    /// How many times the fonts were swapped, so measured transcript heights are dropped.
    fonts_loaded: u32,
    frames_held: u32,
    fonts_arrived: bool,
    fonts_applying: bool,
    header_bottoms: [f32; 2],
    started: Instant,
    /// Whether a phone tells you in the background when a chat needs you or finishes.
    alerts: bool,
    alerts_managed: bool,
    issues_first: bool,
    questions: questions::QuestionsLog,
    github: HashMap<Id, github::GithubView>,
    gh_tab: github::GhTab,
    outbox_shown: github::Sent,
    detail: Option<Id>,
    /// Put the cursor back in this tile's composer: set when speech lands in its draft.
    refocus: Option<Tile>,
    rewind_to: HashMap<SessionId, Id>,
    resending: HashMap<SessionId, (Id, String, Vec<agentbench_core::Upload>, egui::Context)>,
    /// How tall each tile's composer was when last drawn, so the transcript leaves it room.
    composer_h: HashMap<Option<Tile>, f32>,
    /// The tile being drawn, so a key pressed in it knows whose draft it works on.
    drawing: Option<Tile>,
    /// The tile whose speak key started the take in progress; the words go to its draft.
    speaking_in: Option<Tile>,
    /// The words the voice has put at the end of that draft so far, so the next reading can
    /// replace them rather than add to them.
    spoken: String,
    heard: HashMap<SessionId, Vec<String>>,
    /// A take given through `hear` is under way, as one from the microphone would be.
    hearing: bool,
    pairing_file: Option<std::path::PathBuf>,
    failures: u32,
    network: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Connected,
    Waiting,
    Reconnecting(Duration),
    Offline(Duration),
}

const BACKOFF: [u64; 5] = [1, 2, 5, 10, 30];

fn done_tally(o: &Overview) -> Vec<(Id, usize, i64)> {
    o.issue_tally
        .iter()
        .filter(|t| t.state == IssueState::Done)
        .map(|t| (t.project_id, t.count, t.updated_at))
        .collect()
}

fn backoff(failures: u32) -> Duration {
    let i = (failures.max(1) as usize - 1).min(BACKOFF.len() - 1);
    Duration::from_secs(BACKOFF[i])
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        storage: Option<&dyn eframe::Storage>,
        default_url: Option<String>,
    ) -> App {
        App::with_local(ctx, storage, default_url, None)
    }

    pub fn with_local(
        ctx: &egui::Context,
        storage: Option<&dyn eframe::Storage>,
        default_url: Option<String>,
        local: Option<LocalServer>,
    ) -> App {
        App::with_pairing(ctx, storage, default_url, local, None)
    }

    pub fn with_pairing(
        ctx: &egui::Context,
        storage: Option<&dyn eframe::Storage>,
        default_url: Option<String>,
        local: Option<LocalServer>,
        pairing_file: Option<std::path::PathBuf>,
    ) -> App {
        install(ctx);
        crate::probe::from_env();
        crate::probe::count_repaints(ctx);
        crate::probe::count_uploads(ctx);
        agent_ui::form::set_hooks(agent_ui::form::Hooks {
            drawn: crate::system::ime_field,
            owns_clipboard: crate::system::owns_clipboard,
            paste: crate::system::queue_paste,
        });
        let paired = pairing_file.as_deref().and_then(pairing::read);
        let pin = paired
            .as_ref()
            .map(|s| s.pin.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| storage.and_then(|s| s.get_string("pin")))
            .unwrap_or_default();
        let url = paired
            .as_ref()
            .map(|s| s.url.clone())
            .or_else(|| storage.and_then(|s| s.get_string("url")))
            .or(default_url)
            .unwrap_or_default();
        let token = paired
            .map(|s| s.token)
            .or_else(|| storage.and_then(|s| s.get_string("token")))
            .unwrap_or_default();
        let remote = local.is_none()
            || storage.and_then(|s| s.get_string("remote")).as_deref() == Some("true");
        let face = Typeface::load(storage);
        let installed = std::sync::Arc::new(Installed::none());
        fonts::apply(ctx, &face, &installed);
        let icon_channel = std::sync::mpsc::channel();
        let mut app = App {
            client: None,
            servers: storage
                .and_then(|s| s.get_string("servers"))
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default(),
            view: storage.and_then(|s| s.get_string("view")).and_then(|v| v.parse().ok()),
            home_supervisor: storage
                .and_then(|s| s.get_string("home_supervisor"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            server_icons: HashMap::new(),
            add_workspace: None,
            add_trust: None,
            server_name: storage
                .and_then(|s| s.get_string("server_name"))
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "this server".into()),
            face,
            installed,
            font_scan: scan_fonts(ctx),
            font_load: None,
            local: local.map(std::sync::Arc::new),
            remote,
            external: storage.and_then(|s| s.get_string("external")).unwrap_or_default(),
            starting: None,
            own: None,
            own_tried: false,
            own_starting: None,
            overview: None,
            cursor: None,
            watching: false,
            offline: None,
            stall_block: None,
            notice: None,
            tab: if storage.and_then(|s| s.get_string("issues_first")).as_deref() == Some("true") {
                Tab::Issues
            } else {
                Tab::Chat
            },
            fresh: None,
            filter: Filter::Open,
            query: String::new(),
            label: String::new(),
            sort: Sort::Priority,
            scope: Scope::Project,
            project_query: String::new(),
            project_sort: ProjectSort::Name,
            project_view: None,
            project_notes: HashMap::new(),
            prompts: HashMap::new(),
            prompts_asked: HashMap::new(),
            nodes: None,
            nodes_asked: None,
            memory: Vec::new(),
            memory_asked: None,
            node_link: None,
            tag_filter: String::new(),
            edit_tags: None,
            notes_view: None,
            work: HashMap::new(),
            work_summaries: HashMap::new(),
            work_view: None,
            vision_edit: None,
            group: Group::State,
            rename_chat: None,
            rename_project: None,
            viewer: None,
            gpu: None,
            project: None,
            session: None,
            grid: storage
                .and_then(|s| s.get_string("grid"))
                .and_then(|k| Grid::from_key(&k))
                .unwrap_or(Grid::Single),
            narrow: false,
            drawer: false,
            quota_sheet: false,
            last_link: None,
            open_pending: None,
            scanner: None,
            scan_view: None,
            keyboard: 0.0,
            link_checked: Instant::now() - Duration::from_secs(5),
            slots: {
                let mut slots = [None; SLOTS];
                let saved = storage.and_then(|s| s.get_string("tiles")).unwrap_or_default();
                for (slot, id) in slots.iter_mut().zip(saved.split(',')) {
                    *slot = id.parse::<SessionId>().ok();
                }
                slots
            },
            focus_at: storage
                .and_then(|s| s.get_string("focus"))
                .and_then(|f| f.parse::<usize>().ok())
                .filter(|f| *f < SLOTS)
                .unwrap_or(0),
            panes: HashMap::new(),
            new_pane: Pane::default(),
            compact: false,
            focused: true,
            issue: None,
            opened: HashSet::new(),
            side_filter: String::new(),
            folded_families: HashSet::new(),
            transcripts: HashMap::new(),
            comments: HashMap::new(),
            issue_store: Default::default(),
            draft: String::new(),
            reply_target: HashMap::new(),
            open_list: None,
            comment: String::new(),
            add_project: None,
            file_issue: None,
            model_drafts: HashMap::new(),
            start: None,
            help: false,
            new_worktree: None,
            confirm: None,
            terminal: None,
            onboard: None,
            onboard_opening: false,
            onboard_dismissed: false,
            onboard_checked: false,
            preferred_agent: String::new(),
            settings: None,
            save_requested: false,
            tray: crate::attach::Tray::default(),
            icons: HashMap::new(),
            icon_tx: icon_channel.0,
            icon_rx: icon_channel.1,
            voice: Default::default(),
            hold: Default::default(),
            hint: None,
            reader: Default::default(),
            reading: None,
            converse: Default::default(),
            talk_key: Default::default(),
            test_take: None,
            last_talk: None,
            conversing: None,
            talk_turn: false,
            focus: Default::default(),
            phone_keys: crate::voice::talk_key_is_button(),
            ignored_at: None,
            ignored_count: 0,
            hands_free: Default::default(),
            bridge: Default::default(),
            haru: HashMap::new(),
            engine: crate::voice::engine::Engine::in_dir(crate::voice::engine::dir()),
            auto: None,
            clock: None,
            speech: crate::voice::Settings::load(storage),
            #[cfg(not(target_arch = "wasm32"))]
            speech_watch: None,
            agent_models: HashMap::new(),
            asking_models: HashSet::new(),
            markdown: markdown::Cache::default(),
            follow: true,
            jump: None,
            awaiting: Vec::new(),
            unconfirmed: Vec::new(),
            consumed: agentbench_core::Consumed::default(),
            outbox: storage
                .and_then(|s| s.get_string("outbox"))
                .map(|j| agentbench_core::Outbox::load(&j))
                .unwrap_or_default(),
            cache_boot: storage.and_then(|s| s.get_string("rows_cache")),
            title_sent: String::new(),
            refocus: None,
            rewind_to: HashMap::new(),
            resending: HashMap::new(),
            composer_h: HashMap::new(),
            drawing: None,
            speaking_in: None,
            spoken: String::new(),
            heard: HashMap::new(),
            hearing: false,
            fonts_loaded: 0,
            frames_held: 0,
            fonts_arrived: false,
            fonts_applying: false,
            header_bottoms: [0.0; 2],
            started: Instant::now(),
            thinking: storage.and_then(|s| s.get_string("thinking")).as_deref() != Some("false"),
            frame_stats: storage.and_then(|s| s.get_string("frame_stats")).as_deref() == Some("true"),
            views: find::load_filters(storage.and_then(|s| s.get_string("chat_filters"))),
            found: None,
            alerts: storage.and_then(|s| s.get_string("alerts")).as_deref() != Some("false"),
            alerts_managed: storage.and_then(|s| s.get_string("alerts_managed")).as_deref()
                == Some("true"),
            issues_first: storage.and_then(|s| s.get_string("issues_first")).as_deref()
                == Some("true"),
            questions: questions::QuestionsLog::opened(storage.and_then(|s| s.get_string("questions_open")).as_deref() == Some("true")),
            github: HashMap::new(),
            gh_tab: github::GhTab::Issues,
            outbox_shown: github::Sent::Waiting,
            detail: None,
            pairing_file,
            failures: 0,
            network: crate::system::network_generation(),
        };
        if app.frame_stats {
            crate::probe::enable(true);
        }
        if !app.remote {
            app.start_local(ctx);
        } else if url.is_empty() || token.is_empty() {
            log::info!("agentbench connect screen shown");
            app.open_settings();
            if let Some(st) = &mut app.settings {
                (st.url, st.token, st.pin) = (url, token, pin);
            }
        } else {
            log::info!("agentbench connecting to the saved server");
            app.connect_to(ctx, Server::new(url, token).pinned(pin));
        }
        app
    }

    pub fn store(&self, storage: &mut dyn eframe::Storage) {
        self.face.save(storage);
        storage.set_string("remote", self.remote.to_string());
        storage.set_string("external", self.external.clone());
        storage.set_string("servers", serde_json::to_string(&self.servers).unwrap_or_default());
        storage.set_string("server_name", self.server_name.clone());
        storage.set_string("view", self.view.map(|v| v.to_string()).unwrap_or_default());
        storage.set_string("home_supervisor", self.home_supervisor.to_string());
        storage.set_string("thinking", self.thinking.to_string());
        storage.set_string("frame_stats", self.frame_stats.to_string());
        storage.set_string("chat_filters", find::save_filters(&self.views));
        storage.set_string("alerts", self.alerts.to_string());
        storage.set_string("alerts_managed", self.alerts_managed.to_string());
        storage.set_string("issues_first", self.issues_first.to_string());
        storage.set_string("questions_open", self.questions.open.to_string());
        storage.set_string("outbox", self.outbox.save());
        storage.set_string("rows_cache", self.rows_cache());
        self.speech.save(storage);
        storage.set_string("grid", self.grid.key());
        let tiles: Vec<String> =
            self.slots.iter().map(|s| s.map(|s| s.to_string()).unwrap_or_default()).collect();
        storage.set_string("tiles", tiles.join(","));
        storage.set_string("focus", self.focus_at.to_string());
        if let Some(c) = self.client.as_ref().filter(|_| self.remote) {
            storage.set_string("url", c.server.url.clone());
            storage.set_string("token", c.server.token.clone());
            storage.set_string("pin", c.server.pin.clone());
        }
    }

    pub fn is_local(&self) -> bool {
        !self.remote
    }

    pub fn drop_connection(&mut self) {
        if let Some(client) = &mut self.client {
            client.reset();
            self.watching = false;
            self.offline = None;
            client.overview();
        }
    }

    pub fn failure_count(&self) -> u32 {
        self.failures
    }

    pub fn link_needs_row(&self) -> bool {
        self.remote && self.link() != Link::Connected && (self.failures > 1 || self.link() == Link::Waiting)
    }

    pub fn set_watch_wait(&mut self, seconds: u64) {
        if let Some(client) = &mut self.client {
            client.set_watch_wait(seconds);
        }
    }

    pub fn link(&self) -> Link {
        match &self.offline {
            None if self.failures == 0 && self.client.as_ref().is_some_and(|c| c.waiting_for_server()) => Link::Waiting,
            None if self.failures == 0 => Link::Connected,
            None => Link::Reconnecting(Duration::ZERO),
            Some((_, at)) => {
                let wait = backoff(self.failures).saturating_sub(at.elapsed());
                if self.failures as usize >= BACKOFF.len() {
                    Link::Offline(wait)
                } else {
                    Link::Reconnecting(wait)
                }
            }
        }
    }

    fn start_local(&mut self, ctx: &egui::Context) {
        let Some(local) = self.local.clone() else {
            return;
        };
        self.client = None;
        self.overview = None;
        self.offline = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        crate::spawn_blocking(move || {
            let _ = tx.send((local.start)());
            ctx.request_repaint();
        });
        self.starting = Some(rx);
    }

    fn poll_starting(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.starting else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(server)) => {
                self.starting = None;
                self.own = Some(server.clone());
                self.connect_to(ctx, server);
            }
            Ok(Err(e)) => {
                self.starting = None;
                self.offline = Some((e, Instant::now()));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.starting = None,
        }
    }

    /// Tell the background service which server to watch, and whether to.
    fn watch_targets(&self, primary: &Server) -> Vec<crate::notify::Watched> {
        let w = |name: &str, url: &str, token: &str| crate::notify::Watched {
            name: name.to_string(),
            url: url.to_string(),
            token: token.to_string(),
        };
        crate::notify::watch_list(
            w(&self.server_name, &primary.url, &primary.token),
            self.servers.iter().map(|r| w(&r.name, &r.url, &r.token)),
        )
    }

    fn sync_alerts(&self) {
        if let Some(c) = &self.client {
            crate::notify::watch(&self.watch_targets(&c.server), self.alerts, self.alerts_managed);
        }
    }

    fn connect_to(&mut self, ctx: &egui::Context, server: Server) {
        crate::notify::watch(&self.watch_targets(&server), self.alerts, self.alerts_managed);
        self.keep_pairing(&server);
        let ctx = ctx.clone();
        let client =
            Hub::new(&self.server_name, server, &self.servers, move || ctx.request_repaint());
        self.client = Some(client);
        self.apply_view();
        self.agent_models.clear();
        self.asking_models.clear();
        self.overview = None;
        self.cursor = None;
        self.watching = false;
        self.offline = None;
        self.onboard_checked = false;
        self.onboard_dismissed = false;
        self.transcripts.clear();
        self.comments.clear();
        self.work.clear();
        self.work_summaries.clear();
    }

    fn keep_pairing(&self, server: &Server) {
        let Some(file) = self.pairing_file.clone().filter(|_| self.remote) else {
            return;
        };
        let server = server.clone();
        crate::spawn_blocking(move || {
            if pairing::read(&file).as_ref() == Some(&server) {
                return;
            }
            if let Err(e) = pairing::write(&file, &server) {
                log::warn!("could not keep the pairing in {}: {e}", file.display());
            }
        });
    }

    /// Whether a project is the built-in home folder, which has no git repo behind it.
    pub(super) fn project_icon(&mut self, project: Id) -> Option<&Icon> {
        if let std::collections::hash_map::Entry::Vacant(e) = self.icons.entry(project) {
            e.insert(Icon::Loading);
            if let Some(c) = &self.client {
                let tx = self.icon_tx.clone();
                c.project_icon(project, move |bytes| {
                    let image = bytes.as_deref().and_then(crate::attach::decode);
                    let _ = tx.send((project, image));
                });
            }
        }
        self.icons.get(&project)
    }

    pub fn icon_state(&self, project: Id) -> &'static str {
        match self.icons.get(&project) {
            None => "unasked",
            Some(Icon::Loading) => "loading",
            Some(Icon::Missing) => "missing",
            Some(Icon::Ready(_)) => "ready",
        }
    }

    fn is_home(&self, project: Id) -> bool {
        self.overview
            .as_ref()
            .is_some_and(|o| o.projects.iter().any(|p| p.id == project && p.builtin()))
    }

    /// Connect to the server a pairing link names, and keep it for next time.
    pub fn pair(&mut self, ctx: &egui::Context, with: agentbench_core::pairing::Pairing) {
        self.settings = None;
        self.remote = true;
        self.connect_to(
            ctx,
            Server::new(with.url.trim(), with.token.trim()).pinned(with.fp.trim()),
        );
        self.notice = Some((true, format!("paired with {}", agentbench_core::host_of(&with.url))));
    }

    /// Reads the link the app was opened with, when it is new, and pairs with it.
    fn open_launch_link(&mut self, ctx: &egui::Context) {
        let Some(text) = crate::system::launch_link() else {
            return;
        };
        if self.last_link.as_deref() == Some(text.as_str()) {
            return;
        }
        self.last_link = Some(text.clone());
        if let Some(p) = agentbench_core::pairing::Pairing::parse(&text) {
            self.pair(ctx, p);
        } else if let Some(id) = chat_in_link(&text) {
            // A tapped notification: show that chat once the overview has it.
            self.open_pending = Some(id);
        } else if cfg!(debug_assertions)
            && let Some((said, last)) = speech_in_link(&text)
        {
            self.hear(&said, last);
        }
    }

    /// Opens the chat a notification named, when the server's chats are known.
    fn open_pending_chat(&mut self) {
        let Some(id) = self.open_pending else {
            return;
        };
        let Some(o) = &self.overview else {
            return;
        };
        let found = o.sessions.iter().find(|s| s.id == id).map(|s| s.project_id);
        self.open_pending = None;
        if let Some(project) = found {
            self.open_session(id, project);
        }
    }

    /// On a phone the app is drawn under the status bar and the gesture bar, and the window is not
    /// resized for the keyboard. Tell egui how much of the screen those take, so panels and
    /// dialogs stay clear of them.
    fn keep_clear_of_the_system(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !cfg!(target_os = "android") {
            return;
        }
        let height = crate::system::keyboard_height(ctx);
        if (height > 0.0) != (self.keyboard > 0.0) {
            crate::system::keyboard_visible(ctx, height > 0.0);
        }
        self.keyboard = height;
        let bottom = self.keyboard.max(crate::system::bottom_inset(ctx));
        raw.safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
            left: 0.0,
            right: 0.0,
            top: crate::system::top_inset(ctx),
            bottom,
        }));
    }

    fn keep_drawing_while_the_keyboard_moves(&self, ctx: &egui::Context) {
        if cfg!(target_os = "android") && (self.keyboard > 0.0 || ctx.egui_wants_keyboard_input()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub fn open_add_workspace_form(&mut self) {
        let slot = self.servers.iter().map(|r| r.slot).max().unwrap_or(0) + 1;
        self.add_workspace = Some(Remote {
            slot,
            name: String::new(),
            url: String::new(),
            token: String::new(),
            icon: String::new(),
            pin: String::new(),
        });
    }

    pub fn ask_to_close_chat(&mut self, sid: SessionId) {
        if let Some(title) = self.session_by_id(sid).map(|s| s.title.clone()) {
            self.confirm = Some(Confirm::Session(sid, title));
        }
    }

    pub fn open_file_issue_form(&mut self, project: Id) {
        self.file_issue = Some(FileIssue { project, title: String::new(), body: String::new(), level: None });
    }

    pub fn open_new_chat_form(&mut self) {
        self.open_start(None);
    }

    pub fn open_issue_start_form(&mut self, issue: Id) {
        let found = self.listed_issues().into_iter().find(|i| i.id == issue);
        if let Some(issue) = found {
            self.open_start(Some(&issue));
        }
    }

    pub fn type_start_prompt(&mut self, text: &str) {
        if let Some(s) = &mut self.start {
            s.prompt = text.to_string();
            if s.issue.is_none() {
                s.place = PlaceChoice::Main;
            } else {
                s.branch = "issue-branch".into();
            }
        }
    }

    pub fn inject_reply(&mut self, reply: crate::client::Reply) {
        self.handle(reply);
    }

    pub fn open_settings_page(&mut self, page: &str) {
        self.open_settings();
        self.settings_page(page);
    }

    pub fn show_issue_work(&mut self, issue: Id) {
        self.tab = Tab::Issues;
        self.issue = Some(issue);
        if let Some(c) = &mut self.client {
            c.comments(issue);
        }
        self.ask_work(issue);
    }

    pub fn open_help(&mut self) {
        self.help = true;
    }

    /// Whether the project list is open over a narrow window.
    pub fn drawer_open(&self) -> bool {
        self.drawer
    }

    /// The device the server says its speech runs on, once the settings dialog has asked.
    /// The speech models the settings dialog was told about, once the server has answered.
    pub fn settings_speech_models(&self) -> Option<Option<Vec<(String, String)>>> {
        self.settings.as_ref()?.speech_models.clone()
    }

    /// The voices the settings dialog was told about, once the server has answered.
    pub fn settings_voices(&self) -> Option<Option<Vec<(String, String)>>> {
        self.settings.as_ref()?.voices.clone()
    }

    pub fn settings_audio_device(&self) -> Option<String> {
        self.settings.as_ref()?.audio.clone()?.map(|a| a.device)
    }

    pub fn onboarding_open(&self) -> bool {
        self.onboard.is_some()
    }

    pub fn onboarding_providers(&self) -> Vec<agentbench_core::ProviderKind> {
        self.onboard.as_ref().map(|o| o.working_kinds()).unwrap_or_default()
    }

    pub fn onboarding_step(&self) -> String {
        self.onboard.as_ref().map(|o| o.step_name()).unwrap_or_default()
    }

    pub fn settings_loaded(&self) -> Option<bool> {
        self.settings.as_ref().map(|s| s.loaded)
    }

    pub fn pick_fresh_agent(&mut self, agent: &str) {
        if let Some(f) = &mut self.fresh {
            f.agent = agent.into();
        }
    }

    pub fn models_for(&self, agent: &str) -> Option<usize> {
        match self.agent_models.get(agent)? {
            Ok(l) => Some(l.len()),
            Err(_) => Some(0),
        }
    }

    /// Show a page of the settings dialog: general, speech, agent or titles.
    pub fn settings_page(&mut self, page: &str) {
        if let Some(st) = &mut self.settings {
            st.page = match page {
                "speech" => Page::Speech,
                "autopilot" | "projects" => Page::Autopilot,
                "disk" => Page::Disk,
                "branches" => Page::Branches,
                "agent" => Page::Agent,
                "titles" => Page::Titles,
                _ => Page::General,
            };
        }
    }

    /// Pick the model voice input runs locally.
    /// Read speech on the agentbench server, as a phone does.
    pub fn settings_use_server_speech(&mut self) {
        if let Some(st) = &mut self.settings {
            st.speech.mode = crate::voice::Mode::Agentbench;
        }
    }

    pub fn settings_set_speech_model(&mut self, id: &str) {
        if let Some(st) = &mut self.settings {
            st.speech.model = id.into();
        }
    }

    pub fn settings_title_loaded(&self) -> bool {
        self.settings.as_ref().is_some_and(|s| s.title_loaded)
    }

    pub fn settings_supervisor_loaded(&self) -> bool {
        self.settings.as_ref().is_some_and(|s| s.supervisor_loaded)
    }

    pub fn settings_set_supervisor_model(&mut self, model: &str) {
        if let Some(st) = &mut self.settings {
            st.supervisor_model = model.into();
        }
    }

    pub fn settings_restart(&self) -> Option<agentbench_core::RestartSettings> {
        self.settings.as_ref().and_then(|s| s.restart.clone())
    }

    pub fn settings_web_search(&self) -> Option<agentbench_core::WebSearchStatus> {
        self.settings.as_ref().and_then(|s| s.web_search.clone())
    }

    pub fn settings_web_test(&self) -> Option<Result<agentbench_core::WebSearchTestResult, String>> {
        self.settings.as_ref().and_then(|s| s.web_test.clone())
    }

    /// Fill in one model level (low, medium or high) as the settings dialog would.
    pub fn settings_set_level(&mut self, level: &str, url: &str, model: &str) {
        if let Some(st) = &mut self.settings {
            let l = match level {
                "low" => &mut st.model.low,
                "medium" => &mut st.model.medium,
                _ => &mut st.model.high,
            };
            l.url = url.into();
            l.model = model.into();
        }
    }

    pub fn settings_set_title(&mut self, url: &str, model: &str) {
        if let Some(st) = &mut self.settings {
            st.title.url = url.into();
            st.title.model = model.into();
        }
    }

    pub fn settings_set_server(&mut self, url: &str, token: &str) {
        if let Some(st) = &mut self.settings {
            st.place = Where::Remote;
            st.url = url.into();
            st.token = token.into();
        }
    }

    pub fn settings_set_agent_model(&mut self, url: &str, model: &str) {
        if let Some(st) = &mut self.settings {
            st.model.url = url.into();
            st.model.model = model.into();
        }
    }

    pub fn settings_use_this_machine(&mut self) {
        if let Some(st) = &mut self.settings {
            st.place = Where::Local;
        }
    }

    pub fn settings_external(&self) -> Option<String> {
        self.settings.as_ref().map(|st| st.external.clone())
    }

    pub fn settings_set_external(&mut self, external: &str) {
        if let Some(st) = &mut self.settings {
            st.external = external.into();
        }
    }

    /// The link the settings' pairing code holds, if it shows one.
    pub fn settings_pairing(&self) -> Option<agentbench_core::pairing::Pairing> {
        self.settings.as_ref().and_then(pairing_of)
    }

    pub fn settings_set_text_size(&mut self, size: f32) {
        if let Some(st) = &mut self.settings {
            st.face.size = size;
        }
    }

    /// The draft of the tile whose speak key was pressed. The draft on screen belongs to
    /// whichever tile is being drawn, and none is when speech arrives.
    fn speech_draft(&mut self) -> (Tile, &mut String) {
        let tile = self.speaking_in.unwrap_or(Tile::New);
        let draft = match tile {
            Tile::Chat(s) => &mut self.panes.entry(s).or_default().draft,
            Tile::New | Tile::Empty => &mut self.new_pane.draft,
        };
        (tile, draft)
    }

    /// Put what was said at the end of the draft, in place of what an earlier reading of the same
    /// take put there. `last` ends the take.
    pub fn add_speech(&mut self, text: &str, last: bool) {
        let spoken = std::mem::take(&mut self.spoken);
        let (tile, draft) = self.speech_draft();
        if !spoken.is_empty() && draft.ends_with(&spoken) {
            draft.truncate(draft.len() - spoken.len());
        }
        let before = draft.len();
        crate::voice::append(draft, text);
        let added = draft[before..].to_string();
        if let Tile::Chat(s) = tile {
            let heard = self.heard.entry(s).or_default();
            heard.retain(|h| *h != spoken.trim());
            if !added.trim().is_empty() {
                heard.push(added.trim().to_string());
            }
        }
        self.refocus = Some(tile);
        if last {
            self.speaking_in = None;
        } else {
            self.spoken = added;
        }
    }

    pub fn take_was_sent(&mut self, session: SessionId, text: &str) -> bool {
        let heard = self.heard.remove(&session).unwrap_or_default();
        heard.iter().any(|h| text.contains(h.as_str()))
    }

    /// Take `said` as speech heard for the chat in use, as the microphone would give it.
    #[doc(hidden)]
    pub fn hear(&mut self, said: &str, last: bool) {
        if self.speaking_in.is_none() {
            self.speaking_in = match self.session {
                Some(s) => Some(Tile::Chat(s)),
                None => Some(Tile::New),
            };
        }
        self.hearing = !last;
        self.add_speech(said, last);
    }

    /// Take back what a take wrote into the draft, because it came to nothing.
    fn drop_speech(&mut self) {
        let spoken = std::mem::take(&mut self.spoken);
        if !spoken.is_empty() {
            let (tile, _) = self.speech_draft();
            if let Tile::Chat(s) = tile
                && let Some(h) = self.heard.get_mut(&s)
            {
                h.retain(|x| *x != spoken.trim());
            }
            let (_, draft) = self.speech_draft();
            if draft.ends_with(&spoken) {
                draft.truncate(draft.len() - spoken.len());
            }
        }
        self.speaking_in = None;
    }

    fn release_hold(&mut self, now: f64, wake: impl Fn() + Send + Sync + 'static) {
        use crate::voice::Release;
        let seconds = self.voice.seconds();
        match self.hold.release(seconds) {
            Release::Finish => self.voice.finish(&self.speech_now(), wake),
            Release::Cancel => {
                self.voice.cancel();
                self.drop_speech();
            }
            Release::TooShort => {
                self.voice.cancel();
                self.drop_speech();
                self.hint = Some((now + 2.0, "Hold to talk"));
            }
            Release::Nothing => {}
        }
    }

    fn hold_hint(&mut self, now: f64) -> Option<&'static str> {
        match self.hint {
            Some((until, text)) if now < until => Some(text),
            _ => {
                self.hint = None;
                None
            }
        }
    }

    #[doc(hidden)]
    pub fn recording_held(&mut self, seconds: f32, level: f32, off_button: bool) {
        self.voice.show_recording(seconds, level);
        self.hold.press();
        self.hold.drag(!off_button);
    }

    #[doc(hidden)]
    pub fn short_tap_on_speak(&mut self, now: f64) {
        self.hold.press();
        self.release_hold(now, || {});
    }

    /// Whether `speak` is under way, for tests.
    pub fn speaking(&self) -> bool {
        self.voice.busy()
    }

    /// The speech settings as the voice should use them now: the agentbench server option becomes
    /// the address and token of the server this window is connected to.
    fn speech_now(&self) -> crate::voice::Settings {
        let server = self.client.as_ref().map(|c| (c.server.url.as_str(), c.server.token.as_str()));
        let own = self.own.as_ref().or_else(|| self.client.as_ref().filter(|_| !self.remote).map(|c| &c.server));
        let mut now = self.speech.resolved_with(server, own.map(|s| (s.url.as_str(), s.token.as_str())));
        if self.speech.mode == crate::voice::Mode::Agentbench {
            now.pin = self.client.as_ref().map(|c| c.server.pin.clone()).unwrap_or_default();
        } else if self.speech.mode == crate::voice::Mode::Local {
            now.pin = own.map(|s| s.pin.clone()).unwrap_or_default();
        }
        now
    }

    fn own_server(&mut self) {
        if self.own.is_some() || self.own_tried || self.speech.mode != crate::voice::Mode::Local || !self.remote {
            return;
        }
        let Some(local) = self.local.clone() else { return };
        self.own_tried = true;
        let (tx, rx) = std::sync::mpsc::channel();
        crate::spawn_blocking(move || {
            let _ = tx.send((local.start)());
        });
        self.own_starting = Some(rx);
    }

    fn poll_own(&mut self) {
        let Some(rx) = &self.own_starting else { return };
        match rx.try_recv() {
            Ok(Ok(s)) => {
                self.own = Some(s);
                self.own_starting = None;
            }
            Ok(Err(e)) => {
                self.own_starting = None;
                self.notice = Some((false, format!("could not start the agentbench server on this machine: {e}")));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.own_starting = None,
        }
    }

    fn rewindable(&self, session: SessionId) -> Option<Option<&'static str>> {
        let s = self.session_by_id(session)?;
        if !self.server_has(s.project_id, agentbench_core::API_REWIND_REMOVES) {
            return Some(Some("the server is older than this feature"));
        }
        if s.status.busy() {
            return Some(Some("stop the agent first"));
        }
        if self.worktree(s.worktree_id).is_some_and(|w| self.node_lost(&w.node_name)) {
            return Some(Some("the node this session runs on is offline"));
        }
        let agent = self
            .overview
            .as_ref()
            .and_then(|o| o.agents.iter().find(|a| a.name == s.agent));
        if !agent.is_none_or(|a| a.rewinds) {
            return Some(Some("this agent carries its own conversation"));
        }
        Some(None)
    }

    /// Read a reply aloud with the connected server's voice, or stop if that reply is being read.
    pub(super) fn toggle_reading(&mut self, ctx: &egui::Context, id: Id, text: &str) {        if self.reading == Some(id) && self.reader.busy() {
            self.reader.stop();
            self.reading = None;
            return;
        }
        let Some(from) = self.reading_source() else {
            self.notice =
                Some((false, "no server to read aloud from; set one in settings".into()));
            return;
        };
        let ctx = ctx.clone();
        match self.reader.start(text, from, move || ctx.request_repaint()) {
            Ok(()) => self.reading = Some(id),
            Err(e) => {
                self.reading = None;
                self.notice = Some((false, e));
            }
        }
    }

    fn reading_source(&self) -> Option<crate::voice::Source> {
        if self.speech.mode == crate::voice::Mode::Server && !self.speech.url.trim().is_empty() {
            let url = self.speech.url.trim_end_matches('/').trim_end_matches("/v1");
            return Some(crate::voice::Source {
                url: url.trim_end_matches('/').to_string(),
                token: self.speech.key.clone(),
                pin: String::new(),
                voice: self.speech.reply_voice.clone(),
            });
        }
        let c = self.client.as_ref()?;
        Some(crate::voice::Source {
            url: c.server.base(),
            token: c.server.token.clone(),
            pin: c.server.pin.clone(),
            voice: self.speech.reply_voice.clone(),
        })
    }

    #[doc(hidden)]
    pub fn voice_test_silent(&mut self) {
        self.reader.silent();
    }

    fn now(&self, ctx: &egui::Context) -> f64 {
        self.clock.unwrap_or_else(|| ctx.input(|i| i.time))
    }

    fn start_auto_send(&mut self, ctx: &egui::Context, tile: Tile, said: &str) {
        self.auto = None;
        let Tile::Chat(sid) = tile else { return };
        let supervisor_voice = self.speech.converse && self.supervisor_chat() == Some(sid);
        if !self.speech.auto_send
            || supervisor_voice
            || !crate::voice::autosend::sendable(said)
            || self.client.is_none()
        {
            return;
        }
        let draft = self.draft_of(sid).to_string();
        if let Some(c) = crate::voice::autosend::Countdown::start(
            &draft,
            self.now(ctx),
            self.speech.auto_send_secs,
        ) {
            self.auto = Some((tile, c));
            ctx.request_repaint();
        }
    }

    #[doc(hidden)]
    pub fn voice_test_clock(&mut self, now: f64) {
        self.clock = Some(now);
    }

    #[doc(hidden)]
    pub fn voice_test_auto_send(&self) -> bool {
        self.speech.auto_send
    }

    #[doc(hidden)]
    pub fn voice_test_countdown(&self) -> bool {
        self.auto.is_some()
    }

    #[doc(hidden)]
    pub fn voice_test_set_auto_send(&mut self, on: bool, secs: u32) {
        self.speech.auto_send = on;
        self.speech.auto_send_secs = secs;
    }

    #[doc(hidden)]
    pub fn voice_test_final(&mut self, ctx: &egui::Context, said: &str) {
        let tile = match self.session {
            Some(s) => Tile::Chat(s),
            None => Tile::New,
        };
        self.speaking_in = Some(tile);
        self.add_speech(said, true);
        self.start_auto_send(ctx, tile, said);
    }

    #[doc(hidden)]
    pub fn voice_test_take(&mut self, wav: &[u8], ctx: &egui::Context) -> Result<(), String> {
        let ctx = ctx.clone();
        self.auto = None;
        if let Some(sid) = self.supervisor_chat().filter(|_| self.speech.converse) {
            if self.conversing.is_none() {
                let last = self.transcripts.get(&sid).map_or(0, |t| t.last);
                self.converse.begin(last);
                self.conversing = Some(sid);
            }
            self.talk_turn = true;
        }
        self.voice.read_take(wav, &self.speech_now(), move || ctx.request_repaint())
    }

    #[doc(hidden)]
    pub fn voice_test_spoken(&mut self) -> Vec<String> {
        self.reader.spoken()
    }

    #[doc(hidden)]
    pub fn voice_test_waiting(&self) -> usize {
        self.converse.waiting()
    }

    #[doc(hidden)]
    pub fn voice_test_pending(&self) -> usize {
        self.converse.waiting() + self.reader.busy() as usize
    }

    #[doc(hidden)]
    pub fn voice_test_reading(&self) -> bool {
        self.reader.busy()
    }

    #[doc(hidden)]
    pub fn transcript_talk(&self, session: SessionId) -> Vec<String> {
        self.transcripts
            .get(&session)
            .map(|t| {
                t.rows
                    .iter()
                    .filter_map(|m| match &m.entry {
                        Entry::User { text, .. } => Some(format!("user: {text}")),
                        Entry::Assistant { text } => Some(format!("assistant: {text}")),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[doc(hidden)]
    pub fn voice_test_barge(&mut self, wav: &[u8], ctx: &egui::Context) -> Result<(), String> {
        self.barge_in();
        self.voice_test_take(wav, ctx)
    }

    #[doc(hidden)]
    pub fn voice_test_talk_key(
        &mut self,
        wav: &[u8],
        ctx: &egui::Context,
        down: bool,
    ) -> Option<crate::voice::Talk> {
        self.test_take = Some(wav.to_vec());
        self.talk(ctx, down);
        self.test_take = None;
        self.last_talk.take()
    }

    #[doc(hidden)]
    pub fn voice_test_conversing(&self) -> bool {
        self.conversing.is_some() && self.conversing == self.session
    }

    #[doc(hidden)]
    pub fn voice_test_send(&mut self, said: &str) {
        self.say_to_supervisor(said);
    }

    pub(super) fn talk_toggle(&mut self, ctx: &egui::Context) {
        let hold = self.speech.hold_to_talk;
        self.speech.hold_to_talk = false;
        self.talk_key.release(false, false);
        self.talk(ctx, true);
        self.speech.hold_to_talk = hold;
    }

    fn phone_audio_tick(&mut self, ctx: &egui::Context) {
        for _ in 0..crate::voice::headset_presses() {
            self.headset_press(ctx);
        }
        let want = self.speech.converse
            && self.conversing.is_some()
            && (self.voice.listening() || self.reader.busy());
        self.focus.set(want);
        if self.speech.converse
            && self.conversing.is_some()
            && self.conversing == self.session
            && let Some(wav) = crate::voice::injected_take()
        {
            self.talk_turn = true;
            self.voice.cancel();
            let ctx = ctx.clone();
            if let Err(e) = self.voice.read_take(&wav, &self.speech_now(), move || ctx.request_repaint()) {
                self.notice = Some((false, e));
            }
        }
    }

    pub fn headset_press(&mut self, ctx: &egui::Context) {
        let here = self.speech.converse && self.conversing.is_some() && self.conversing == self.session;
        match crate::voice::headset_action(here, self.reader.busy(), self.voice.listening()) {
            crate::voice::HeadsetAction::CutReading => self.barge_in(),
            crate::voice::HeadsetAction::Toggle => self.talk_toggle(ctx),
            crate::voice::HeadsetAction::Ignore => {}
        }
    }

    #[doc(hidden)]
    pub fn voice_test_phone_keys(&mut self, on: bool) {
        self.phone_keys = on;
    }

    #[doc(hidden)]
    pub fn voice_test_headset(&mut self, wav: &[u8], ctx: &egui::Context) {
        self.test_take = Some(wav.to_vec());
        self.headset_press(ctx);
        self.test_take = None;
    }

    #[doc(hidden)]
    pub fn voice_test_focus(&mut self, handle: std::sync::Arc<dyn crate::voice::FocusHandle>) {
        self.focus = crate::voice::Focus::with(handle);
    }

    #[doc(hidden)]
    pub fn voice_test_focus_held(&self) -> bool {
        self.focus.held()
    }

    #[doc(hidden)]
    pub fn voice_test_listening(&self) -> bool {
        self.voice.listening() || self.voice.staged()
    }

    #[doc(hidden)]
    pub fn voice_test_tick_audio(&mut self, ctx: &egui::Context) {
        self.phone_audio_tick(ctx);
    }

    #[doc(hidden)]
    pub fn voice_test_talk_button(&mut self, wav: &[u8], ctx: &egui::Context) {
        self.test_take = Some(wav.to_vec());
        self.talk_toggle(ctx);
        self.test_take = None;
    }

    fn talk(&mut self, ctx: &egui::Context, down: bool) {
        if self.hands_free_wanted() {
            if !down {
                self.talk_key.release(false, false);
                self.last_talk = Some(crate::voice::Talk::Nothing);
                return;
            }
            self.talk_key.press(false, false);
            self.barge_in();
            if self.voice.open() {
                self.pause_hands_free();
                self.last_talk = Some(crate::voice::Talk::Finish);
            } else {
                self.hands_free.paused = None;
                self.last_talk = Some(crate::voice::Talk::Start);
            }
            return;
        }
        let listening = self.voice.listening() || self.voice.staged();
        let key = if down {
            self.talk_key.press(self.speech.hold_to_talk, listening)
        } else {
            self.talk_key.release(self.speech.hold_to_talk, listening)
        };
        use crate::voice::Talk;
        self.last_talk = Some(key);
        match key {
            Talk::Nothing => return,
            Talk::Finish => {
                self.barge_in();
                let wake = {
                    let ctx = ctx.clone();
                    move || ctx.request_repaint()
                };
                if let Some(wav) = self.test_take.clone() {
                    self.voice.cancel();
                    if let Err(e) = self.voice.read_take(&wav, &self.speech_now(), wake) {
                        self.notice = Some((false, e));
                    }
                } else {
                    self.voice.finish(&self.speech_now(), wake);
                }
                return;
            }
            Talk::Start => {}
        }
        if self.conversing != self.session || self.conversing.is_none() {
            return;
        }
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        self.barge_in();
        if self.voice.busy() {
            return;
        }
        if let Some(p) = self.speech.problem() {
            self.notice = Some((false, p.into()));
        } else if self.test_take.is_some() {
            self.talk_turn = true;
            self.voice.stage_take();
        } else if let Err(e) = self.voice.start_on(wake, &self.speech.input_device.clone()) {
            self.notice = Some((false, e));
        } else {
            self.talk_turn = true;
        }
    }

    pub fn barge_in(&mut self) {
        self.reader.stop();
        self.reading = None;
        self.converse.barge_in();
    }

    fn hands_free_wanted(&self) -> bool {
        self.speech.converse
            && self.speech.hands_free
            && self.conversing.is_some()
            && self.conversing == self.session
    }

    pub fn hands_free_on(&self) -> bool {
        self.voice.open()
    }

    fn hands_free_tick(&mut self, ctx: &egui::Context) {
        if self.hands_free.paused.is_some() && self.hands_free.paused != self.session {
            self.hands_free.paused = None;
        }
        let want = self.hands_free_wanted() && self.hands_free.paused.is_none();
        if !want {
            self.hands_free.asking = false;
            if self.voice.open() {
                self.voice.cancel();
                self.talk_turn = false;
            }
            return;
        }
        if self.voice.open() {
            return;
        }
        if self.voice.busy() || self.hands_free.asking {
            return;
        }
        let sink = self.hands_free.sink.clone().unwrap_or_else(crate::voice::output::default_sink);
        use crate::voice::Verdict;
        match crate::voice::output::verdict(&sink, self.speech.headphones, self.speech.echo_cancel) {
            Verdict::Ask => {
                self.hands_free.asking = true;
                return;
            }
            Verdict::Refuse(why) => {
                self.hands_free.paused = self.session;
                self.notice = Some((false, why));
                return;
            }
            Verdict::Go => {}
        }
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let opened = if let Some(problem) = self.speech.problem() {
            Err(problem.to_string())
        } else if self.hands_free.fake {
            self.hands_free.mic = Some(self.voice.open_fake());
            Ok(())
        } else {
            self.voice.start_open(wake, &self.speech.input_device.clone())
        };
        if let Err(e) = opened {
            self.hands_free.paused = self.session;
            self.notice = Some((false, e));
        }
    }

    fn pause_hands_free(&mut self) {
        self.voice.cancel();
        self.talk_turn = false;
        self.hands_free.paused = self.session;
    }

    pub fn answer_headphones(&mut self, headphones: bool) {
        self.speech.headphones = Some(headphones);
        self.hands_free.asking = false;
    }

    pub fn asking_headphones(&self) -> bool {
        self.hands_free.asking
    }

    pub fn dismiss_headphones(&mut self) {
        self.hands_free.asking = false;
        self.hands_free.paused = self.session;
    }

    #[doc(hidden)]
    pub fn voice_test_hands_free(&mut self, sink: crate::voice::Sink) {
        self.speech.converse = true;
        self.speech.hands_free = true;
        self.hands_free.sink = Some(sink);
        self.hands_free.fake = true;
    }

    #[doc(hidden)]
    pub fn voice_test_hear(&mut self, pcm: &[f32]) {
        if let Some(mic) = &self.hands_free.mic {
            mic.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(pcm);
        }
    }

    #[doc(hidden)]
    pub fn voice_test_ignored(&mut self) {
        self.ignored_at = Some(Instant::now());
    }

    #[doc(hidden)]
    pub fn voice_test_ignored_count(&self) -> usize {
        self.ignored_count
    }

    #[doc(hidden)]
    pub fn voice_test_notice(&self) -> Option<String> {
        self.notice.as_ref().map(|(_, t)| t.clone())
    }

    #[doc(hidden)]
    pub fn voice_test_in_speech(&self) -> bool {
        self.voice.in_speech()
    }

    pub fn say_to_supervisor(&mut self, text: &str) {
        let Some(sid) = self.conversing else { return };
        let last = self.transcripts.get(&sid).map_or(0, |t| t.last);
        self.converse.begin(last);
        let text = match self.bridge.take_heard() {
            Some(heard) => crate::voice::heard_note(&heard, text.trim()),
            None => text.trim().to_string(),
        };
        self.send_from_composer(sid, &text, Vec::new(), true, None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn watch_speech_file(&mut self, path: std::path::PathBuf) {
        self.speech_watch = Some(crate::voice::settings::Watch::new(path, &self.speech));
    }

    fn absorb_speech(&mut self, force: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _g = crate::stall::phase(crate::stall::Phase::SpeechFile);
            let Some(w) = &mut self.speech_watch else { return };
            let before = self.speech.keys();
            if !w.absorb(&mut self.speech, Instant::now(), force) {
                return;
            }
            let now = self.speech.keys();
            if let Some(st) = &mut self.settings {
                st.speech = crate::voice::Settings::merged(&before, &st.speech, &now);
            }
        }
        let _ = force;
    }

    fn engine_want(&self) -> crate::voice::engine::Want {
        use crate::voice::engine::{ModelSpec, Plan, Want};
        let Some(dir) = self.speech.local_duplex().filter(|_| self.speech.converse && self.speech.hands_free) else {
            return Want::Off;
        };
        let plan = Plan {
            models: vec![ModelSpec { id: crate::voice::LOCAL_DUPLEX.into(), path: dir, kind: "duplex".into(), preload: true }],
            gpu: self.speech.duplex_gpu(),
            program: self.speech.engine_program.trim().to_string(),
            need_mib: crate::voice::engine::NEED_MIB,
            host: crate::voice::engine::Host::Never,
        };
        if self.voice.open() && self.hands_free_wanted() { Want::Use(plan) } else { Want::Idle(plan) }
    }

    fn engine_tick(&mut self, ctx: &egui::Context) {
        let want = self.engine_want();
        let busy = want != crate::voice::engine::Want::Off;
        let idle = Duration::from_secs(self.speech.engine_idle_secs);
        if let Some(n) = self.engine.sync(want, idle, Instant::now()) {
            self.notice = Some((false, n));
        }
        if busy && (self.engine.pid().is_some() || self.engine.loading()) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub fn voice_progress(&self) -> Option<String> {
        self.engine.progress(Instant::now())
    }

    fn local_voice(&mut self, sp: &crate::voice::Settings) -> settings::LocalVoice {
        let shown = sp.converse && sp.hands_free && sp.duplex_local && sp.duplex_url.trim().is_empty();
        if !shown {
            return settings::LocalVoice { gpus: Ok(Vec::new()), program: Err(String::new()), running: None };
        }
        let running = self.engine.gpu().map(|g| match self.engine.endpoint() {
            Some(_) => format!("loaded on GPU {} ({})", g.index, g.name),
            None => format!("loading on GPU {} ({})", g.index, g.name),
        });
        settings::LocalVoice {
            gpus: self.engine.gpus(),
            program: self.engine.program(sp.engine_program.trim()),
            running,
        }
    }

    fn duplex_wanted(&self) -> Option<crate::voice::DuplexModel> {
        if !(self.voice.open() && self.hands_free_wanted()) {
            return None;
        }
        if let Some(m) = self.speech.duplex() {
            return Some(m);
        }
        self.speech.local_duplex()?;
        let (url, key) = self.engine.endpoint()?;
        Some(crate::voice::DuplexModel {
            url,
            model: crate::voice::LOCAL_DUPLEX.into(),
            key,
            voice: self.speech.duplex_voice.trim().to_string(),
            speak_first: self.speech.duplex_speak_first,
            free: self.speech.duplex_free || self.speech.duplex_haru_only,
        })
    }

    fn bridge_says(&self) -> bool {
        self.bridge.active() && !self.bridge.free() && self.speech.duplex_replies
    }

    fn haru_only_now(&self) -> bool {
        self.speech.haru_only() && self.bridge.active()
    }

    fn haru_heard(&mut self, words: &str, now: Instant) {
        let Some(sid) = self.conversing else { return };
        let list = self.haru.entry(sid).or_default();
        match list.last_mut() {
            Some(last) if now.saturating_duration_since(last.last) < HARU_GAP => {
                last.text.push_str(words);
                last.last = now;
            }
            _ if words.trim().is_empty() => {}
            _ => list.push(HaruWords { at: agentbench_core::now_ms(), last: now, text: words.to_string() }),
        }
    }

    pub fn haru_words(&self, session: SessionId) -> Vec<(i64, String)> {
        self.haru
            .get(&session)
            .map(|l| {
                l.iter()
                    .map(|w| (w.at, w.text.split_whitespace().collect::<Vec<_>>().join(" ")))
                    .filter(|(_, t)| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn bridge_tick(&mut self, ctx: &egui::Context) -> bool {
        let want = self.duplex_wanted();
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        if let Some(e) = self.bridge.sync(want.as_ref(), wake) {
            self.notice = Some((false, e));
            self.pause_hands_free();
            return false;
        }
        self.voice.set_tap(self.bridge.active());
        if !self.bridge.active() {
            return false;
        }
        let (pcm, rate) = self.voice.take_tapped();
        self.bridge.feed(&pcm, rate);
        let now = Instant::now();
        let more = self.converse.pending() || self.reader.busy();
        for out in self.bridge.tick(self.voice.in_speech(), more, now) {
            match out {
                crate::voice::Out::Interrupted => self.barge_in(),
                crate::voice::Out::Heard(text) => self.bridge.note_heard(text),
                crate::voice::Out::Notice(n) => self.notice = Some((false, n)),
                crate::voice::Out::Words(w) => self.haru_heard(&w, now),
            }
        }
        if self.bridge_says() && !self.voice.in_speech() {
            while let Some(sentence) = self.converse.next() {
                self.bridge.say(&sentence, now);
            }
        }
        ctx.request_repaint_after(Duration::from_millis(50));
        true
    }

    pub fn talk_state(&self) -> Option<&'static str> {
        let sid = self.conversing.filter(|_| self.conversing == self.session)?;
        if !self.voice.open() {
            return None;
        }
        if self.voice.in_speech() {
            return Some("hearing you");
        }
        if self.ignored_at.is_some_and(|at| at.elapsed() < IGNORED_SHOWN) {
            return Some(crate::voice::IGNORED);
        }
        if self.engine.loading() && self.speech.local_duplex().is_some() {
            return Some("loading");
        }
        if self.bridge.active() {
            match self.bridge.conn() {
                crate::voice::Conn::Connecting => return Some("connecting"),
                crate::voice::Conn::Reconnecting => return Some("reconnecting"),
                _ => {}
            }
        }
        if self.bridge.speaking() || self.reader.busy() || self.bridge.queued(Instant::now()) {
            return Some("model speaking");
        }
        if self.session_by_id(sid).is_some_and(|s| s.status.busy()) {
            return Some("supervisor thinking");
        }
        if self.speech.duplex_needs_clip() {
            return Some("record your voice clip first");
        }
        Some("listening")
    }

    pub(super) fn voice_clip(&mut self, ctx: &egui::Context, start: bool) -> Result<Option<String>, String> {
        if start {
            self.pause_hands_free();
            self.bridge.close();
            if self.hands_free.fake {
                self.hands_free.mic = Some(self.voice.record_fake());
                return Ok(None);
            }
            let ctx = ctx.clone();
            self.voice.start_recording(move || ctx.request_repaint(), &self.speech.input_device.clone())?;
            return Ok(None);
        }
        let (pcm, rate) = self.voice.take_raw().ok_or("nothing was recorded")?;
        if pcm.len() < rate as usize {
            return Err("record at least a second of your voice".into());
        }
        let pcm = &pcm[..pcm.len().min(rate as usize * crate::voice::VOICE_SECONDS)];
        let _g = crate::stall::phase(crate::stall::Phase::VoiceClipWrite);
        let path = self.clip_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, crate::voice::wav_bytes(pcm, rate)).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Some(path.display().to_string()))
    }

    fn clip_path(&self) -> std::path::PathBuf {
        if let Some(p) = &self.hands_free.clip_dir {
            return p.join("duplex-voice.wav");
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        return agentbench_server::home().join("duplex-voice.wav");
        #[cfg(any(target_arch = "wasm32", target_os = "android"))]
        return std::env::temp_dir().join("duplex-voice.wav");
    }

    #[doc(hidden)]
    pub fn voice_test_clip_dir(&mut self, dir: std::path::PathBuf) {
        self.hands_free.clip_dir = Some(dir);
    }

    #[doc(hidden)]
    pub fn voice_test_record_clip(&mut self, ctx: &egui::Context, pcm: &[f32]) -> Result<String, String> {
        self.voice_clip(ctx, true)?;
        self.voice_test_hear(pcm);
        let path = self.voice_clip(ctx, false)?.ok_or("no clip")?;
        self.speech.duplex_voice = path.clone();
        self.hands_free.paused = None;
        Ok(path)
    }

    #[doc(hidden)]
    pub fn voice_test_duplex(&mut self, url: &str) {
        self.speech.duplex_url = url.to_string();
        self.speech.duplex_model = "Haru-4B".into();
        self.bridge.set_manual();
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_model(&mut self, model: &str) {
        self.speech.duplex_model = model.to_string();
    }

    #[doc(hidden)]
    pub fn voice_test_local_engine(
        &mut self,
        program: &std::path::Path,
        model: &std::path::Path,
        dir: std::path::PathBuf,
        gpus: Vec<crate::voice::engine::Gpu>,
    ) {
        self.speech.duplex_local = true;
        self.speech.duplex_path = model.display().to_string();
        self.speech.engine_program = program.display().to_string();
        self.engine.set_test(dir, gpus);
        self.bridge.set_manual();
    }

    #[doc(hidden)]
    pub fn voice_test_real_engine(&mut self, program: &str, model: &str, gpu: u32) {
        self.speech.duplex_local = true;
        self.speech.duplex_path = model.to_string();
        self.speech.engine_program = program.to_string();
        self.speech.duplex_gpu = gpu.to_string();
        self.bridge.set_manual();
    }

    #[doc(hidden)]
    pub fn voice_test_settings(&self) -> &crate::voice::Settings {
        &self.speech
    }

    #[doc(hidden)]
    pub fn voice_test_settings_speech(&mut self) -> Option<&mut crate::voice::Settings> {
        self.settings.as_mut().map(|s| &mut s.speech)
    }

    #[doc(hidden)]
    pub fn voice_test_speech(&mut self) -> &mut crate::voice::Settings {
        &mut self.speech
    }

    #[doc(hidden)]
    pub fn voice_test_engine(&self) -> &crate::voice::engine::Engine {
        &self.engine
    }

    #[doc(hidden)]
    pub fn voice_test_pause(&mut self) {
        self.pause_hands_free();
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_url(&self) -> Option<String> {
        self.duplex_wanted().map(|m| m.url)
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_on(&self) -> bool {
        self.bridge.conn() == crate::voice::Conn::Ready
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_sent(&self) -> usize {
        self.bridge.sent_frames
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_says(&self) -> Vec<String> {
        self.bridge.says.clone()
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_pull(&self) -> Option<Vec<f32>> {
        self.bridge.pull_frame()
    }

    #[doc(hidden)]
    pub fn voice_test_duplex_muted(&self) -> u64 {
        self.bridge.muted_frames()
    }

    fn converse_tick(&mut self, ctx: &egui::Context) {
        let supervisor = self.supervisor_chat().filter(|_| self.speech.converse);
        if supervisor != self.conversing {
            self.reader.stop();
            self.conversing = None;
            self.talk_turn = false;
        }
        let Some(sid) = supervisor else { return };
        if self.conversing.is_none() {
            let Some(t) = self.transcripts.get(&sid).filter(|t| !t.loading) else {
                return;
            };
            self.converse.begin(t.last);
            self.conversing = Some(sid);
        }
        let busy = self.session_by_id(sid).is_some_and(|s| s.status.busy());
        if let Some(t) = self.transcripts.get(&sid) {
            for m in &t.rows {
                if let Entry::Assistant { text } = &m.entry {
                    let last = t.rows.last().map(|l| l.id) == Some(m.id);
                    self.converse.feed(m.id, text, !busy || !last);
                }
            }
        }
        if self.bridge.free() || self.haru_only_now() {
            while self.converse.next().is_some() {}
        }
        if !self.reader.busy()
            && !self.bridge_says()
            && !(self.voice.listening() && !self.voice.open())
            && !self.voice.in_speech()
            && let Some(sentence) = self.converse.next()
            && let Some(from) = self.reading_source()
        {
            let ctx = ctx.clone();
            if let Err(e) = self.reader.start(&sentence, from, move || ctx.request_repaint()) {
                self.notice = Some((false, e));
            }
        }
        if self.converse.pending() || self.reader.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// The hotkey: start listening in the tile in use, or finish the take now.
    fn toggle_speech(&mut self, ctx: &egui::Context) {
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        if self.voice.open() {
            self.barge_in();
            self.pause_hands_free();
            return;
        }
        if self.voice.listening() {
            self.voice.finish(&self.speech_now(), wake);
            return;
        }
        let tile = match self.session {
            Some(s) => Tile::Chat(s),
            None if self.fresh.is_some() => Tile::New,
            None => return,
        };
        self.begin_speech(tile, wake);
    }

    fn begin_speech(&mut self, tile: Tile, wake: impl Fn() + Send + Sync + 'static) {
        self.auto = None;
        if self.voice.busy() {
            return;
        }
        if let Some(p) = self.speech.problem() {
            self.notice = Some((false, p.into()));
        } else if self.speech.mode == crate::voice::Mode::Agentbench && self.client.is_none() {
            self.notice =
                Some((false, "not connected to an agentbench server to read speech".into()));
        } else if let Err(e) = self.voice.start(wake) {
            self.notice = Some((false, e));
        } else {
            self.speaking_in = Some(tile);
            self.spoken.clear();
        }
    }

    /// The draft of the chat `session`, as the tile shows it.
    pub fn draft_of(&self, session: SessionId) -> &str {
        self.panes.get(&session).map_or("", |p| p.draft.as_str())
    }

    fn restore_queued(&mut self, session: SessionId, queued: &[String]) {
        if queued.is_empty() {
            return;
        }
        let pane = self.panes.entry(session).or_default();
        pane.draft = agentbench_core::restore_queued(&pane.draft, queued);
        self.refocus = Some(Tile::Chat(session));
    }

    pub fn follows(&self, session: SessionId) -> bool {
        self.panes.get(&session).is_none_or(|p| p.follow)
    }

    /// Whether the microphone is open.
    pub fn listening(&self) -> bool {
        self.voice.listening()
    }

    pub fn pending_files(&self) -> usize {
        self.tray.files.values().map(Vec::len).sum::<usize>() + self.tray.fresh_files.len()
    }

    pub fn thumbnails_ready(&self) -> usize {
        self.tray.ready()
    }

    pub fn header_bottoms(&self) -> [f32; 2] {
        self.header_bottoms
    }

    pub fn fonts_settled(&self) -> bool {
        self.font_scan.is_none() && self.font_load.is_none()
    }

    pub fn text_size(&self) -> f32 {
        self.face.size
    }

    /// Read the chosen font files in the background and swap them in when they are ready.
    fn load_fonts(&mut self, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        let (face, installed, ctx) = (self.face.clone(), self.installed.clone(), ctx.clone());
        crate::spawn_blocking(move || {
            if FAIL_FONT_LOAD.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let _ = tx.send(fonts::definitions(&face, &installed));
            ctx.request_repaint();
        });
        self.font_load = Some(rx);
    }

    /// What the save button does, for tests that cannot click a painted key.
    pub fn settings_save(&mut self) {
        self.save_requested = true;
    }

    pub fn settings_model(&self) -> Option<String> {
        self.settings.as_ref().map(|s| s.model.model.clone())
    }

    pub fn settings_models(&self) -> Option<usize> {
        match &self.settings.as_ref()?.models {
            Some(Ok(l)) => Some(l.len()),
            _ => None,
        }
    }

    pub fn issue_open(&self) -> Option<Id> {
        self.issue
    }

    pub fn open(&self) -> Option<SessionId> {
        self.session
    }

    pub fn last_error(&self) -> Option<String> {
        self.notice.as_ref().filter(|(ok, _)| !ok).map(|(_, t)| t.clone())
    }

    pub fn transcript_rebuilds(&self, session: SessionId) -> u32 {
        self.transcripts.get(&session).map_or(0, |t| t.rebuilds)
    }

    pub fn prompt_names(&self, project: Id) -> Vec<String> {
        self.prompts.get(&project).map_or_else(Vec::new, |p| p.iter().map(|t| t.name.clone()).collect())
    }

    pub fn refresh_chat_for_test(&mut self, session: SessionId) {
        self.refresh_chat(session);
    }

    pub fn requests_outstanding(&self) -> usize {
        self.client.as_ref().map_or(0, |c| c.requests_outstanding())
    }

    pub fn wait_state(&self) -> String {
        let transcripts: Vec<String> = self
            .transcripts
            .iter()
            .map(|(sid, t)| {
                format!(
                    "{sid}: rows {} shown {} loading {} failures {} error {:?} retry_in_ms {:?} loaded_at {}",
                    t.rows.len(),
                    t.messages.len(),
                    t.loading,
                    t.load_failures,
                    t.load_error,
                    t.retry_at.map(|at| at.saturating_duration_since(Instant::now()).as_millis()),
                    t.loaded_at,
                )
            })
            .collect();
        format!(
            "requests outstanding {}, timed request in flight {}, offline {:?}, onboarding open {}, settings loaded {:?} error {:?}, transcripts [{}]",
            self.requests_outstanding(),
            self.timed_request_in_flight(),
            self.offline.as_ref().map(|(e, at)| (e.clone(), at.elapsed().as_secs())),
            self.onboarding_open(),
            self.settings_loaded(),
            self.settings.as_ref().and_then(|s| s.agent_error.clone()),
            transcripts.join("; "),
        )
    }

    pub fn timed_request_in_flight(&self) -> bool {
        self.client.as_ref().is_some_and(|c| c.has_timed_request())
    }

    pub fn send_states(&self, session: SessionId) -> Vec<(String, String)> {
        self.outbox
            .pending(session)
            .map(|o| (o.text.clone(), o.state.label().to_string()))
            .collect()
    }

    pub fn delivered_count(&self, session: SessionId) -> usize {
        self.transcripts.get(&session).map_or(0, |t| t.rows.iter().filter(|m| self.delivered_row(m)).count())
    }

    pub fn load_state(&self, session: SessionId) -> (Option<String>, i64, usize) {
        self.transcripts
            .get(&session)
            .map_or((None, 0, 0), |t| (t.load_error.clone(), t.loaded_at, t.rows.len()))
    }

    pub fn outbox_for_test(&mut self) -> &mut agentbench_core::Outbox {
        &mut self.outbox
    }

    pub fn pending_sends(&self, session: SessionId) -> usize {
        self.outbox.pending(session).count()
    }

    pub fn load_retry(&self, session: SessionId) -> Option<(u32, Duration)> {
        let t = self.transcripts.get(&session)?;
        let at = t.retry_at?;
        Some((t.load_failures, at.saturating_duration_since(Instant::now())))
    }

    pub fn load_failures(&self, session: SessionId) -> u32 {
        self.transcripts.get(&session).map_or(0, |t| t.load_failures)
    }

    pub fn backoff_for(failures: u32) -> Duration {
        Duration::from_millis(delivery::backoff_ms(failures) as u64)
    }

    pub fn transcript_len(&self, session: SessionId) -> usize {
        self.transcripts.get(&session).map_or(0, |t| t.messages.len())
    }

    pub fn transcript_top(&self, session: SessionId) -> Option<(Id, f32)> {
        self.transcripts.get(&session).and_then(|t| t.place.top())
    }

    pub fn transcript_view_top(&self, session: SessionId) -> f32 {
        self.transcripts.get(&session).map_or(0.0, |t| t.view_bottom - t.view_h)
    }

    pub fn transcript_view_height(&self, session: SessionId) -> f32 {
        self.transcripts.get(&session).map_or(0.0, |t| t.view_h)
    }

    pub fn scroll_frame(&self, session: SessionId) -> (f32, f32, f32, f32) {
        let composer = self.composer_h.get(&Some(Tile::Chat(session))).copied().unwrap_or(0.0);
        self.transcripts
            .get(&session)
            .map_or((0.0, 0.0, 0.0, composer), |t| (t.view_h, t.content_h, t.scroll_y, composer))
    }

    pub fn transcript_view_bottom(&self, session: SessionId) -> f32 {
        self.transcripts.get(&session).map_or(0.0, |t| t.view_bottom)
    }

    pub fn composer_draft(&mut self) -> &mut String {
        &mut self.draft
    }

    pub fn server_label(&self, id: Id) -> Option<String> {
        let slot = crate::hub::slot_of(id);
        let hub = self.client.as_ref()?;
        (slot != 0).then(|| hub.name(slot).to_string())
    }

    pub fn server_note(&self, id: Id) -> String {
        match self.server_label(id) {
            Some(name) if self.server_down(id) => format!("  [{name}] server offline"),
            Some(name) => format!("  [{name}]"),
            None if self.server_down(id) => "  server offline".to_string(),
            None => String::new(),
        }
    }

    pub fn compat_notices(&self) -> Vec<String> {
        let Some(hub) = &self.client else {
            return Vec::new();
        };
        hub.compat_notices()
            .into_iter()
            .map(|(slot, text)| if hub.multi() { format!("{}: {text}", hub.name(slot)) } else { text })
            .collect()
    }

    pub fn server_has(&self, id: Id, needs: u32) -> bool {
        self.client.as_ref().is_none_or(|h| h.server_has(crate::hub::slot_of(id), needs))
    }

    fn compat_banner(&self, ui: &mut Ui) {
        let notices = self.compat_notices();
        if notices.is_empty() {
            return;
        }
        egui::Panel::top("compat")
            .frame(egui::Frame::NONE.fill(CHASSIS).inner_margin(Margin::symmetric(12, 4)))
            .show(ui, |ui| {
                let app_old = notices.iter().any(|t| t.contains("Update the app"));
                for text in notices {
                    ui.label(egui::RichText::new(text).color(WARN).size(12.0));
                }
                if app_old {
                    if cfg!(target_os = "android") {
                        ui.hyperlink_to(RELEASES_URL, RELEASES_URL);
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new(INSTALL_COMMAND).monospace().size(11.5).color(VALUE));
                            ui.hyperlink_to("or download a release", RELEASES_URL);
                        });
                    }
                }
            });
    }

    pub fn server_down(&self, id: Id) -> bool {
        self.client.as_ref().is_some_and(|h| h.offline(crate::hub::slot_of(id)).is_some())
    }

    pub fn server_statuses(&self) -> Vec<(u32, bool, String)> {
        let Some(hub) = &self.client else {
            return Vec::new();
        };
        hub.slots()
            .into_iter()
            .map(|slot| {
                let up = hub.offline(slot).is_none();
                let text = match (up, hub.host(slot)) {
                    (false, _) => match hub.offline(slot).and_then(agentbench_core::pin::mismatch) {
                        Some((pinned, got)) => format!("the certificate changed, {}: pinned {pinned} but the server presented {got}", agentbench_core::pin::MISMATCH),
                        None => "server offline".to_string(),
                    },
                    (true, Some(h)) => format!(
                        "RAM {}%, disk {}%, CPU {}%",
                        h.mem_percent(),
                        h.disk_percent(),
                        h.cpu_percent()
                    ),
                    (true, None) => "connected".to_string(),
                };
                (slot, up, text)
            })
            .collect()
    }

    pub fn connected_pin(&self) -> Option<String> {
        self.client.as_ref().map(|c| c.pin(0))
    }

    pub fn settings_server_pin(&self, slot: u32) -> Option<String> {
        self.settings.as_ref()?.servers.iter().find(|r| r.slot == slot).map(|r| r.pin.clone())
    }

    pub fn settings_set_server_icon(&mut self, slot: u32, icon: &str) {
        if let Some(r) = self.settings.as_mut().and_then(|s| s.servers.iter_mut().find(|r| r.slot == slot)) {
            r.icon = icon.into();
        }
    }

    pub fn stored_server_icon(&self, slot: u32) -> Option<String> {
        self.servers.iter().find(|r| r.slot == slot).map(|r| r.icon.clone())
    }

    pub fn bar_icon_loaded(&self, slot: u32) -> bool {
        self.server_icons.get(&slot).is_some_and(|(_, t)| t.is_some())
    }

    pub fn server_names(&self) -> Vec<(u32, String)> {
        self.client
            .as_ref()
            .map(|h| h.slots().into_iter().map(|s| (s, h.name(s).to_string())).collect())
            .unwrap_or_default()
    }

    pub fn add_server(&mut self, name: &str, url: &str, token: &str) -> u32 {
        let slot = self.servers.iter().map(|r| r.slot).max().unwrap_or(0) + 1;
        self.servers.push(Remote {
            slot,
            name: name.to_string(),
            url: url.to_string(),
            token: token.to_string(),
            icon: String::new(),
            pin: String::new(),
        });
        self.sync_servers();
        slot
    }

    pub fn remove_server(&mut self, slot: u32) {
        self.servers.retain(|r| r.slot != slot);
        self.sync_servers();
    }

    pub fn rename_server(&mut self, slot: u32, name: &str) {
        match self.servers.iter_mut().find(|r| r.slot == slot) {
            Some(r) => r.name = name.to_string(),
            None => self.server_name = name.to_string(),
        }
        self.sync_servers();
    }

    pub fn add_project_on_server(&mut self, slot: u32, path: &str) {
        let new = NewProject { path: path.to_string(), name: None, create: false, folder: false };
        if let Some(c) = &mut self.client {
            c.add_project_on(slot, &new);
        }
    }

    pub fn server_entries(&self) -> &[Remote] {
        &self.servers
    }

    fn apply_view(&mut self) {
        if self.view.is_some_and(|v| v != 0 && !self.servers.iter().any(|r| r.slot == v)) {
            self.view = None;
        }
        if self.home_supervisor != 0 && !self.servers.iter().any(|r| r.slot == self.home_supervisor) {
            self.home_supervisor = 0;
        }
        if let Some(c) = &mut self.client {
            c.set_focus(self.view);
            c.set_supervisor(self.home_supervisor);
        }
    }

    pub fn set_view(&mut self, view: Option<u32>) {
        self.view = view;
        self.apply_view();
        self.fresh = None;
        self.session = None;
        self.detail = None;
    }

    pub fn file_issue_on(&mut self, project: Id, title: &str, body: &str) {
        let new = NewIssue { project_id: project, title: title.into(), body: body.into(), ..Default::default() };
        if let Some(c) = &mut self.client {
            c.add_issue(&new);
        }
    }

    pub fn refresh(&mut self) {
        if let Some(c) = &mut self.client {
            c.overview();
        }
    }

    pub fn first_project_of(&self, slot: u32) -> Option<Id> {
        let o = self.overview.as_ref()?;
        let mine = || o.projects.iter().filter(|p| crate::hub::slot_of(p.id) == slot);
        mine().find(|p| !p.builtin()).or(mine().next()).map(|p| p.id)
    }

    fn workspace_choices(&self) -> Vec<(u32, String)> {
        match &self.client {
            Some(c) if c.multi() && self.view.is_none() => self.server_names(),
            _ => Vec::new(),
        }
    }

    pub fn view(&self) -> Option<u32> {
        self.view
    }

    pub fn pick_supervisor(&mut self, slot: u32) {
        self.home_supervisor = slot;
        self.apply_view();
    }

    pub fn home_supervisor(&self) -> u32 {
        self.home_supervisor
    }

    pub fn open_waiting(&mut self, slot: u32, sid: SessionId, supervisor: bool) {
        if supervisor && self.view.is_none() {
            self.pick_supervisor(slot);
        } else if self.view.is_some_and(|v| v != slot) {
            self.set_view(Some(slot));
        }
        self.open_pending = Some(sid);
    }

    pub fn open_proposals_of(&mut self, slot: u32) {
        if self.view.is_none() {
            self.pick_supervisor(slot);
        } else if self.view != Some(slot) {
            self.set_view(Some(slot));
        }
        let theirs = self.client.as_ref().and_then(|c| c.supervisor_of(slot));
        match theirs {
            Some(sid) => self.open_supervisor_chat(sid),
            None => {
                let agent = self.default_agent();
                if let Some(c) = &mut self.client {
                    c.open_supervisor(&agent);
                }
            }
        }
    }

    fn sync_servers(&mut self) {
        if let Some(c) = &mut self.client {
            c.sync(&self.server_name, &self.servers);
            c.overview();
        }
        self.apply_view();
        self.sync_alerts();
        self.session = self.session.filter(|s| self.session_by_id(*s).is_some());
    }

    pub fn overview(&self) -> Option<&Overview> {
        self.overview.as_ref()
    }

    pub fn listed_issues(&self) -> Vec<Issue> {
        let Some(o) = self.overview.as_ref() else { return Vec::new() };
        if o.list_issues.is_empty() {
            return o.issues.clone();
        }
        o.list_issues.iter().map(|row| self.issue_with_body(row)).collect()
    }

    pub fn issues_tagged(&self) -> Vec<Issue> {
        let Some(o) = self.overview.as_ref() else { return Vec::new() };
        let mut out = self.listed_issues();
        if !o.list_issues.is_empty() {
            let mut have: std::collections::HashSet<Id> = out.iter().map(|i| i.id).collect();
            let extra: Vec<Issue> = self
                .issue_store
                .extra_rows(self.view)
                .into_iter()
                .map(|r| r.into_issue())
                .chain(self.issue_store.done_values(self.view))
                .collect();
            out.extend(extra.into_iter().filter(|i| have.insert(i.id)));
        }
        let open: std::collections::HashSet<Id> = out.iter().map(|i| i.id).collect();
        for id in o.issues.iter().map(|i| i.id).filter(|id| !open.contains(id)) {
            out.push(o.issues.iter().find(|i| i.id == id).expect("the id came from that list").clone());
        }
        for i in out.iter_mut() {
            if let Some(full) = self.issue_store.held(i.id).filter(|f| f.updated_at == i.updated_at) {
                if i.depends_on.is_empty() {
                    i.depends_on = full.depends_on.clone();
                }
                if i.blocks.is_empty() {
                    i.blocks = full.blocks.clone();
                }
                if i.body.is_empty() {
                    i.body = full.body.clone();
                }
            }
        }
        out
    }

    pub fn issue_store_rows(&self) -> Vec<String> {
        self.issue_store.debug_rows()
    }

    pub fn wants_bodies(&self) -> bool {
        let words = ["body", "description", "details"];
        self.query.split_whitespace().any(|w| words.contains(&w))
    }

    pub fn fetch_missing_bodies(&mut self) {
        if !self.wants_bodies() {
            return;
        }
        let Some(o) = self.overview.as_ref() else { return };
        let wanted: Vec<Id> = o
            .list_issues
            .iter()
            .filter(|row| self.issue_store.body_of(row).is_none())
            .map(|row| row.id)
            .collect();
        for id in wanted {
            self.want_body_row(id);
        }
    }

    fn want_body_row(&mut self, id: Id) {
        if let Some(c) = &mut self.client {
            c.issue(id);
        }
    }

    fn issue_with_body(&self, row: &agentbench_core::IssueList) -> Issue {
        let mut issue = row.clone().into_issue();
        if let Some(body) = self.issue_store.body_of(row) {
            issue.body = body.to_string();
        }
        issue
    }

    fn current_session(&self) -> Option<&Session> {
        self.session_by_id(self.session?)
    }

    fn session_by_id(&self, id: SessionId) -> Option<&Session> {
        self.overview.as_ref()?.sessions.iter().find(|s| s.id == id)
    }

    /// The grid in use: a narrow window has no room to tile.
    fn grid_now(&self) -> Grid {
        if self.narrow { Grid::Single } else { self.grid }
    }

    pub fn blank_chat_in_home(&mut self) {
        let home = self.overview.as_ref().and_then(|o| {
            let p = o.projects.iter().find(|p| p.home)?;
            o.worktrees.iter().find(|w| w.project_id == p.id).cloned()
        });
        self.new_chat(home.as_ref());
    }

    pub fn blank_chat_here(&mut self) {
        if self.project.is_none() {
            self.project = self.overview.as_ref().and_then(|o| {
                o.projects.iter().find(|p| !p.builtin()).or(o.projects.first()).map(|p| p.id)
            });
        }
        self.new_chat(None);
    }

    pub fn chat_order(&self) -> Vec<SessionId> {
        let mut all: Vec<&Session> = self.overview.iter().flat_map(|o| &o.sessions).collect();
        all.sort_by_key(|s| chat_key(s));
        all.into_iter().map(|s| s.id).collect()
    }

    pub fn rename_project_from_chat(&mut self, sid: SessionId) {
        let Some(project) = self.session_by_id(sid).map(|s| s.project_id) else {
            return;
        };
        let name = self.project_name(project);
        self.rename_project = Some((project, name));
    }

    pub fn rename_project_open(&self) -> bool {
        self.rename_project.is_some()
    }

    pub fn start_rename_chat(&mut self, sid: SessionId) {
        if let Some(title) = self.session_by_id(sid).map(|s| s.title.clone()) {
            self.rename_chat = Some((sid, title));
        }
    }

    pub fn rename_chat_open(&self) -> bool {
        self.rename_chat.is_some()
    }

    pub fn open_in_tile(&mut self, sid: SessionId, at: usize) {
        if at >= self.grid_now().slots() {
            return;
        }
        for x in self.slots.iter_mut().filter(|x| **x == Some(sid)) {
            *x = None;
        }
        self.slots[at] = Some(sid);
        self.focus_at = at;
        self.tab = Tab::Chat;
        self.focus_tile(at);
        self.session = Some(sid);
        if let Some(p) = self.session_by_id(sid).map(|s| s.project_id) {
            self.project = Some(p);
        }
        self.fetch_shown();
    }

    pub fn helping(&self) -> bool {
        self.help
    }

    pub fn starting(&self) -> bool {
        self.start.is_some()
    }

    pub fn grid(&self) -> Grid {
        self.grid
    }

    pub fn set_grid(&mut self, grid: Grid) {
        self.grid = grid;
        // A tile that is hidden cannot stay focused: its chat moves to the first tile.
        let n = self.grid_now().slots();
        if self.focus_at >= n {
            self.slots.swap(0, self.focus_at);
            self.focus_at = 0;
        }
        self.fetch_shown();
    }

    /// The focused tile, which stays inside the grid.
    fn focus_slot(&self) -> usize {
        self.focus_at.min(self.grid_now().slots() - 1)
    }

    /// What each tile of the chat area shows, first tile first.
    fn tiles(&self) -> Vec<Tile> {
        let focus = self.focus_slot();
        (0..self.grid_now().slots())
            .map(|i| match self.slots[i] {
                Some(s) => Tile::Chat(s),
                None if i == focus => Tile::New,
                None => Tile::Empty,
            })
            .collect()
    }

    /// The chats on screen, first tile first.
    pub fn shown(&self) -> Vec<SessionId> {
        self.slots[..self.grid_now().slots()].iter().flatten().copied().collect()
    }

    /// The focused tile, counting from 0 in reading order.
    pub fn focused_tile(&self) -> usize {
        self.focus_slot()
    }

    /// Forgets a chat that has been deleted, as closing it does.
    pub fn forget_chat(&mut self, sid: SessionId) {
        self.forget(sid);
    }

    fn fetch_shown(&mut self) {
        self.fetch_missing_bodies();
        if let Some(pid) = self.project
            && self.server_has(pid, agentbench_core::API_OVERVIEW_LIST_ISSUES)
            && let Some(c) = &mut self.client
        {
            c.issue_rows(pid, None);
        }
        for sid in self.shown() {
            self.fetch_messages(sid);
        }
        if let Some(sid) = self.detail_session() {
            self.fetch_messages(sid);
        }
        if self.view.is_none()
            && let Some(c) = self.client.as_ref().filter(|c| c.multi())
        {
            let asking: Vec<SessionId> = c.waiting().into_iter().map(|w| w.1).collect();
            for sid in asking {
                self.fetch_messages(sid);
            }
        }
    }

    /// The chat in tile `at`, if it has one.
    pub fn tile_chat(&self, at: usize) -> Option<SessionId> {
        self.slots.get(at).copied().flatten()
    }

    /// Moves focus to a tile. Its chat, if any, becomes the open one.
    pub fn focus_tile(&mut self, at: usize) {
        self.focus_at = at;
        let next = self.slots[at];
        if self.session == next {
            return;
        }
        self.session = next;
        if self.fresh.is_none()
            && let Some(p) = next.and_then(|s| self.session_by_id(s)).map(|s| s.project_id)
        {
            self.project = Some(p);
        }
    }

    fn hold_until_listed(&mut self, session: &Session) {
        if let Some(o) = &mut self.overview
            && !o.sessions.iter().any(|s| s.id == session.id)
        {
            o.sessions.push(session.clone());
            self.unconfirmed.push(session.clone());
        }
    }

    /// A chat is gone: drop what is kept for it. Its tile is left empty.
    fn forget(&mut self, sid: SessionId) {
        self.unconfirmed.retain(|s| s.id != sid);
        for x in self.slots.iter_mut().filter(|x| **x == Some(sid)) {
            *x = None;
        }
        self.panes.remove(&sid);
        self.transcripts.remove(&sid);
        if self.session == Some(sid) {
            self.session = None;
        }
    }

    fn worktree(&self, id: Id) -> Option<&Worktree> {
        self.overview.as_ref()?.worktrees.iter().find(|w| w.id == id)
    }

    fn handle(&mut self, reply: Reply) {
        match reply {
            Reply::Overview(mut o) => {
                if let Some(c) = &mut self.client {
                    c.overview_again();
                }
                self.unconfirmed.retain(|s| !o.sessions.iter().any(|x| x.id == s.id));
                o.sessions.extend(self.unconfirmed.iter().cloned());
                if self.failures > 0 {
                    log::info!("agentbench reconnected");
                }
                self.failures = 0;
                self.offline = None;
                if self.settings.as_mut().is_some_and(|st| std::mem::take(&mut st.ask_again) && !st.loaded) {
                    self.ask_settings();
                }
                if !self.onboard_checked && !cfg!(target_os = "android") {
                    self.onboard_checked = true;
                    if let Some(c) = &mut self.client {
                        c.onboarding();
                    }
                }
                let cursor = o.cursor;
                if self.project.is_none_or(|p| !o.projects.iter().any(|x| x.id == p)) {
                    self.project = o
                        .projects
                        .iter()
                        .find(|p| !p.builtin())
                        .or(o.projects.first())
                        .map(|p| p.id);
                }
                if self.session.is_some_and(|s| !o.sessions.iter().any(|x| x.id == s)) {
                    self.session = None;
                }
                for x in self.slots.iter_mut() {
                    if x.is_some_and(|s| !o.sessions.iter().any(|y| y.id == s)) {
                        *x = None;
                    }
                }
                self.panes.retain(|id, _| o.sessions.iter().any(|x| x.id == *id));
                // Ids can be reused once a chat is deleted, so a cached transcript must not
                // outlive its session or the next chat to take the id would show it.
                self.transcripts.retain(|id, _| o.sessions.iter().any(|x| x.id == *id));
                let done_before = self.overview.as_ref().map(done_tally);
                let want = self.detail;
                self.issue_store.fill(&mut o, self.view);
                let done_now = done_tally(&o);
                self.overview = Some(o);
                if done_before.is_some_and(|d| d != done_now) {
                    self.issues_changed();
                }
                self.note_queued_baseline();
                self.cursor = Some(cursor);
                // A window just started gets back the chat of the tile that was focused.
                if self.session.is_none() && self.fresh.is_none() {
                    self.session = self.slots[self.focus_slot()];
                }
                self.fetch_shown();
                if let Some(iid) = self.issue
                    && let Some(c) = &mut self.client
                {
                    c.comments(iid);
                }
                if let Some(iid) = want.filter(|id| *id != self.issue.unwrap_or_default())
                    && let Some(c) = &mut self.client
                {
                    c.issue(iid);
                }
                if let Some(iid) = self.issue {
                    self.ask_work(iid);
                }
            }
            Reply::Touched(cursor, _) => {
                self.watching = false;
                self.cursor = Some(cursor);
                self.fetch_shown();
            }
            r @ (Reply::Issue(_) | Reply::IssuePage(..) | Reply::IssueRows(_)) => self.issue_reply(r),
            Reply::Changed(cursor) => {
                self.watching = false;
                if Some(cursor) != self.cursor {
                    self.github_stale();
                }
                if Some(cursor) != self.cursor
                    && let Some(c) = &mut self.client
                {
                    c.overview();
                }
            }
            Reply::SupervisorLog(..) => {}
            Reply::Approvals(list) => {
                self.questions.approvals = list;
                self.questions.approvals_known = true;
            }
            Reply::ApprovalGone(id) => self.approval_gone(&id),
            Reply::OpenMessages(sid, list) => {
                self.questions.in_flight = false;
                self.transcripts.entry(sid).or_default().open = list;
            }
            Reply::Search(found) => self.found = Some(found),
            r @ (Reply::GithubStatus(..) | Reply::Outbox(..) | Reply::Pulls(..) | Reply::GithubSettings(..) | Reply::WebhookSecret(..)) => {
                self.github_replied(r);
            }
            Reply::Older(sid, msgs, limit) => {
                self.rows_arrived(sid, &msgs);
                let t = self.transcripts.entry(sid).or_default();
                t.older_loading = false;
                t.complete = msgs.len() < limit;
                t.anchor = Some(t.content_h);
                let mut older: Vec<Message> =
                    msgs.into_iter().filter(|m| !t.rows.iter().any(|x| x.id == m.id)).collect();
                older.append(&mut t.rows);
                t.rows = older;
                t.messages = agentbench_core::shown(&t.rows);
            }
            Reply::Sent(sid, client_id, ack) => self.sent_reply(sid, &client_id, &ack),
            Reply::SendFailed(_, client_id, e, offline) => {
                self.send_failed(&client_id, &e, offline);
                if offline {
                    self.handle(Reply::Offline(e));
                }
            }
            Reply::LoadFailed(sid, older, e, offline) => {
                self.load_failed(sid, older, e.clone());
                if offline {
                    self.handle(Reply::Offline(e));
                }
            }
            Reply::Messages(sid, msgs) => {
                self.drop_gap(sid);
                let last = self.transcripts.get(&sid).map_or(0, |t| t.last);
                let fresh: Vec<Message> = if last > 0 {
                    msgs.iter().filter(|m| m.id > last).cloned().collect()
                } else {
                    msgs.iter().rev().find(|m| matches!(m.entry, Entry::User { .. } | Entry::Wire { .. })).cloned().into_iter().collect()
                };
                self.note_consumed(sid, &fresh);
                self.rows_arrived(sid, &msgs);
                let boss = self.supervisor_chat() == Some(sid);
                let mut opens = false;
                let t = self.transcripts.entry(sid).or_default();
                t.loading = false;
                if t.rows.is_empty() && msgs.len() < FIRST_PAGE {
                    t.complete = true;
                }
                let mut changed = false;
                for m in msgs {
                    t.last = t.last.max(m.id);
                    match t.rows.iter_mut().rev().find(|x| x.id == m.id) {
                        Some(x) if *x == m => continue,
                        Some(x) => *x = m.clone(),
                        None => t.rows.push(m.clone()),
                    }
                    for i in 0..agentbench_core::SHOWN_PER_ROW {
                        t.heights.forget(m.id * agentbench_core::SHOWN_PER_ROW + i);
                    }
                    changed = true;
                    if boss && questions::touches_open_set(&m) {
                        opens = true;
                    }
                }
                if changed || t.messages.is_empty() && !t.rows.is_empty() {
                    t.messages = agentbench_core::shown(&t.rows);
                    t.rebuilds += 1;
                }
                if opens {
                    self.questions.dirty = true;
                }
            }
            Reply::VisionVersions(pid, v) => {
                if let Some(e) = self.vision_edit.as_mut().filter(|e| e.project == pid) {
                    e.versions = v;
                }
            }
            Reply::Nodes(list) => self.node_reply(list),
            Reply::Caps(rows) => self.memory = rows,
            Reply::NodeDrained(node) => self.node_drained(node),
            Reply::NodeLink(made) => self.node_link_reply(made),
            Reply::Prompts(pid, p) => {
                self.prompts.insert(pid, p);
            }
            Reply::Notes(pid, n) => {
                self.project_notes.insert(pid, n.clone());
                if self.notes_view.as_ref().is_some_and(|(p, _)| *p == pid) {
                    self.notes_view = Some((pid, n));
                }
            }
            Reply::Comments(iid, c) => {
                self.comments.insert(iid, c);
            }
            Reply::IssueWork(iid, w) => {
                self.work.insert(iid, w);
            }
            Reply::WorkSummary(pid, s) => {
                self.work_summaries.insert(pid, s);
            }
            Reply::Interrupted(sid, queued, queued_ids) => {
                self.notice = Some((true, "stopping".into()));
                self.outbox.withdraw(sid, &queued_ids, &queued);
                self.restore_queued(sid, &queued);
            }
            Reply::Rewound(sid) => {
                self.notice = Some((true, agentbench_core::REWOUND_DONE.into()));
                self.resending.remove(&sid);
                self.reset_transcript(sid, None);
                self.fetch_messages(sid);
            }
            Reply::RewindRefused(sid, why) => {
                self.edit_refused(sid);
                self.notice = Some((false, why));
            }
            Reply::Screen(sid, screen) => {
                if let Some(t) = self.terminal.as_mut().filter(|t| t.session == sid) {
                    t.screen = Some(screen);
                    t.asked = None;
                }
            }
            Reply::Jobs(sid, jobs) => {
                if let Some(t) = self.terminal.as_mut().filter(|t| t.session == sid) {
                    t.jobs = jobs;
                    t.jobs_asked = None;
                }
            }
            Reply::Model(m) => {
                if let Some(st) = &mut self.settings {
                    if st.loaded {
                        self.settings = None;
                        self.notice =
                            Some((true, format!("native agent uses {} at {}", m.model, m.url)));
                    } else {
                        st.model = m;
                        st.loaded = true;
                        if let Some(c) = &mut self.client {
                            c.title();
                        }
                        if !st.model.url.trim().is_empty()
                            && let Some(c) = &mut self.client
                        {
                            st.asking = true;
                            c.models(&st.model);
                        }
                    }
                }
                self.agent_models.remove("native");
                if let Some(c) = &mut self.client {
                    c.overview();
                }
            }
            Reply::SupervisorModel(model) => {
                if let Some(st) = self.settings.as_mut().filter(|s| !s.supervisor_loaded) {
                    st.supervisor_model = model;
                    st.supervisor_loaded = true;
                }
            }
            Reply::ToolMediaSettings(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.tool_media = Some(r);
                }
            }
            Reply::RestartSettings(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.restart = Some(r);
                }
            }
            Reply::ShellSettings(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.shell = Some(r);
                }
            }
            Reply::Branches(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.branches = Some(r);
                }
            }
            Reply::Disk(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.disk = Some(r);
                }
            }
            Reply::WebSearch(s) => {
                if let Some(st) = self.settings.as_mut() {
                    st.web_search = Some(s);
                }
            }
            Reply::WebSearchTest(r) => {
                if let Some(st) = self.settings.as_mut() {
                    st.web_testing = false;
                    st.web_test = Some(r);
                }
                if let Some(c) = &mut self.client {
                    c.web_search();
                }
            }
            Reply::Onboarding(o) => self.onboarding_reply(o),
            Reply::Providers(list) => self.providers_reply(list),
            Reply::ProviderTest(kind, check) => self.provider_test_reply(kind, check),
            Reply::ProviderModels(kind, list) => self.provider_models_reply(kind, list),
            Reply::ProviderHealth(list) => self.provider_health_reply(list),
            Reply::LoginScreen(screen) => self.login_reply(screen),
            Reply::Models(list) => {
                if let Some(st) = &mut self.settings {
                    st.asking = false;
                    if let (Ok(l), true) = (&list, st.model.model.trim().is_empty()) {
                        st.model.model = l.first().cloned().unwrap_or_default();
                    }
                    st.models = Some(list);
                }
            }
            Reply::SpeechModels(m) => {
                if let Some(st) = &mut self.settings {
                    st.speech_models = Some(m);
                }
            }
            Reply::Voices(v) => {
                if let Some(st) = &mut self.settings {
                    st.voices = Some(v);
                }
            }
            Reply::Audio(a) => {
                if let Some(st) = &mut self.settings {
                    st.audio = Some(a);
                }
            }
            Reply::Title(t) => {
                if let Some(st) = self.settings.as_mut().filter(|s| !s.title_loaded) {
                    st.title = t;
                    st.title_loaded = true;
                    if !st.title.url.trim().is_empty()
                        && let Some(c) = &mut self.client
                    {
                        st.title_asking = true;
                        c.title_models(&st.title);
                    }
                }
            }
            Reply::TitleModels(list) => {
                if let Some(st) = &mut self.settings {
                    st.title_asking = false;
                    st.title_models = Some(list);
                }
            }
            Reply::AgentModels(agent, list) => {
                self.asking_models.remove(&agent);
                self.agent_models.insert(agent, list);
            }
            Reply::Supervisor(session) => {
                self.transcripts.remove(&session.id);
                self.hold_until_listed(&session);
                self.open_supervisor_chat(session.id);
                if let Some(c) = &mut self.client {
                    c.overview();
                }
            }
            Reply::Started(session) => {
                self.transcripts.remove(&session.id);
                let wanted = self.awaiting.iter().position(|(p, i, _)| {
                    *p == session.project_id && i.is_none_or(|i| Some(i) == session.issue_id)
                });
                if let Some(at) = wanted {
                    self.awaiting.remove(at);
                    self.hold_until_listed(&session);
                    self.open_session(session.id, session.project_id);
                }
                if let Some(c) = &mut self.client {
                    c.overview();
                }
            }
            Reply::Done(said) => {
                self.nodes_asked = None;
                self.github_stale();
                if !said.is_empty() {
                    self.notice = Some((true, said));
                }
            }
            Reply::StartFailed(project, issue, e) => {
                if let Some(at) =
                    self.awaiting.iter().position(|(p, i, _)| *p == project && *i == issue)
                {
                    self.awaiting.remove(at);
                }
                self.notice = Some((false, e));
            }
            Reply::Failed(e) => {
                if let Some(st) = self.settings.as_mut().filter(|s| s.asking_agent && !s.loaded) {
                    st.asking_agent = false;
                    st.agent_error = Some(e.clone());
                }
                self.notice = Some((false, e));
            }
            Reply::Reset => self.requests_cancelled(),
            Reply::Offline(e) => {
                self.awaiting.clear();
                self.watching = false;
                self.failures += 1;
                log::info!("agentbench reconnecting: {e}");
                self.offline = Some((e, Instant::now()));
            }
        }
    }

    pub(super) fn requests_cancelled(&mut self) {
        self.watching = false;
        if let Some(st) = self.settings.as_mut().filter(|s| s.asking_agent && !s.loaded) {
            st.ask_again = true;
        }
        for t in self.transcripts.values_mut() {
            t.loading = false;
            t.older_loading = false;
        }
        if let Some(t) = self.terminal.as_mut() {
            t.asked = None;
            t.jobs_asked = None;
        }
        self.prompts_asked.clear();
        self.nodes_asked = None;
        self.memory_asked = None;
        self.questions.forget_in_flight();
        self.issue_store.forget_in_flight();
        self.github_cancelled();
        self.fetch_shown();
    }

    fn reset_transcript(&mut self, sid: SessionId, history_rev: Option<u32>) {
        if let Some(t) = self.transcripts.get_mut(&sid) {
            *t = Transcript { history_rev, rebuilds: t.rebuilds + 1, ..Transcript::default() };
        }
        self.cache_boot = None;
    }

    fn fetch_messages(&mut self, sid: SessionId) {
        if let Some(rev) = self.session_by_id(sid).map(|s| s.history_rev)
            && let Some(old) = self.transcripts.entry(sid).or_default().history_rev.replace(rev)
            && old != rev
        {
            self.reset_transcript(sid, Some(rev));
        }
        self.seed_from_cache(sid);
        let t = self.transcripts.entry(sid).or_default();
        if t.loading {
            return;
        }
        t.loading = true;
        let first = t.rows.is_empty() || t.cached;
        let recent = t.rows.iter().rev().take(3).map(|m| m.id).min();
        let call = t.rows.iter().rev().find(|m| matches!(m.entry, Entry::Tool { .. }));
        let running = call.filter(|m| matches!(m.entry, Entry::Tool { output: None, .. })).map(|m| m.id);
        let tail = recent.into_iter().chain(running).min().unwrap_or(0);
        let after = if first { 0 } else { tail.saturating_sub(1) };
        if let Some(c) = &mut self.client {
            c.messages(sid, after, if first { FIRST_PAGE } else { usize::MAX >> 1 });
        }
    }

    pub(super) fn fetch_older(&mut self, sid: SessionId) {
        let Some(t) = self.transcripts.get_mut(&sid) else {
            return;
        };
        if t.older_loading || t.complete || t.loading {
            return;
        }
        let Some(before) = t.rows.first().map(|m| m.id) else {
            return;
        };
        t.older_loading = true;
        if let Some(c) = &mut self.client {
            c.older_messages(sid, before, OLDER_PAGE);
        }
    }

    fn tick(&mut self, ctx: &egui::Context) {
        self.poll_starting(ctx);
        self.approvals_refresh();
        let title = window_title(match &self.client {
            Some(c) if c.multi() => c.waiting_total(),
            _ => self.overview.as_ref().map_or(0, |o| waiting_on_you(&o.sessions)),
        });
        if title != self.title_sent {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title_sent = title;
        }
        if cfg!(target_os = "android") && self.link_checked.elapsed() > Duration::from_secs(1) {
            self.link_checked = Instant::now();
            self.open_launch_link(ctx);
            self.open_pending_chat();
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if let Some(rx) = &self.font_scan {
            match rx.try_recv() {
                Ok(found) => {
                    self.font_scan = None;
                    self.installed = std::sync::Arc::new(found);
                    self.load_fonts(ctx);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    log::warn!("agentbench font scan ended without a result, keeping the built in fonts");
                    self.font_scan = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.font_load {
            match rx.try_recv() {
                Ok(defs) => {
                    self.font_load = None;
                    ctx.set_fonts(defs);
                    self.fonts_loaded += 1;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    log::warn!("agentbench font load ended without a result, keeping the built in fonts");
                    self.font_load = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Ok((id, image)) = self.icon_rx.try_recv() {
            let icon = match image {
                Some(img) => Icon::Ready(ctx.load_texture(
                    format!("project-icon-{id}"),
                    img,
                    Default::default(),
                )),
                None => Icon::Missing,
            };
            self.icons.insert(id, icon);
        }
        if let Some(told) = self.tray.poll(ctx) {
            self.notice = Some(told);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
            self.help = !self.help;
        }
        if self.overview.is_some()
            && self.start.is_none()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N))
        {
            self.open_start(None);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::M)) {
            self.toggle_speech(ctx);
        }
        if let Some(key) = self.speech.talk_key()
            && self.speech.converse
            && self.session.is_some()
            && self.conversing == self.session
        {
            let (down, pressed, released) = ctx.input(|i| {
                (
                    i.key_down(key),
                    i.key_pressed(key),
                    i.key_released(key),
                )
            });
            if pressed {
                self.talk(ctx, true);
            } else if released {
                self.talk(ctx, false);
            } else if down && self.speech.hold_to_talk && self.talk_key.down() {
                self.talk(ctx, true);
            }
        }
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        for e in self.reader.tick() {
            self.notice = Some((false, e));
        }
        if !self.reader.busy() {
            self.reading = None;
        }
        self.converse_tick(ctx);
        self.phone_audio_tick(ctx);
        self.hands_free_tick(ctx);
        self.engine_tick(ctx);
        let speech = self.speech_now();
        self.voice.set_discard(self.haru_only_now());
        self.voice.tick(&speech, wake);
        let bridge_on = self.bridge_tick(ctx);
        if self.haru_only_now() {
            self.talk_turn = false;
        } else if self.voice.take_speech_start() && !bridge_on {
            self.barge_in();
            self.talk_turn = true;
        } else if bridge_on && self.voice.in_speech() {
            self.talk_turn = true;
        }
        self.voice.take_quiet_stop();
        for said in self.voice.poll() {
            if matches!(said, crate::voice::Said::Ignored) {
                self.talk_turn = false;
                self.ignored_at = Some(Instant::now());
                self.ignored_count += 1;
                ctx.request_repaint_after(IGNORED_SHOWN);
                continue;
            }
            if self.talk_turn && !matches!(said, crate::voice::Said::Partial(_)) {
                self.talk_turn = false;
                if let crate::voice::Said::Final(text) = &said
                    && !text.trim().is_empty()
                {
                    self.say_to_supervisor(text);
                    continue;
                }
            } else if self.talk_turn {
                continue;
            }
            match said {
                crate::voice::Said::Partial(text) => self.add_speech(&text, false),
                crate::voice::Said::Final(text) if text.trim().is_empty() => {
                    self.drop_speech();
                    self.notice = Some((false, "no speech was heard".into()));
                }
                crate::voice::Said::Final(text) => {
                    let tile = self.speaking_in.unwrap_or(Tile::New);
                    self.add_speech(&text, true);
                    self.start_auto_send(ctx, tile, &text);
                }
                crate::voice::Said::Failed(e) => {
                    self.drop_speech();
                    self.notice = Some((false, e));
                }
                crate::voice::Said::Ignored => {}
            }
        }
        if self.voice.busy() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        if let Some((Tile::Chat(s), _)) = &self.auto
            && self.session != Some(*s)
            && !self.shown().contains(s)
        {
            self.auto = None;
        }
        let drawing = self.drawing;
        self.drawing = self.tiles().into_iter().nth(self.focus_slot());
        self.take_dropped(ctx);
        self.drawing = drawing;
        let wants = self
            .start
            .as_ref()
            .map(|s| s.agent.clone())
            .or_else(|| {
                let fresh = self.fresh.as_ref()?;
                (self.tab == Tab::Chat).then(|| fresh.agent.clone())
            })
            .filter(|a| !a.is_empty());
        if let Some(agent) = wants
            && !self.agent_models.contains_key(&agent)
            && !self.asking_models.contains(&agent)
            && let Some(c) = &mut self.client
        {
            self.asking_models.insert(agent.clone());
            c.agent_models(&agent);
        }
        if self.client.is_none() {
            if let (false, Some((_, at)), None) = (self.remote, &self.offline, &self.starting)
                && at.elapsed() >= RETRY
            {
                self.start_local(ctx);
            }
            return;
        }
        let Some(client) = &mut self.client else {
            return;
        };
        let replies = {
            let _g = crate::stall::phase(crate::stall::Phase::Replies);
            client.poll()
        };
        for r in replies {
            let _g = crate::stall::phase(crate::stall::Phase::Replies);
            self.handle(r);
        }
        self.send_due(ctx);
        let network = crate::system::network_generation();
        let network_changed = network != self.network;
        self.network = network;
        if network_changed && self.remote {
            log::info!("agentbench network changed, reconnecting");
            self.drop_connection();
        }
        let Some(client) = &mut self.client else {
            return;
        };
        let retry = if self.remote { backoff(self.failures) } else { RETRY };
        match &self.offline {
            Some((_, at)) if at.elapsed() >= RETRY && !self.remote && self.local.is_some() => {
                self.client = None;
                self.offline = None;
                self.start_local(ctx);
            }
            Some((_, at)) if at.elapsed() >= retry => {
                self.offline = None;
                client.overview();
            }
            Some(_) => {}
            None => {
                if let (Some(cursor), false) = (self.cursor, self.watching) {
                    self.watching = true;
                    client.watch(cursor);
                }
            }
        }
    }

    fn default_agent(&self) -> String {
        let Some(o) = &self.overview else {
            return String::new();
        };
        let last = (!self.preferred_agent.is_empty())
            .then(|| self.preferred_agent.clone())
            .or_else(|| o.sessions.iter().max_by_key(|s| s.updated_at).map(|s| s.agent.clone()));
        last.filter(|a| o.agents.iter().any(|x| &x.name == a && x.available))
            .or_else(|| o.agents.iter().find(|a| a.available).map(|a| a.name.clone()))
            .unwrap_or_default()
    }

    fn new_chat(&mut self, worktree: Option<&Worktree>) {
        let Some(project) = worktree.map(|w| w.project_id).or(self.project) else {
            return;
        };
        self.project = Some(project);
        // The form takes the focused tile; the chat that was there is only closed to view.
        let at = self.focus_slot();
        self.slots[at] = None;
        self.session = None;
        self.tab = Tab::Chat;
        self.new_pane.draft.clear();
        let agent = self.default_agent();
        let place = match worktree {
            Some(w) if !w.main => PlaceChoice::Existing(w.id),
            _ => PlaceChoice::Main,
        };
        self.fresh = Some(Fresh::new(project, place, agent));
    }

    fn open_start(&mut self, issue: Option<&Issue>) {
        let Some(o) = &self.overview else {
            return;
        };
        let project = issue.map(|i| i.project_id).or(self.project).or_else(|| {
            o.projects.iter().find(|p| !p.builtin()).or(o.projects.first()).map(|p| p.id)
        });
        let Some(project) = project else {
            return;
        };
        let agent = o
            .agents
            .iter()
            .find(|a| a.available && !self.preferred_agent.is_empty() && a.name == self.preferred_agent)
            .or_else(|| o.agents.iter().find(|a| a.available && a.name == "pi"))
            .or_else(|| o.agents.iter().find(|a| a.available))
            .map(|a| a.name.clone())
            .unwrap_or_default();
        let busy_main = o.sessions.iter().any(|s| {
            s.project_id == project
                && s.status.busy()
                && o.worktrees.iter().any(|w| w.id == s.worktree_id && w.main)
        });
        self.start = Some(Start {
            project,
            issue: issue.map(|i| i.id),
            agent,
            model: String::new(),
            place: if issue.is_some() || busy_main { PlaceChoice::New } else { PlaceChoice::Main },
            branch: String::new(),
            prompt: String::new(),
        });
    }

    pub fn autopilot(&self) -> Option<&agentbench_core::AutopilotState> {
        self.overview.as_ref().and_then(|o| o.autopilot.as_ref())
    }

    pub fn default_level(&self) -> agentbench_core::Automation {
        self.autopilot().map(|a| a.default_level).unwrap_or_default()
    }

    pub fn set_project_risky(&mut self, id: Id, risky: Vec<agentbench_core::Risky>) {
        self.patch_project(id, ProjectPatch { risky: Some(risky), ..Default::default() });
    }

    pub fn set_project_judge(&mut self, id: Id, on: Option<bool>) {
        self.patch_project(id, ProjectPatch { judge_unset_goals: Some(on), ..Default::default() });
    }

    pub fn set_judge_unset_goals(&mut self, on: bool) {
        if let Some(a) = self.overview.as_mut().and_then(|o| o.autopilot.as_mut()) {
            a.judge_unset_goals = on;
        }
        if let Some(c) = &mut self.client {
            c.autopilot(&agentbench_core::AutopilotPatch { judge_unset_goals: Some(on), ..Default::default() });
        }
    }

    fn patch_project(&mut self, id: Id, patch: ProjectPatch) {
        if let Some(p) = self.overview.as_mut().and_then(|o| o.projects.iter_mut().find(|p| p.id == id)) {
            if let Some(l) = patch.automation {
                p.automation = l;
            }
            if let Some(r) = &patch.risky {
                p.risky = r.clone();
            }
            if let Some(j) = patch.judge_unset_goals {
                p.judge_unset_goals = j;
            }
            if let Some(m) = &patch.model_levels {
                p.model_levels = m.clone();
            }
        }
        if let Some(c) = &mut self.client {
            c.update_project(id, &patch);
        }
    }

    pub fn set_default_level(&mut self, level: agentbench_core::Automation) {
        if let Some(a) = self.overview.as_mut().and_then(|o| o.autopilot.as_mut()) {
            a.default_level = level;
        }
        if let Some(c) = &mut self.client {
            c.autopilot(&agentbench_core::AutopilotPatch {
                default_level: Some(level),
                ..Default::default()
            });
        }
    }

    pub(super) fn model_levels_row(&mut self, ui: &mut Ui, project: &Project) {
        let saved = &project.model_levels;
        let draft = self.model_drafts.entry(project.id).or_insert_with(|| [saved.low.clone(), saved.med.clone(), saved.high.clone()]);
        let mut save = false;
        Line::new().legend("model levels").size(10.0).show(ui);
        let hints = ["low: the server's low model", "med: the default model", "high: the server's high model"];
        for (text, hint) in draft.iter_mut().zip(hints) {
            let r = field(ui, text, hint);
            if r.lost_focus() {
                save = true;
            }
        }
        if save {
            let levels = agentbench_core::ModelLevels { low: draft[0].clone(), med: draft[1].clone(), high: draft[2].clone() };
            if levels != *saved {
                self.patch_project(project.id, ProjectPatch { model_levels: Some(levels), ..Default::default() });
            }
        }
    }

    pub fn set_pressure_lines(&mut self, patch: agentbench_core::AutopilotPatch) {
        if let Some(a) = self.overview.as_mut().and_then(|o| o.autopilot.as_mut()) {
            if let Some(v) = patch.pressure_disk_pct {
                a.pressure_disk_pct = v;
            }
            if let Some(v) = patch.pressure_cpu_pct {
                a.pressure_cpu_pct = v;
            }
            if let Some(v) = patch.pressure_ram_pct {
                a.pressure_ram_pct = v;
            }
            if let Some(v) = patch.pressure_hold_secs {
                a.pressure_hold_secs = v;
            }
        }
        if let Some(c) = &mut self.client {
            c.autopilot(&patch);
        }
    }

    pub fn set_auto_close(&mut self, on: bool) {
        if let Some(a) = self.overview.as_mut().and_then(|o| o.autopilot.as_mut()) {
            a.auto_close = on;
        }
        if let Some(c) = &mut self.client {
            c.autopilot(&agentbench_core::AutopilotPatch { auto_close: Some(on), ..Default::default() });
        }
    }

    pub fn toggle_autopilot(&mut self) {
        let Some(on) = self.autopilot().map(|a| a.enabled) else { return };
        if let Some(c) = &mut self.client {
            c.autopilot(&agentbench_core::AutopilotPatch {
                enabled: Some(!on),
                ..Default::default()
            });
        }
    }

    pub fn supervisor_chat(&self) -> Option<SessionId> {
        self.overview.as_ref().and_then(|o| o.supervisor)
    }

    pub fn open_supervisor_chat(&mut self, sid: SessionId) {
        let project = self.project;
        self.open_session(sid, project.unwrap_or_default());
        self.project = project;
    }

    pub fn open_supervisor(&mut self) {
        if let Some(sid) = self.supervisor_chat() {
            self.open_supervisor_chat(sid);
            return;
        }
        let agent = self.default_agent();
        if let Some(c) = &mut self.client {
            c.open_supervisor(&agent);
        }
    }

    pub fn open_session(&mut self, sid: SessionId, project: Id) {
        self.session = Some(sid);
        self.project = Some(project);
        self.opened.insert(project);
        let issue = self.session_by_id(sid).and_then(|s| s.issue_id);
        match issue {
            Some(id) if self.issues_first => {
                self.tab = Tab::Issues;
                self.detail = Some(id);
            }
            _ => self.tab = Tab::Chat,
        }
        self.fresh = None;
        self.panes.entry(sid).or_default().follow = true;
        // The chat replaces the one in the focused tile. One already on screen is only focused.
        let shown = self.grid_now().slots();
        let focus = self.focus_slot();
        self.focus_at = place(&mut self.slots, shown, focus, sid);
        self.fetch_messages(sid);
    }

    #[doc(hidden)]
    pub fn block_ui_in_for_test(&mut self, phase: crate::stall::Phase, wait: Duration) {
        self.stall_block = Some((phase, wait));
    }

    #[doc(hidden)]
    pub fn stop_blocking_ui_for_test(&mut self) {
        self.stall_block = None;
    }

    pub fn set_frame_stats(&mut self, on: bool) {
        self.frame_stats = on;
        crate::probe::enable(on);
    }

    pub fn frame_stats(&self) -> bool {
        self.frame_stats
    }

    fn frame_stats_line(&self, ctx: &egui::Context) {
        if !self.frame_stats {
            return;
        }
        let text = crate::probe::last()
            .map(|r| r.short())
            .unwrap_or_else(|| "measuring frames".to_string());
        egui::Area::new(egui::Id::unique("frame-stats"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .anchor(egui::Align2::LEFT_TOP, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_black_alpha(190))
                    .inner_margin(Margin::symmetric(3, 0))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(
                            egui::RichText::new(text).monospace().size(8.0).color(egui::Color32::WHITE),
                        ).extend());
                    });
            });
    }

    pub fn set_issues_first(&mut self, on: bool) {
        self.issues_first = on;
        self.tab = if on { Tab::Issues } else { Tab::Chat };
    }

    pub fn show_process_issues(&mut self) {
        self.tab = Tab::Issues;
        self.filter = Filter::Process;
    }

    pub fn show_all_projects(&mut self) {
        self.tab = Tab::Issues;
        self.scope = Scope::Everything;
    }

    pub fn show_board(&mut self) {
        self.tab = Tab::Issues;
    }

    pub fn show_all_issues(&mut self) {
        self.tab = Tab::Issues;
        self.filter = Filter::All;
    }

    pub fn open_issue_pane(&mut self, id: Id) {
        self.detail = Some(id);
        self.tab = Tab::Issues;
        if let Some(c) = &mut self.client {
            c.issue(id);
        }
    }

    pub fn open_issue_pane_clicked(&mut self, issue: &agentbench_core::Issue) -> bool {
        self.open_issue_pane(issue.id);
        if let Some(c) = &mut self.client {
            c.comments(issue.id);
        }
        true
    }

    pub fn open_issue(&mut self, id: Id) {
        self.issue = Some(id);
    }

    pub fn issue_pane_labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!("done pages {:?}", self.issue_store.page_ends()));
        out.push(format!("detail {:?}", self.detail));
        out
    }

    pub fn group_by_goal(&mut self) {
        self.group = Group::Goal;
    }

    pub fn vision_open(&self) -> Option<Id> {
        self.vision_edit.as_ref().map(|e| e.project)
    }

    pub fn open_vision(&mut self, project: Id) {
        let current = self
            .overview
            .as_ref()
            .and_then(|o| o.visions.iter().find(|v| v.project_id == project))
            .cloned()
            .unwrap_or_default();
        self.vision_edit = Some(VisionEdit {
            project,
            summary: current.body.summary,
            goals: current.body.goals,
            non_goals: current.body.non_goals.join("\n"),
            versions: Vec::new(),
        });
        if let Some(c) = &mut self.client {
            c.vision_versions(project);
        }
    }

    pub fn issue_pane_open(&self) -> Option<Id> {
        self.detail.filter(|_| self.tab == Tab::Issues)
    }

    fn detail_session(&self) -> Option<SessionId> {
        let id = self.detail?;
        self.overview
            .as_ref()?
            .sessions
            .iter()
            .filter(|s| s.issue_id == Some(id))
            .max_by_key(|s| s.created_at)
            .map(|s| s.id)
    }

    fn issues(&mut self, ui: &mut Ui) {
        if let Some(id) = self.detail {
            let found = self.issues_tagged().into_iter().find(|i| i.id == id);
            match found {
                Some(issue) => return self.issue_pane(ui, issue),
                None if self.awaiting_issue(id) => {
                    hint(ui, "loading the issue");
                    return;
                }
                None if self.issue_store.held(id).is_some() => {
                    let issue = self.issues_tagged().into_iter().find(|i| i.id == id).expect("held");
                    return self.issue_pane(ui, issue);
                }
                None => self.detail = None,
            }
        }
        if self.overview.is_none() {
            return;
        }
        let Some(pid) = self.project else {
            note(ui, "Add a project to file issues against it.", LEGEND);
            return;
        };
        if self.scope == Scope::Project && self.github_mode(pid) && self.github_issues_page(ui, pid) {
            return;
        }
        if self.filter == Filter::All {
            self.want_done_issues((self.scope != Scope::Everything).then_some(pid));
        }
        let Some(o) = &self.overview else {
            return;
        };
        let everything = self.scope == Scope::Everything;
        let names: HashMap<Id, String> =
            o.projects.iter().map(|p| (p.id, p.name.clone())).collect();
        let tagged: HashSet<Id> = o
            .projects
            .iter()
            .filter(|p| self.tag_filter.is_empty() || p.tags.contains(&self.tag_filter))
            .map(|p| p.id)
            .collect();
        let all: Vec<Issue> = self
            .issues_tagged()
            .into_iter()
            .filter(
                |i| if everything { tagged.contains(&i.project_id) } else { i.project_id == pid },
            )
            .collect();
        ui.push_id("scope", |ui| {
            segments(
                ui,
                &mut self.scope,
                &[
                    (Scope::Project, "this project", None),
                    (Scope::Everything, "all projects", None),
                ],
            );
        });
        ui.add_space(8.0);
        let open = all.iter().filter(|i| i.state.is_open()).count();
        let total = if everything {
            o.projects.iter().filter(|p| tagged.contains(&p.id)).map(|p| o.issue_total(p.id)).sum::<usize>()
        } else {
            o.issue_total(pid)
        }
        .max(all.len());
        let process: u32 = all.iter().filter(|i| filter_keeps(Filter::Process, i)).map(process_count).sum();
        segments(
            ui,
            &mut self.filter,
            &[
                (Filter::Open, "open", Some(open)),
                (Filter::All, "all", Some(total)),
                (Filter::Process, "process", Some(process as usize)),
            ],
        );
        ui.add_space(8.0);
        let mut labels: Vec<String> = all.iter().flat_map(|i| i.labels.clone()).collect();
        labels.sort();
        labels.dedup();
        let narrow = self.narrow;
        let filters = |sort: &mut Sort, group: &mut Group, label: &mut String, query: &mut String, ui: &mut Ui| {
            ui.allocate_ui(Vec2::new(150.0, KEY_H), |ui| {
                choice(ui, "sort", sort, Sort::ALL.map(|s| (s, s.label().to_string())));
            });
            ui.allocate_ui(Vec2::new(150.0, KEY_H), |ui| {
                choice(ui, "group", group, Group::ALL.map(|g| (g, g.label().to_string())));
            });
            if !labels.is_empty() {
                ui.allocate_ui(Vec2::new(130.0, KEY_H), |ui| {
                    let options = std::iter::once((String::new(), "all labels".to_string()))
                        .chain(labels.iter().map(|l| (l.clone(), l.clone())));
                    choice(ui, "label", label, options);
                });
            }
            field(ui, query, "search title, text, label, project or agent");
        };
        if narrow {
            ui.horizontal_wrapped(|ui| filters(&mut self.sort, &mut self.group, &mut self.label, &mut self.query, ui));
        } else {
            ui.horizontal(|ui| filters(&mut self.sort, &mut self.group, &mut self.label, &mut self.query, ui));
        }
        ui.add_space(8.0);
        let sessions_now = o.sessions.clone();
        let mut shown: Vec<&Issue> = all
            .iter()
            .filter(|i| filter_keeps(self.filter, i))
            .filter(|i| {
                let project = names.get(&i.project_id).map_or("", String::as_str);
                issue_matches(i, project, &sessions_now, &self.query, &self.label)
            })
            .collect();
        sort_issues(&mut shown, self.sort);
        if all.is_empty() {
            section(ui, "nothing to do", "", |ui| {
                note(
                    ui,
                    "File an issue, then start an agent on it. It gets its own worktree and the issue moves to doing.",
                    LEGEND,
                );
            });
            return;
        }
        let sessions = o.sessions.clone();
        let visions = o.visions.clone();
        if everything {
            let rows: Vec<Project> = o
                .projects
                .iter()
                .filter(|p| !p.builtin() && tagged.contains(&p.id))
                .cloned()
                .collect();
            self.board_levels(ui, &rows);
            ui.add_space(8.0);
        }
        let columns: Vec<(String, Option<IssueState>, Vec<&Issue>)> = match self.group {
            Group::State => IssueState::ALL
                .into_iter()
                .filter(|s| self.filter == Filter::All || s.is_open())
                .map(|s| (s.as_str().to_string(), Some(s), shown.iter().copied().filter(|i| i.state == s).collect()))
                .collect(),
            Group::Goal => goal_columns(&shown, &visions, &names, everything),
        };
        if self.narrow {
            self.phone_board(ui, &columns, &sessions, &names, everything);
            return;
        }
        let gap = 10.0;
        let height = ui.available_height();
        let width = ((ui.available_width() - gap * (columns.len().max(1) - 1) as f32)
            / columns.len().max(1) as f32)
            .max(170.0);
        egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (label, state, group) in &columns {
                    let column = ui.allocate_ui_with_layout(
                        Vec2::new(width, height),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            self.board_column(ui, label, group, &sessions, &names, everything);
                        },
                    );
                    if let Some(state) = state {
                        self.drop_on_column(ui, column.response.rect, *state);
                    }
                }
            });
        });
    }

    fn phone_board(
        &mut self,
        ui: &mut Ui,
        columns: &[(String, Option<IssueState>, Vec<&Issue>)],
        sessions: &[Session],
        names: &HashMap<Id, String>,
        everything: bool,
    ) {
        let key = egui::Id::unique("board_column");
        let wanted = ui.ctx().data(|d| d.get_temp::<String>(key)).unwrap_or_default();
        let at = columns.iter().position(|c| c.0 == wanted).unwrap_or(0);
        let mut pick = at;
        ui.horizontal_wrapped(|ui| {
            for (i, (label, _, group)) in columns.iter().enumerate() {
                let text = format!("{label} {}", group.len());
                let r = tab_chip(ui, &text, VALUE, i == at);
                if r.clicked() {
                    pick = i;
                }
            }
        });
        if pick != at {
            ui.ctx().data_mut(|d| d.insert_temp(key, columns[pick].0.clone()));
        }
        ui.add_space(6.0);
        if let Some((label, _, group)) = columns.get(pick) {
            self.board_column(ui, label, group, sessions, names, everything);
        }
    }

    fn board_levels(&mut self, ui: &mut Ui, projects: &[Project]) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let default = self.default_level();
            for p in projects {
                let level = p.level(default);
                let tint = if p.automation.is_none() { READOUT_DIM } else { READOUT };
                let text = format!("{} {}", p.name, level.label());
                let c = chip(ui, &text, tint, p.automation.is_some()).on_hover_text(level.about());
                c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
            }
        });
    }

    fn drop_on_column(&mut self, ui: &mut Ui, rect: egui::Rect, state: IssueState) {
        let Some(id) = egui::DragAndDrop::payload::<Id>(ui.ctx()) else {
            return;
        };
        if !ui.rect_contains_pointer(rect) {
            return;
        }
        ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, READOUT), egui::StrokeKind::Inside);
        if ui.input(|i| i.pointer.any_released()) {
            egui::DragAndDrop::clear_payload(ui.ctx());
            self.move_issue(*id, state);
        }
    }

    pub fn move_issue(&mut self, id: Id, state: IssueState) {
        let current = self.issues_tagged().into_iter().find(|i| i.id == id).map(|i| i.state);
        if current.is_some_and(|c| c != state)
            && let Some(c) = &mut self.client
        {
            c.update_issue(id, &IssuePatch { state: Some(state), ..Default::default() });
        }
    }

    fn board_column(
        &mut self,
        ui: &mut Ui,
        label: &str,
        group: &[&Issue],
        sessions: &[Session],
        names: &HashMap<Id, String>,
        everything: bool,
    ) {
        let working = group
            .iter()
            .flat_map(|i| sessions.iter().filter(|s| s.issue_id == Some(i.id)))
            .filter(|s| s.status.busy())
            .count();
        let title = format!("{label} {}", group.len());
        let head = heading(ui, &title);
        head.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &title));
        if working > 0 {
            hint(ui, &format!("{working} agent{} working", if working == 1 { "" } else { "s" }));
        }
        ui.add_space(4.0);
        let mut group: Vec<&Issue> = group.to_vec();
        if label == "todo" {
            group.sort_by_key(|i| {
                let mine: Vec<&Session> = sessions.iter().filter(|s| s.issue_id == Some(i.id)).collect();
                blocked_word(&mine).is_some()
            });
        }
        #[allow(deprecated)]
        let expand_key = egui::Id::new(("column_all", label));
        let collapsed = label == "backlog"
            && group.len() > BACKLOG_SHOWN
            && !ui.ctx().data(|d| d.get_temp::<bool>(expand_key)).unwrap_or(false);
        let total = group.len();
        if collapsed {
            group.truncate(BACKLOG_SHOWN);
        }
        let mut expand = false;
        egui::ScrollArea::vertical()
            .id_salt(("column", label))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for issue in group.iter().copied() {
                    let project = if everything { names.get(&issue.project_id) } else { None };
                    self.issue_card(ui, issue, sessions, project.map(String::as_str));
                    ui.add_space(6.0);
                }
                if collapsed {
                    let text = format!("show all {total}");
                    expand = ui.add(Key::new(&text).outline(READOUT).id_salt(("show_all", label))).clicked();
                }
                let scope = if everything { None } else { self.project };
                if label == IssueState::Done.as_str()
                    && !self.done_issues_complete(scope)
                    && ui.add(Key::new("load older").outline(READOUT).id_salt(("load_older", label))).clicked()
                {
                    self.more_done_issues(scope);
                }
            });
        if expand {
            ui.ctx().data_mut(|d| d.insert_temp(expand_key, true));
        }
    }

    fn session_data(ui: &mut Ui, s: &Session) {
        let (tint, word) = match (s.status, s.paused_until) {
            (SessionStatus::Running, Some(t)) => (
                READOUT,
                format!("paused for quota until {}", agentbench_core::clock_hm(t)),
            ),
            _ => session_look(s),
        };
        let model = if s.usage.model.is_empty() {
            s.model.clone().unwrap_or_default()
        } else {
            s.usage.model.clone()
        };
        let mut line = Line::new().value(&s.agent).gap(6.0).value(&word).tint(tint).size(10.5);
        if !model.is_empty() {
            line = line.gap(6.0).note(model).size(10.5);
        }
        line.elided(ui);
        let mut line = Line::new()
            .measured(format!("{} turns", s.usage.turns))
            .size(10.5)
            .gap(8.0)
            .measured(format!("${:.2}", s.usage.cost_usd))
            .size(10.5);
        if let Some(pct) = (s.usage.context * 100).checked_div(s.usage.window) {
            line = line
                .gap(8.0)
                .measured(format!("ctx {pct}%"))
                .size(10.5);
        }
        if s.usage.bash_edits + s.usage.file_edits > 0 {
            line = line
                .gap(8.0)
                .measured(format!("edits {} file / {} bash", s.usage.file_edits, s.usage.bash_edits))
                .size(10.5);
        }
        line.gap(8.0).note(ago(s.updated_at)).size(10.5).elided(ui);
        if s.stuck {
            Line::new()
                .value("stuck")
                .tint(egui::Color32::from_rgb(220, 90, 70))
                .size(10.5)
                .elided(ui);
        }
        if let Some(n) = s.no_plan_reads {
            let text = format!("no plan after {n} reads");
            let r = Line::new()
                .value(&text)
                .tint(egui::Color32::from_rgb(220, 160, 60))
                .size(10.5)
                .elided(ui);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
        }
    }

    fn issue_card(
        &mut self,
        ui: &mut Ui,
        issue: &Issue,
        sessions: &[Session],
        project: Option<&str>,
    ) {
        let mine: Vec<&Session> =
            sessions.iter().filter(|s| s.issue_id == Some(issue.id)).collect();
        let working = mine.iter().any(|s| s.status.busy());
        let rail = match issue.state {
            IssueState::Done => Some(OK),
            IssueState::Review => Some(READOUT),
            _ if working => Some(TRACE),
            _ => None,
        };
        let open = self.issue == Some(issue.id);
        let deps_known = self.server_has(issue.id, agentbench_core::API_ISSUE_DEPS);
        let level_known = self.server_has(issue.id, agentbench_core::API_MODEL_LEVEL);
        let r = card(
            ui,
            rail,
            |ui| {
                let grip = ui
                    .add(
                        egui::Label::new(egui::RichText::new("::").font(mono(12.0)).color(LEGEND))
                            .sense(Sense::drag()),
                    )
                    .on_hover_cursor(egui::CursorIcon::Grab);
                if grip.drag_started() {
                    egui::DragAndDrop::set_payload(ui.ctx(), issue.id);
                }
                Line::new()
                    .value(format!("#{}", crate::hub::untag(issue.id)))
                    .tint(LEGEND)
                    .size(11.0)
                    .elided(ui);
                if let Some(word) = blocked_word(&mine) {
                    let c = chip(ui, word, FAULT, true);
                    c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, word));
                }
            },
            |ui| {
                let mut title = Line::new().value(&issue.title).size(12.5).job();
                title.wrap.max_rows = 2;
                title.wrap.overflow_character = Some('…');
                title.wrap.max_width = ui.available_width();
                ui.add(egui::Label::new(title).wrap()).on_hover_text(&issue.title);
                if issue.wanted_level().is_some() && level_known {
                    let text = format!("model {}", issue.wanted_level().map_or("", |l| l.as_str()));
                    let c = chip(ui, &text, TRACE, false);
                    c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
                }
                if let Some(text) = self.overview.as_ref().and_then(|o| o.autopilot.as_ref()).and_then(|a| crate::app::projects::host_wait_chip(&a.waiting_for_host, issue)) {
                    let c = chip(ui, &text, WARN, true).on_hover_text("no linked host has this yet, the autopilot starts it when one does");
                    c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
                }
                for lc in crate::app::projects::label_chips(issue) {
                    let c = chip(ui, lc.text, WARN, true).on_hover_text(lc.hover);
                    c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, lc.hover));
                }
                if !issue.waiting_on.is_empty() && deps_known {
                    let full = format!(
                        "waiting on {}",
                        issue.waiting_on.iter().map(|d| format!("#{}", crate::hub::untag(*d))).collect::<Vec<_>>().join(", ")
                    );
                    let shown = if chip_fits(ui, &full) {
                        full.clone()
                    } else {
                        format!("waits on {}", issue.waiting_on.len())
                    };
                    let c = chip(ui, &shown, FAULT, false).on_hover_text(&full);
                    c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &full));
                }
                let on_server = self.server_note(issue.project_id);
                if let Some(name) = project {
                    Line::new().note(format!("{name}{on_server}")).size(10.5).elided(ui);
                } else if !on_server.is_empty() {
                    Line::new().note(on_server.trim()).size(10.5).elided(ui);
                }
                for s in &mine {
                    Self::session_data(ui, s);
                }
                ui.horizontal_wrapped(|ui| {
                    let mut state = issue.state;
                    ui.allocate_ui(Vec2::new(100.0, KEY_H), |ui| {
                        if choice(
                            ui,
                            ("state", issue.id),
                            &mut state,
                            IssueState::ALL.map(|s| (s, s.as_str().to_string())),
                        ) && let Some(c) = &mut self.client
                        {
                            c.update_issue(
                                issue.id,
                                &IssuePatch { state: Some(state), ..Default::default() },
                            );
                        }
                    });
                    if let Some(goal) = &issue.goal {
                        let label = format!("goal {goal}");
                        let c = chip(ui, goal, READOUT, true);
                        c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &label));
                    } else if issue.off_vision {
                        let c = chip(ui, "off vision", FAULT, false);
                        c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, "off vision"));
                    }
                    for s in &mine {
                        let (tint, word) = session_look(s);
                        let waiting = s.status == SessionStatus::Waiting;
                        let text = if waiting {
                            format!("? {} {word}", s.agent)
                        } else {
                            format!("{} {word}", s.agent)
                        };
                        let chip = chip(ui, &text, tint, s.status.busy()).interact(Sense::click());
                        if waiting {
                            chip.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    format!("needs you: {}", s.title),
                                )
                            });
                        }
                        if chip.clicked() {
                            self.open_session(s.id, s.project_id);
                        }
                    }
                    if ui
                        .add(Key::new("start").outline(READOUT).id_salt(("start", issue.id)))
                        .clicked()
                    {
                        self.open_start(Some(issue));
                    }
                    if ui
                        .add(
                            Key::new(if open { "less" } else { "more" })
                                .outline(VALUE)
                                .id_salt(("more", issue.id)),
                        )
                        .clicked()
                    {
                        if self.issues_first {
                            self.detail = Some(issue.id);
                            self.comment.clear();
                            if let Some(c) = &mut self.client {
                                c.comments(issue.id);
                            }
                            self.ask_work(issue.id);
                            if let Some(sid) = self.detail_session() {
                                self.fetch_messages(sid);
                            }
                        } else if open {
                            self.issue = None;
                        } else {
                            self.issue = Some(issue.id);
                            self.comment.clear();
                            if let Some(c) = &mut self.client {
                                c.comments(issue.id);
                            }
                            self.ask_work(issue.id);
                        }
                    }
                });
                if open {
                    self.issue_detail(ui, issue);
                }
            },
        );
        r.response.context_menu(|ui| {
            if ui.add(Key::new("delete issue").outline(FAULT).min_width(150.0)).clicked() {
                self.confirm = Some(Confirm::Issue(issue.id, issue.title.clone()));
                ui.close();
            }
        });
    }

    fn issue_pane(&mut self, ui: &mut Ui, issue: Issue) {
        let session = self.detail_session().and_then(|sid| self.session_by_id(sid).cloned());
        let narrow = self.narrow;
        let controls = |this: &mut Self, ui: &mut Ui| {
                match &session {
                    Some(s) if s.status.busy() => {
                        if ui.add(Key::new("stop").outline(FAULT)).clicked()
                            && let Some(c) = &mut this.client
                        {
                            c.interrupt(s.id);
                        }
                    }
                    _ => {
                        let label = if session.is_some() { "new agent" } else { "start agent" };
                        if ui.add(Key::new(label).solid(READOUT)).clicked() {
                            this.open_start(Some(&issue));
                        }
                    }
                }
                let mut state = issue.state;
                ui.allocate_ui(Vec2::new(110.0, KEY_H), |ui| {
                    if choice(
                        ui,
                        ("pane-state", issue.id),
                        &mut state,
                        IssueState::ALL.map(|s| (s, s.as_str().to_string())),
                    ) && let Some(c) = &mut this.client
                    {
                        c.update_issue(
                            issue.id,
                            &IssuePatch { state: Some(state), ..Default::default() },
                        );
                    }
                });
        };
        ui.horizontal(|ui| {
            if ui.add(Key::new("board").outline(VALUE)).clicked() {
                self.detail = None;
            }
            Line::new()
                .value(format!("#{}", crate::hub::untag(issue.id)))
                .tint(LEGEND)
                .gap(8.0)
                .value(&issue.title)
                .elided(ui);
            if !narrow {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| controls(self, ui));
            }
        });
        if narrow {
            ui.horizontal(|ui| controls(self, ui));
        }
        ui.add_space(8.0);
        let info_w = if self.narrow { ui.available_width() } else { 340.0 };
        let height = ui.available_height();
        let layout = if self.narrow {
            Layout::top_down(Align::Min)
        } else {
            Layout::left_to_right(Align::Min)
        };
        ui.with_layout(layout, |ui| {
            let info_h = if self.narrow { 220.0 } else { height };
            ui.allocate_ui_with_layout(
                Vec2::new(info_w, info_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(info_w);
                    egui::ScrollArea::vertical()
                        .id_salt(("pane-info", issue.id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(info_w - 12.0);
                            if let Some(s) = &session {
                                Self::session_data(ui, s);
                                ui.add_space(6.0);
                            }
                            self.issue_detail(ui, &issue);
                        });
                },
            );
            ui.add_space(10.0);
            ui.vertical(|ui| match session {
                Some(s) => {
                    let sid = s.id;
                    let tree = self.worktree(s.worktree_id).cloned();
                    self.focused = true;
                    self.compact = false;
                    self.in_pane(Tile::Chat(sid), |app| app.session_body(ui, s, tree));
                }
                None => {
                    ui.add_space(12.0);
                    hint(ui, "no agent has worked on this yet");
                }
            });
        });
    }

    fn dependency_list(&mut self, ui: &mut Ui, issue: &Issue) {
        if !self.server_has(issue.id, agentbench_core::API_ISSUE_DEPS) {
            return;
        }
        let states: HashMap<Id, IssueState> = self.issues_tagged().into_iter().map(|i| (i.id, i.state)).collect();
        let word = |id: &Id| match states.get(id) {
            Some(s) => format!("#{} ({})", crate::hub::untag(*id), s.as_str()),
            None => format!("#{} (done)", crate::hub::untag(*id)),
        };
        if !issue.depends_on.is_empty() {
            let text = format!("depends on {}", issue.depends_on.iter().map(word).collect::<Vec<_>>().join(", "));
            ui.add_space(4.0);
            ui.label(egui::RichText::new(text).font(mono(10.5)).color(LEGEND));
        }
        if !issue.blocks.is_empty() {
            let text = format!("blocks {}", issue.blocks.iter().map(word).collect::<Vec<_>>().join(", "));
            ui.label(egui::RichText::new(text).font(mono(10.5)).color(LEGEND));
        }
        let mut changed = None;
        let mut deps = issue.depends_on.clone();
        ui.horizontal_wrapped(|ui| {
            let others: Vec<Id> = states
                .keys()
                .copied()
                .filter(|i| *i != issue.id && !issue.depends_on.contains(i))
                .collect();
            let mut picked: Option<Id> = None;
            let mut shown: Vec<Id> = others;
            shown.sort_unstable();
            let combo = egui::ComboBox::from_id_salt(("dep-add", issue.id))
                .selected_text("add dependency")
                .show_ui(ui, |ui| {
                    for id in shown.iter().take(200) {
                        let title = self
                            .issues_tagged()
                            .into_iter()
                            .find(|i| i.id == *id)
                            .map(|i| i.title)
                            .unwrap_or_default();
                        let label = format!("#{} {}", crate::hub::untag(*id), title);
                        if ui.selectable_label(false, label).clicked() {
                            picked = Some(*id);
                        }
                    }
                });
            combo.response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, "add dependency")
            });
            if let Some(id) = picked {
                deps.push(id);
                changed = Some(deps.clone());
            }
            for d in issue.depends_on.clone() {
                let label = format!("remove dependency #{}", crate::hub::untag(d));
                let remove = if self.narrow {
                    ui.add(Key::new(format!("x #{}", crate::hub::untag(d))).outline(VALUE))
                } else {
                    ui.small_button(format!("x #{}", crate::hub::untag(d)))
                };
                if remove.on_hover_text(&label).clicked() {
                    deps.retain(|x| *x != d);
                    changed = Some(deps.clone());
                }
            }
        });
        if let Some(list) = changed
            && let Some(c) = &mut self.client
        {
            c.update_issue(issue.id, &IssuePatch { depends_on: Some(list), ..Default::default() });
        }
    }

    fn issue_detail(&mut self, ui: &mut Ui, issue: &Issue) {
        self.want_body(issue);
        ui.add_space(4.0);
        self.github_issue_block(ui, issue);
        if self.server_has(issue.id, agentbench_core::API_MODEL_LEVEL) {
            Line::new().legend("model level").size(10.0).show(ui);
            if let Some(level) = widgets::level_picker(ui, issue.model_level)
                && let Some(c) = &mut self.client
            {
                c.update_issue(issue.id, &IssuePatch { model_level: Some(level), ..Default::default() });
            }
            ui.add_space(4.0);
        }
        if issue.body.trim().is_empty() {
            hint(ui, "no description");
        } else {
            markdown::show(ui, &mut self.markdown, &issue.body, issue.id as usize);
        }
        let comments = self.comments.get(&issue.id).cloned().unwrap_or_default();
        self.dependency_list(ui, issue);
        self.work_section(ui, issue);
        for c in &comments {
            ui.add_space(4.0);
            Line::new().legend(&c.author).gap(8.0).note(ago(c.created_at)).size(10.5).show(ui);
            markdown::show(ui, &mut self.markdown, &c.body, 100_000 + c.id as usize);
        }
        ui.add_space(4.0);
        let mut post = false;
        let has_text = !self.comment.trim().is_empty();
        field_then(ui, &mut self.comment, "add a comment", 90.0, |ui| {
            post = ui.add(Key::new("comment").outline(VALUE).enabled(has_text)).clicked();
        });
        if post {
            if let Some(c) = &mut self.client {
                c.add_comment(
                    issue.id,
                    &NewComment { author: None, body: self.comment.trim().to_string() },
                );
                c.comments(issue.id);
            }
            self.comment.clear();
        }
    }

    pub fn frame(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if let Some(block) = self.stall_block {
            let _g = crate::stall::phase(block.0);
            std::thread::sleep(block.1);
        }
        crate::system::ime_before_frame(&ctx);
        crate::system::deliver_paste(&ctx);
        self.absorb_speech(false);
        self.own_server();
        self.poll_own();
        self.tick(&ctx);
        if !self.fonts_arrived {
            let settled = self.fonts_settled();
            let applied = std::mem::replace(&mut self.fonts_applying, settled);
            if !(applied && settled) {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    ui.painter().rect_filled(ui.max_rect(), 0.0, CHASSIS);
                });
                self.frames_held += 1;
                ctx.request_repaint();
                return;
            }
        }
        self.fonts_arrived = true;
        if self.frames_held > 0 {
            log::info!("agentbench fonts settled after {} frames, {} ms", self.frames_held, self.started.elapsed().as_millis());
            self.frames_held = 0;
        }
        let narrow = ctx.content_rect().width() < 720.0 || ctx.content_rect().height() < 480.0;
        self.narrow = narrow;
        let want = if narrow { agent_ui::key::TAP } else { 18.0 };
        if (ctx.global_style().spacing.interact_size.y - want).abs() > 0.1 {
            ctx.all_styles_mut(|st| st.spacing.interact_size.y = want);
        }

        // The root panels cover the whole screen, so they keep clear of the system's bars and the
        // keyboard themselves; dialogs already stay inside `content_rect`.
        let (above, below) = (
            ctx.content_rect().top() - ctx.viewport_rect().top(),
            ctx.viewport_rect().bottom() - ctx.content_rect().bottom(),
        );
        let (beside_left, beside_right) = (
            ctx.content_rect().left() - ctx.viewport_rect().left(),
            ctx.viewport_rect().right() - ctx.content_rect().right(),
        );
        if beside_left > 0.0 {
            egui::Panel::left("system-left")
                .exact_size(beside_left)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(CHASSIS))
                .show(ui, |_| {});
        }
        if beside_right > 0.0 {
            egui::Panel::right("system-right")
                .exact_size(beside_right)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(CHASSIS))
                .show(ui, |_| {});
        }
        if below > 0.0 {
            egui::Panel::bottom("system-bottom")
                .exact_size(below)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(CHASSIS))
                .show(ui, |_| {});
        }
        let header = egui::Panel::top("header")
            .frame(egui::Frame::NONE.fill(CHASSIS).inner_margin(Margin {
                left: 12,
                right: 12,
                top: header_top_margin(above),
                bottom: 6,
            }))
            .show(ui, |ui| {
                let _t = crate::probe::span(crate::probe::Part::Header);
                self.header(ui)
            });
        if self.header_bottoms[0] == 0.0 {
            self.header_bottoms[0] = header.response.rect.bottom();
        }
        self.header_bottoms[1] = header.response.rect.bottom();
        if let Some((ok, text)) = self.notice.clone() {
            let tone = if ok { Tone::Ok } else { Tone::Fault };
            if egui_bench::toast::toast(&ctx, "notice", &text, tone) {
                self.notice = None;
            }
        }
        self.compat_banner(ui);
        self.ask_nodes_for_badges();
        self.ask_memory();
        self.workspace_bar(ui);
        if narrow {
            self.drawer_panel(&ctx);
            self.quota_sheet_panel(&ctx);
            self.open_sheet(&ctx);
        } else {
            self.open_list = None;
            self.drawer = false;
            self.quota_sheet = false;
            egui::Panel::left("side")
                .exact_size(SIDE_W)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(CHASSIS).inner_margin(8))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    self.side(ui);
                });
        }
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let r = ui.max_rect();
            ui.painter().rect_filled(r, 0.0, CHASSIS);
            ui.painter().line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, ETCH));
            egui::Frame::NONE.inner_margin(Margin::same(10)).show(ui, |ui| match self.tab {
                Tab::Issues => self.issues(ui),
                Tab::Chat => self.chat(ui),
                Tab::Projects => self.projects_tab(ui),
                Tab::Nodes => self.nodes_tab(ui),
            });
        });
        self.modals(&ctx);
        self.escape_stops_agent(&ctx);
        // Entries scrolled out of sight are not drawn, so they do not touch their markdown; keep
        // it until the cache has grown well past what a screen needs.
        if self.markdown.len() > 400 {
            self.markdown.sweep();
        }
        if let Some((_, at)) = &self.offline {
            let retry = if self.remote { backoff(self.failures) } else { RETRY };
            ctx.request_repaint_after(
                retry.saturating_sub(at.elapsed()).min(Duration::from_secs(1))
                    + Duration::from_millis(50),
            );
        }
        if self.client.as_ref().is_some_and(|c| c.has_timed_request()) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if (self.tab == Tab::Chat || self.detail.is_some())
            && self
                .shown()
                .into_iter()
                .chain(self.detail_session())
                .any(|id| self.session_by_id(id).is_some_and(|s| s.status.busy()))
        {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        crate::system::copy_what_egui_copied(&ctx);
        self.frame_stats_line(&ctx);
        crate::system::ime_after_frame(&ctx);
        self.keep_drawing_while_the_keyboard_moves(&ctx);
    }
}

static HOLD_FONT_SCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static FAIL_FONT_LOAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn fail_font_load_for_test() {
    FAIL_FONT_LOAD.store(true, std::sync::atomic::Ordering::Relaxed);
}

static FAIL_FONT_SCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn fail_font_scan_for_test() {
    FAIL_FONT_SCAN.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn hold_font_scan_for_test() {
    HOLD_FONT_SCAN.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn release_font_scan_for_test() {
    HOLD_FONT_SCAN.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Scan the installed fonts off the UI thread; the window draws with egui's own until it is done.
fn scan_fonts(ctx: &egui::Context) -> Option<std::sync::mpsc::Receiver<Installed>> {
    if cfg!(any(target_arch = "wasm32", target_os = "android")) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    crate::spawn_blocking(move || {
        while HOLD_FONT_SCAN.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if FAIL_FONT_SCAN.load(std::sync::atomic::Ordering::Relaxed) {
            drop(tx);
            return;
        }
        let _ = tx.send(Installed::load());
        ctx.request_repaint();
    });
    Some(rx)
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.keep_clear_of_the_system(ctx, raw);
        self.watch_paste(ctx, raw);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if crate::stall::refresh_unread() {
            crate::stall::start_watcher();
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            crate::stall::set_refresh_millihertz(
                frame.winit_window().and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz()),
            );
        }
        crate::stall::set_status(self.requests_outstanding(), self.offline.is_some());
        let begin = crate::stall::frame_begin();
        let begin_probe = crate::probe::frame_begin();
        crate::probe::log_surface(ui.ctx());
        if self.gpu.is_none() {
            self.gpu = frame.wgpu_render_state().cloned();
        }
        self.frame(ui);
        crate::probe::frame_end(begin_probe);
        crate::stall::frame_end(begin);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.remove_string("egui");
        self.absorb_speech(true);
        self.store(storage);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = &mut self.speech_watch {
            w.saved(&self.speech);
        }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn on_exit(&mut self) {
        self.engine.stop_now();
    }
}

#[cfg(test)]
mod tests {
    use agent_ui::transcript::{tool_body, tool_summary};
    use super::*;

    #[test]
    fn the_header_top_margin_saturates_instead_of_overflowing() {
        for above in [0.0, 120.0, 127.0, 128.0, 300.0, 1.0e9, f32::INFINITY, f32::NAN, -5.0] {
            let m = header_top_margin(above);
            assert!((8..=i8::MAX).contains(&m), "{above} gave {m}");
        }
        assert_eq!(header_top_margin(0.0), 8);
        assert_eq!(header_top_margin(20.0), 28);
        assert_eq!(header_top_margin(300.0), i8::MAX);
    }

    fn issue(id: Id, title: &str, labels: &[&str], priority: i64) -> Issue {
        Issue {
            id,
            project_id: 1,
            title: title.into(),
            body: String::new(),
            state: IssueState::Todo,
            priority,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            goal: None,
            off_vision: false,
            depends_on: vec![],
            waiting_on: vec![],
            blocks: vec![],
            source: Default::default(),
            external_number: None,
            external_url: None,
            external_author: None,
            external_updated_at: None,
            trust: Default::default(),
            ready_by: None,
            held: None,
            model_level: None,
            created_at: 0,
            updated_at: id,
        }
    }

    #[test]
    fn the_process_filter_keeps_open_process_issues_and_sums_their_counts() {
        let a = issue(1, "DONE message not delivered (x3)", &["process"], 0);
        let b = issue(2, "GPU tests collide", &["process"], 0);
        let c = issue(3, "Fix login", &["bug"], 0);
        let mut done = issue(4, "Old (x9)", &["process"], 0);
        done.state = IssueState::Done;
        let kept: Vec<_> = [&a, &b, &c, &done].into_iter().filter(|i| filter_keeps(Filter::Process, i)).collect();
        assert_eq!(kept.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(kept.iter().map(|i| process_count(i)).sum::<u32>(), 4);
    }

    #[test]
    fn the_waiting_gpu_count_skips_done_issues() {
        let a = issue(1, "a", &["waiting-gpu"], 0);
        let b = issue(2, "b", &["bug"], 0);
        let mut c = issue(3, "c", &["Waiting-GPU"], 0);
        let mut d = issue(4, "d", &["waiting-gpu"], 0);
        d.state = IssueState::Done;
        c.state = IssueState::Todo;
        assert_eq!(crate::app::projects::waiting_gpu_count(&[a, b, c, d]), 2);
    }

    #[test]
    fn only_waiting_gpu_gets_a_chip_and_a_parking_label_does_not() {
        use crate::app::projects::{label_chips, LabelChip};
        let waiting = issue(1, "a", &["bug", "Waiting-GPU"], 0);
        assert_eq!(label_chips(&waiting), [LabelChip { text: "waiting gpu", hover: "waiting for the GPUs" }]);
        for parking in ["needs-gpu", "blocked", "parked", "bug"] {
            assert!(label_chips(&issue(2, "b", &[parking], 0)).is_empty(), "{parking}");
        }
        let mut done = issue(3, "c", &["waiting-gpu"], 0);
        done.state = IssueState::Done;
        assert!(label_chips(&done).is_empty());
    }

    #[test]
    fn the_projects_header_counts_waiting_gpu_issues() {
        use crate::app::projects::waiting_gpu_header;
        assert_eq!(waiting_gpu_header(0), None);
        assert_eq!(waiting_gpu_header(1).as_deref(), Some("1 waiting for the GPUs"));
        assert_eq!(waiting_gpu_header(3).as_deref(), Some("3 waiting for the GPUs"));
    }

    #[test]
    fn the_issue_search_matches_words_labels_and_ids() {
        let a = issue(7, "Fix the login loop", &["bug"], 1);
        assert!(issue_matches(&a, "", &[], "login fix", ""));
        assert!(issue_matches(&a, "", &[], "#7", ""));
        assert!(!issue_matches(&a, "", &[], "logout", ""));
        assert!(issue_matches(&a, "", &[], "", "bug"));
        assert!(!issue_matches(&a, "", &[], "", "ui"));
    }

    fn project(id: Id, name: &str, remote: Option<&str>) -> Project {
        Project {
            id,
            name: name.into(),
            path: format!("/git/{name}"),
            branch: None,
            remote: remote.map(Into::into),
            created_at: id,
            home: false,
            supervisor: false,
            folder: false,
            pinned: false,
            tags: vec![],
            automation: None,
            risky: vec![],
            deploy: None,
            tracker: Default::default(),
            post_mode: Default::default(),
            model_levels: Default::default(),
            top_model: String::new(),
            merge_mode: Default::default(),
            automerge: Default::default(),
            merge_method: Default::default(),
            judge_unset_goals: None,
            sign_commits: false,
            default_branch: None,
            ship_remote: None,
            open_pull_requests: Default::default(),
            paused: None,
            devices: Vec::new(),
        }
    }

    #[test]
    fn the_project_search_matches_name_path_and_remote() {
        let p = project(1, "waveshark", Some("git@github.com:v0l/waveshark.git"));
        assert!(project_matches(&p, ""));
        assert!(project_matches(&p, "WAVE"));
        assert!(project_matches(&p, "v0l shark"));
        assert!(project_matches(&p, "/git/"));
        assert!(!project_matches(&p, "gcad"));
    }

    #[test]
    fn projects_sort_by_name_open_issues_or_activity() {
        let (a, b, c) =
            (project(1, "alpha", None), project(2, "Bravo", None), project(3, "charlie", None));
        let mut busy = issue(10, "x", &[], 0);
        busy.project_id = 3;
        busy.updated_at = 500;
        let mut also = issue(11, "y", &[], 0);
        also.project_id = 3;
        let mut one = issue(12, "z", &[], 0);
        one.project_id = 2;
        one.updated_at = 900;
        let issues = [busy, also, one];
        let ids = |v: &[&Project]| v.iter().map(|p| p.id).collect::<Vec<_>>();
        let mut v = vec![&c, &b, &a];
        sort_projects(&mut v, &issues, &[], ProjectSort::Name);
        assert_eq!(ids(&v), [1, 2, 3]);
        sort_projects(&mut v, &issues, &[], ProjectSort::Open);
        assert_eq!(ids(&v), [3, 2, 1]);
        sort_projects(&mut v, &issues, &[], ProjectSort::Recent);
        assert_eq!(ids(&v), [2, 3, 1]);
    }

    #[test]
    fn pinned_projects_lead_every_sort_and_tags_are_searched() {
        let (a, mut b) = (project(1, "alpha", None), project(2, "bravo", None));
        b.pinned = true;
        b.tags = vec!["infra".into()];
        let mut v = vec![&a, &b];
        for by in ProjectSort::ALL {
            sort_projects(&mut v, &[], &[], by);
            assert_eq!(v[0].id, 2);
        }
        assert!(project_matches(&b, "infra"));
        assert!(!project_matches(&a, "infra"));
    }

    #[test]
    fn an_issue_search_finds_the_project_name() {
        let a = issue(7, "Fix the login loop", &[], 1);
        assert!(issue_matches(&a, "waveshark", &[], "waveshark", ""));
        assert!(!issue_matches(&a, "gcad", &[], "waveshark", ""));
    }

    #[test]
    fn issues_sort_by_priority_then_recency() {
        let (a, b, c) = (issue(1, "a", &[], 1), issue(2, "b", &[], 5), issue(3, "c", &[], 1));
        let mut v = vec![&a, &b, &c];
        sort_issues(&mut v, Sort::Priority);
        assert_eq!(v.iter().map(|i| i.id).collect::<Vec<_>>(), [2, 3, 1]);
        sort_issues(&mut v, Sort::Newest);
        assert_eq!(v.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 2, 1]);
    }

    #[test]
    fn a_checklist_is_drawn_as_a_list_with_its_progress() {
        let input = serde_json::json!({"items": [
            {"text": "read", "status": "done"},
            {"text": "write", "status": "in_progress"},
            {"text": "test"},
        ]});
        assert_eq!(tool_body("todo_write", &input).unwrap(), "[x] read\n[~] write\n[ ] test");
        assert_eq!(tool_summary("todo_write", &input), "1 of 3 done");
    }

    #[test]
    fn claudes_checklist_is_drawn_too() {
        let input = serde_json::json!({"todos": [
            {"content": "read", "status": "completed"},
            {"content": "write", "status": "pending"},
        ]});
        assert_eq!(tool_body("TodoWrite", &input).unwrap(), "[x] read\n[ ] write");
        assert_eq!(tool_summary("TodoWrite", &input), "1 of 2 done");
    }

    #[test]
    fn the_pinned_plan_is_the_newest_checklist() {
        let call = |id: i64, name: &str, input: serde_json::Value| Message {
            id,
            session_id: SessionId(Default::default()),
            rewound: None, reply: None, client_ids: Vec::new(),
            entry: Entry::Tool {
                call_id: format!("c{id}"),
                name: name.into(),
                input,
                output: None,
                error: false, live: None,
                media: Vec::new(),
            },
            created_at: 0,
        };
        let old = serde_json::json!({"items": [{"text": "old", "status": "done"}]});
        let new = serde_json::json!({"items": [{"text": "new", "status": "in_progress"}]});
        let msgs = vec![
            call(1, "todo_write", old),
            call(2, "bash", serde_json::json!({"command": "ls"})),
            call(3, "todo_write", new),
            call(4, "bash", serde_json::json!({"command": "ls"})),
        ];
        let plan = super::transcript::latest_plan(&msgs).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].1, "new");
        assert!(super::transcript::latest_plan(&msgs[1..2]).is_none());
    }

    #[test]
    fn only_a_phone_gets_the_short_status_tags() {
        use super::composer::status_form;
        assert_eq!(
            status_form(false, false),
            (false, false),
            "a wide window: everything, in words"
        );
        assert_eq!(status_form(true, false), (true, false), "a tile: less, still in words");
        assert_eq!(status_form(false, true), (true, true), "a phone: less, and short");
    }

    #[test]
    fn a_notification_link_names_its_chat() {
        let id = "ab0e0099-33d5-494c-bc8c-cbdc8ea44989";
        let got = chat_in_link(&format!("agentbench://open?session={id}&t=1"));
        assert_eq!(got.map(|i| i.to_string()).as_deref(), Some(id));
        assert!(chat_in_link("agentbench://pair?url=x&token=y").is_none());
        assert!(chat_in_link("agentbench://open?session=nope").is_none());
    }

    #[test]
    fn language_servers_are_listed_once_each_in_their_worst_state() {
        use super::composer::lsp_summary;
        let l = |name: &str, dir: &str, health, detail: &str| Lsp {
            name: name.into(),
            dir: dir.into(),
            health,
            detail: detail.into(),
        };
        let all = [
            l("rust", ".", LspHealth::Ready, ""),
            l("typescript", "web", LspHealth::Ready, ""),
            l("typescript", "docs", LspHealth::Indexing, ""),
            l("go", ".", LspHealth::Missing, "go install gopls"),
        ];
        let sum = lsp_summary(&all);
        let names: Vec<_> = sum.iter().map(|(n, h, _)| (n.as_str(), *h)).collect();
        assert_eq!(
            names,
            [
                ("rust", LspHealth::Ready),
                ("typescript", LspHealth::Indexing),
                ("go", LspHealth::Missing)
            ]
        );
        assert_eq!(sum[0].2, "lsp rust: ready");
        assert_eq!(sum[1].2, "lsp typescript in web: ready\nlsp typescript in docs: indexing");
        assert_eq!(sum[2].2, "lsp go: missing: go install gopls");
        assert!(lsp_summary(&[]).is_empty());
    }

    #[test]
    fn a_usage_stored_before_language_servers_still_reads() {
        let old = r#"{"input_tokens":1,"output_tokens":2,"cache_read_tokens":0,"cost_usd":0.0,"turns":1}"#;
        let u: agentbench_core::Usage = serde_json::from_str(old).unwrap();
        assert!(u.lsp.is_empty());
        let mut total = u.clone();
        total.add(&agentbench_core::Usage {
            lsp: vec![Lsp { name: "rust".into(), health: LspHealth::Ready, ..Lsp::default() }],
            ..Default::default()
        });
        assert_eq!(total.lsp.len(), 1);
        // a reading that says nothing about servers leaves the last one
        total.add(&agentbench_core::Usage { context: 5, ..Default::default() });
        assert_eq!(total.lsp.len(), 1);
        let back: agentbench_core::Usage =
            serde_json::from_str(&serde_json::to_string(&total).unwrap()).unwrap();
        assert_eq!(back.lsp[0].health, LspHealth::Ready);
    }

    #[test]
    fn status_counts_skip_empty_statuses_and_lead_with_attention() {
        let s = |status| Session {
            id: SessionId::default(),
            project_id: 1,
            worktree_id: 1,
            agent: "a".into(),
            title: String::new(),
            cwd: String::new(),
            model: None,
            effort: None,
            issue_id: None,
            status,
            agent_session: None,
            usage: Default::default(),
            created_at: 0,
            updated_at: 0,
            queued: Vec::new(),
            deferred: 0,
            queue_system: false,
            paused_until: None,
            released: false,
            stuck: false,
            verdict: None,
            no_plan_reads: None,
            parent: None,
            node: String::new(),
            node_lost: false,
            history_rev: 0,
            merging: None,
            stopped_by: None,
        };
        let all = [
            s(SessionStatus::Idle),
            s(SessionStatus::Running),
            s(SessionStatus::Running),
            s(SessionStatus::Waiting),
        ];
        assert_eq!(
            status_counts(&all),
            vec![
                (SessionStatus::Waiting, 1),
                (SessionStatus::Running, 2),
                (SessionStatus::Idle, 1)
            ]
        );
        assert!(status_counts(&[]).is_empty());
    }

    fn ids(n: usize) -> Vec<SessionId> {
        (0..n).map(|i| format!("00000000-0000-0000-0000-{:012}", i + 1).parse().unwrap()).collect()
    }

    #[test]
    fn a_chat_replaces_the_focused_tile() {
        let id = ids(6);
        let mut slots = [Some(id[0]), Some(id[1]), Some(id[2]), Some(id[3])];
        let at = place(&mut slots, 4, 1, id[4]);
        assert_eq!(at, 1);
        assert_eq!(slots, [Some(id[0]), Some(id[4]), Some(id[2]), Some(id[3])]);
    }

    #[test]
    fn a_chat_already_on_screen_only_takes_focus() {
        let id = ids(5);
        let mut slots = [Some(id[0]), Some(id[1]), Some(id[2]), Some(id[3])];
        let at = place(&mut slots, 4, 0, id[2]);
        assert_eq!(at, 2);
        assert_eq!(slots, [Some(id[0]), Some(id[1]), Some(id[2]), Some(id[3])]);
    }

    #[test]
    fn a_chat_in_a_hidden_tile_moves_instead_of_showing_twice() {
        let id = ids(5);
        let mut slots = [Some(id[0]), Some(id[1]), None, Some(id[3])];
        let at = place(&mut slots, 2, 0, id[3]);
        assert_eq!(at, 0);
        assert_eq!(slots, [Some(id[3]), Some(id[1]), None, None]);
    }

    fn row(id: Id, text: &str) -> Message {
        Message {
            id,
            session_id: SessionId::default(),
            rewound: None, reply: None, client_ids: Vec::new(),
            entry: Entry::Assistant { text: text.into() },
            created_at: 0,
        }
    }

    #[test]
    fn saving_drops_the_egui_memory_that_grew_without_bound() {
        use eframe::Storage;
        #[derive(Default)]
        struct Mem(HashMap<String, String>);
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
        let mut app = App::new(&egui::Context::default(), None, None);
        assert!(!eframe::App::persist_egui_memory(&app));
        let mut storage = Mem::default();
        storage.set_string("egui", "x".repeat(4_000_000));
        eframe::App::save(&mut app, &mut storage);
        assert!(storage.get_string("egui").is_none());
        assert!(storage.get_string("grid").is_some(), "the app's own settings are still saved");
    }

    #[test]
    fn a_refresh_that_changes_nothing_does_not_rebuild_the_transcript() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let sid = SessionId::default();
        let rows: Vec<Message> = (1..=5).map(|i| row(i, &format!("row {i}"))).collect();
        app.handle(Reply::Messages(sid, rows.clone()));
        assert_eq!(app.transcript_rebuilds(sid), 1);
        app.handle(Reply::Messages(sid, rows[2..].to_vec()));
        assert_eq!(app.transcript_rebuilds(sid), 1, "the same rows again change nothing");
        let mut edited = rows[4..].to_vec();
        edited[0] = row(5, "row 5 grew");
        app.handle(Reply::Messages(sid, edited));
        assert_eq!(app.transcript_rebuilds(sid), 2, "a row that changed is picked up");
        app.handle(Reply::Messages(sid, vec![row(6, "row 6")]));
        assert_eq!(app.transcript_rebuilds(sid), 3, "a new row is picked up");
        assert_eq!(app.transcript_len(sid), 6);
    }

    #[test]
    fn grids_know_their_size() {
        let sizes: Vec<usize> =
            [Grid::Single, Grid::Columns, Grid::Rows, Grid::Quad, Grid::Six, Grid::new(6, 6)]
                .iter()
                .map(|g| g.slots())
                .collect();
        assert_eq!(sizes, vec![1, 2, 2, 4, 6, 36]);
        for g in [Grid::Single, Grid::Six, Grid::new(4, 3), Grid::new(6, 6)] {
            assert_eq!(Grid::from_key(&g.key()), Some(g));
        }
        assert_eq!(Grid::from_key("7x1"), None);
        assert_eq!(Grid::from_key("0x2"), None);
        assert_eq!(Grid::new(9, 0).dims(), (6, 1));
    }

    #[test]
    fn speech_lands_in_the_draft_of_the_tile_that_asked() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let (a, b) = (
            "00000000-0000-0000-0000-000000000001".parse::<SessionId>().unwrap(),
            "00000000-0000-0000-0000-000000000002".parse::<SessionId>().unwrap(),
        );
        app.panes.entry(a).or_default().draft = "first".into();
        app.speaking_in = Some(Tile::Chat(b));
        app.add_speech(" hello there ", true);
        assert_eq!(app.draft_of(b), "hello there");
        assert_eq!(app.draft_of(a), "first");
        assert_eq!(app.refocus, Some(Tile::Chat(b)));
    }

    #[test]
    fn stopping_puts_the_queued_messages_back_in_the_draft() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let a = "00000000-0000-0000-0000-000000000001".parse::<SessionId>().unwrap();
        app.panes.entry(a).or_default().draft = "half typed".into();
        app.handle(Reply::Interrupted(a, vec!["first".into(), "second".into()], Vec::new()));
        assert_eq!(app.draft_of(a), "first\nsecond\nhalf typed");
        assert_eq!(app.refocus, Some(Tile::Chat(a)));
    }

    #[test]
    fn stopping_drops_the_sent_copy_of_a_queued_message_the_server_never_wrote() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let a = "00000000-0000-0000-0000-000000000001".parse::<SessionId>().unwrap();
        let id = app.outbox.queue(a, "that pve node is hot", Vec::new(), false, None, 1).client_id.unwrap();
        app.outbox.accepted(&id);
        assert_eq!(app.outbox.pending(a).count(), 1);
        app.handle(Reply::Interrupted(a, vec!["that pve node is hot".into()], vec![id]));
        assert_eq!(app.outbox.pending(a).count(), 0);
        assert_eq!(app.draft_of(a), "that pve node is hot");
    }

    #[test]
    fn a_job_tab_can_be_clicked() {
        let ctx = egui::Context::default();
        let rect = std::cell::Cell::new(egui::Rect::NOTHING);
        let clicked = std::cell::Cell::new(0);
        let frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                let r = widgets::tab_chip(ui, "job-2 running", OK, false);
                rect.set(r.rect);
                clicked.set(clicked.get() + r.clicked() as u32);
            })
            .textures_delta
            .clear();
        };
        frame(&ctx, vec![]);
        let at = rect.get().center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&ctx, vec![egui::Event::PointerMoved(at)]);
        frame(&ctx, vec![button(true)]);
        frame(&ctx, vec![button(false)]);
        assert_eq!(clicked.get(), 1);
    }

    #[test]
    fn terminal_keys_become_what_a_shell_expects() {
        use egui::{Event, Key, Modifiers};
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        assert_eq!(
            terminal_bytes(&[Event::Text("ls".into()), key(Key::Enter, Modifiers::NONE)]),
            "ls\r"
        );
        assert_eq!(terminal_bytes(&[Event::Paste("a\nb".into())]), "a\rb");
        assert_eq!(terminal_bytes(&[key(Key::ArrowUp, Modifiers::NONE)]), "\x1b[A");
        assert_eq!(terminal_bytes(&[key(Key::Escape, Modifiers::NONE)]), "\x1b");
        assert_eq!(terminal_bytes(&[key(Key::D, Modifiers::CTRL)]), "\x04");
        assert_eq!(terminal_bytes(&[Event::Copy]), "\x03");
    }

    #[test]
    fn job_text_loses_colour_codes_and_carriage_returns() {
        assert_eq!(
            strip_ansi("\x1b[32mready\x1b[0m in 3ms\r\nnext\rtick"),
            "ready in 3ms\nnext\ntick"
        );
        assert_eq!(strip_ansi("\x1b]0;title\x07plain"), "plain");
    }

    #[test]
    fn the_terminal_keeps_the_jobs_of_its_own_chat_only() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let a = "00000000-0000-0000-0000-000000000001".parse::<SessionId>().unwrap();
        let b = "00000000-0000-0000-0000-000000000002".parse::<SessionId>().unwrap();
        let job =
            agentbench_core::Job { handle: "job-1".into(), running: true, ..Default::default() };
        app.handle(Reply::Jobs(a, vec![job.clone()]));
        assert!(app.terminal.is_none());
        app.terminal = Some(TerminalView::new(a));
        app.handle(Reply::Jobs(b, vec![job.clone()]));
        assert!(app.terminal.as_ref().unwrap().jobs.is_empty());
        app.handle(Reply::Jobs(a, vec![job]));
        assert_eq!(app.terminal.as_ref().unwrap().jobs.len(), 1);
    }

    #[test]
    fn a_take_ending_on_quiet_sets_no_notice() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None, None);
        app.voice.fake_quiet_stop(3.0);
        app.tick(&ctx);
        assert!(app.notice.is_none(), "{:?}", app.notice);
    }

    #[test]
    fn a_voice_error_still_sets_a_notice() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None, None);
        app.voice.fake_failure("no microphone");
        app.tick(&ctx);
        assert_eq!(app.notice, Some((false, "no microphone".into())));
    }

    #[test]
    fn each_reading_of_a_take_replaces_the_one_before() {
        let mut app = App::new(&egui::Context::default(), None, None);
        let a = "00000000-0000-0000-0000-000000000001".parse::<SessionId>().unwrap();
        app.panes.entry(a).or_default().draft = "fix".into();
        app.speaking_in = Some(Tile::Chat(a));
        app.add_speech("the bug", false);
        assert_eq!(app.draft_of(a), "fix the bug");
        app.add_speech("the bug in the parser", false);
        assert_eq!(app.draft_of(a), "fix the bug in the parser");
        app.add_speech("the bug in the parser please", true);
        assert_eq!(app.draft_of(a), "fix the bug in the parser please");
        app.speaking_in = Some(Tile::Chat(a));
        app.add_speech("again", false);
        app.drop_speech();
        assert_eq!(app.draft_of(a), "fix the bug in the parser please");
    }

    #[test]
    fn token_counts_shorten() {
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_400), "12.4k");
        assert_eq!(tokens(3_200_000), "3.2M");
    }

    #[test]
    fn tool_summaries_pick_the_telling_field() {
        assert_eq!(tool_summary("bash", &serde_json::json!({"command": "ls -la\necho"})), "ls -la");
        assert_eq!(tool_summary("read", &serde_json::json!({"path": "/a/b.rs"})), "/a/b.rs");
        assert_eq!(tool_summary("x", &serde_json::Value::Null), "");
    }

    #[test]
    fn paths_shorten_to_their_last_two_parts() {
        assert_eq!(short_path("/home/k/git/snort"), "git/snort");
        assert_eq!(short_path("snort/"), "snort");
    }
}
