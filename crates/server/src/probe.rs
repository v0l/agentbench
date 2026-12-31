use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const GPU: &str = "gpu";
pub const GPU_NVIDIA: &str = "gpu:nvidia";
pub const GPU_RUN: &str = "gpu_run";
pub const CUDA_TOOLS: &str = "cuda_tools";
pub const ANDROID: &str = "android";
pub const MAC_SSH: &str = "mac_ssh";
pub const WIN_SSH: &str = "win_ssh";
pub const DATA_DISK: &str = "data_disk";
pub const CORE_DISK: &str = "core_disk";
pub const FONTS: &str = "fonts";
pub const DISPLAY_TOOLS: &str = "display_tools";
pub const GH_AUTH: &str = "gh_auth";
pub const DOCKER: &str = "docker";
pub const KUBECTL: &str = "kubectl";
pub const HELM: &str = "helm";
pub const VIRSH: &str = "virsh";
pub const RAM_GB: &str = "ram_gb";

pub fn all() -> impl Iterator<Item = &'static str> {
    agentbench_core::nodes::CAP_SETUP.iter().chain(&agentbench_core::nodes::GPU_KINDS).map(|(c, _)| *c)
}

pub struct Tool {
    pub cap: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

pub const TOOLS: [Tool; 5] = [
    Tool { cap: GH_AUTH, program: "gh", args: &["auth", "status"] },
    Tool { cap: DOCKER, program: "docker", args: &["version"] },
    Tool { cap: KUBECTL, program: "kubectl", args: &["config", "current-context"] },
    Tool { cap: HELM, program: "helm", args: &["version"] },
    Tool { cap: VIRSH, program: "virsh", args: &["--version"] },
];

const SSH_REACHED: [(&str, &str); 2] = [(MAC_SSH, "mac"), (WIN_SSH, "win")];

pub const SSH_CACHE: Duration = Duration::from_secs(600);

pub fn is_host_cap(cap: &str) -> bool {
    agentbench_core::nodes::host_cap(cap)
}

#[derive(Clone, Debug)]
pub struct Root {
    pub root: PathBuf,
    pub home: PathBuf,
    pub path: Vec<PathBuf>,
    pub android_home: Option<PathBuf>,
}

impl Root {
    pub fn system() -> Root {
        Root {
            root: PathBuf::from("/"),
            home: dirs::home_dir().unwrap_or_default(),
            path: std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default(),
            android_home: std::env::var_os("ANDROID_HOME").or_else(|| std::env::var_os("ANDROID_SDK_ROOT")).map(PathBuf::from),
        }
    }

    fn at(&self, abs: &str) -> PathBuf {
        self.root.join(abs.trim_start_matches('/'))
    }

    fn find(&self, program: &str) -> Option<PathBuf> {
        let path = std::env::join_paths(&self.path).ok()?;
        agent_core::spawn::resolve_in(Path::new(program), &path, std::env::var_os("PATHEXT").as_deref())
    }

    fn on_path(&self, program: &str) -> bool {
        self.find(program).is_some()
    }
}

pub fn gpu_caps(r: &Root) -> Vec<String> {
    if r.root == Path::new("/") { crate::gpu::caps(&crate::gpu::system()) } else { crate::gpu::caps(&crate::gpu::linux(&r.root)) }
}

pub fn gpu_run(r: &Root) -> bool {
    r.home.join(".agents").join("bin").join("gpu-run").is_file()
}

pub fn cuda_tools(r: &Root) -> bool {
    let cuda = r.at("/usr/local/cuda/bin");
    let has = |p: &str| r.on_path(p) || cuda.join(p).is_file();
    has("nvcc") && has("ncu")
}

pub fn android(r: &Root) -> bool {
    let sdks = [r.android_home.clone(), Some(r.home.join("Android").join("Sdk")), Some(r.home.join("Android").join("sdk"))];
    sdks.into_iter().flatten().any(|d| d.join("emulator").join("emulator").is_file())
}

pub fn mounted(r: &Root, point: &str) -> bool {
    let table = std::fs::read_to_string(r.at("/proc/mounts")).unwrap_or_default();
    table.lines().any(|l| l.split_whitespace().nth(1) == Some(point))
}

fn writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir() && !m.permissions().readonly())
}

