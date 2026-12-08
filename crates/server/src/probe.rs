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
    ALL.contains(&cap) || cap.starts_with("ram_gb:")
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

pub fn ssh_connects(alias: &str) -> bool {
    let child = std::process::Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=1", "-o", "StrictHostKeyChecking=accept-new", alias, "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < Duration::from_secs(3) => std::thread::sleep(Duration::from_millis(50)),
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

pub fn host_caps(r: &Root, cache: &SshCache, now: Instant, ssh: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let checks: [(&str, bool); 9] = [
        (GPU, gpu(r)),
        (GPU_RUN, gpu_run(r)),
        (CUDA_TOOLS, cuda_tools(r)),
        (ANDROID, android(r)),
        (DATA_DISK, data_disk(r)),
        (CORE_DISK, core_disk(r)),
        (FONTS, fonts(r)),
        (DISPLAY_TOOLS, display_tools(r)),
        (GH_AUTH, gh_auth(r)),
    ];
    out.extend(checks.into_iter().filter(|(_, ok)| *ok).map(|(n, _)| n.to_string()));
    for (cap, alias) in [(MAC_SSH, "mac"), (WIN_SSH, "win")] {
        if ssh_alias(r, alias) && cache.reach(alias, now, ssh) {
            out.push(cap.to_string());
        }
    }
    if let Some(gb) = ram_gb(r) {
        out.push(format!("{RAM_GB}:{gb}"));
    }
    out
}

static CACHE: std::sync::OnceLock<SshCache> = std::sync::OnceLock::new();
static LAST: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);

pub fn system_caps() -> Vec<String> {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, caps)) = last.as_ref()
        && at.elapsed() < Duration::from_secs(60)
    {
        return caps.clone();
    }
    let caps = host_caps(&Root::system(), CACHE.get_or_init(SshCache::default), Instant::now(), &ssh_connects);
    *last = Some((Instant::now(), caps.clone()));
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
