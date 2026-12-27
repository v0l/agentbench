use crate::browser::Browsers;
use crate::code::Code;
use crate::native::{file_tool, mcp_settings, open_workspace, prompt_files_in};
use crate::{CancellationToken, async_trait, media};
use agent_core::jobs::{Jobs, Until};
use agent_core::limits::Limits;
use agent_core::mcp::Mcp;
use agent_core::shell::Shell;
use agent_core::skillset::Skill;
use agentbench_core::{Job, Lsp, SessionId};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Place {
    pub session: SessionId,
    pub root: PathBuf,
    pub env: Vec<(String, String)>,
}

impl Place {
    pub fn of(cx: &crate::Context, root: &Path) -> Place {
        Place { session: cx.session, root: root.to_path_buf(), env: cx.env() }
    }

    pub fn bare(session: SessionId) -> Place {
        Place { session, root: PathBuf::new(), env: Vec::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ran {
    pub text: String,
    pub parts: Vec<Value>,
}

impl Ran {
    pub fn of(text: String) -> Ran {
        Ran { text, parts: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Chunk {
    Out(String),
    Status(Vec<Lsp>),
}

#[derive(Clone, Debug, Default)]
pub struct PromptFiles {
    pub instructions: Option<String>,
    pub skills: Vec<Skill>,
    pub mcp: Option<String>,
}

pub type Router =
    Arc<dyn Fn(&Path) -> Result<Option<Arc<dyn ToolHost>>, String> + Send + Sync>;

#[async_trait]
pub trait ToolHost: Send + Sync {
    fn node(&self) -> Option<&str>;

    async fn samples(&self, at: &Place, args: &Value) -> Result<(String, Vec<f32>), String>;

    async fn file(&self, at: &Place, tool: &str, args: &Value) -> Result<Ran, String>;

    #[allow(clippy::too_many_arguments)]
    async fn bash(
        &self,
        at: &Place,
        command: &str,
        timeout: Duration,
        limits: Limits,
        shell: Shell,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String>;

    async fn job_start(
        &self,
        at: &Place,
        command: &str,
        limits: Limits,
        shell: Shell,
    ) -> Result<String, String>;

    async fn job_output(
        &self,
        at: &Place,
        handle: Option<&str>,
        wait: Duration,
        until: Option<&str>,
        stop: &CancellationToken,
    ) -> Result<String, String>;

    async fn job_kill(&self, at: &Place, handle: &str) -> Result<String, String>;
    async fn jobs(&self, session: SessionId) -> Vec<Job>;
    async fn end(&self, session: SessionId);

    async fn code(
        &self,
        at: &Place,
        tool: &str,
        args: &Value,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String>;

    async fn after_edit(
        &self,
        at: &Place,
        edited: &[PathBuf],
        broken: &mut HashSet<PathBuf>,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Option<String>;

    async fn languages(&self, root: &Path) -> Vec<String>;
    async fn status(&self, root: &Path) -> Vec<Lsp>;
    fn role(&self) -> String;

    async fn browser(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;
    async fn screenshot(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;
    async fn mcp(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String>;

    async fn prompt_files(&self, root: &Path) -> PromptFiles;
    async fn git(&self, root: &Path, args: &[String]) -> Result<String, String>;
}

#[derive(Clone)]
pub struct LocalHost {
    pub jobs: Jobs,
    pub code: Arc<Code>,
    pub browsers: Browsers,
    pub mcp: Arc<Mcp>,
}

impl Default for LocalHost {
    fn default() -> Self {
        LocalHost {
            jobs: Jobs::default(),
            code: Arc::new(Code::new(crate::code::unconfined(crate::code::Settings::default()))),
            browsers: Browsers::default(),
            mcp: Arc::new(Mcp::new(mcp_settings())),
        }
    }
}

pub fn usable_languages(code: &Code, root: &Path) -> Vec<String> {
    let mut names: Vec<String> = code
        .status(root)
        .into_iter()
        .filter(|l| {
            !matches!(
                l.health,
                agent_core::code::Health::Missing | agent_core::code::Health::Failed
            )
        })
        .map(|l| l.name)
        .collect();
    names.sort();
    names.dedup();
    names
}

impl LocalHost {
    fn report(&self, root: &Path, last: &mut Vec<Lsp>, out: &(dyn Fn(Chunk) + Send + Sync)) {
        let now = crate::code::status(&self.code, root);
        if now != *last && !now.is_empty() {
            out(Chunk::Status(now.clone()));
            *last = now;
        }
    }

    async fn watched<T>(
        &self,
        work: impl std::future::Future<Output = T>,
        root: &Path,
        out: &(dyn Fn(Chunk) + Send + Sync),
    ) -> T {
        let mut last = crate::code::status(&self.code, root);
        let mut work = std::pin::pin!(work);
        let mut tick = tokio::time::interval(Duration::from_millis(700));
        tick.tick().await;
        let done = loop {
            tokio::select! {
                done = &mut work => break done,
                _ = tick.tick() => self.report(root, &mut last, out),
            }
        };
        self.report(root, &mut last, out);
        done
    }
}

#[async_trait]
impl ToolHost for LocalHost {
    fn node(&self) -> Option<&str> {
        None
    }

    async fn samples(&self, at: &Place, args: &Value) -> Result<(String, Vec<f32>), String> {
        let ws = open_workspace(&at.root)?;
        let path = crate::files::text(args, &crate::files::PATH).ok_or("missing `path`")?.to_string();
        let path = crate::files::expand(&path, &at.env)?;
        let file = ws.resolve_for(&path, agent_core::grants::Access::Read)?;
        let shown = ws.shown(&file);
        let named = shown.clone();
        let pcm = tokio::task::spawn_blocking(move || media::samples(&file, &named))
            .await
            .map_err(|e| e.to_string())??;
        Ok((shown, pcm))
    }

    async fn file(&self, at: &Place, tool: &str, args: &Value) -> Result<Ran, String> {
        let ws = open_workspace(&at.root)?;
        let (tool, args, env) = (tool.to_string(), args.clone(), at.env.clone());
        tokio::task::spawn_blocking(move || {
            if tool == "read_file"
                && let Some(found) = media::read(&ws, &args, &env)
            {
                return found.map(|m| Ran { text: m.note, parts: m.parts });
            }
            file_tool(&tool, &args, &ws, &env).map(Ran::of)
        })
        .await
        .map_err(|e| e.to_string())?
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
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let work = crate::native::bash_stream(
            &at.root, command, timeout, limits, shell, at.session, &at.env, stop, Some(tx),
        );
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => {
                    while let Ok(bytes) = rx.try_recv() {
                        out(Chunk::Out(String::from_utf8_lossy(&bytes).into_owned()));
                    }
                    return done;
                }
                Some(bytes) = rx.recv() => out(Chunk::Out(String::from_utf8_lossy(&bytes).into_owned())),
            }
        }
    }

    async fn job_start(
        &self,
        at: &Place,
        command: &str,
        limits: Limits,
        shell: Shell,
    ) -> Result<String, String> {
        let confine = agent_core::spawn::Confine::Open { env: at.env.clone() };
        self.jobs.start_shell(&at.session.to_string(), &at.root, command, &confine, limits, shell)
    }

    async fn job_output(
        &self,
        at: &Place,
        handle: Option<&str>,
        wait: Duration,
        until: Option<&str>,
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let session = at.session.to_string();
        let Some(handle) = handle else { return Ok(self.jobs.list(&session)) };
        let until = match until {
            Some(u) => Some(Until::pattern(u)?),
            None => None,
        };
        self.jobs.output_until(&session, handle, wait, until.as_ref(), stop).await
    }

    async fn job_kill(&self, at: &Place, handle: &str) -> Result<String, String> {
        self.jobs.kill(&at.session.to_string(), handle).await
    }

    async fn jobs(&self, session: SessionId) -> Vec<Job> {
        let key = session.to_string();
        self.jobs
            .snapshot(&key)
            .into_iter()
            .map(|j| Job {
                handle: j.handle,
                running: j.running,
                exit: j.exit,
                seconds: j.seconds,
                dropped: j.dropped,
                text: j.text,
                command: j.command,
            })
            .collect()
    }

    async fn end(&self, session: SessionId) {
        self.browsers.close(&session.to_string());
    }

    async fn code(
        &self,
        at: &Place,
        tool: &str,
        args: &Value,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let ws = open_workspace(&at.root)?;
        let holder = format!("session {}", at.session);
        self.watched(self.code.run_as(&holder, tool, args, &ws, stop), &at.root, out).await
    }

    async fn after_edit(
        &self,
        at: &Place,
        edited: &[PathBuf],
        broken: &mut HashSet<PathBuf>,
        out: &(dyn Fn(Chunk) + Send + Sync),
        stop: &CancellationToken,
    ) -> Option<String> {
        let reports = self.watched(self.code.after_edit(edited, &at.root, stop), &at.root, out).await;
        crate::code::render(&reports, &at.root, broken)
    }

    async fn languages(&self, root: &Path) -> Vec<String> {
        usable_languages(&self.code, root)
    }

    async fn status(&self, root: &Path) -> Vec<Lsp> {
        crate::code::status(&self.code, root)
    }

    fn role(&self) -> String {
        self.code.role().to_string()
    }

    async fn browser(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        let ws = open_workspace(&at.root)?;
        self.browsers.act(&at.session.to_string(), &ws, args, &at.env, stop).await.map(Ran::of)
    }

    async fn screenshot(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        let ws = open_workspace(&at.root)?;
        crate::screenshot::take(&ws, args, &at.env, stop)
            .await
            .map(|m| Ran { text: m.note, parts: m.parts })
    }

    async fn mcp(&self, at: &Place, args: &Value, stop: &CancellationToken) -> Result<Ran, String> {
        self.mcp.run(args, &at.root, stop).await.map(|a| Ran {
            text: a.text,
            parts: a.images.iter().map(|i| media::inline_picture(&i.mime, &i.data)).collect(),
        })
    }

    async fn prompt_files(&self, root: &Path) -> PromptFiles {
        prompt_files_in(root, &self.mcp)
    }

    async fn git(&self, root: &Path, args: &[String]) -> Result<String, String> {
        let out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .await
            .map_err(|e| format!("git: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            Ok(text)
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(if err.trim().is_empty() { text } else { err.into_owned() })
        }
    }
}