pub fn data_disk(r: &Root) -> bool {
    mounted(r, "/mnt/data") && writable(&r.at("/mnt/data"))
}

pub fn core_disk(r: &Root) -> bool {
    mounted(r, "/core")
}

fn has_sans_font(dir: &Path, depth: u32) -> bool {
    let Ok(read) = std::fs::read_dir(dir) else { return false };
    read.flatten().any(|e| {
        let path = e.path();
        if path.is_dir() {
            return depth > 0 && has_sans_font(&path, depth - 1);
        }
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let font = name.ends_with(".ttf") || name.ends_with(".otf") || name.ends_with(".ttc") || name.ends_with(".pfb");
        font && ["sans", "dejavu", "liberation", "roboto", "arial", "helvet", "inter", "ubuntu"].iter().any(|k| name.contains(k)) && !name.contains("mono")
    })
}

pub fn fonts(r: &Root) -> bool {
    [r.at("/usr/share/fonts"), r.at("/usr/local/share/fonts"), r.home.join(".fonts"), r.home.join(".local/share/fonts")].iter().any(|d| has_sans_font(d, 4))
}

pub fn display_tools(r: &Root) -> bool {
    r.on_path("sway") && r.on_path("grim")
}

pub fn ram_gb(r: &Root) -> Option<u64> {
    let info = std::fs::read_to_string(r.at("/proc/meminfo")).ok()?;
    let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.split_whitespace().next()?.parse().ok()?;
    Some(kb / 1024 / 1024)
}

pub fn ssh_aliases(config: &str) -> Vec<String> {
    config
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let head = l.get(..5).filter(|h| h.eq_ignore_ascii_case("host "))?;
            Some(&l[head.len()..])
        })
        .flat_map(|names| names.split_whitespace())
        .filter(|n| !n.contains(['*', '?', '!']))
        .map(str::to_string)
        .collect()
}

pub fn ssh_hosts(r: &Root) -> Vec<String> {
    ssh_aliases(&std::fs::read_to_string(r.home.join(".ssh").join("config")).unwrap_or_default())
}

pub fn ssh_alias(r: &Root, alias: &str) -> bool {
    ssh_hosts(r).iter().any(|a| a.eq_ignore_ascii_case(alias))
}

pub fn ssh_caps(r: &Root) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for host in ssh_hosts(r) {
        let cap = format!("{}{}", agentbench_core::nodes::SSH_CAP, host.to_ascii_lowercase());
        if !SSH_REACHED.iter().any(|(_, a)| a.eq_ignore_ascii_case(&host)) && !out.contains(&cap) {
            out.push(cap);
        }
    }
    out
}

pub const PROBE_COMMAND: &str = "echo reachable";

pub fn ssh_connects(alias: &str) -> bool {
    ssh_connects_with("ssh", alias)
}

pub fn ssh_connects_with(program: &str, alias: &str) -> bool {
    let mut ssh = std::process::Command::new(program);
    ssh.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=2", "-o", "StrictHostKeyChecking=accept-new", alias, PROBE_COMMAND]);
    answers(ssh.stdout(std::process::Stdio::piped()), "reachable")
}

pub fn tool_works(program: &Path, args: &[&str]) -> bool {
    answers(std::process::Command::new(program).args(args).stdout(std::process::Stdio::null()), "")
}

fn answers(command: &mut std::process::Command, want: &str) -> bool {
    let child = command.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    let Ok(mut child) = child else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut said = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut out, &mut said);
                }
                return status.success() && said.contains(want);
            }
            Ok(None) if started.elapsed() < Duration::from_secs(4) => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[derive(Default)]
