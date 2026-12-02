use crate::host::{Chunk, LocalHost, Place, PromptFiles, Ran, ToolHost};
use crate::{CancellationToken, async_trait};
use agent_core::limits::Limits;
use agent_core::shell::Shell;
use agentbench_core::nodes::{Frame, Span, Wire};
use agentbench_core::{Job, Lsp, SessionId};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const JOB_POLL: Duration = Duration::from_millis(200);

pub struct Way {
    pub tx: UnboundedSender<Frame>,
    pub rx: UnboundedReceiver<Frame>,
}

pub fn loopback() -> (Way, Way) {
    let (a_tx, b_rx) = unbounded_channel();
    let (b_tx, a_rx) = unbounded_channel();
    (Way { tx: a_tx, rx: a_rx }, Way { tx: b_tx, rx: b_rx })
}

pub fn strip_media(parts: &mut [Value]) -> (Vec<Span>, Vec<u8>) {
    let mut spans = Vec::new();
    let mut tail = Vec::new();
    for (i, part) in parts.iter_mut().enumerate() {
        let url = part["image_url"]["url"].as_str().map(str::to_string);
        if let Some(url) = url
            && url.starts_with("data:")
            && let Some(at) = url.find(";base64,")
            && let Ok(bytes) = STANDARD.decode(&url[at + 8..])
        {
            part["image_url"]["url"] = json!(&url[..at + 8]);
            spans.push(Span { part: i, len: bytes.len() });
            tail.extend_from_slice(&bytes);
            continue;
        }
        let data = part["input_audio"]["data"].as_str().map(str::to_string);
        if let Some(data) = data
            && let Ok(bytes) = STANDARD.decode(&data)
        {
            part["input_audio"]["data"] = json!("");
            spans.push(Span { part: i, len: bytes.len() });
            tail.extend_from_slice(&bytes);
        }
    }
    (spans, tail)
}

pub fn restore_media(parts: &mut [Value], spans: &[Span], tail: &[u8]) {
    let mut at = 0;
    for span in spans {
        let Some(bytes) = tail.get(at..at + span.len) else { return };
        at += span.len;
        let Some(part) = parts.get_mut(span.part) else { continue };
        let encoded = STANDARD.encode(bytes);
        if let Some(head) = part["image_url"]["url"].as_str().map(str::to_string) {
            part["image_url"]["url"] = json!(format!("{head}{encoded}"));
        } else {
            part["input_audio"]["data"] = json!(encoded);
        }
    }
}

