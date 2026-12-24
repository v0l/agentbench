use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const UNIT: &str = "agentbench-sccache";
const DEFAULT_PORT: u16 = 4226;
const TICK: Duration = Duration::from_secs(10);
const STOP_LIMIT_SECS: &str = "30";

#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    program: String,
    env: Vec<(String, String)>,
}

pub fn setup(env: &HashMap<String, String>, cargo_config: &str) -> Option<Setup> {
    let config: toml::Table = cargo_config.parse().unwrap_or_default();
    let program = env
        .get("RUSTC_WRAPPER")
        .or_else(|| env.get("CARGO_BUILD_RUSTC_WRAPPER"))
        .map(String::as_str)
        .or_else(|| config.get("build")?.get("rustc-wrapper")?.as_str())?
        .to_string();
    if Path::new(&program).file_stem()? != "sccache" {
        return None;
    }
    let mut set: std::collections::BTreeMap<String, String> = Default::default();
    for (name, entry) in config.get("env").and_then(|e| e.as_table()).into_iter().flatten() {
        let value = entry.as_str().or_else(|| entry.get("value")?.as_str());
        let forced = entry.get("force").and_then(|f| f.as_bool()).unwrap_or(false);
        if let Some(value) = value.filter(|_| name.starts_with("SCCACHE_")) {
            let value = env.get(name).filter(|_| !forced).map_or(value, String::as_str);
            set.insert(name.clone(), value.to_string());
        }
    }
    for (name, value) in env.iter().filter(|(n, _)| n.starts_with("SCCACHE_")) {
        set.entry(name.clone()).or_insert_with(|| value.clone());
    }
    for (name, value) in [("SCCACHE_NO_DAEMON", "1"), ("SCCACHE_START_SERVER", "1"), ("SCCACHE_IDLE_TIMEOUT", "0")] {
        set.insert(name.to_string(), value.to_string());
    }
    Some(Setup { program, env: set.into_iter().collect() })
}

pub fn unit_command(setup: &Setup) -> Vec<String> {
    let unit = format!("--unit={UNIT}");
    let mut cmd: Vec<String> = ["systemd-run", "--user", "--collect", "--quiet", &unit, "--slice=app.slice", "--property=Restart=on-failure", "--property=RestartSec=5"]
        .map(String::from)
        .to_vec();
    cmd.extend(setup.env.iter().map(|(name, value)| format!("--setenv={name}={value}")));
    cmd.extend(["--".to_string(), setup.program.clone()]);
    cmd
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub server: u32,
    pub cpu_ticks: u64,
    pub compilers: usize,
    pub waiting: usize,
}

pub struct Stall {
    after: Duration,
    last: Option<(Sample, Instant)>,
    told: bool,
}

impl Stall {
    pub fn new(after: Duration) -> Stall {
        Stall { after, last: None, told: false }
    }

    pub fn see(&mut self, now: Instant, sample: Option<Sample>) -> Option<Duration> {
        let Some(s) = sample.filter(|s| s.waiting > 0 && s.compilers == 0) else {
            *self = Stall::new(self.after);
            return None;
        };
        match self.last {
            Some((was, since)) if was.server == s.server && was.cpu_ticks == s.cpu_ticks => {
                let still = now.duration_since(since);
                if self.told || still < self.after {
                    return None;
                }
                self.told = true;
                Some(still)
            }
            _ => {
                self.last = Some((s, now));
                self.told = false;
                None
            }
        }
    }
}

struct Process {
    pid: u32,
    parent: u32,
    cpu_ticks: u64,
    name: String,
}

fn process(stat: &str) -> Option<Process> {
    let (head, tail) = stat.rsplit_once(')')?;
    let (pid, name) = head.split_once(" (")?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let ticks = |i: usize| fields.get(i)?.parse::<u64>().ok();
    Some(Process {
        pid: pid.parse().ok()?,
        parent: fields.get(1)?.parse().ok()?,
        cpu_ticks: ticks(11)? + ticks(12)?,
        name: name.to_string(),
    })
}