pub struct SshCache {
    seen: Mutex<HashMap<String, (Instant, bool)>>,
}

impl SshCache {
    pub fn peek(&self, alias: &str) -> Option<bool> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).get(alias).map(|(_, ok)| *ok)
    }

    pub fn stale(&self, alias: &str, now: Instant) -> bool {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.get(alias).is_none_or(|(at, ok)| now.duration_since(*at) >= SSH_CACHE || (!ok && TOOLS.iter().any(|t| t.cap == alias)))
    }

    pub fn reach(&self, alias: &str, now: Instant, probe: &dyn Fn(&str) -> bool) -> bool {
        if !self.stale(alias, now) {
            return self.peek(alias).unwrap_or(false);
        }
        let ok = probe(alias);
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).insert(alias.to_string(), (now, ok));
        ok
    }
}

pub fn guarded(f: impl FnOnce() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(false)
}

pub fn host_caps(r: &Root, cache: &SshCache, now: Instant, probe: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.extend(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gpu_caps(r))).unwrap_or_default());
    let checks: [(&str, bool); 7] = [
        (GPU_RUN, guarded(|| gpu_run(r))),
        (CUDA_TOOLS, guarded(|| cuda_tools(r))),
        (ANDROID, guarded(|| android(r))),
        (DATA_DISK, guarded(|| data_disk(r))),
        (CORE_DISK, guarded(|| core_disk(r))),
        (FONTS, guarded(|| fonts(r))),
        (DISPLAY_TOOLS, guarded(|| display_tools(r))),
    ];
    out.extend(checks.into_iter().filter(|(_, ok)| *ok).map(|(n, _)| n.to_string()));
    for t in &TOOLS {
        if guarded(|| r.on_path(t.program) && cache.reach(t.cap, now, probe)) {
            out.push(t.cap.to_string());
        }
    }
    for (cap, alias) in SSH_REACHED {
        if guarded(|| ssh_alias(r, alias) && cache.reach(alias, now, probe)) {
            out.push(cap.to_string());
        }
    }
    out.extend(ssh_caps(r));
    if let Some(gb) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ram_gb(r))).ok().flatten() {
        out.push(format!("{RAM_GB}:{gb}"));
    }
    out
}

pub const PROBE_DEADLINE: Duration = Duration::from_secs(2);

pub fn within<T: Send + 'static>(deadline: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(deadline).ok()
}

static CACHE: std::sync::OnceLock<std::sync::Arc<SshCache>> = std::sync::OnceLock::new();
static LAST: Mutex<Option<Vec<String>>> = Mutex::new(None);
static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn ssh_cache() -> std::sync::Arc<SshCache> {
    CACHE.get_or_init(Default::default).clone()
}

fn probe_of(r: &Root, key: &str) -> Option<Box<dyn Fn() -> bool + Send>> {
    if let Some(t) = TOOLS.iter().find(|t| t.cap == key) {
        let program = r.find(t.program)?;
        return Some(Box::new(move || tool_works(&program, t.args)));
    }
    let alias = key.to_string();
    ssh_alias(r, key).then(|| Box::new(move || ssh_connects(&alias)) as Box<dyn Fn() -> bool + Send>)
}

fn refresh_in_background(r: &Root) -> Option<std::thread::JoinHandle<()>> {
    use std::sync::atomic::Ordering;
    let cache = ssh_cache();
    let now = Instant::now();
    let keys = TOOLS.iter().map(|t| t.cap).chain(SSH_REACHED.iter().map(|(_, alias)| *alias));
    let due: Vec<_> = keys.filter(|k| cache.stale(k, now)).filter_map(|k| Some((k, probe_of(r, k)?))).collect();
    if due.is_empty() || REFRESHING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let cold = due.iter().any(|(k, _)| cache.peek(k).is_none());
    let handle = std::thread::spawn(move || {
        let threads: Vec<_> = due
            .into_iter()
            .map(|(key, probe)| {
                let cache = cache.clone();
                std::thread::spawn(move || {
                    cache.reach(key, Instant::now(), &|_| probe());
                })
            })
            .collect();
        for t in threads {
            let _ = t.join();
        }
        REFRESHING.store(false, Ordering::SeqCst);
    });
    cold.then_some(handle)
}