fn samples_to_bytes(pcm: &[f32]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn samples_from_bytes(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

struct Answer {
    ok: bool,
    text: String,
    parts: Vec<Value>,
    tail: Vec<u8>,
}

impl Answer {
    fn result(self) -> Result<String, String> {
        if self.ok { Ok(self.text) } else { Err(self.text) }
    }
}

type Routes = Arc<Mutex<HashMap<u64, UnboundedSender<Frame>>>>;
type Cache = Arc<Mutex<HashMap<String, BTreeMap<String, Job>>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct RemoteHost {
    name: String,
    tx: UnboundedSender<Frame>,
    routes: Routes,
    jobs: Cache,
    next: AtomicU64,
}

impl RemoteHost {
    pub fn new(name: &str, way: Way) -> RemoteHost {
        let Way { tx, mut rx } = way;
        let routes: Routes = Arc::default();
        let jobs: Cache = Arc::default();
        let (route, cache) = (routes.clone(), jobs.clone());
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                match &frame.head {
                    Wire::JobEvent { session, handle, exit, running, command, seconds, dropped, text } => {
                        lock(&cache).entry(session.clone()).or_default().insert(
                            handle.clone(),
                            Job {
                                handle: handle.clone(),
                                command: command.clone(),
                                running: *running,
                                exit: *exit,
                                seconds: *seconds,
                                dropped: *dropped,
                                text: text.clone(),
                            },
                        );
                    }
                    Wire::Chunk { id, .. } | Wire::Pong { id } | Wire::Synced { id, .. } => {
                        if let Some(to) = lock(&route).get(id) {
                            let _ = to.send(frame);
                        }
                    }
                    Wire::Done { id, .. } => {
                        let id = *id;
                        if let Some(to) = lock(&route).remove(&id) {
                            let _ = to.send(frame);
                        }
                    }
                    _ => {}
                }
            }
            lock(&route).clear();
        });
        RemoteHost { name: name.to_string(), tx, routes, jobs, next: AtomicU64::new(1) }
    }

    pub async fn sync(&self, kind: &str, version: &str, bytes: Vec<u8>) -> Result<(), String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (to, mut from) = unbounded_channel();
        lock(&self.routes).insert(id, to);
        let head = Wire::Sync { id, kind: kind.to_string(), version: version.to_string() };
        if self.tx.send(Frame::with_tail(head, bytes)).is_err() {
            lock(&self.routes).remove(&id);
            return Err(format!("node {} lost", self.name));
        }
        let got = from.recv().await;
        lock(&self.routes).remove(&id);
        match got.map(|f| f.head) {
            Some(Wire::Synced { ok: true, .. }) => Ok(()),
            Some(Wire::Synced { reason, .. }) => Err(reason),
            _ => Err(format!("node {} lost", self.name)),
        }
    }

    pub async fn ping(&self) -> Result<Duration, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (to, mut from) = unbounded_channel();
        lock(&self.routes).insert(id, to);
        let at = std::time::Instant::now();
        self.tx.send(Frame::new(Wire::Ping { id })).map_err(|_| "node lost".to_string())?;
        let got = from.recv().await;
        lock(&self.routes).remove(&id);
        got.map(|_| at.elapsed()).ok_or_else(|| "node lost".into())
    }

    #[allow(clippy::too_many_arguments)]
    async fn call(
        &self,
        at: &Place,
        tool: &str,
        args: Value,
        tail: Vec<u8>,
        deadline: Duration,
        on_chunk: &(dyn Fn(&str, &[u8]) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<Answer, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (to, mut from) = unbounded_channel();
        lock(&self.routes).insert(id, to);
        let head = Wire::Call {
            id,
            session: at.session.to_string(),
            root: at.root.to_string_lossy().into_owned(),
            tool: tool.to_string(),
            args,
            env: at.env.clone(),
            deadline_ms: deadline.as_millis() as u64,
        };
        if self.tx.send(Frame::with_tail(head, tail)).is_err() {
            lock(&self.routes).remove(&id);
            return Err(format!("node {} lost", self.name));
        }
        let mut cancelled = false;
        loop {
            tokio::select! {
                got = from.recv() => {
                    let Some(frame) = got else { return Err(format!("node {} lost", self.name)) };
                    match frame.head {
                        Wire::Chunk { ref kind, .. } => on_chunk(kind, &frame.tail),
                        Wire::Done { ok, text, mut parts, spans, .. } => {
                            restore_media(&mut parts, &spans, &frame.tail);
                            return Ok(Answer { ok, text, parts, tail: frame.tail });
                        }
                        _ => {}
                    }
                }
                _ = stop.cancelled(), if !cancelled => {
                    cancelled = true;
                    let _ = self.tx.send(Frame::new(Wire::Cancel { id }));
                }
            }
        }
    }

    async fn plain(&self, at: &Place, tool: &str, args: Value) -> Result<Answer, String> {
        self.call(at, tool, args, Vec::new(), Duration::ZERO, &|_, _| {}, &CancellationToken::new()).await
    }

    async fn json<T: serde::de::DeserializeOwned + Default>(&self, at: &Place, tool: &str, args: Value) -> T {
        match self.plain(at, tool, args).await {
            Ok(a) if a.ok => serde_json::from_str(&a.text).unwrap_or_default(),
            _ => T::default(),
        }
    }
}

