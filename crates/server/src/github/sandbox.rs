use super::review::{OUTPUT_CLIP, Ran, clip_tail};
use super::outbox::sanitize;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const BWRAP: &str = "/usr/bin/bwrap";

#[derive(Clone, Copy, PartialEq)]
pub enum Net {
    Off,
    Fetch,
}

const SYSTEM: [&str; 11] = [
    "/usr",
    "/etc/alternatives",
    "/etc/ca-certificates",
    "/etc/group",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    "/etc/passwd",
    "/etc/pki",
    "/etc/ssl",
];
const NAMES: [&str; 3] = ["/etc/hosts", "/etc/nsswitch.conf", "/etc/resolv.conf"];

fn toolchain() -> (Vec<PathBuf>, Option<PathBuf>) {
    let home = dirs::home_dir();
    let rustup = std::env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(".rustup"))).filter(|r| r.exists());
    let mut dirs: Vec<PathBuf> = home.iter().flat_map(|h| [h.join(".cargo/bin"), h.join(".bun/bin")]).collect();
    dirs.extend(rustup.iter().flat_map(|r| [r.join("toolchains"), r.join("settings.toml")]));
    dirs.retain(|d| d.exists());
    (dirs, rustup)
}

pub fn fetch_commands(tree: &Path) -> Vec<&'static str> {
    [
        ("Cargo.toml", "cargo fetch"),
        ("package-lock.json", "npm ci --ignore-scripts"),
        ("bun.lock", "bun install --frozen-lockfile --ignore-scripts"),
        ("go.mod", "go mod download"),
    ]
    .into_iter()
    .filter(|(file, _)| tree.join(file).is_file())
    .map(|(_, command)| command)
    .collect()
}

pub struct Sandbox {
    program: PathBuf,
    root: tempfile::TempDir,
}

impl Sandbox {
    pub fn open(program: &Path) -> Result<Sandbox, String> {
        let root = tempfile::Builder::new().prefix("agentbench-review-").tempdir().map_err(|e| e.to_string())?;
        for dir in ["box/tree", "box/home", "tmp"] {
            std::fs::create_dir_all(root.path().join(dir)).map_err(|e| e.to_string())?;
        }
        let sandbox = Sandbox { program: program.into(), root };
        let probe = sandbox.run("true", Net::Off, Duration::from_secs(60));
        if !probe.ok {
            return Err(format!("bubblewrap ({}) is not usable on this machine: {}", program.display(), probe.tail));
        }
        Ok(sandbox)
    }

    pub fn tree(&self) -> PathBuf {
        self.root.path().join("box/tree")
    }

    fn command(&self, command: &str, net: Net) -> Command {
        let (tools, rustup) = toolchain();
        let mut c = Command::new(&self.program);
        c.args(["--unshare-all", "--die-with-parent", "--new-session"]);
        if net == Net::Fetch {
            c.arg("--share-net");
            for path in NAMES {
                c.args(["--ro-bind-try", path, path]);
            }
        }
        for path in SYSTEM {
            c.args(["--ro-bind-try", path, path]);
        }
        for path in ["/bin", "/lib", "/lib64", "/sbin"] {
            match std::fs::read_link(path) {
                Ok(target) => c.arg("--symlink").arg(target).arg(path),
                Err(_) => c.args(["--ro-bind-try", path, path]),
            };
        }
        for path in &tools {
            c.arg("--ro-bind").arg(path).arg(path);
        }
        c.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/dev/shm", "--remount-ro", "/dev"]);
        c.arg("--bind").arg(self.root.path().join("box")).arg("/box");
        c.arg("--bind").arg(self.root.path().join("tmp")).arg("/tmp");
        c.args(["--remount-ro", "/", "--chdir", "/box/tree", "--", "sh", "-c", command]);
        let mut path: Vec<PathBuf> = tools.iter().filter(|t| t.ends_with("bin")).cloned().collect();
        path.extend(["/usr/local/bin", "/usr/bin", "/bin", "/usr/local/sbin", "/usr/sbin", "/sbin", "/usr/local/go/bin"].map(PathBuf::from));
        c.env_clear()
            .env("PATH", std::env::join_paths(path).unwrap_or_else(|_| "/usr/bin:/bin".into()))
            .env("HOME", "/box/home")
            .env("TMPDIR", "/tmp")
            .env("CARGO_HOME", "/box/cargo")
            .env("CARGO_TARGET_DIR", "/box/target")
            .env("GOFLAGS", "-modcacherw")
            .env("npm_config_prefer_offline", "true")
            .env("LANG", "C.UTF-8")
            .env("CI", "true");
        if net == Net::Off {
            c.env("CARGO_NET_OFFLINE", "true");
        }
        if let Some(rustup) = rustup {
            c.env("RUSTUP_HOME", rustup);
        }
        c
    }

