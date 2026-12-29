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
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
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

type Orphans = Arc<Mutex<HashMap<u64, Orphan>>>;

#[derive(Clone, Debug, Default)]
pub struct Orphan {
    pub session: String,
    pub tool: String,
    pub text: String,
    pub reattached: bool,
    pub done: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recovered {
    pub session: String,
    pub tool: String,
    pub ok: bool,
    pub text: String,
}

pub struct RemoteHost {
    name: String,
    tx: Arc<Mutex<UnboundedSender<Frame>>>,
    routes: Routes,
    jobs: Cache,
    orphans: Orphans,
    pending: Arc<Mutex<HashMap<u64, (String, String)>>>,
    next: AtomicU64,
}

impl RemoteHost {
    pub fn new(name: &str, way: Way) -> RemoteHost {
        let (dead, _) = unbounded_channel();
        let host = RemoteHost {
            name: name.to_string(),
            tx: Arc::new(Mutex::new(dead)),
            routes: Arc::default(),
            jobs: Arc::default(),
            orphans: Arc::default(),
            pending: Arc::default(),
            next: AtomicU64::new(1),
        };
        host.attach(way);
        host
    }

    fn send(&self, frame: Frame) -> Result<(), ()> {
        lock(&self.tx).send(frame).map_err(|_| ())
    }

