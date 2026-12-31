use super::limits::Limits;
use super::shell::Shell;
use super::spawn::{self, Confine, Scratch};
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub type Owner = String;

const KEPT: usize = 256 * 1024;
const RUNNING_MAX: usize = 8;
pub const TAIL: usize = 32 * 1024;

pub enum Until {
    Exit,
    Pattern(regex::Regex),
}

impl Until {
    pub fn pattern(text: &str) -> Result<Until, String> {
        if text.trim().eq_ignore_ascii_case("exit") {
            return Ok(Until::Exit);
        }
        regex::Regex::new(text).map(Until::Pattern).map_err(|e| format!("bad `until` regex: {e}"))
    }
}

fn tail_of(text: &str) -> (String, Option<String>) {
    if text.len() <= TAIL {
        return (text.to_string(), None);
    }
    let mut from = text.len() - TAIL;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    if let Some(nl) = text[from..].find('\n') {
        from += nl + 1;
    }
    let lines = text.lines().count();
    let shown = text[from..].lines().count();
    (
        text[from..].to_string(),
        Some(format!("[{lines} lines of new output, showing the last {shown}]\n")),
    )
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    dropped: usize,
    read: usize,
    exit: Option<Option<i32>>,
    killed: Option<String>,
    stopped: bool,
}

struct Job {
    command: String,
    started: Instant,
    pid: Option<u32>,
    out: Arc<Mutex<Output>>,
    woke: Arc<Notify>,
    _scratch: Option<Arc<Scratch>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub handle: String,
    pub command: String,
    pub running: bool,
    pub exit: Option<i32>,
    pub seconds: u64,
    pub dropped: usize,
    pub text: String,
}

#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<HashMap<(Owner, String), Job>>>);

pub mod scope {
    use tokio::process::Command;