    pub fn run(&self, command: &str, net: Net, limit: Duration) -> Ran {
        let ran = |ok: bool, tail: String, spawn_failed: bool| Ran { command: command.into(), ok, tail, spawn_failed };
        let log = tempfile::tempfile_in(self.root.path()).and_then(|f| Ok((f.try_clone()?, f.try_clone()?, f)));
        let (out, err, mut log) = match log {
            Ok(files) => files,
            Err(e) => return ran(false, format!("could not run: {e}"), true),
        };
        let child = self.command(command, net).stdin(Stdio::null()).stdout(out).stderr(err).spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return ran(false, format!("could not run: {e}"), true),
        };
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let why = other.err().map_or_else(|| format!("stopped after {} seconds", limit.as_secs()), |e| e.to_string());
                    return ran(false, why, false);
                }
            }
        };
        let mut bytes = Vec::new();
        let end = log.seek(SeekFrom::End(0)).unwrap_or(0);
        let _ = log.seek(SeekFrom::Start(end.saturating_sub(4 * OUTPUT_CLIP as u64))).and_then(|_| log.read_to_end(&mut bytes));
        ran(status.success(), sanitize(&clip_tail(&String::from_utf8_lossy(&bytes), OUTPUT_CLIP)), false)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.command("chmod -R u+rwX /box /tmp", Net::Off).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(120);

    fn sandbox() -> Sandbox {
        Sandbox::open(Path::new(BWRAP)).unwrap()
    }

    #[test]
    fn a_command_cannot_read_a_file_in_the_real_home() {
        let secret = tempfile::NamedTempFile::new_in(dirs::home_dir().unwrap()).unwrap();
        std::fs::write(secret.path(), "the-secret").unwrap();
        let ran = sandbox().run(&format!("cat {}", secret.path().display()), Net::Off, LIMIT);
        assert!(!ran.ok && !ran.tail.contains("the-secret"), "{}", ran.tail);
        let ran = sandbox().run(&format!("cat {}", secret.path().display()), Net::Fetch, LIMIT);
        assert!(!ran.ok && !ran.tail.contains("the-secret"), "{}", ran.tail);
    }

    #[test]
    fn a_command_cannot_write_outside_the_scratch_dir() {
        let outside = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir_in(dirs::home_dir().unwrap()).unwrap();
        let s = sandbox();
        for target in [outside.path().join("x"), home.path().join("x"), "/x".into(), "/usr/x".into(), "/etc/x".into(), "/dev/x".into()] {
            let ran = s.run(&format!("echo hi > {}", target.display()), Net::Off, LIMIT);
            assert!(!ran.ok && !target.exists(), "{} {}", target.display(), ran.tail);
        }
        let ran = s.run("echo hi > made && echo hi > /tmp/t && echo hi > \"$HOME/h\" && cat made", Net::Off, LIMIT);
        assert!(ran.ok && ran.tail == "hi", "{}", ran.tail);
        assert!(s.tree().join("made").exists());
    }

    #[test]
    fn only_the_dependency_fetch_step_can_open_a_tcp_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let connect = format!("bash -c 'exec 3<>/dev/tcp/127.0.0.1/{}'", listener.local_addr().unwrap().port());
        let ran = sandbox().run(&connect, Net::Off, LIMIT);
        assert!(!ran.ok, "{}", ran.tail);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "nothing reached the host");
        let ran = sandbox().run(&connect, Net::Fetch, LIMIT);
        assert!(ran.ok, "{}", ran.tail);
    }

    fn running(marker: &str) -> Vec<String> {
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok())
            .map(|c| String::from_utf8_lossy(&c).replace('\0', " "))
            .filter(|c| c.starts_with("sleep ") && c.contains(marker))
            .collect()
    }

    #[test]
    fn no_process_is_left_after_the_time_limit_or_the_end_of_a_command() {
        for (i, (command, limit, ok)) in [("setsid sleep {m} & sleep {m}", 1, false), ("setsid sleep {m} & true", 60, true)].into_iter().enumerate() {
            let marker = format!("987{}.{i}", std::process::id());
            let ran = sandbox().run(&command.replace("{m}", &marker), Net::Off, Duration::from_secs(limit));
            assert_eq!(ran.ok, ok, "{}", ran.tail);
            let started = Instant::now();
            while !running(&marker).is_empty() && started.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(running(&marker), Vec::<String>::new(), "{command}");
        }
    }

    #[test]
    fn a_command_cannot_aim_a_later_mount_at_the_host() {
        let home = tempfile::tempdir_in(dirs::home_dir().unwrap()).unwrap();
        std::fs::write(home.path().join("secret"), "the-secret").unwrap();
        let s = sandbox();
        let dir = home.path().display();
        s.run(&format!("rm -rf /box/tmp; ln -s {dir} /box/tmp"), Net::Off, LIMIT);
        let ran = s.run("cat /tmp/secret; echo mine > /tmp/written; true", Net::Off, LIMIT);
        assert!(!ran.tail.contains("the-secret") && !home.path().join("written").exists(), "{}", ran.tail);
    }

    #[test]
    fn output_larger_than_a_pipe_does_not_stall_a_command() {
        let ran = sandbox().run("head -c 1000000 /dev/zero | tr '\\0' a; echo end", Net::Off, LIMIT);
        assert!(ran.ok && ran.tail.ends_with("end"), "{}", ran.tail);
    }

    #[test]
    fn the_rust_toolchain_builds_inside_the_sandbox() {
        let s = sandbox();
        std::fs::create_dir_all(s.tree().join("src")).unwrap();
        std::fs::write(s.tree().join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
        std::fs::write(s.tree().join("src/main.rs"), "fn main() {}\n").unwrap();
        let ran = s.run("cargo run", Net::Off, LIMIT);
        assert!(ran.ok, "{}", ran.tail);
    }

    #[test]
    fn a_missing_or_broken_bubblewrap_refuses_to_open() {
        for program in ["/nonexistent/bwrap", "/bin/false"] {
            let e = Sandbox::open(Path::new(program)).err().unwrap_or_default();
            assert!(e.contains("bubblewrap"), "{program}: {e}");
        }
    }
}