fn sample(proc: &Path, server: u32) -> Option<Sample> {
    let all: Vec<Process> = std::fs::read_dir(proc)
        .ok()?
        .flatten()
        .filter_map(|e| process(&std::fs::read_to_string(e.path().join("stat")).ok()?))
        .collect();
    let parents: HashSet<u32> = all.iter().map(|p| p.parent).collect();
    let caches: Vec<&Process> = all.iter().filter(|p| p.name == "sccache").collect();
    let server = caches.iter().find(|p| p.pid == server)?;
    Some(Sample {
        server: server.pid,
        cpu_ticks: server.cpu_ticks,
        compilers: all.iter().filter(|p| p.parent == server.pid).count(),
        waiting: caches.iter().filter(|p| p.pid != server.pid && !parents.contains(&p.pid)).count(),
    })
}

fn listening(setup: &Setup) -> bool {
    let var = |name: &str| setup.env.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    #[cfg(unix)]
    if let Some(path) = var("SCCACHE_SERVER_UDS") {
        return std::os::unix::net::UnixStream::connect(path).is_ok();
    }
    let port = var("SCCACHE_SERVER_PORT").and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1)).is_ok()
}

fn run(cmd: &[String], env: &[(String, String)]) -> Result<(), String> {
    let out = Command::new(&cmd[0])
        .args(&cmd[1..])
        .envs(env.iter().map(|(n, v)| (n, v)))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", cmd[0]))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!("{}: {} {}", cmd[0], out.status, String::from_utf8_lossy(&out.stderr).trim()))
}

fn unit_property(name: &str) -> Option<String> {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", name, "--value", &format!("{UNIT}.service")])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ensure(setup: &Setup) -> Result<(), String> {
    let state = unit_property("ActiveState").unwrap_or_default();
    if state == "active" {
        return Ok(());
    }
    if listening(setup) {
        tracing::warn!("an sccache server runs outside {UNIT}.service, stopping it");
        let stop = ["timeout", STOP_LIMIT_SECS, &setup.program, "--stop-server"].map(String::from);
        let env: Vec<_> = setup.env.iter().filter(|(n, _)| n != "SCCACHE_START_SERVER" && n != "SCCACHE_NO_DAEMON").cloned().collect();
        if let Err(why) = run(&stop, &env) {
            tracing::warn!("could not stop the old sccache server: {why}");
        }
    }
    if state == "activating" || state == "reloading" {
        return Ok(());
    }
    run(&unit_command(setup), &[])?;
    tracing::info!("sccache server started as {UNIT}.service");
    Ok(())
}

fn installed() -> Option<Setup> {
    let env: HashMap<String, String> = std::env::vars().collect();
    let cargo_home = env.get("CARGO_HOME").map(PathBuf::from).or_else(|| Some(Path::new(env.get("HOME")?).join(".cargo")))?;
    let config = std::fs::read_to_string(cargo_home.join("config.toml")).unwrap_or_default();
    setup(&env, &config)
}

pub async fn start(stuck_minutes: impl Fn() -> u64 + Send + 'static) {
    if let Err(e) = tokio::task::spawn_blocking(move || start_and_watch(stuck_minutes)).await {
        tracing::warn!("sccache setup failed: {e}");
    }
}