fn sink_of(out: &(dyn Fn(Chunk) + Send + Sync)) -> impl Fn(&str, &[u8]) + Send + Sync + '_ {
    move |kind: &str, bytes: &[u8]| match kind {
        "lsp" => {
            if let Ok(rows) = serde_json::from_slice::<Vec<Lsp>>(bytes) {
                out(Chunk::Status(rows));
            }
        }
        _ => out(Chunk::Out(String::from_utf8_lossy(bytes).into_owned())),
    }
}

fn ran_of(a: Answer) -> Result<Ran, String> {
    if a.ok { Ok(Ran { text: a.text, parts: a.parts }) } else { Err(a.text) }
}

fn chunk_sender(id: u64, tx: UnboundedSender<Frame>) -> impl Fn(Chunk) + Send + Sync {
    move |c: Chunk| {
        let frame = match c {
            Chunk::Out(s) => Frame::with_tail(Wire::Chunk { id, kind: "out".into() }, s.into_bytes()),
            Chunk::Status(rows) => Frame::with_tail(
                Wire::Chunk { id, kind: "lsp".into() },
                serde_json::to_vec(&rows).unwrap_or_default(),
            ),
        };
        let _ = tx.send(frame);
    }
}

#[async_trait]
impl ToolHost for RemoteHost {
    fn node(&self) -> Option<&str> {
        Some(&self.name)
    }

    async fn samples(&self, at: &Place, args: &Value) -> Result<(String, Vec<f32>), String> {
        let a = self.plain(at, "samples", args.clone()).await?;
        if !a.ok {
            return Err(a.text);
        }
        Ok((a.text, samples_from_bytes(&a.tail)))
    }

    async fn file(&self, at: &Place, tool: &str, args: &Value) -> Result<Ran, String> {
        let mut args = args.clone();
        let mut tail = Vec::new();
        if tool == "write_file"
            && let Some(content) = args["content"].as_str()
        {
            tail = content.as_bytes().to_vec();
            args["content"] = Value::Null;
            args["content_in_tail"] = json!(true);
        }
        let a = self.call(at, tool, args, tail, Duration::ZERO, &|_, _| {}, &CancellationToken::new()).await?;
        ran_of(a)
    }

    async fn bash(
        &self,
        at: &Place,
        command: &str,
        timeout: Duration,
        limits: Limits,
        shell: Shell,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let args = json!({
            "command": command,
            "timeout_ms": timeout.as_millis() as u64,
            "memory_mb": limits.memory_mb,
            "shell": shell.name(),
        });
        self.call(at, "bash", args, Vec::new(), timeout, &sink_of(out), stop).await?.result()
    }

    async fn job_start(&self, at: &Place, command: &str, limits: Limits, shell: Shell) -> Result<String, String> {
        let args = json!({"command": command, "memory_mb": limits.memory_mb, "shell": shell.name()});
        self.plain(at, "job_start", args).await?.result()
    }

    async fn job_output(
        &self,
        at: &Place,
        handle: Option<&str>,
        wait: Duration,
        until: Option<&str>,
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let args = json!({"handle": handle, "wait_ms": wait.as_millis() as u64, "until": until});
        self.call(at, "job_output", args, Vec::new(), Duration::ZERO, &|_, _| {}, stop).await?.result()
    }

    async fn job_kill(&self, at: &Place, handle: &str) -> Result<String, String> {
        self.plain(at, "job_kill", json!({"handle": handle})).await?.result()
    }

    async fn jobs(&self, session: SessionId) -> Vec<Job> {
        let cache = lock(&self.jobs);
        let mut rows: Vec<Job> =
            cache.get(&session.to_string()).map(|m| m.values().cloned().collect()).unwrap_or_default();
        rows.sort_by_key(|j| j.handle.strip_prefix("job-").and_then(|n| n.parse::<usize>().ok()).unwrap_or(usize::MAX));
        rows
    }