    #[cfg(target_os = "linux")]
    pub fn available() -> bool {
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *OK.get_or_init(|| {
            std::process::Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "-p", "MemoryMax=64M", "--", "true"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn available() -> bool {
        false
    }

    static TRACKING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static NEXT_UNIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static UNITS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    pub struct TrackedUnits;

    pub fn tracked_units() -> TrackedUnits {
        TRACKING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        TrackedUnits
    }

    pub fn fresh_unit() -> String {
        let n = NEXT_UNIT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let name = format!("abtest-p{}-n{n}", std::process::id());
        UNITS.lock().unwrap_or_else(|e| e.into_inner()).push(name.clone());
        name
    }

    impl Drop for TrackedUnits {
        fn drop(&mut self) {
            if TRACKING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) != 1 {
                return;
            }
            let names = std::mem::take(&mut *UNITS.lock().unwrap_or_else(|e| e.into_inner()));
            for name in names {
                let _ = std::process::Command::new("systemctl")
                    .args(["--user", "reset-failed", &format!("{name}.scope")])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }

    fn job_unit() -> String {
        let n = NEXT_UNIT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        format!("ab-p{}-{at}-n{n}", std::process::id())
    }

    pub fn wrap(cmd: Command, mb: u64) -> Command {
        wrap_in(cmd, Some(mb), None)
    }

    const RETRY_DELAYS: &str = "0.01 0.02 0.04 0.08 0.16 0.32";
    pub const SYSTEMCTL_ENV: &str = "AGENTBENCH_SYSTEMCTL";

    const START_SLICE: &str = "\"$p\" --user --scope --quiet --slice=\"$s\" \"$@\" 3>&2 2>\"$e\"; rc=$?; \
         if [ $rc -eq 0 ]; then rm -f \"$e\"; exit 0; fi; \
         if [ $rc -gt 128 ]; then rm -f \"$e\"; kill -$((rc-128)) $$; fi; \
         if ! grep -q -e \"stop' job queued\" -e \"was already loaded\" \"$e\"; then cat \"$e\" >&2; rm -f \"$e\"; exit $rc; fi; ";

    const WAIT_FOR_STOP: &str = "c=${AGENTBENCH_SYSTEMCTL:-systemctl}; \
         n=$(\"$c\" --user show -p TimeoutStopUSec --value \"$s\" 2>/dev/null | awk '{ t=0; for (i=1;i<=NF;i++) { v=$i+0; u=$i; sub(/^[0-9.]+/,\"\",u); \
         if (u==\"us\") t+=v/1000000; else if (u==\"ms\") t+=v/1000; else if (u==\"s\") t+=v; else if (u==\"min\") t+=v*60; else if (u==\"h\") t+=v*3600 } print int(t*4) }'); \
         n=${n:-0}; \
         while [ \"$n\" -gt 0 ] && [ \"$(\"$c\" --user is-active \"$s\" 2>/dev/null)\" = deactivating ]; do sleep 0.25; n=$((n-1)); done; ";

    fn retry_script() -> String {
        format!(
            "p=$1; s=$2; shift 2; e=$(mktemp) || exit 1; \
             for d in {RETRY_DELAYS}; do {START_SLICE} sleep $d; done; \
             {WAIT_FOR_STOP}{START_SLICE} rm -f \"$e\"; \
             echo \"agentbench: ran without a memory scope: the slice $s was stopping\" >&2; \
             exec 3>&2 \"$p\" --user --scope --quiet \"$@\""
        )
    }

    pub fn wrap_in(cmd: Command, mb: Option<u64>, slice: Option<&str>) -> Command {
        wrap_program("systemd-run", cmd, mb, slice)
    }

    const NO_EXPAND: &str = "--expand-environment=no";

    fn takes_no_expand(program: &str) -> bool {
        static KNOWN: std::sync::Mutex<Vec<(String, bool)>> = std::sync::Mutex::new(Vec::new());
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, takes)) = known.iter().find(|(p, _)| p == program) {
            return *takes;
        }
        let probe = std::process::Command::new(program)
            .args([NO_EXPAND, "--version"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match probe {
            Ok(status) => {
                known.push((program.to_string(), status.success()));
                status.success()
            }
            Err(_) => false,
        }
    }

    pub(super) fn wrap_program(program: &str, cmd: Command, mb: Option<u64>, slice: Option<&str>) -> Command {
        let inner = cmd.as_std();
        let mut wrapped = match slice {
            Some(slice) => {
                let mut w = Command::new("sh");
                w.args(["-c", &retry_script(), "sh", program, slice]);
                w
            }
            None => {
                let mut w = Command::new(program);
                w.args(["--user", "--scope", "--quiet"]);
                w
            }
        };
        let unit = if TRACKING.load(std::sync::atomic::Ordering::SeqCst) > 0 { fresh_unit() } else { job_unit() };
        wrapped.arg(format!("{}{unit}", crate::kill_reason::UNIT_ARG));
        if takes_no_expand(program) {
            wrapped.arg(NO_EXPAND);
        }
        if let Some(mb) = mb {
            wrapped.arg("-p").arg(format!("MemoryMax={mb}M")).args(["-p", "MemorySwapMax=0"]);
        }
        wrapped.args(["-p", "CPUWeight=30", "-p", "IOWeight=30", "--"]);
        if slice.is_some() {
            wrapped.args(["sh", "-c", "exec 2>&3 3>&-; exec \"$@\"", "sh"]);
        }
        wrapped.arg(inner.get_program()).args(inner.get_args());
        for (k, v) in inner.get_envs() {
            match v {
                Some(v) => wrapped.env(k, v),
                None => wrapped.env_remove(k),
            };
        }
        if let Some(dir) = inner.get_current_dir() {
            wrapped.current_dir(dir);
        }
        wrapped.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        wrapped.process_group(0);
        wrapped
    }
}

pub const KERNEL_KILL_PREFIX: &str = "killed by the kernel";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn exit_code(s: Option<ExitStatus>) -> Option<i32> {
    s.map(|s| crate::kill_reason::exit_code(&s))
}

impl Jobs {
    pub fn start(
        &self,
        session: &str,
        cwd: &Path,
        command: &str,
        confine: &Confine,
    ) -> Result<String, String> {
        self.start_limited(session, cwd, command, confine, Limits::default())
    }

    pub fn start_limited(
        &self,
        session: &str,
        cwd: &Path,
        command: &str,
        confine: &Confine,
        limits: Limits,
    ) -> Result<String, String> {
        self.start_shell(session, cwd, command, confine, limits, Shell::current())
    }

    pub fn start_shell(
        &self,
        session: &str,
        cwd: &Path,
        command: &str,
        confine: &Confine,
        limits: Limits,
        shell: Shell,
    ) -> Result<String, String> {
        self.start_with(session, cwd, command, confine, limits, scope::available(), shell)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with(
        &self,
        session: &str,
        cwd: &Path,
        command: &str,
        confine: &Confine,
        limits: Limits,
        use_scope: bool,
        shell: Shell,
    ) -> Result<String, String> {
        if command.trim().is_empty() {
            return Err("`command` is empty".into());
        }
        let running = lock(&self.0)
            .iter()
            .filter(|((s, _), j)| s == session && lock(&j.out).exit.is_none())
            .count();
        if running >= RUNNING_MAX {
            return Err(format!(
                "{running} background commands are already running; bash_kill some"
            ));
        }
        let spawn::Prepared { command: mut cmd, scratch, input } =
            spawn::prepare_with(shell, command, cwd, confine)?;
        cmd.stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut cmd = if use_scope { scope::wrap_in(cmd, limits.memory_mb, crate::cap::slice_for(session).as_deref()) } else { cmd };
        let oom_before = if use_scope { crate::slicemem::oom_kills_now() } else { None };
        let unit = crate::kill_reason::unit_of(&cmd);
        let mut child = cmd.spawn().map_err(|e| format!("bash: {e}"))?;
        spawn::track(&child, if cfg!(windows) { limits.memory_mb } else { None });
        spawn::feed(&mut child, input);
        let out = Arc::new(Mutex::new(Output::default()));
        let woke = Arc::new(Notify::new());
        let mut readers = Vec::new();
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
            child.stderr.take().map(|p| Box::new(p) as _),
        ]
        .into_iter()
        .flatten()
        {
            let (out, woke) = (out.clone(), woke.clone());
            readers.push(tokio::spawn(async move {
                let mut pipe = pipe;
                let mut buf = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut o = lock(&out);
                    o.bytes.extend_from_slice(&buf[..n]);
                    if o.bytes.len() > KEPT {
                        let over = o.bytes.len() - KEPT;
                        o.bytes.drain(..over);
                        o.dropped += over;
                    }
                    drop(o);
                    woke.notify_waiters();
                }
            }));
        }
        let pid = child.id();
        let handle = {
            let jobs = lock(&self.0);
            let n = jobs.keys().filter(|(s, _)| s == session).count() + 1;
            format!("job-{n}")
        };
        let (watch_out, watch_woke) = (out.clone(), woke.clone());
        tokio::spawn(async move {
            let mut over = None;
            let status = tokio::select! {
                s = child.wait() => s.ok(),
                used = limits.exceeded(pid) => {
                    over = Some(used);
                    if let Some(pid) = pid {
                        spawn::kill_now(pid);
                    }
                    child.wait().await.ok()
                }
            };
            if let Some(pid) = pid
                && status.as_ref().and_then(crate::kill_reason::signal_of).is_some()
            {
                spawn::kill_now(pid);
            }
            spawn::untrack(pid);
            for r in readers {
                let _ = tokio::time::timeout(Duration::from_secs(2), r).await;
            }
            let stopped = lock(&watch_out).stopped;
            let note = match status {
                Some(s) if !stopped => {
                    let job = crate::kill_reason::Job { unit: unit.as_deref(), cap_mb: limits.memory_mb, oom_before, watched_mb: over };
                    crate::kill_reason::note(&s, job).await
                }
                _ => None,
            };
            if note.is_some() {
                tracing::warn!(command = %unit.as_deref().unwrap_or("unscoped"), why = note.as_deref(), "background job killed");
                lock(&watch_out).killed = note;
            }
            lock(&watch_out).exit = Some(exit_code(status));
            watch_woke.notify_waiters();
        });
        lock(&self.0).insert(
            (session.to_string(), handle.clone()),
            Job {
                command: command.to_string(),
                started: Instant::now(),
                pid,
                out,
                woke,
                _scratch: scratch.map(Arc::new),
            },
        );
        Ok(handle)
    }

    fn find(&self, session: &str, handle: &str) -> Result<Job, String> {
        let jobs = lock(&self.0);
        jobs.get(&(session.to_string(), handle.to_string()))
            .map(|j| Job {
                command: j.command.clone(),
                started: j.started,
                pid: j.pid,
                out: j.out.clone(),
                woke: j.woke.clone(),
                _scratch: j._scratch.clone(),
            })
            .ok_or_else(|| {
                let mut names: Vec<_> =
                    jobs.keys().filter(|(s, _)| s == session).map(|(_, h)| h.clone()).collect();
                names.sort();
                if names.is_empty() {
                    format!("no background command called {handle:?}; none are running")
                } else {
                    format!(
                        "no background command called {handle:?}; there are {}",
                        names.join(", ")
                    )
                }
            })
    }

    pub fn owners(&self) -> Vec<Owner> {
        let mut all: Vec<Owner> = lock(&self.0).keys().map(|(s, _)| s.clone()).collect();
        all.sort();
        all.dedup();
        all
    }

    pub fn busy_owners(&self) -> usize {
        let mut busy: Vec<Owner> = lock(&self.0).iter().filter(|(_, j)| lock(&j.out).exit.is_none()).map(|((s, _), _)| s.clone()).collect();
        busy.sort();
        busy.dedup();
        busy.len()
    }

    pub fn list(&self, session: &str) -> String {
        let jobs = lock(&self.0);
        let mut rows: Vec<_> = jobs.iter().filter(|((s, _), _)| s == session).collect();
        rows.sort_by(|a, b| a.0.1.cmp(&b.0.1));
        if rows.is_empty() {
            return "no background commands".into();
        }
        rows.iter()
            .map(|((_, h), j)| {
                let state = match lock(&j.out).exit {
                    None => "running".to_string(),
                    Some(Some(c)) => format!("exited {c}"),
                    Some(None) => "ended".to_string(),
                };
                format!("{h}: {state}, {}s: {}", j.started.elapsed().as_secs(), j.command)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn snapshot(&self, session: &str) -> Vec<Snapshot> {
        let jobs = lock(&self.0);
        let mut rows: Vec<_> = jobs.iter().filter(|((s, _), _)| s == session).collect();
        rows.sort_by_key(|((_, h), _)| {
            h.strip_prefix("job-").and_then(|n| n.parse::<usize>().ok()).unwrap_or(usize::MAX)
        });
        rows.into_iter()
            .map(|((_, h), j)| {
                let o = lock(&j.out);
                Snapshot {
                    handle: h.clone(),
                    command: j.command.clone(),
                    running: o.exit.is_none(),
                    exit: o.exit.flatten(),
                    seconds: j.started.elapsed().as_secs(),
                    dropped: o.dropped,
                    text: spawn::decode(&o.bytes),
                }
            })
            .collect()
    }

    pub async fn output(
        &self,
        session: &str,
        handle: &str,
        wait: Duration,
        stop: &CancellationToken,
    ) -> Result<String, String> {
        self.output_until(session, handle, wait, None, stop).await
    }

    pub async fn output_until(
        &self,
        session: &str,
        handle: &str,
        wait: Duration,
        until: Option<&Until>,
        stop: &CancellationToken,
    ) -> Result<String, String> {
        let job = self.find(session, handle)?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = job.woke.notified();
            {
                let o = lock(&job.out);
                if o.exit.is_some() {
                    break;
                }
                let fresh = o.read < o.dropped + o.bytes.len();
                let done = match until {
                    None => fresh,
                    Some(Until::Exit) => false,
                    Some(Until::Pattern(re)) => {
                        let start = o.read.max(o.dropped) - o.dropped;
                        spawn::decode(&o.bytes[start..]).lines().any(|l| re.is_match(l))
                    }
                };
                if done {
                    break;
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep_until(deadline) => break,
                _ = stop.cancelled() => return Err("stopped".into()),
            }
        }
        let mut o = lock(&job.out);
        let start = o.read.max(o.dropped);
        let skipped = start - o.read;
        let full = spawn::decode(&o.bytes[start - o.dropped..]);
        let (text, counted) = tail_of(&full);
        o.read = o.dropped + o.bytes.len();
        let state = match o.exit {
            None => format!("[{handle} still running after {}s]", job.started.elapsed().as_secs()),
            Some(Some(c)) => format!("[{handle} exited {c}]"),
            Some(None) => format!("[{handle} ended]"),
        };
        let state = match &o.killed {
            Some(why) => format!("[{why}]\n{state}"),
            None => state,
        };
        let mut lost = if skipped > 0 {
            format!("[{skipped} bytes of older output were dropped]\n")
        } else {
            String::new()
        };
        lost.push_str(&counted.unwrap_or_default());
        Ok(format!(
            "{lost}{text}{}{state}",
            if text.ends_with('\n') || text.is_empty() { "" } else { "\n" }
        ))
    }

    pub async fn kill_all(&self, session: &str) {
        let handles: Vec<String> =
            lock(&self.0).keys().filter(|(s, _)| s == session).map(|(_, h)| h.clone()).collect();
        for h in handles {
            let _ = self.kill(session, &h).await;
        }
    }

    pub async fn kill(&self, session: &str, handle: &str) -> Result<String, String> {
        let job = self.find(session, handle)?;
        if lock(&job.out).exit.is_some() {
            return Ok(format!("{handle} had already finished"));
        }
        if let Some(pid) = job.pid {
            lock(&job.out).stopped = true;
            spawn::kill_now(pid);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while lock(&job.out).exit.is_none() && tokio::time::Instant::now() < deadline {
            let _ = tokio::time::timeout(Duration::from_millis(100), job.woke.notified()).await;
        }
        Ok(format!("{handle} stopped"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn fake_systemd_run(dir: &Path, failures: usize) -> String {
        fake_systemd_run_saying(dir, failures, "Failed to start transient scope unit: Transaction is destructive (x.slice has 'stop' job queued, but 'start' is included in transaction).")
    }

    fn fake_systemd_run_saying(dir: &Path, failures: usize, message: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let counter = dir.join("count");
        std::fs::write(&counter, "0").unwrap();
        let script = dir.join("systemd-run");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncase \"$*\" in *--version) exit 0;; esac\nn=$(cat {c})\necho $((n+1)) > {c}\nif [ \"$n\" -lt {failures} ] && case \"$*\" in *--slice*) true;; *) false;; esac; then echo \"{message}\" >&2; exit 1; fi\nwhile [ \"$1\" != -- ]; do shift; done; shift\nexec \"$@\"\n",
                c = counter.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.display().to_string()
    }

    async fn run_wrapped(program: &str, slice: Option<&str>, script: &str) -> (Option<i32>, String, String) {
        run_wrapped_with(program, None, slice, script).await
    }

    fn fake_systemctl(dir: &Path, deactivating_polls: usize) -> String {
        use std::os::unix::fs::PermissionsExt;
        let counter = dir.join("polls");
        std::fs::write(&counter, "0").unwrap();
        let script = dir.join("systemctl");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncase \"$2\" in show) echo 2s;; is-active) n=$(cat {c}); echo $((n+1)) > {c}; if [ \"$n\" -lt {deactivating_polls} ]; then echo deactivating; else echo inactive; fi;; esac\n",
                c = counter.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.display().to_string()
    }

    async fn run_wrapped_with(program: &str, systemctl: Option<&str>, slice: Option<&str>, script: &str) -> (Option<i32>, String, String) {
        let mut inner = tokio::process::Command::new("sh");
        inner.args(["-c", script]);
        let mut wrapped = scope::wrap_program(program, inner, Some(64), slice);
        if let Some(c) = systemctl {
            wrapped.env(scope::SYSTEMCTL_ENV, c);
        }
        let out = wrapped.output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
    }

    fn starts(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("count")).unwrap().trim().to_string()
    }

    fn fake_systemd_run_of_a_version(dir: &Path, knows_the_flag: bool) -> String {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("systemd-run");
        let flag = if knows_the_flag { "expand=no" } else { "echo \"unrecognized option\" >&2; exit 1" };
        let expands = if knows_the_flag { "yes" } else { "no" };
        std::fs::write(
            &script,
            format!("#!/bin/sh\nexpand={expands}\nwhile [ $# -gt 0 ] && [ \"$1\" != -- ]; do case \"$1\" in --expand-environment=no) {flag};; --version) exit 0;; esac; shift; done\nshift\nif [ $expand = yes ]; then echo \"expanded the command line\" >&2; exit 1; fi\nexec \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.display().to_string()
    }

    const DOLLARS: &str = r#"f=one.txt; echo "${f%%[!a-z]*} $f $$x" | sed "s/[0-9]*x$/pid/""#;

    #[tokio::test]
    async fn a_command_in_a_slice_keeps_its_stderr_as_it_prints_it() {
        for slice in [None, Some("agentbench-workers-t4455.slice")] {
            let dir = tempfile::tempdir().unwrap();
            let program = fake_systemd_run_of_a_version(dir.path(), true);
            let (code, out, err) = run_wrapped(&program, slice, "echo out; echo err >&2").await;
            assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "out\n", "err\n"), "slice={slice:?}");
        }
    }

    #[tokio::test]
    async fn a_scope_never_expands_dollars_in_the_command() {
        for knows_the_flag in [true, false] {
            for slice in [None, Some("agentbench-workers-t4364.slice")] {
                let dir = tempfile::tempdir().unwrap();
                let program = fake_systemd_run_of_a_version(dir.path(), knows_the_flag);
                let (code, out, err) = run_wrapped(&program, slice, DOLLARS).await;
                assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "one one.txt pid\n", ""), "knows_the_flag={knows_the_flag} slice={slice:?}");
            }
        }
    }

    #[tokio::test]
    async fn the_hosts_systemd_run_leaves_dollars_in_the_command_alone() {
        if !scope::available() {
            return;
        }
        let _units = scope::tracked_units();
        let (code, out, err) = run_wrapped("systemd-run", None, DOLLARS).await;
        assert_eq!((code, out.as_str()), (Some(0), "one one.txt pid\n"), "{err}");
    }

    #[tokio::test]
    async fn a_command_in_a_slice_keeps_its_stderr_and_runs_once() {
        for exit in [0, 7] {
            let dir = tempfile::tempdir().unwrap();
            let program = fake_systemd_run(dir.path(), 0);
            let script = format!("echo hi; echo 'unit was already loaded' >&2; exit {exit}");
            let (code, out, err) = run_wrapped(&program, Some("agentbench-workers-t4470.slice"), &script).await;
            assert_eq!((code, out.as_str(), err.as_str()), (Some(exit), "hi\n", "unit was already loaded\n"));
            assert_eq!(starts(dir.path()), "1");
        }
    }

    #[tokio::test]
    async fn a_start_refused_by_a_queued_stop_job_is_retried_and_the_command_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run(dir.path(), 3);
        let (code, out, err) = run_wrapped(&program, Some("agentbench-workers-t2680.slice"), "echo hi; echo oops >&2; exit 7").await;
        assert_eq!((code, out.as_str(), err.as_str()), (Some(7), "hi\n", "oops\n"));
        assert_eq!(starts(dir.path()), "4");
    }

    #[tokio::test]
    async fn a_scope_name_that_was_already_loaded_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run_saying(dir.path(), 2, "Failed to start transient scope unit: Unit run-p1-i2.scope was already loaded or has a fragment file.");
        let (code, out, _) = run_wrapped(&program, Some("agentbench-workers-t2680.slice"), "echo hi").await;
        assert_eq!((code, out.as_str()), (Some(0), "hi\n"));
        assert_eq!(starts(dir.path()), "3");
    }

    #[tokio::test]
    async fn a_slice_that_keeps_its_stop_job_runs_the_command_without_the_slice() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run(dir.path(), 100);
        let systemctl = fake_systemctl(dir.path(), 0);
        let (code, out, err) = run_wrapped_with(&program, Some(&systemctl), Some("agentbench-workers-t2680.slice"), "echo hi").await;
        assert_eq!((code, out.as_str()), (Some(0), "hi\n"));
        assert!(err.contains("ran without a memory scope"), "{err}");
        assert_eq!(starts(dir.path()), "8");
    }

    #[tokio::test]
    async fn a_stop_job_longer_than_the_retries_is_waited_for_and_the_scope_then_starts() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run(dir.path(), 6);
        let systemctl = fake_systemctl(dir.path(), 2);
        let (code, out, err) = run_wrapped_with(&program, Some(&systemctl), Some("agentbench-workers-t2680.slice"), "echo hi").await;
        assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "hi\n", ""));
        assert_eq!(starts(dir.path()), "7");
        assert_eq!(std::fs::read_to_string(dir.path().join("polls")).unwrap().trim(), "3");
    }

    #[tokio::test]
    async fn the_next_command_after_a_killed_scope_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run(dir.path(), 9);
        let systemctl = fake_systemctl(dir.path(), 1);
        let slice = Some("agentbench-workers-t2680.slice");
        let (code, out, _) = run_wrapped_with(&program, Some(&systemctl), slice, "echo hi").await;
        assert_eq!((code, out.as_str()), (Some(0), "hi\n"));
        let (code, out, _) = run_wrapped_with(&program, Some(&systemctl), slice, "echo again").await;
        assert_eq!((code, out.as_str()), (Some(0), "again\n"));
    }