fn start_and_watch(stuck_minutes: impl Fn() -> u64 + Send + 'static) {
    let host = agent_core::cap::owns_the_host(agent_core::cap::root_slice());
    if !host || !cfg!(target_os = "linux") || !agent_core::jobs::scope::available() {
        return;
    }
    let Some(setup) = installed() else { return };
    let mut failing = ensure(&setup).inspect_err(|e| tracing::warn!("sccache server unit: {e}")).is_err();
    std::thread::spawn(move || {
        let limit = || Duration::from_secs(stuck_minutes().saturating_mul(60));
        let mut stall = Stall::new(limit());
        loop {
            std::thread::sleep(TICK);
            let made = ensure(&setup);
            if let Err(why) = &made
                && !failing
            {
                tracing::warn!("sccache server unit: {why}");
            }
            failing = made.is_err();
            stall.after = limit();
            let now = unit_property("MainPID").and_then(|p| p.parse().ok()).and_then(|pid| sample(Path::new("/proc"), pid));
            if let (Some(still), Some(s)) = (stall.see(Instant::now(), now), now) {
                tracing::warn!(
                    pid = s.server,
                    waiting = s.waiting,
                    seconds = still.as_secs(),
                    "sccache looks frozen: clients wait, no compiler runs and the server used no CPU. Restart it with: systemctl --user restart {UNIT}"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    const CONFIG: &str = "[build]\nrustc-wrapper = \"/h/.cargo/bin/sccache\"\n[env]\nSCCACHE_DIR = \"/data/sc\"\nSCCACHE_CACHE_SIZE = { value = \"60G\", force = true }\nOTHER = \"x\"\n";

    #[test]
    fn the_sccache_server_is_its_own_restarting_unit_outside_the_worker_slices() {
        let setup = setup(&vars(&[("SCCACHE_CACHE_SIZE", "1G"), ("HOME", "/h")]), CONFIG).unwrap();
        assert_eq!(
            unit_command(&setup),
            [
                "systemd-run",
                "--user",
                "--collect",
                "--quiet",
                "--unit=agentbench-sccache",
                "--slice=app.slice",
                "--property=Restart=on-failure",
                "--property=RestartSec=5",
                "--setenv=SCCACHE_CACHE_SIZE=60G",
                "--setenv=SCCACHE_DIR=/data/sc",
                "--setenv=SCCACHE_IDLE_TIMEOUT=0",
                "--setenv=SCCACHE_NO_DAEMON=1",
                "--setenv=SCCACHE_START_SERVER=1",
                "--",
                "/h/.cargo/bin/sccache",
            ]
        );
    }

    #[test]
    fn waiting_clients_of_a_server_that_uses_no_cpu_are_warned_about_once() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let frozen = Sample { server: 7, cpu_ticks: 100, compilers: 0, waiting: 90 };
        let after = Duration::from_secs(120);
        let mut stall = Stall::new(after);
        assert_eq!(stall.see(at(0), Some(frozen)), None);
        assert_eq!(stall.see(at(110), Some(frozen)), None);
        assert_eq!(stall.see(at(120), Some(frozen)), Some(after));
        assert_eq!(stall.see(at(130), Some(frozen)), None);
        for busy in [Sample { cpu_ticks: 101, ..frozen }, Sample { compilers: 1, ..frozen }, Sample { waiting: 0, ..frozen }] {
            let mut stall = Stall::new(after);
            stall.see(at(0), Some(frozen));
            assert_eq!(stall.see(at(180), Some(busy)), None, "{busy:?}");
        }
    }

    #[test]
    fn the_server_its_compilers_and_its_waiting_clients_are_read_from_proc() {
        let proc = tempfile::tempdir().unwrap();
        for (pid, name, parent) in [(7, "sccache", 1), (8, "rustc", 7), (9, "sccache", 1), (10, "sccache", 1), (11, "rustc", 10)] {
            let dir = proc.path().join(pid.to_string());
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("stat"), format!("{pid} ({name}) S {parent} 0 0 0 0 0 0 0 0 0 3 4 0 0")).unwrap();
        }
        assert_eq!(sample(proc.path(), 7), Some(Sample { server: 7, cpu_ticks: 7, compilers: 1, waiting: 1 }));
    }

    #[test]
    fn a_unit_is_only_wanted_when_the_wrapper_is_sccache() {
        assert!(setup(&vars(&[]), "").is_none());
        assert!(setup(&vars(&[]), "[build]\nrustc-wrapper = \"/usr/bin/ccache\"\n").is_none());
        assert!(setup(&vars(&[("RUSTC_WRAPPER", "")]), CONFIG).is_none());
        assert!(setup(&vars(&[("RUSTC_WRAPPER", "sccache")]), "").is_some());
    }
}