    async fn end(&self, session: SessionId) {
        lock(&self.jobs).remove(&session.to_string());
        let _ = self.plain(&Place::bare(session), "end", json!({})).await;
    }

    async fn code(
        &self,
        at: &Place,
        tool: &str,
        args: &Value,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let args = json!({"tool": tool, "args": args});
        self.call(at, "host_code", args, Vec::new(), Duration::ZERO, &sink_of(out), stop).await?.result()
    }

    async fn after_edit(
        &self,
        at: &Place,
        edited: &[PathBuf],
        broken: &mut std::collections::HashSet<PathBuf>,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Option<String> {
        let args = json!({"edited": edited, "broken": broken.iter().collect::<Vec<_>>()});
        let a = self.call(at, "host_after_edit", args, Vec::new(), Duration::ZERO, &sink_of(out), stop).await.ok()?;
        let back: Edited = serde_json::from_slice(&a.tail).ok()?;
        *broken = back.broken.into_iter().collect();
        back.text
    }

    async fn languages(&self, root: &Path) -> Vec<String> {
        let at = Place { session: SessionId(uuid::Uuid::nil()), root: root.to_path_buf(), env: Vec::new() };
        self.json(&at, "host_languages", json!({})).await
    }

    async fn status(&self, root: &Path) -> Vec<Lsp> {
        let at = Place { session: SessionId(uuid::Uuid::nil()), root: root.to_path_buf(), env: Vec::new() };
        self.json(&at, "host_status", json!({})).await
    }

    fn role(&self) -> String {
        "user".into()
    }

    async fn browser(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        let a = self.call(at, "host_browser", args.clone(), Vec::new(), Duration::ZERO, &|_, _| {}, stop).await?;
        ran_of(a)
    }

    async fn screenshot(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        let a = self.call(at, "host_screenshot", args.clone(), Vec::new(), Duration::ZERO, &|_, _| {}, stop).await?;
        ran_of(a)
    }

    async fn mcp(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        let a = self.call(at, "host_mcp", args.clone(), Vec::new(), Duration::ZERO, &|_, _| {}, stop).await?;
        ran_of(a)
    }

    async fn prompt_files(&self, root: &Path) -> PromptFiles {
        let at = Place { session: SessionId(uuid::Uuid::nil()), root: root.to_path_buf(), env: Vec::new() };
        let found: Remembered = self.json(&at, "host_prompt_files", json!({})).await;
        PromptFiles {
            instructions: found.instructions,
            skills: found
                .skills
                .into_iter()
                .map(|s| agent_core::skillset::Skill { name: s.name, description: s.description, dir: s.dir })
                .collect(),
            mcp: found.mcp,
        }
    }

    async fn git(&self, root: &Path, args: &[String]) -> Result<String, String> {
        self.git_raw(root, args, Vec::new(), false).await.map(|(text, _)| text)
    }
}

impl RemoteHost {
    pub async fn git_raw(&self, root: &Path, args: &[String], tail: Vec<u8>, raw: bool) -> Result<(String, Vec<u8>), String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (to, mut from) = unbounded_channel();
        lock(&self.routes).insert(id, to);
        let head = Wire::Git { id, root: root.to_string_lossy().into_owned(), args: args.to_vec(), raw };
        if self.tx.send(Frame::with_tail(head, tail)).is_err() {
            lock(&self.routes).remove(&id);
            return Err(format!("node {} lost", self.name));
        }
        loop {
            let Some(frame) = from.recv().await else { return Err(format!("node {} lost", self.name)) };
            if let Wire::Done { ok, text, .. } = frame.head {
                return if ok { Ok((text, frame.tail)) } else { Err(text) };
            }
        }
    }
}

pub fn node_home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

const GIT_ALLOWED: &[&str] = &[
    "status", "diff", "log", "rev-list", "rev-parse", "worktree", "branch", "bundle", "fetch", "clone", "add", "commit", "apply",
    "config", "remote", "merge-base", "check-ref-format", "symbolic-ref", "ls-files", "merge", "reset", "clean", "rm", "restore",
    "for-each-ref", "show-ref", "cat-file",
];