pub fn caps_with(root: Root, cache: std::sync::Arc<SshCache>, deadline: Duration) -> Vec<String> {
    let fallback = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let found = within(deadline, move || host_caps(&root, &SshCache::default(), Instant::now(), &|a| cache.peek(a).unwrap_or(false)));
    found.unwrap_or(fallback)
}

#[derive(Default)]
struct Kept {
    read: Mutex<Option<(Instant, Vec<String>)>>,
}

impl Kept {
    fn get(&self, every: Duration, probe: impl FnOnce() -> Vec<String>) -> Vec<String> {
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, caps)) = read.as_ref()
            && at.elapsed() < every
        {
            return caps.clone();
        }
        let caps = probe();
        *read = Some((Instant::now(), caps.clone()));
        caps
    }
}

static SYSTEM: Kept = Kept { read: Mutex::new(None) };

pub fn system_caps() -> Vec<String> {
    SYSTEM.get(crate::pressure::SAMPLE_EVERY, probe_system)
}

fn probe_system() -> Vec<String> {
    let root = Root::system();
    if let Some(first) = refresh_in_background(&root) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = first.join();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
    let caps = caps_with(root, ssh_cache(), PROBE_DEADLINE);
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(caps.clone());
    caps
}


#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root { root: dir.path().to_path_buf(), home: dir.path().join("home/u"), path: vec![dir.path().join("bin")], android_home: None };
        std::fs::create_dir_all(&root.home).unwrap();
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        (dir, root)
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }

    #[test]
    fn an_empty_host_has_no_caps_but_ram() {
        let (dir, r) = fake();
        touch(&dir.path().join("proc/meminfo"));
        std::fs::write(dir.path().join("proc/meminfo"), "MemTotal:       65536000 kB\n").unwrap();
        let caps = host_caps(&r, &SshCache::default(), Instant::now(), &|_| true);
        assert_eq!(caps, ["ram_gb:62"]);
    }

    #[cfg(unix)]
    #[test]
    fn gpu_needs_a_card_under_proc() {
        let (dir, r) = fake();
        assert!(gpu_caps(&r).is_empty());
        std::fs::create_dir_all(dir.path().join("proc/driver/nvidia/gpus/0000:01:00.0")).unwrap();
        assert_eq!(gpu_caps(&r), ["gpu", "gpu:nvidia"]);
    }

    #[test]
    fn gpu_run_is_the_lock_helper_in_the_agents_bin() {
        let (_d, r) = fake();
        assert!(!gpu_run(&r));
        touch(&r.home.join(".agents/bin/gpu-run"));
        assert!(gpu_run(&r));
    }

    #[test]
    fn cuda_tools_need_nvcc_and_ncu() {
        let (dir, r) = fake();
        touch(&dir.path().join("bin/nvcc"));
        assert!(!cuda_tools(&r));
        touch(&dir.path().join("usr/local/cuda/bin/ncu"));
        assert!(cuda_tools(&r));
    }

    #[test]
    fn android_needs_an_emulator_binary_in_the_sdk() {
        let (dir, mut r) = fake();
        assert!(!android(&r));
        std::fs::create_dir_all(r.home.join("Android/Sdk/platform-tools")).unwrap();
        assert!(!android(&r));
        touch(&dir.path().join("sdk/emulator/emulator"));
        r.android_home = Some(dir.path().join("sdk"));
        assert!(android(&r));
    }

    #[test]
    fn disks_need_a_mount_and_the_data_disk_must_be_writable() {
        let (dir, r) = fake();
        std::fs::create_dir_all(dir.path().join("mnt/data")).unwrap();
        assert!(!data_disk(&r) && !core_disk(&r));
        touch(&dir.path().join("proc/mounts"));
        std::fs::write(dir.path().join("proc/mounts"), "tank /core zfs rw 0 0\n/dev/sdb1 /mnt/data ext4 rw 0 0\n").unwrap();
        assert!(data_disk(&r) && core_disk(&r));
        let mut perms = std::fs::metadata(dir.path().join("mnt/data")).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(dir.path().join("mnt/data"), perms.clone()).unwrap();
        assert!(!data_disk(&r));
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(dir.path().join("mnt/data"), perms).unwrap();
    }

    #[test]
    fn fonts_need_a_latin_sans_face_and_not_just_mono() {
        let (dir, r) = fake();
        assert!(!fonts(&r));
        touch(&dir.path().join("usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"));
        assert!(!fonts(&r));
        touch(&dir.path().join("usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"));
        assert!(fonts(&r));
    }

    #[test]
    fn display_tools_need_sway_and_grim() {
        let (dir, r) = fake();
        touch(&dir.path().join("bin/sway"));
        assert!(!display_tools(&r));
        touch(&dir.path().join("bin/grim"));
        assert!(display_tools(&r));
    }

    #[cfg(unix)]
    #[test]
    fn every_tool_is_reported_only_when_it_is_installed_and_its_own_check_passes() {
        use std::os::unix::fs::PermissionsExt;
        for t in &TOOLS {
            let (dir, r) = fake();
            assert!(host_caps(&r, &SshCache::default(), Instant::now(), &|_| true).is_empty(), "{} without {}", t.cap, t.program);
            let program = dir.path().join("bin").join(t.program);
            let caps = |body: &str| {
                std::fs::write(&program, body).unwrap();
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
                host_caps(&r, &SshCache::default(), Instant::now(), &|key| probe_of(&r, key).is_some_and(|works| works()))
            };
            assert_eq!(caps(&format!("#!/bin/sh\n[ \"$*\" = \"{}\" ]\n", t.args.join(" "))), [t.cap]);
            assert!(caps("#!/bin/sh\nexit 1\n").is_empty(), "{} installed but not usable", t.cap);
        }
    }

    #[test]
    fn reads_within_the_interval_share_one_probe_even_from_many_threads() {
        let kept = Kept::default();
        let probes = std::sync::atomic::AtomicUsize::new(0);
        let probe = || vec![probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst).to_string()];
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| assert_eq!(kept.get(Duration::from_secs(3600), probe), ["0"]));
            }
        });
        assert_eq!(kept.get(Duration::ZERO, probe), ["1"], "an old reading is probed again");
    }

    #[test]
    fn repeated_gui_reads_do_not_probe_the_machine_each_time() {
        let runner = crate::runner::Runner::new(crate::store::Store::memory().unwrap(), vec![]);
        let started = Instant::now();
        let mut probed = std::collections::HashSet::new();
        for _ in 0..50 {
            crate::placing::candidates(&runner, 1, 2);
            probed.insert(SYSTEM.read.lock().unwrap().as_ref().unwrap().0);
        }
        let intervals = started.elapsed().as_secs() / crate::pressure::SAMPLE_EVERY.as_secs();
        assert!(probed.len() as u64 <= intervals + 2, "{} probes for 50 reads", probed.len());
    }

    #[test]
    fn a_tool_that_failed_is_checked_again_at_once_so_a_login_shows_up() {
        let cache = SshCache::default();
        let now = Instant::now();
        assert!(!cache.reach(GH_AUTH, now, &|_| false));
        assert!(cache.reach(GH_AUTH, now, &|_| true));
        assert!(cache.reach(GH_AUTH, now, &|_| false), "a working login is kept for the cache time");
    }

    #[test]
    fn each_ssh_host_in_the_config_is_a_cap() {
        let (_d, r) = fake();
        touch(&r.home.join(".ssh/config"));
        std::fs::write(r.home.join(".ssh/config"), "Host mac Spark\n  HostName 1.2.3.4\nHost *\n  User x\nhost spark\n").unwrap();
        assert_eq!(ssh_caps(&r), ["ssh:spark"]);
    }

    #[test]
    fn ram_is_read_from_meminfo() {
        let (dir, r) = fake();
        assert_eq!(ram_gb(&r), None);
        touch(&dir.path().join("proc/meminfo"));
        std::fs::write(dir.path().join("proc/meminfo"), "MemTotal:       16777216 kB\nMemFree: 1 kB\n").unwrap();
        assert_eq!(ram_gb(&r), Some(16));
    }

    #[cfg(unix)]
    #[test]
    fn ssh_probe_treats_a_cmd_exe_host_as_reachable_and_a_dead_one_as_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p.to_string_lossy().into_owned()
        };
        let cmd_exe = fake(
            "ssh-win",
            "#!/bin/sh\nfor last; do :; done\ncase \"$last\" in\n  'echo reachable') echo reachable; exit 0;;\n  *) echo \"'$last' is not recognized as an internal or external command,\"; exit 1;;\nesac\n",
        );
        let dead = fake("ssh-dead", "#!/bin/sh\nexit 255\n");
        let silent = fake("ssh-silent", "#!/bin/sh\nexit 0\n");
        assert!(ssh_connects_with(&cmd_exe, "win"));
        assert!(!ssh_connects_with(&dead, "win"));
        assert!(!ssh_connects_with(&silent, "win"));
        assert!(!ssh_connects_with("/no/such/ssh", "win"));
    }

    #[test]
    fn a_probe_that_panics_reports_the_cap_missing() {
        assert!(!guarded(|| panic!("probe broke")));
        assert!(guarded(|| true));
    }

    #[test]
    fn a_probe_that_runs_past_its_deadline_falls_back_without_blocking() {
        let started = Instant::now();
        let got = within(Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(600));
            1
        });
        assert_eq!(got, None);
        assert!(started.elapsed() < agent_core::testing::LOADED_CEILING);
    }

    #[test]
    fn the_system_probe_never_runs_ssh_itself_and_only_reads_the_cache() {
        let (_d, r) = fake();
        touch(&r.home.join(".ssh/config"));
        std::fs::write(r.home.join(".ssh/config"), "Host mac\n").unwrap();
        let cache = std::sync::Arc::new(SshCache::default());
        assert!(!caps_with(r.clone(), cache.clone(), Duration::from_secs(2)).contains(&MAC_SSH.to_string()));
        cache.reach("mac", Instant::now(), &|_| true);
        assert!(caps_with(r, cache, Duration::from_secs(2)).contains(&MAC_SSH.to_string()));
    }

    #[test]
    fn ssh_caps_need_the_alias_and_a_connection_and_are_cached_for_ten_minutes() {
        let (_d, r) = fake();
        let cache = SshCache::default();
        let now = Instant::now();
        assert!(!host_caps(&r, &cache, now, &|_| true).contains(&MAC_SSH.to_string()));
        touch(&r.home.join(".ssh/config"));
        std::fs::write(r.home.join(".ssh/config"), "Host mac\n  HostName 1.2.3.4\nHost win\n").unwrap();
        let calls = std::cell::Cell::new(0);
        let up = |a: &str| {
            calls.set(calls.get() + 1);
            a == "mac"
        };
        let caps = host_caps(&r, &cache, now, &up);
        assert!(caps.contains(&MAC_SSH.to_string()) && !caps.contains(&WIN_SSH.to_string()));
        assert_eq!(calls.get(), 2);
        host_caps(&r, &cache, now + Duration::from_secs(599), &up);
        assert_eq!(calls.get(), 2);
        host_caps(&r, &cache, now + Duration::from_secs(601), &up);
        assert_eq!(calls.get(), 4);
    }
}
