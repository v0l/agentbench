use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const GPU: &str = "gpu";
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
pub const RAM_GB: &str = "ram_gb";

pub const ALL: [&str; 11] = [GPU, GPU_RUN, CUDA_TOOLS, ANDROID, MAC_SSH, WIN_SSH, DATA_DISK, CORE_DISK, FONTS, DISPLAY_TOOLS, GH_AUTH];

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

    fn on_path(&self, program: &str) -> bool {
        self.path.iter().any(|d| d.join(program).is_file())
    }
}

pub fn gpu(r: &Root) -> bool {
    std::fs::read_dir(r.at("/proc/driver/nvidia/gpus")).is_ok_and(|d| d.flatten().next().is_some())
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

pub fn gh_auth(r: &Root) -> bool {
    r.home.join(".config/gh/hosts.yml").is_file()
}

pub fn ram_gb(r: &Root) -> Option<u64> {
    let info = std::fs::read_to_string(r.at("/proc/meminfo")).ok()?;
    let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.split_whitespace().next()?.parse().ok()?;
    Some(kb / 1024 / 1024)
}

pub fn ssh_alias(r: &Root, alias: &str) -> bool {
    let config = std::fs::read_to_string(r.home.join(".ssh").join("config")).unwrap_or_default();
    crate::placement::ssh_aliases(&config).iter().any(|a| a.eq_ignore_ascii_case(alias))
}

pub const PROBE_COMMAND: &str = "echo reachable";

pub fn ssh_connects(alias: &str) -> bool {
    ssh_connects_with("ssh", alias)
}

pub fn ssh_connects_with(program: &str, alias: &str) -> bool {
    let child = std::process::Command::new(program)
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=2", "-o", "StrictHostKeyChecking=accept-new", alias, PROBE_COMMAND])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut said = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut out, &mut said);
                }
                return status.success() && said.contains("reachable");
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
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).get(alias).is_none_or(|(at, _)| now.duration_since(*at) >= SSH_CACHE)
    }

    pub fn reach(&self, alias: &str, now: Instant, probe: &dyn Fn(&str) -> bool) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ok)) = seen.get(alias)
            && now.duration_since(*at) < SSH_CACHE
        {
            return *ok;
        }
        let ok = probe(alias);
        seen.insert(alias.to_string(), (now, ok));
        ok
    }
}

pub fn guarded(f: impl FnOnce() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(false)
}

pub fn host_caps(r: &Root, cache: &SshCache, now: Instant, ssh: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let checks: [(&str, bool); 9] = [
        (GPU, guarded(|| gpu(r))),
        (GPU_RUN, guarded(|| gpu_run(r))),
        (CUDA_TOOLS, guarded(|| cuda_tools(r))),
        (ANDROID, guarded(|| android(r))),
        (DATA_DISK, guarded(|| data_disk(r))),
        (CORE_DISK, guarded(|| core_disk(r))),
        (FONTS, guarded(|| fonts(r))),
        (DISPLAY_TOOLS, guarded(|| display_tools(r))),
        (GH_AUTH, guarded(|| gh_auth(r))),
    ];
    out.extend(checks.into_iter().filter(|(_, ok)| *ok).map(|(n, _)| n.to_string()));
    for (cap, alias) in [(MAC_SSH, "mac"), (WIN_SSH, "win")] {
        if guarded(|| ssh_alias(r, alias) && cache.reach(alias, now, ssh)) {
            out.push(cap.to_string());
        }
    }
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

fn refresh_ssh_in_background(r: &Root) -> Option<std::thread::JoinHandle<()>> {
    use std::sync::atomic::Ordering;
    let cache = ssh_cache();
    let now = Instant::now();
    let due: Vec<&str> = ["mac", "win"].into_iter().filter(|a| ssh_alias(r, a) && cache.stale(a, now)).collect();
    if due.is_empty() || REFRESHING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let cold = due.iter().any(|a| cache.peek(a).is_none());
    let due: Vec<String> = due.into_iter().map(String::from).collect();
    let handle = std::thread::spawn(move || {
        let threads: Vec<_> = due
            .into_iter()
            .map(|alias| {
                let cache = cache.clone();
                std::thread::spawn(move || {
                    cache.reach(&alias, Instant::now(), &ssh_connects);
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

pub fn system_caps() -> Vec<String> {
    let root = Root::system();
    if let Some(first) = refresh_ssh_in_background(&root) {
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
        assert!(!gpu(&r));
        std::fs::create_dir_all(dir.path().join("proc/driver/nvidia/gpus/0000:01:00.0")).unwrap();
        assert!(gpu(&r));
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

    #[test]
    fn gh_auth_is_a_hosts_file() {
        let (_d, r) = fake();
        assert!(!gh_auth(&r));
        touch(&r.home.join(".config/gh/hosts.yml"));
        assert!(gh_auth(&r));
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