const GIT_OPTIONS_REFUSED: &[&str] = &[
    "--config", "--upload-pack", "--receive-pack", "--exec-path", "--git-dir", "--work-tree", "--exec", "--template", "--output", "--namespace",
];

pub fn git_refusal(home: &str, root: &str, args: &[String]) -> Option<String> {
    let sub = args.first()?.as_str();
    if sub == "@home" || sub == "@mtime" || sub == "@sweep" {
        return None;
    }
    if !GIT_ALLOWED.contains(&sub) {
        return Some(format!("git {sub} is not allowed on a node"));
    }
    if !root.is_empty() && !Path::new(root).starts_with(home) {
        return Some(format!("{root} is outside the node home"));
    }
    if Path::new(root).components().any(|c| c == std::path::Component::ParentDir) {
        return Some("a path with .. is not allowed".into());
    }
    for a in &args[1..] {
        let name = a.split('=').next().unwrap_or(a);
        if a == "-c" || a == "-u" || GIT_OPTIONS_REFUSED.contains(&name) {
            return Some(format!("{a} is not allowed on a node"));
        }
        if a.starts_with("ext::") || a.contains("::") && a.split("::").next().is_some_and(|p| !p.contains('/')) {
            return Some(format!("{a} is not an allowed remote"));
        }
        if Path::new(a).components().any(|c| c == std::path::Component::ParentDir) {
            return Some(format!("{a} has a .. component"));
        }
    }
    if sub == "config" {
        let key = args[1..].iter().find(|a| !a.starts_with('-'));
        if !key.is_some_and(|k| k == "user.name" || k == "user.email") {
            return Some("git config is only allowed for user.name and user.email".into());
        }
    }
    None
}

fn sweep_builds(home: &str, root: &str, args: &[String]) -> Result<(String, Vec<u8>), String> {
    if root.is_empty() || !Path::new(root).starts_with(home) || Path::new(root).components().any(|c| c == std::path::Component::ParentDir) {
        return Err(format!("{root} is not a build root inside the node home"));
    }
    let stale_ms: i64 = args.first().and_then(|s| s.parse().ok()).ok_or("the stale time is missing")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default();
    let freed = agent_core::builds::sweep_named(Path::new(root), Path::new("/proc"), now, stale_ms, &args[1..]);
    Ok((freed.iter().map(|(n, b)| format!("{n}\t{b}")).collect::<Vec<_>>().join("\n"), Vec::new()))
}

