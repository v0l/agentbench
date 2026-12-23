use agent_core::spawn::kill_tree;
use crate::{Agent, Decoder, Event, Io, Turn, async_trait, brief, resolve, with_files};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const STDERR_KEPT: usize = 4000;

pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub env: Vec<(String, String)>,
}

#[async_trait]
pub trait Cli: Send + Sync {
    fn name(&self) -> &str;
    fn label(&self) -> &str;
    fn program(&self) -> &Path;
    fn resumable(&self) -> bool;
    fn launch(&self, turn: &Turn, brief: &str) -> Launch;
    async fn models(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn decoder(&self) -> Box<dyn Decoder>;
}

#[async_trait]
impl<T: Cli> Agent for T {
    fn name(&self) -> &str {
        Cli::name(self)
    }

    fn label(&self) -> &str {
        Cli::label(self)
    }

    fn available(&self) -> bool {
        resolve(self.program()).is_some()
    }

    fn about(&self) -> String {
        self.program().display().to_string()
    }

    fn resumable(&self) -> bool {
        Cli::resumable(self)
    }

    async fn models(&self) -> Result<Vec<String>, String> {
        Cli::models(self).await
    }

    async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
        let prompt = with_files(turn.prompt, turn.files);
        let told = Turn {
            prompt: &prompt,
            files: &[],
            cwd: turn.cwd,
            model: turn.model,
            effort: turn.effort,
            resume: turn.resume,
            history: turn.history,
            context: turn.context,
        };
        let launch = self.launch(&told, &brief(turn.context));
        run_process(self, launch, turn, io).await
    }
}

async fn run_process<T: Cli + ?Sized>(
    cli: &T,
    launch: Launch,
    turn: &Turn<'_>,
    io: &dyn Io,
) -> Result<(), String> {
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.args)
        .current_dir(turn.cwd)
        .envs(turn.context.env())
        .envs(launch.env.iter().cloned());
    #[cfg(unix)]
    cmd.process_group(0);
    let capped = agent_core::cap::effective_mb(None).filter(|_| resolve(&launch.program).is_some() && agent_core::jobs::scope::available());
    if let Some(mb) = capped {
        let slice = agent_core::cap::slice_for(&turn.context.session.to_string());
        cmd = agent_core::jobs::scope::wrap_in(cmd, mb, slice.as_deref());
    }
    cmd.stdin(if launch.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let oom_before = capped.and_then(|_| agent_core::slicemem::oom_kills_now());
    let unit = agent_core::kill_reason::unit_of(&cmd);
    let mut child =
        cmd.spawn().map_err(|e| format!("could not start {}: {e}", launch.program.display()))?;
    if let (Some(text), Some(mut stdin)) = (launch.stdin, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(text.as_bytes()).await;
        });
    }
    let stderr = child.stderr.take().map(|err| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err.take(64 * 1024).read_to_end(&mut buf).await;
            let text = String::from_utf8_lossy(&buf).trim().to_string();
            let start = text.len().saturating_sub(STDERR_KEPT);
            text[text.floor_char_boundary(start)..].to_string()
        })
    });
    let mut lines = BufReader::new(child.stdout.take().expect("stdout piped")).lines();
    let mut decoder = cli.decoder();
    let mut errored = false;
    loop {
        let line = tokio::select! {
            _ = io.stop().cancelled() => {
                kill_tree(&mut child).await;
                return Err("stopped".into());
            }
            line = lines.next_line() => line,
        };
        let Ok(Some(line)) = line else { break };
        for event in decoder.line(&line) {
            errored |= matches!(event, Event::Error(_));
            io.emit(event);
        }
    }
    let exit = tokio::select! {
        _ = io.stop().cancelled() => {
            kill_tree(&mut child).await;
            return Err("stopped".into());
        }
        exit = child.wait() => exit.ok(),
    };
    let stderr = match stderr {
        Some(t) => t.await.unwrap_or_default(),
        None => String::new(),
    };
    if exit.is_some_and(|s| s.success()) || errored {
        return if errored { Err(String::new()) } else { Ok(()) };
    }
    let code = exit.map(|s| format!(" (exit {})", agent_core::kill_reason::exit_code(&s))).unwrap_or_default();
    let mut detail = if stderr.is_empty() { "no output".to_string() } else { stderr };
    if let Some(status) = exit {
        let job = agent_core::kill_reason::Job { unit: unit.as_deref(), cap_mb: capped, oom_before, watched_mb: None };
        if let Some(why) = agent_core::kill_reason::note(&status, job).await {
            tracing::warn!(agent = cli.name(), %why, "agent process killed");
            detail = format!("{detail}\n[{why}]");
        }
    }
    Err(format!("{} failed{code}: {detail}", cli.name()))
}