    #[tokio::test]
    async fn real_starts_racing_a_slice_stop_all_run_their_command() {
        if !scope::available() {
            return;
        }
        let slice = format!("agentbench-t2680-{}.slice", std::process::id());
        let mut failed = 0;
        let mut ran = 0;
        for _ in 0..200 {
            let stopper = tokio::process::Command::new("systemctl").args(["--user", "stop", &slice]).output();
            let (_, (_, out, err)) = tokio::join!(stopper, run_wrapped("systemd-run", Some(&slice), "echo hi"));
            failed += usize::from(err.contains("Failed to start") || err.contains("job queued"));
            ran += usize::from(out == "hi\n");
        }
        let _ = std::process::Command::new("systemctl").args(["--user", "stop", &slice]).output();
        assert_eq!(failed, 0);
        assert!(ran > 0);
    }

    #[tokio::test]
    async fn another_start_error_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_systemd_run(dir.path(), 0);
        let (code, out, _) = run_wrapped(&program, Some("agentbench-workers-t2680.slice"), "echo hi").await;
        assert_eq!((code, out.as_str()), (Some(0), "hi\n"));
        assert_eq!(starts(dir.path()), "1");
    }

    const SID: &str = "chat-1";

    fn open() -> Confine {
        Confine::Open { env: Vec::new() }
    }

    #[tokio::test]
    async fn a_background_job_over_its_memory_cap_is_killed_and_says_so() {
        let _units = scope::tracked_units();
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let cmd = "python3 -c 'b = bytearray(300 << 20); import time; time.sleep(30)'";
        let limits = Limits { memory_mb: Some(64) };
        for scoped in [true, false] {
            if scoped && !scope::available() {
                continue;
            }
            let h = jobs.start_with(SID, dir.path(), cmd, &open(), limits, scoped, Shell::Posix).unwrap();
            let out = jobs
                .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
                .await
                .unwrap();
            let own = out.contains("killed: used") && out.contains("over memory_mb 64");
            assert!(own || out.contains(KERNEL_KILL_PREFIX), "{scoped} {out}");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_job_started_by_a_test_runs_under_that_processs_own_root_slice() {
        let _units = scope::tracked_units();
        if !scope::available() {
            return;
        }
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits { memory_mb: Some(64) };
        let h = jobs.start_limited(SID, dir.path(), "cat /proc/self/cgroup", &open(), limits).unwrap();
        let out = jobs.output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &CancellationToken::new()).await.unwrap();
        assert!(out.contains(&format!("/abtest{}.slice/", std::process::id())), "{out}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_test_process_leaves_no_slice_behind() {
        const CHILD: &str = "AB_TEST_LEAVES_A_SLICE";
        if !scope::available() {
            return;
        }
        if std::env::var_os(CHILD).is_some() {
            let slice = crate::cap::slice_for(SID).unwrap();
            let run = std::process::Command::new("systemd-run").args(["--user", "--scope", "--quiet", &format!("--slice={slice}"), "true"]).status();
            assert!(run.unwrap().success());
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "jobs::tests::a_test_process_leaves_no_slice_behind"])
            .env(CHILD, "1")
            .env_remove(crate::cap::ROOT_SLICE_ENV)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let slice = format!("{}{}.slice", crate::cap::TEST_ROOT_PREFIX, child.id());
        assert!(child.wait().unwrap().success());
        let shown = std::process::Command::new("systemctl").args(["--user", "show", &slice, "-p", "ActiveState", "--value"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), "inactive", "{slice}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_background_build_stopped_after_an_oom_kill_says_why() {
        let _units = scope::tracked_units();
        if !scope::available() {
            return;
        }
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let cmd = "python3 -c 'b = bytearray(300 << 20); import time; time.sleep(3)'; sleep 600";
        let limits = Limits { memory_mb: Some(64) };
        let h = jobs.start_limited(SID, dir.path(), cmd, &open(), limits).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.contains("over memory_mb 64") || out.contains(KERNEL_KILL_PREFIX), "{out}");
        assert!(!out.contains("exited -1"), "{out}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_job_killed_by_a_signal_names_it() {
        let _units = scope::tracked_units();
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "kill -TERM $$", &open()).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.contains("killed by signal 15 (SIGTERM)") && out.contains("exited 143"), "{out}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_whose_shell_is_killed_leaves_no_process_behind() {
        let _units = scope::tracked_units();
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let cmd = "sleep 600 >/dev/null 2>&1 & echo pid=$!; kill -TERM $$";
        let h = jobs.start(SID, dir.path(), cmd, &open()).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        let pid: i32 = out.lines().find_map(|l| l.strip_prefix("pid=")).unwrap().parse().unwrap();
        let alive = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| !s.rsplit_once(')').is_some_and(|r| r.1.trim_start().starts_with('Z')))
                .unwrap_or_else(|_| !cfg!(target_os = "linux") && unsafe { libc::kill(pid, 0) } == 0)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(), "pid {pid} outlived the job: {out}");

        let shell = spawn::prepare_with(Shell::current(), cmd, dir.path(), &open()).unwrap();
        let ran = spawn::run(shell, None, Duration::from_secs(30), &stop).await.unwrap();
        let pid: i32 = ran.text.lines().find_map(|l| l.strip_prefix("pid=")).unwrap().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(unsafe { libc::kill(pid, 0) } != 0, "pid {pid} outlived the foreground command");
    }

    #[tokio::test]
    async fn a_background_job_under_its_memory_cap_finishes_with_its_output() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let limits = Limits { memory_mb: Some(512) };
        let h = jobs.start_limited(SID, dir.path(), "echo fine", &open(), limits).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.contains("fine") && out.contains("exited 0") && !out.contains("killed"), "{out}");
    }

    #[tokio::test]
    async fn a_background_job_with_no_memory_cap_is_left_alone() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let cmd = "python3 -c 'b = bytearray(300 << 20); print(len(b))'";
        let h = jobs.start_limited(SID, dir.path(), cmd, &open(), Limits::default()).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.contains("314572800") && out.contains("exited 0"), "{out}");
    }

    #[tokio::test]
    async fn a_background_command_is_read_from_and_stopped() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "echo up; sleep 600", &open()).unwrap();
        assert_eq!(h, "job-1");
        let first = jobs.output(SID, &h, Duration::from_secs(5), &stop).await.unwrap();
        assert!(first.contains("up") && first.contains("still running"), "{first}");
        let again = jobs.output(SID, &h, Duration::from_millis(50), &stop).await.unwrap();
        assert!(!again.contains("up"), "only new output is returned: {again}");
        assert!(jobs.list(SID).contains("running"));
        jobs.kill(SID, &h).await.unwrap();
        let last = jobs.output(SID, &h, Duration::from_secs(1), &stop).await.unwrap();
        assert!(last.contains("exited"), "{last}");
        assert!(jobs.list(SID).contains("exited"));
    }

    #[tokio::test]
    async fn until_exit_waits_for_the_exit_not_for_output() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "echo chatty; sleep 1; echo end", &open()).unwrap();
        let began = Instant::now();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(600), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.contains("exited 0") && out.contains("end"), "{out}");
        assert!(began.elapsed() < crate::testing::LOADED_CEILING, "{:?}", began.elapsed());
    }

    #[tokio::test]
    async fn until_a_pattern_returns_on_the_matching_line_not_earlier_ones() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let cmd = "echo compiling; sleep 1; echo more; sleep 1; echo 'test result: FAILED'; sleep 600";
        let h = jobs.start(SID, dir.path(), cmd, &open()).unwrap();
        let until = Until::pattern("test result:|panicked").unwrap();
        let began = Instant::now();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(600), Some(&until), &stop)
            .await
            .unwrap();
        assert!(out.contains("test result: FAILED") && out.contains("still running"), "{out}");
        assert!(out.contains("compiling") && out.contains("more"), "{out}");
        assert!(began.elapsed() >= Duration::from_secs(2), "returned on an earlier line");
        assert!(began.elapsed() < crate::testing::LOADED_CEILING);
        jobs.kill(SID, &h).await.unwrap();
    }

    #[tokio::test]
    async fn until_a_pattern_returns_on_exit_when_nothing_matches() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "echo fine; exit 2", &open()).unwrap();
        let until = Until::pattern("never-printed").unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(60), Some(&until), &stop)
            .await
            .unwrap();
        assert!(out.contains("exited 2"), "{out}");
    }

    #[tokio::test]
    async fn stop_cancels_an_until_wait() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "sleep 600", &open()).unwrap();
        let canceller = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            canceller.cancel();
        });
        let began = Instant::now();
        let err = jobs
            .output_until(SID, &h, Duration::from_secs(600), Some(&Until::Exit), &stop)
            .await
            .unwrap_err();
        assert_eq!(err, "stopped");
        assert!(began.elapsed() < crate::testing::LOADED_CEILING);
        jobs.kill(SID, &h).await.unwrap();
    }

    #[tokio::test]
    async fn long_output_is_returned_as_a_capped_tail_with_a_line_count() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "seq 1 40000; echo last-line", &open()).unwrap();
        let out = jobs
            .output_until(SID, &h, Duration::from_secs(30), Some(&Until::Exit), &stop)
            .await
            .unwrap();
        assert!(out.len() <= TAIL + 512, "{}", out.len());
        assert!(out.contains("last-line") && out.contains("exited 0"), "tail kept");
        assert!(out.contains("40001 lines") && out.contains("showing the last"), "{}", &out[..200]);
        assert!(!out.contains("\n1\n"), "head dropped");
    }

    #[tokio::test]
    async fn a_snapshot_shows_all_output_without_consuming_it() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "echo up; sleep 600", &open()).unwrap();
        jobs.output(SID, &h, Duration::from_secs(5), &stop).await.unwrap();
        let seen = jobs.snapshot(SID);
        assert_eq!(seen.len(), 1);
        assert!(seen[0].running && seen[0].text.contains("up"), "{seen:?}");
        assert_eq!(seen[0].handle, "job-1");
        assert_eq!(jobs.snapshot(SID)[0].text, seen[0].text);
        assert!(jobs.snapshot("other").is_empty());
        jobs.kill(SID, &h).await.unwrap();
        assert!(!jobs.snapshot(SID)[0].running);
    }

    #[tokio::test]
    async fn a_finished_command_reports_its_exit_code() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let h = jobs.start(SID, dir.path(), "echo bye >&2; exit 3", &open()).unwrap();
        let out = jobs.output(SID, &h, Duration::from_secs(5), &stop).await.unwrap();
        assert!(out.contains("bye"), "{out}");
        let out = if out.contains("exited") {
            out
        } else {
            jobs.output(SID, &h, Duration::from_secs(5), &stop).await.unwrap()
        };
        assert!(out.contains("exited 3"), "{out}");
    }

    #[tokio::test]
    async fn kill_all_stops_every_job_of_a_chat() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let a = jobs.start(SID, dir.path(), "sleep 600", &open()).unwrap();
        let b = jobs.start(SID, dir.path(), "sleep 600", &open()).unwrap();
        jobs.kill_all(SID).await;
        for h in [a, b] {
            let out = jobs.output(SID, &h, Duration::from_secs(2), &stop).await.unwrap();
            assert!(out.contains("exited") || out.contains("ended"), "{out}");
        }
    }

    #[tokio::test]
    async fn jobs_belong_to_their_session() {
        let jobs = Jobs::default();
        let dir = tempfile::tempdir().unwrap();
        let h = jobs.start(SID, dir.path(), "sleep 600", &open()).unwrap();
        let other = "chat-2";
        let stop = CancellationToken::new();
        assert!(jobs.output(other, &h, Duration::ZERO, &stop).await.is_err());
        assert_eq!(jobs.list(other), "no background commands");
        jobs.kill(SID, &h).await.unwrap();
    }
}