async fn serve_git(home: &str, root: &str, args: Vec<String>, tail: Vec<u8>, raw: bool) -> Result<(String, Vec<u8>), String> {
    if let Some(why) = git_refusal(home, root, &args) {
        return Err(why);
    }
    if args.first().map(String::as_str) == Some("@home") {
        return Ok((home.to_string(), Vec::new()));
    }
    if args.first().map(String::as_str) == Some("@sweep") {
        return sweep_builds(home, root, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("@mtime") {
        let newest = args[1..]
            .iter()
            .filter_map(|p| std::fs::metadata(Path::new(root).join(p)).and_then(|m| m.modified()).ok())
            .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .max()
            .unwrap_or(0);
        return Ok((newest.to_string(), Vec::new()));
    }
    let spool = if tail.is_empty() {
        None
    } else {
        let file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        std::fs::write(file.path(), &tail).map_err(|e| e.to_string())?;
        Some(file)
    };
    let spooled = spool.as_ref().map(|f| f.path().to_string_lossy().into_owned()).unwrap_or_default();
    let mut cmd = tokio::process::Command::new("git");
    if !root.is_empty() {
        cmd.arg("-C").arg(root);
    }
    cmd.args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"]);
    cmd.args(args.iter().map(|a| a.replace("@TAIL", &spooled)));
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GPG_TTY", "").env("GIT_ALLOW_PROTOCOL", "file:git:http:https:ssh").stdin(std::process::Stdio::null());
    let out = cmd.output().await.map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        if raw {
            Ok((String::new(), out.stdout))
        } else {
            Ok((String::from_utf8_lossy(&out.stdout).trim_end().to_string(), Vec::new()))
        }
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { format!("git {} failed", args.join(" ")) } else { err })
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Edited {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    broken: Vec<PathBuf>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct SkillRow {
    name: String,
    description: String,
    dir: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Remembered {
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    skills: Vec<SkillRow>,
    #[serde(default)]
    mcp: Option<String>,
}

pub struct Node {
    host: LocalHost,
    agents: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl Node {
    pub fn at_home(home: PathBuf) -> Node {
        Node { host: LocalHost::default(), agents: None, home: Some(home) }
    }
}

impl Default for Node {
    fn default() -> Self {
        Node { host: LocalHost::default(), agents: None, home: None }
    }
}

fn path_env(agents: &Path, mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let bin = agents.join("bin");
    if bin.is_dir() {
        let path = agent_core::mirror::path_with(&bin, std::env::var_os("PATH"));
        env.retain(|(k, _)| k != "PATH");
        env.push(("PATH".into(), path.to_string_lossy().into_owned()));
    }
    env
}

struct Served {
    ok: bool,
    text: String,
    parts: Vec<Value>,
    tail: Vec<u8>,
}

impl Served {
    fn of(r: Result<String, String>) -> Served {
        match r {
            Ok(text) => Served { ok: true, text, parts: Vec::new(), tail: Vec::new() },
            Err(text) => Served { ok: false, text, parts: Vec::new(), tail: Vec::new() },
        }
    }
}

fn limits_of(args: &Value) -> Limits {
    Limits { memory_mb: args["memory_mb"].as_u64() }
}

fn shell_of(args: &Value) -> Shell {
    args["shell"].as_str().and_then(Shell::parse).unwrap_or_else(Shell::current)
}

impl Node {
    pub fn with_host(host: LocalHost) -> Node {
        Node { host, agents: None, home: None }
    }

    pub fn mirrored(agents: PathBuf) -> Node {
        agent_core::mirror::use_skills(Some(agents.join("skills")));
        Node { host: LocalHost::default(), agents: Some(agents), home: None }
    }

    pub fn held(agents: &Path) -> std::collections::BTreeMap<String, String> {
        agent_core::mirror::KINDS
            .iter()
            .filter_map(|k| agent_core::mirror::held(&agents.join(k)).map(|v| (k.to_string(), v)))
            .collect()
    }

    pub fn jobs(&self) -> &agent_core::jobs::Jobs {
        &self.host.jobs
    }

    async fn mirror(&self, id: u64, kind: String, version: String, tail: Vec<u8>) -> Wire {
        let failed = |reason: String| Wire::Synced { id, kind: kind.clone(), version: version.clone(), ok: false, reason };
        let Some(agents) = self.agents.clone() else { return failed("this node keeps no mirror".into()) };
        if !agent_core::mirror::KINDS.contains(&kind.as_str()) {
            return failed(format!("{kind} is not a mirrored kind"));
        }
        let (to, v) = (agents.join(&kind), version.clone());
        match tokio::task::spawn_blocking(move || agent_core::mirror::unpack(&to, &v, &tail)).await {
            Ok(Ok(())) => Wire::Synced { id, kind, version, ok: true, reason: String::new() },
            Ok(Err(e)) => failed(e),
            Err(e) => failed(e.to_string()),
        }
    }

    pub async fn serve(self, mut way: Way) {
        let node = Arc::new(self);
        let running: Arc<Mutex<HashMap<u64, CancellationToken>>> = Arc::default();
        while let Some(frame) = way.rx.recv().await {
            match frame.head {
                Wire::Ping { id } => {
                    let _ = way.tx.send(Frame::new(Wire::Pong { id }));
                }
                Wire::Cancel { id } => {
                    if let Some(t) = lock(&running).get(&id) {
                        t.cancel();
                    }
                }
                Wire::Sync { id, kind, version } => {
                    let (node, tx, tail) = (node.clone(), way.tx.clone(), frame.tail);
                    tokio::spawn(async move {
                        let _ = tx.send(Frame::new(node.mirror(id, kind, version, tail).await));
                    });
                }
                Wire::Git { id, root, args, raw } => {
                    let tx = way.tx.clone();
                    let tail = frame.tail;
                    let home = node.home.clone().map(|h| h.to_string_lossy().into_owned()).unwrap_or_else(node_home);
                    tokio::spawn(async move {
                        let reply = match serve_git(&home, &root, args, tail, raw).await {
                            Ok((text, bytes)) => Frame::with_tail(Wire::Done { id, ok: true, text, parts: Vec::new(), spans: Vec::new() }, bytes),
                            Err(text) => Frame::new(Wire::Done { id, ok: false, text, parts: Vec::new(), spans: Vec::new() }),
                        };
                        let _ = tx.send(reply);
                    });
                }
                Wire::Call { id, session, root, tool, args, env, .. } => {
                    let stop = CancellationToken::new();
                    lock(&running).insert(id, stop.clone());
                    let (node, tx, running) = (node.clone(), way.tx.clone(), running.clone());
                    let tail = frame.tail;
                    tokio::spawn(async move {
                        let served = node.run(id, &session, &root, &tool, args, env, tail, &stop, &tx).await;
                        lock(&running).remove(&id);
                        let mut parts = served.parts;
                        let (spans, media) = strip_media(&mut parts);
                        let tail = if media.is_empty() { served.tail } else { media };
                        let head = Wire::Done { id, ok: served.ok, text: served.text, parts, spans };
                        let _ = tx.send(Frame::with_tail(head, tail));
                    });
                }
                _ => {}
            }
        }
        for t in lock(&running).values() {
            t.cancel();
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        id: u64,
        session: &str,
        root: &str,
        tool: &str,
        mut args: Value,
        env: Vec<(String, String)>,
        tail: Vec<u8>,
        stop: &CancellationToken,
        tx: &UnboundedSender<Frame>,
    ) -> Served {
        let Ok(sid) = session.parse::<SessionId>() else {
            return Served::of(Err(format!("bad session {session}")));
        };
        let env = match &self.agents {
            Some(agents) => path_env(agents, env),
            None => env,
        };
        let at = Place { session: sid, root: PathBuf::from(root), env };
        match tool {
            "bash" => {
                let sink = chunk_sender(id, tx.clone());
                let timeout = Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(120_000));
                let command = args["command"].as_str().unwrap_or_default().to_string();
                Served::of(
                    self.host.bash(&at, &command, timeout, limits_of(&args), shell_of(&args), &sink, stop).await,
                )
            }
            "job_start" => {
                let command = args["command"].as_str().unwrap_or_default().to_string();
                let started = self.host.job_start(&at, &command, limits_of(&args), shell_of(&args)).await;
                if let Ok(handle) = &started {
                    watch(self.host.clone(), sid, handle.clone(), tx.clone());
                }
                Served::of(started)
            }
            "job_output" => {
                let handle = args["handle"].as_str().map(str::to_string);
                let until = args["until"].as_str().map(str::to_string);
                let wait = Duration::from_millis(args["wait_ms"].as_u64().unwrap_or(0));
                Served::of(self.host.job_output(&at, handle.as_deref(), wait, until.as_deref(), stop).await)
            }
            "job_kill" => {
                let handle = args["handle"].as_str().unwrap_or_default().to_string();
                Served::of(self.host.job_kill(&at, &handle).await)
            }
            "end" => {
                self.host.jobs.kill_all(session).await;
                self.host.end(sid).await;
                Served::of(Ok(String::new()))
            }
            "host_code" => {
                let sink = chunk_sender(id, tx.clone());
                let name = args["tool"].as_str().unwrap_or_default().to_string();
                Served::of(self.host.code(&at, &name, &args["args"], &sink, stop).await)
            }
            "host_after_edit" => {
                let sink = chunk_sender(id, tx.clone());
                let edited: Vec<PathBuf> = serde_json::from_value(args["edited"].clone()).unwrap_or_default();
                let mut broken: std::collections::HashSet<PathBuf> =
                    serde_json::from_value::<Vec<PathBuf>>(args["broken"].clone()).unwrap_or_default().into_iter().collect();
                let text = self.host.after_edit(&at, &edited, &mut broken, &sink, stop).await;
                let back = Edited { text, broken: broken.into_iter().collect() };
                Served { ok: true, text: String::new(), parts: Vec::new(), tail: serde_json::to_vec(&back).unwrap_or_default() }
            }
            "host_languages" => {
                Served::of(Ok(json!(self.host.languages(&at.root).await).to_string()))
            }
            "host_status" => {
                Served::of(Ok(serde_json::to_string(&self.host.status(&at.root).await).unwrap_or_default()))
            }
            "host_browser" => match self.host.browser(&at, &args, stop).await {
                Ok(r) => Served { ok: true, text: r.text, parts: r.parts, tail: Vec::new() },
                Err(e) => Served::of(Err(e)),
            },
            "host_screenshot" => match self.host.screenshot(&at, &args, stop).await {
                Ok(r) => Served { ok: true, text: r.text, parts: r.parts, tail: Vec::new() },
                Err(e) => Served::of(Err(e)),
            },
            "host_mcp" => match self.host.mcp(&at, &args, stop).await {
                Ok(r) => Served { ok: true, text: r.text, parts: r.parts, tail: Vec::new() },
                Err(e) => Served::of(Err(e)),
            },
            "host_prompt_files" => {
                let f = self.host.prompt_files(&at.root).await;
                let found = Remembered {
                    instructions: f.instructions,
                    skills: f
                        .skills
                        .into_iter()
                        .map(|s| SkillRow { name: s.name, description: s.description, dir: s.dir })
                        .collect(),
                    mcp: f.mcp,
                };
                Served::of(Ok(serde_json::to_string(&found).unwrap_or_default()))
            }
            "samples" => match self.host.samples(&at, &args).await {
                Ok((shown, pcm)) => Served { ok: true, text: shown, parts: Vec::new(), tail: samples_to_bytes(&pcm) },
                Err(e) => Served::of(Err(e)),
            },
            _ => {
                if args["content_in_tail"].as_bool().unwrap_or(false) {
                    args["content"] = json!(String::from_utf8_lossy(&tail));
                }
                match self.host.file(&at, tool, &args).await {
                    Ok(ran) => Served { ok: true, text: ran.text, parts: ran.parts, tail: Vec::new() },
                    Err(e) => Served::of(Err(e)),
                }
            }
        }
    }
}

fn watch(host: LocalHost, session: SessionId, handle: String, tx: UnboundedSender<Frame>) {
    tokio::spawn(async move {
        let mut last: Option<(bool, usize, usize)> = None;
        loop {
            let jobs = host.jobs(session).await;
            let Some(j) = jobs.into_iter().find(|j| j.handle == handle) else { return };
            let seen = (j.running, j.text.len(), j.dropped);
            if last != Some(seen) {
                last = Some(seen);
                let event = Wire::JobEvent {
                    session: session.to_string(),
                    handle: j.handle.clone(),
                    exit: j.exit,
                    running: j.running,
                    command: j.command.clone(),
                    seconds: j.seconds,
                    dropped: j.dropped,
                    text: j.text.clone(),
                };
                if tx.send(Frame::new(event)).is_err() {
                    return;
                }
            }
            if !j.running {
                return;
            }
            tokio::time::sleep(JOB_POLL).await;
        }
    });
}