    pub fn attach(&self, way: Way) {
        let Way { tx, mut rx } = way;
        *lock(&self.tx) = tx;
        let (route, cache, orphans, out) = (self.routes.clone(), self.jobs.clone(), self.orphans.clone(), self.tx.clone());
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                match &frame.head {
                    Wire::Inventory { calls, jobs, .. } => {
                        let mut cached = lock(&cache);
                        for (session, rows) in cached.iter_mut() {
                            for (handle, job) in rows.iter_mut() {
                                let held = jobs.iter().any(|j| &j.session == session && &j.handle == handle);
                                if job.running && !held {
                                    job.running = false;
                                    job.text.push_str("\n[node lost: the node killed this command after its hold ran out]");
                                }
                            }
                        }
                        drop(cached);
                        let mut o = lock(&orphans);
                        let ids: Vec<u64> = o.iter().filter(|(_, x)| x.done.is_none() && !x.reattached).map(|(i, _)| *i).collect();
                        for id in ids {
                            let Some(x) = o.get_mut(&id) else { continue };
                            if calls.iter().any(|c| c.id == id) {
                                x.reattached = true;
                                let _ = lock(&out).send(Frame::new(Wire::Reattach { id, seen: 0 }));
                            } else {
                                x.text.push_str("\nnode lost: the node no longer has this call");
                                x.done = Some(false);
                            }
                        }
                    }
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
                    Wire::Chunk { id, kind } => {
                        if let Some(to) = lock(&route).get(id) {
                            let _ = to.send(frame);
                        } else if kind == "out"
                            && let Some(o) = lock(&orphans).get_mut(id)
                        {
                            o.text.push_str(&String::from_utf8_lossy(&frame.tail));
                        }
                    }
                    Wire::Pong { id } | Wire::Synced { id, .. } => {
                        if let Some(to) = lock(&route).get(id) {
                            let _ = to.send(frame);
                        }
                    }
                    Wire::Done { id, ok, text, .. } => {
                        let (id, ok) = (*id, *ok);
                        if let Some(to) = lock(&route).remove(&id) {
                            let _ = to.send(frame);
                        } else if let Some(o) = lock(&orphans).get_mut(&id) {
                            o.text = text.clone();
                            o.done = Some(ok);
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    pub fn drop_link(&self) {
        let (dead, _) = unbounded_channel();
        *lock(&self.tx) = dead;
        self.link_down();
    }

    pub fn link_down(&self) {
        let pending: Vec<(u64, (String, String))> = lock(&self.pending).iter().map(|(i, p)| (*i, p.clone())).collect();
        {
            let routes = lock(&self.routes);
            let mut orphans = lock(&self.orphans);
            for (id, (session, tool)) in pending {
                if routes.contains_key(&id) {
                    orphans.insert(id, Orphan { session, tool, ..Orphan::default() });
                }
            }
        }
        lock(&self.routes).clear();
    }

    pub fn unreattached(&self) -> Vec<u64> {
        lock(&self.orphans).iter().filter(|(_, o)| o.done.is_none() && !o.reattached).map(|(id, _)| *id).collect()
    }

    pub fn orphan_sessions(&self) -> Vec<String> {
        let mut all: Vec<String> = lock(&self.orphans).values().map(|o| o.session.clone()).collect();
        all.sort();
        all.dedup();
        all
    }

    pub fn reattach(&self, id: u64) -> bool {
        if let Some(o) = lock(&self.orphans).get_mut(&id) {
            o.reattached = true;
        }
        self.send(Frame::new(Wire::Reattach { id, seen: 0 })).is_ok()
    }

    pub fn forget(&self, ids: &[u64]) {
        let mut o = lock(&self.orphans);
        for id in ids {
            o.remove(id);
        }
    }

    pub fn waiting_on(&self, session: &str) -> bool {
        lock(&self.orphans).values().any(|o| o.session == session && o.done.is_none())
    }

    pub fn take_recovered_for(&self, session: &str) -> Vec<Recovered> {
        let mut o = lock(&self.orphans);
        let done: Vec<u64> = o.iter().filter(|(_, x)| x.done.is_some() && x.session == session).map(|(id, _)| *id).collect();
        done.into_iter()
            .filter_map(|id| o.remove(&id))
            .map(|x| Recovered { session: x.session, tool: x.tool, ok: x.done.unwrap_or(false), text: x.text })
            .collect()
    }

    pub fn take_recovered(&self) -> Vec<Recovered> {
        let mut o = lock(&self.orphans);
        let done: Vec<u64> = o.iter().filter(|(_, x)| x.done.is_some()).map(|(id, _)| *id).collect();
        done.into_iter()
            .filter_map(|id| o.remove(&id))
            .map(|x| Recovered { session: x.session, tool: x.tool, ok: x.done.unwrap_or(false), text: x.text })
            .collect()
    }

    pub async fn sync(&self, kind: &str, version: &str, bytes: Vec<u8>) -> Result<(), String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (to, mut from) = unbounded_channel();
        lock(&self.routes).insert(id, to);
        let head = Wire::Sync { id, kind: kind.to_string(), version: version.to_string() };
        if self.send(Frame::with_tail(head, bytes)).is_err() {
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
        self.send(Frame::new(Wire::Ping { id })).map_err(|_| "node lost".to_string())?;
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
        if tracked(tool) {
            lock(&self.pending).insert(id, (at.session.to_string(), tool.to_string()));
        }
        let head = Wire::Call {
            id,
            session: at.session.to_string(),
            root: at.root.to_string_lossy().into_owned(),
            tool: tool.to_string(),
            args,
            env: node_env(&at.env, &at.root),
            deadline_ms: deadline.as_millis() as u64,
        };
        if self.send(Frame::with_tail(head, tail)).is_err() {
            lock(&self.routes).remove(&id);
            lock(&self.pending).remove(&id);
            return Err(format!("node {} lost", self.name));
        }
        let outcome = self.wait_for(id, &mut from, on_chunk, stop).await;
        lock(&self.pending).remove(&id);
        outcome
    }

    async fn wait_for(
        &self,
        id: u64,
        from: &mut UnboundedReceiver<Frame>,
        on_chunk: &(dyn Fn(&str, &[u8]) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<Answer, String> {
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
                    let _ = self.send(Frame::new(Wire::Cancel { id }));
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

type Identity = Vec<(String, String)>;

#[derive(Default)]
pub struct IdentityByRoot(Mutex<HashMap<PathBuf, Identity>>);

impl IdentityByRoot {
    pub fn get(&self, root: &Path, read: impl FnOnce(&Path) -> Identity) -> Identity {
        if let Some(found) = self.0.lock().unwrap().get(root) {
            return found.clone();
        }
        let read_once = read(root);
        self.0.lock().unwrap().entry(root.to_path_buf()).or_insert(read_once).clone()
    }
}

static IDENTITY_FOR_LIFE_OF_PROCESS: std::sync::OnceLock<IdentityByRoot> = std::sync::OnceLock::new();

pub fn git_identity_env(dir: &Path) -> Identity {
    IDENTITY_FOR_LIFE_OF_PROCESS.get_or_init(IdentityByRoot::default).get(dir, read_git_identity)
}

pub fn read_git_identity(dir: &Path) -> Identity {
    let read = |key: &str| {
        let mut cmd = std::process::Command::new("git");
        if dir.is_dir() {
            cmd.arg("-C").arg(dir);
        }
        let out = cmd.args(["config", key]).output().ok()?;
        let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !value.is_empty()).then_some(value)
    };
    let mut env = Vec::new();
    if let Some(name) = read("user.name") {
        env.push(("GIT_AUTHOR_NAME".to_string(), name.clone()));
        env.push(("GIT_COMMITTER_NAME".to_string(), name));
    }
    if let Some(email) = read("user.email") {
        env.push(("GIT_AUTHOR_EMAIL".to_string(), email.clone()));
        env.push(("GIT_COMMITTER_EMAIL".to_string(), email));
    }
    env
}

fn node_env(env: &[(String, String)], root: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = env.to_vec();
    let identity = git_identity_env(root);
    out.retain(|(k, _)| !identity.iter().any(|(i, _)| i == k));
    out.extend(identity);
    if !out.iter().any(|(k, _)| k == "GIT_CONFIG_COUNT") {
        out.extend(crate::unsigned_git_env());
    }
    out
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

fn chunk_sender(id: u64, hub: Arc<Hub>) -> impl Fn(Chunk) + Send + Sync {
    move |c: Chunk| {
        let frame = match c {
            Chunk::Out(s) => Frame::with_tail(Wire::Chunk { id, kind: "out".into() }, s.into_bytes()),
            Chunk::Status(rows) => Frame::with_tail(
                Wire::Chunk { id, kind: "lsp".into() },
                serde_json::to_vec(&rows).unwrap_or_default(),
            ),
        };
        hub.emit(id, frame);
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
        if !a.ok && a.text == format!("{tool} is not a file tool") {
            return Err(format!(
                "node {} runs an older build that cannot do {tool}, update it with `agentbench nodes update`",
                self.name
            ));
        }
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
        if self.send(Frame::with_tail(head, tail)).is_err() {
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
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default()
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
    if sub == "@home" || sub == "@mtime" || sub == "@sweep" || sub == "@dep" {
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

fn trees_under(home: &Path) -> Vec<agentbench_core::nodes::TreeRow> {
    let mut rows = Vec::new();
    let Ok(projects) = std::fs::read_dir(home.join("git")) else { return rows };
    for project in projects.flatten() {
        let base = project.path();
        let mut dirs = vec![base.clone()];
        if let Ok(inner) = std::fs::read_dir(home.join("git").join(".worktrees").join(project.file_name())) {
            dirs.extend(inner.flatten().map(|e| e.path()));
        }
        for dir in dirs.into_iter().filter(|d| d.join(".git").exists()) {
            let out = std::process::Command::new("git").arg("-C").arg(&dir).args(["rev-parse", "HEAD"]).output();
            if let Some(o) = out.ok().filter(|o| o.status.success()) {
                rows.push(agentbench_core::nodes::TreeRow {
                    path: dir.to_string_lossy().into_owned(),
                    head: String::from_utf8_lossy(&o.stdout).trim().to_string(),
                });
            }
        }
    }
    rows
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
    if args.first().map(String::as_str) == Some("@dep") {
        let said = crate::node_deps::serve(Path::new(home), &args[1..], spool.as_ref().map(|f| f.path())).await?;
        return Ok((said, Vec::new()));
    }
    let removed = match args.as_slice() {
        [a, b, .., dir] if a == "worktree" && b == "remove" => std::fs::canonicalize(Path::new(root).join(dir)).ok(),
        _ => None,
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
        if let Some(dir) = removed {
            agent_core::leftovers::stop_in_dir(&dir);
        }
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

const BUFFER: usize = 256 * 1024;
const KEPT_DONE: usize = 32;
const HOLD_DEFAULT: Duration = Duration::from_secs(agentbench_core::RESTART_DRAIN_DEFAULT);

struct Kept {
    session: String,
    tool: String,
    size: usize,
    held: bool,
    chunks: Vec<Frame>,
    done: Option<Frame>,
}

#[derive(Default)]
struct Hub {
    out: Mutex<Option<UnboundedSender<Frame>>>,
    kept: Mutex<BTreeMap<u64, Kept>>,
}

fn tracked(tool: &str) -> bool {
    matches!(tool, "bash" | "job_start" | "job_output")
}

impl Hub {
    fn attach(&self, tx: UnboundedSender<Frame>) {
        *lock(&self.out) = Some(tx);
    }

    fn detach(&self) {
        *lock(&self.out) = None;
        for k in lock(&self.kept).values_mut() {
            k.held = true;
        }
    }

    fn live(&self, frame: Frame) {
        if let Some(tx) = lock(&self.out).as_ref() {
            let _ = tx.send(frame);
        }
    }

    fn begin(&self, id: u64, session: &str, tool: &str) {
        if tracked(tool) {
            lock(&self.kept).insert(id, Kept { session: session.to_string(), tool: tool.to_string(), size: 0, held: lock(&self.out).is_none(), chunks: Vec::new(), done: None });
        }
    }

    fn emit(&self, id: u64, frame: Frame) {
        let mut kept = lock(&self.kept);
        let Some(k) = kept.get_mut(&id) else {
            drop(kept);
            self.live(frame);
            return;
        };
        match &frame.head {
            Wire::Chunk { .. } => {
                k.size += frame.tail.len();
                k.chunks.push(frame.clone());
                while k.size > BUFFER && k.chunks.len() > 1 {
                    let dropped = k.chunks.remove(0);
                    k.size -= dropped.tail.len();
                }
            }
            Wire::Done { .. } => k.done = Some(frame.clone()),
            _ => {}
        }
        let held = k.held;
        let finished = k.done.is_some();
        if !held {
            self.live(frame);
            if finished {
                kept.remove(&id);
            }
        }
        let old: Vec<u64> = kept.iter().filter(|(_, k)| k.done.is_some()).map(|(i, _)| *i).collect();
        for gone in old.iter().take(old.len().saturating_sub(KEPT_DONE)) {
            kept.remove(gone);
        }
    }

    fn replay(&self, id: u64) {
        let mut kept = lock(&self.kept);
        let Some(k) = kept.get_mut(&id) else { return };
        k.held = false;
        let frames: Vec<Frame> = k.chunks.iter().cloned().chain(k.done.clone()).collect();
        let finished = k.done.is_some();
        for f in frames {
            self.live(f);
        }
        if finished {
            kept.remove(&id);
        }
    }

    fn rows(&self) -> Vec<agentbench_core::nodes::CallRow> {
        lock(&self.kept)
            .iter()
            .map(|(id, k)| agentbench_core::nodes::CallRow { id: *id, session: k.session.clone(), tool: k.tool.clone(), running: k.done.is_none() })
            .collect()
    }

    fn clear(&self) {
        lock(&self.kept).clear();
    }
}

pub struct Node {
    host: LocalHost,
    agents: Option<PathBuf>,
    home: Option<PathBuf>,
    tree_home: Option<PathBuf>,
    hub: Arc<Hub>,
    running: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    epoch: AtomicU64,
    listening: std::sync::OnceLock<()>,
    proxied: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Frame>>>,
    proxy_ids: AtomicU64,
    hold: Mutex<Duration>,
}

impl Node {
    fn build(host: LocalHost, agents: Option<PathBuf>, home: Option<PathBuf>) -> Node {
        Node {
            host,
            agents,
            tree_home: home.clone(),
            home,
            hub: Arc::default(),
            running: Arc::default(),
            epoch: AtomicU64::new(0),
            listening: Default::default(),
            proxied: Mutex::default(),
            proxy_ids: AtomicU64::new(1),
            hold: Mutex::new(HOLD_DEFAULT),
        }
    }

    pub fn at_home(home: PathBuf) -> Node {
        Node::build(LocalHost::default(), None, Some(home))
    }

    pub fn listing(mut self, home: PathBuf) -> Node {
        self.tree_home = Some(home);
        self
    }

    pub async fn forward_proxy(&self, session: String, name: String, args: Vec<String>, cwd: String, stdin: Vec<u8>) -> crate::proxy::Reply {
        let id = self.proxy_ids.fetch_add(1, Ordering::SeqCst);
        let cwd_path = PathBuf::from(&cwd);
        let root = self.tree_home.clone().unwrap_or_default();
        if let Some(why) = crate::proxy::node_path_refusal(&name, &args, &cwd_path, &root) {
            return crate::proxy::Reply { exit: 126, err: why, out: Vec::new() };
        }
        if lock(&self.hub.out).is_none() {
            return crate::proxy::Reply { exit: 125, err: "the link to the primary is down, so the proxy cannot run this command".into(), out: Vec::new() };
        }
        let (to, from) = tokio::sync::oneshot::channel();
        lock(&self.proxied).insert(id, to);
        self.hub.live(Frame::with_tail(Wire::Proxy { id, session, name, args, cwd }, stdin));
        match from.await {
            Ok(f) => match f.head {
                Wire::ProxyDone { exit, err, .. } => crate::proxy::Reply { exit, err, out: f.tail },
                _ => crate::proxy::Reply { exit: 125, err: "bad proxy reply".into(), out: Vec::new() },
            },
            Err(_) => crate::proxy::Reply { exit: 125, err: "the proxy call was dropped".into(), out: Vec::new() },
        }
    }

    pub fn hold(&self) -> Duration {
        *lock(&self.hold)
    }

    pub fn set_hold(&self, limit: Duration) {
        *lock(&self.hold) = limit;
    }
}

impl Default for Node {
    fn default() -> Self {
        Node::build(LocalHost::default(), None, None)
    }
}

fn path_env_from(agents: &Path, me: Option<PathBuf>, mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let bin = agents.join("bin");
    env.push((crate::proxy::ENV_SOCK.into(), crate::proxy::socket_for(agents).to_string_lossy().into_owned()));
    if let Some(me) = me {
        let text = me.to_string_lossy();
        let cleaned = agent_core::program::clean_exe(&text);
        let clean = PathBuf::from(cleaned);
        if clean.is_file() {
            env.push((crate::proxy::ENV_BIN.into(), clean.to_string_lossy().into_owned()));
        }
    }
    if bin.is_dir() {
        let path = agent_core::mirror::path_with(&bin, std::env::var_os("PATH"));
        env.retain(|(k, _)| k != "PATH");
        env.push(("PATH".into(), path.to_string_lossy().into_owned()));
    }
    env
}

fn path_env(agents: &Path, env: Vec<(String, String)>) -> Vec<(String, String)> {
    path_env_from(agents, Some(agent_core::program::running()), env)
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
        Node::build(host, None, None)
    }

    pub fn mirrored(agents: PathBuf) -> Node {
        agent_core::mirror::use_skills(Some(agents.join("skills")));
        Node::build(LocalHost::default(), Some(agents), None)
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

    pub async fn serve(self, way: Way) {
        let node = Arc::new(self);
        node.link(way).await;
        node.cancel_all().await;
    }

    pub async fn cancel_all(&self) {
        for t in lock(&self.running).values() {
            t.cancel();
        }
        for owner in self.host.jobs.owners() {
            self.host.jobs.kill_all(&owner).await;
        }
        self.hub.clear();
    }

    pub fn kept(&self) -> usize {
        let running: usize = self.host.jobs.owners().iter().map(|o| self.host.jobs.snapshot(o).iter().filter(|j| j.running).count()).sum();
        lock(&self.hub.kept).len() + running
    }

    fn held_root(root: &str) -> bool {
        root.is_empty() || Path::new(root).is_dir()
    }

    fn inventory(&self) -> Wire {
        let mut jobs = Vec::new();
        for owner in self.host.jobs.owners() {
            for j in self.host.jobs.snapshot(&owner) {
                jobs.push(agentbench_core::nodes::JobRow { session: owner.clone(), handle: j.handle, running: j.running });
            }
        }
        let worktrees = self.tree_home.as_ref().map(|h| trees_under(h)).unwrap_or_default();
        Wire::Inventory { calls: self.hub.rows(), jobs, worktrees }
    }

    fn resend_jobs(&self) {
        for owner in self.host.jobs.owners() {
            for j in self.host.jobs.snapshot(&owner) {
                self.hub.live(Frame::new(Wire::JobEvent {
                    session: owner.clone(),
                    handle: j.handle,
                    exit: j.exit,
                    running: j.running,
                    command: j.command,
                    seconds: j.seconds,
                    dropped: j.dropped,
                    text: j.text,
                }));
            }
        }
    }

    pub async fn link(self: &Arc<Self>, mut way: Way) {
        let node = self.clone();
        let epoch = node.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        node.hub.attach(way.tx.clone());
        if let Some(agents) = node.agents.clone()
            && crate::proxy::supported()
        {
            node.listening.get_or_init(|| {
                let (path, me) = (crate::proxy::socket_for(&agents), node.clone());
                tokio::spawn(async move {
                    if let Err(e) = crate::proxy::listen(path, me).await {
                        eprintln!("proxy socket: {e}");
                    }
                });
            });
        }
        node.hub.live(Frame::new(node.inventory()));
        node.resend_jobs();
        let running = node.running.clone();
        while let Some(frame) = way.rx.recv().await {
            match frame.head {
                Wire::Ping { id } => {
                    node.hub.live(Frame::new(Wire::Pong { id }));
                }
                Wire::Cancel { id } => {
                    if let Some(t) = lock(&running).get(&id) {
                        t.cancel();
                    }
                }
                Wire::Reattach { id, .. } => node.hub.replay(id),
                Wire::ProxyDone { id, .. } => {
                    if let Some(to) = lock(&node.proxied).remove(&id) {
                        let _ = to.send(frame);
                    }
                }
                Wire::Sync { id, kind, version } => {
                    let (node, tail) = (node.clone(), frame.tail);
                    tokio::spawn(async move {
                        let reply = node.mirror(id, kind, version, tail).await;
                        node.hub.live(Frame::new(reply));
                    });
                }
                Wire::Git { id, root, args, raw } => {
                    let tail = frame.tail;
                    let home = node.home.clone().map(|h| h.to_string_lossy().into_owned()).unwrap_or_else(node_home);
                    let hub = node.hub.clone();
                    tokio::spawn(async move {
                        let reply = match serve_git(&home, &root, args, tail, raw).await {
                            Ok((text, bytes)) => Frame::with_tail(Wire::Done { id, ok: true, text, parts: Vec::new(), spans: Vec::new() }, bytes),
                            Err(text) => Frame::new(Wire::Done { id, ok: false, text, parts: Vec::new(), spans: Vec::new() }),
                        };
                        hub.live(reply);
                    });
                }
                Wire::Live { sessions } => {
                    if let Some(home) = node.tree_home.clone() {
                        let keep: std::collections::HashSet<String> = sessions.into_iter().collect();
                        tokio::task::spawn_blocking(move || crate::node_area::sweep(&home, &keep, crate::node_area::GRACE));
                    }
                }
                Wire::Call { id, session, root, tool, args, env, .. } => {
                    if !Node::held_root(&root) {
                        let text = format!("this node does not hold {root}");
                        node.hub.live(Frame::new(Wire::Done { id, ok: false, text, parts: Vec::new(), spans: Vec::new() }));
                        continue;
                    }
                    let stop = CancellationToken::new();
                    lock(&running).insert(id, stop.clone());
                    node.hub.begin(id, &session, &tool);
                    let (node, running) = (node.clone(), running.clone());
                    let tail = frame.tail;
                    tokio::spawn(async move {
                        let served = node.run(id, &session, &root, &tool, args, env, tail, &stop, &node.hub).await;
                        lock(&running).remove(&id);
                        let mut parts = served.parts;
                        let (spans, media) = strip_media(&mut parts);
                        let tail = if media.is_empty() { served.tail } else { media };
                        let head = Wire::Done { id, ok: served.ok, text: served.text, parts, spans };
                        node.hub.emit(id, Frame::with_tail(head, tail));
                    });
                }
                _ => {}
            }
        }
        if node.epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        node.hub.detach();
        lock(&node.proxied).clear();
        let limit = *lock(&node.hold);
        let later = node.clone();
        tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            if later.epoch.load(Ordering::SeqCst) == epoch {
                later.cancel_all().await;
            }
        });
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
        tx: &Arc<Hub>,
    ) -> Served {
        let Ok(sid) = session.parse::<SessionId>() else {
            return Served::of(Err(format!("bad session {session}")));
        };
        let mut env = env;
        crate::set_own_bin(&mut env);
        let env = match &self.agents {
            Some(agents) => path_env(agents, env),
            None => env,
        };
        let env = match &self.tree_home {
            Some(home) => crate::node_deps::env(home, crate::node_area::prepare(home, session, crate::node_area::shared_targets_here(), env)),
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
                let gone = session.to_string();
                let _ = tokio::task::spawn_blocking(move || agent_core::leftovers::stop_session(&gone)).await;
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

fn watch(host: LocalHost, session: SessionId, handle: String, hub: Arc<Hub>) {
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
                hub.live(Frame::new(event));
            }
            if !j.running {
                return;
            }
            tokio::time::sleep(JOB_POLL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_replaces_the_primarys_binary_path_with_its_own() {
        let mut env = vec![("AGENTBENCH_BIN".to_string(), "/primary/only/agentbench".to_string())];
        crate::set_own_bin(&mut env);
        assert_eq!(env, vec![("AGENTBENCH_BIN".to_string(), agent_core::program::running().to_string_lossy().into_owned())]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_node_removing_a_worktree_stops_the_agent_processes_working_in_it() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("r");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&main).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).status().unwrap().success());
        std::fs::create_dir(&main).unwrap();
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["worktree", "add", "-q", "-b", "served", "../wt"]);
        let mut inside = std::process::Command::new("sleep").arg("600").current_dir(d.path().join("wt")).env("AGENTBENCH_SESSION", "gone").spawn().unwrap();
        let tree = d.path().join("wt").to_string_lossy().into_owned();
        let args = vec!["worktree".into(), "remove".into(), tree];
        let said = serve_git(&d.path().to_string_lossy(), &main.to_string_lossy(), args, Vec::new(), false).await;
        let stopped = agent_core::testing::polls().into_iter().any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            inside.try_wait().unwrap().is_some()
        });
        let _ = (inside.kill(), inside.wait());
        said.unwrap();
        assert!(stopped, "the server started in the removed worktree is stopped");
    }

    #[test]
    fn the_proxy_binary_in_a_node_env_is_never_a_deleted_path() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("agentbench-server");
        std::fs::write(&real, "#!/bin/sh\n").unwrap();
        let gone = d.path().join("agentbench-server (deleted)");
        let agents = d.path().join("agents");
        let env = path_env_from(&agents, Some(gone), Vec::new());
        let (_, bin) = env.iter().find(|(k, _)| k == crate::proxy::ENV_BIN).expect("the proxy binary is set");
        assert_eq!(bin, &real.to_string_lossy().to_string());
        assert!(!bin.ends_with(" (deleted)"), "{bin}");
    }
}
