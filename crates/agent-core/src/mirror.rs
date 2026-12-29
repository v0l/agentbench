use ignore::WalkBuilder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

pub const KINDS: [&str; 2] = ["skills", "bin"];
pub const MARKER: &str = ".version";

static SKILLS: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn use_skills(dir: Option<PathBuf>) {
    *SKILLS.lock().unwrap_or_else(|e| e.into_inner()) = dir;
}

pub fn skills() -> Option<PathBuf> {
    SKILLS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn source(kind: &str) -> Option<PathBuf> {
    KINDS.contains(&kind).then(|| dirs::home_dir().map(|h| h.join(".agents").join(kind)))?
}

pub fn secret_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n == "secrets"
        || n == ".git"
        || n == ".env"
        || n.starts_with(".env.")
        || n.ends_with(".pem")
        || n.ends_with(".key")
        || n.starts_with("id_rsa")
        || n.starts_with("id_ed25519")
}

pub fn version_of(archive: &[u8]) -> String {
    Sha256::digest(archive).iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Packed {
    pub version: String,
    pub bytes: Vec<u8>,
    pub files: Vec<String>,
    pub skipped: Vec<String>,
}

fn secret_target(real: &Path, vault: Option<&Path>) -> bool {
    vault.is_some_and(|v| real.starts_with(v))
        || real.components().any(|c| matches!(c, Component::Normal(n) if secret_name(&n.to_string_lossy())))
}

pub const PROXY_DEFAULT: [&str; 7] = ["gh", "ssh", "scp", "kubectl", "docker", "helm", "virsh"];
pub const MEMORY_SHIM: &str = "agent-memory";
pub const SHIM: &str = r#"#!/bin/sh
if [ "${0##*/}" = docker ]; then
    local=
    IFS=:
    for d in $PATH; do
        if [ -x "$d/docker" ] && ! [ "$d/docker" -ef "$0" ]; then local=$d/docker; break; fi
    done
    unset IFS
    if [ -n "$local" ]; then
        "$local" version </dev/null >/dev/null 2>&1 && exec "$local" "$@"
        case " $(id -nG "$(id -un)") " in
        *" docker "*)
            if sg docker -c "'$local' version" </dev/null >/dev/null 2>&1; then
                cmd="exec '$local'"
                for a; do q=$(printf '%s.' "$a" | sed "s/'/'\\\\''/g"); cmd="$cmd '${q%.}'"; done
                exec sg docker -c "$cmd"
            fi ;;
        esac
    fi
fi
bin=${AGENTBENCH_PROXY_BIN:-}
[ -n "$bin" ] && [ ! -x "$bin" ] && bin=
exec "${bin:-agentbench-server}" node-proxy "${0##*/}" "$@"
"#;

pub fn pack(dir: &Path) -> Packed {
    pack_with(dir, &[])
}

pub fn pack_shims(dir: &Path, names: &[String]) -> Packed {
    let extra: Vec<(String, Vec<u8>)> = names.iter().map(|n| (n.clone(), SHIM.as_bytes().to_vec())).collect();
    pack_with(dir, &extra)
}

pub fn pack_with(dir: &Path, extra: &[(String, Vec<u8>)]) -> Packed {
    let mut bytes = Vec::new();
    let mut files = Vec::new();
    let skipped: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
    let vault = dirs::home_dir().and_then(|h| h.join(".agents").join("secrets").canonicalize().ok());
    let seen = skipped.clone();
    let root = dir.to_path_buf();
    let walk = WalkBuilder::new(dir)
        .standard_filters(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .hidden(false)
        .follow_links(true)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(move |e| {
            if secret_name(&e.file_name().to_string_lossy()) {
                return false;
            }
            let Ok(real) = e.path().canonicalize() else { return true };
            if secret_target(&real, vault.as_deref()) {
                let shown = e.path().strip_prefix(&root).unwrap_or(e.path()).display().to_string();
                seen.lock().unwrap_or_else(|x| x.into_inner()).push(shown);
                return false;
            }
            true
        })
        .build();
    for entry in walk.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(dir) else { continue };
        let Ok(body) = fs::read(entry.path()) else { continue };
        let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if extra.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let exec = executable(entry.path());
        add_entry(&mut bytes, &name, exec, &body);
        files.push(name);
    }
    let mut extra: Vec<&(String, Vec<u8>)> = extra.iter().collect();
    extra.sort();
    for (name, body) in extra {
        add_entry(&mut bytes, name, true, body);
        files.push(name.clone());
    }
    let skipped = skipped.lock().unwrap_or_else(|x| x.into_inner()).clone();
    Packed { version: version_of(&bytes), bytes, files, skipped }
}

fn add_entry(bytes: &mut Vec<u8>, name: &str, exec: bool, body: &[u8]) {
    bytes.extend_from_slice(&(name.len() as u32).to_be_bytes());
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(exec as u8);
    bytes.extend_from_slice(&(body.len() as u64).to_be_bytes());
    bytes.extend_from_slice(body);
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(_: &Path) -> bool {
    false
}

type Entry<'a> = (String, bool, &'a [u8]);

fn entries(bytes: &[u8]) -> Result<Vec<Entry<'_>>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    let short = || "a mirror archive that ends early".to_string();
    while at < bytes.len() {
        let n = u32::from_be_bytes(bytes.get(at..at + 4).ok_or_else(short)?.try_into().unwrap()) as usize;
        at += 4;
        let name = std::str::from_utf8(bytes.get(at..at + n).ok_or_else(short)?).map_err(|e| e.to_string())?;
        at += n;
        let exec = *bytes.get(at).ok_or_else(short)? != 0;
        at += 1;
        let len = u64::from_be_bytes(bytes.get(at..at + 8).ok_or_else(short)?.try_into().unwrap()) as usize;
        at += 8;
        let body = bytes.get(at..at + len).ok_or_else(short)?;
        at += len;
        out.push((name.to_string(), exec, body));
    }
    Ok(out)
}

fn clean(name: &str) -> Result<PathBuf, String> {
    let p = Path::new(name);
    if p.components().all(|c| matches!(c, Component::Normal(_))) && !name.is_empty() {
        Ok(p.to_path_buf())
    } else {
        Err(format!("{name:?} is not a path inside the mirror"))
    }
}

pub fn held(dest: &Path) -> Option<String> {
    fs::read_to_string(dest.join(MARKER)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn set_mode(path: &Path, _: u32) {
    if let Ok(m) = fs::metadata(path) {
        let mut p = m.permissions();
        p.set_readonly(false);
        let _ = fs::set_permissions(path, p);
    }
}

fn unlock(path: &Path) {
    set_mode(path, 0o755);
    if let Ok(read) = fs::read_dir(path) {
        for e in read.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                unlock(&e.path());
            }
        }
    }
}

fn lock_down(path: &Path) {
    if let Ok(read) = fs::read_dir(path) {
        for e in read.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                lock_down(&p);
            } else {
                let exec = executable(&p);
                set_mode(&p, if exec { 0o555 } else { 0o444 });
            }
        }
    }
    set_mode(path, 0o555);
}

pub fn unpack(dest: &Path, version: &str, bytes: &[u8]) -> Result<(), String> {
    if version_of(bytes) != version {
        return Err("a mirror archive whose hash is not its version".into());
    }
    let parts = entries(bytes)?;
    let parent = dest.parent().ok_or("a mirror folder with no parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let incoming = parent.join(format!(".{name}.incoming"));
    if incoming.exists() {
        unlock(&incoming);
        fs::remove_dir_all(&incoming).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&incoming).map_err(|e| e.to_string())?;
    let write = || -> io::Result<()> {
        for (rel, exec, body) in &parts {
            let rel = clean(rel).map_err(io::Error::other)?;
            let to = incoming.join(rel);
            if let Some(d) = to.parent() {
                fs::create_dir_all(d)?;
            }
            fs::write(&to, body)?;
            if *exec {
                set_mode(&to, 0o755);
            }
        }
        fs::write(incoming.join(MARKER), version)
    };
    if let Err(e) = write() {
        unlock(&incoming);
        let _ = fs::remove_dir_all(&incoming);
        return Err(e.to_string());
    }
    lock_down(&incoming);
    if dest.exists() {
        unlock(dest);
        fs::remove_dir_all(dest).map_err(|e| e.to_string())?;
    }
    fs::rename(&incoming, dest).map_err(|e| e.to_string())
}

pub fn path_with(bin: &Path, existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    let mut all = vec![bin.to_path_buf()];
    if let Some(p) = &existing {
        all.extend(std::env::split_paths(p));
    }
    std::env::join_paths(all).unwrap_or_else(|_| bin.as_os_str().to_os_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/SKILL.md"), "one").unwrap();
        fs::write(root.join("tool"), "#!/bin/sh\n").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_secrets_is_skipped_but_a_link_to_a_skill_elsewhere_is_packed() {
        let d = tempfile::tempdir().unwrap();
        let skills = d.path().join("skills");
        let secrets = d.path().join("secrets");
        let repo = d.path().join("repo/skill");
        fs::create_dir_all(&skills).unwrap();
        fs::create_dir_all(&secrets).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::write(secrets.join("token"), "hunter2").unwrap();
        fs::write(repo.join("SKILL.md"), "linked skill").unwrap();
        std::os::unix::fs::symlink(secrets.join("token"), skills.join("notes")).unwrap();
        std::os::unix::fs::symlink(&secrets, skills.join("docs")).unwrap();
        std::os::unix::fs::symlink(&repo, skills.join("agentee")).unwrap();
        let p = pack(&skills);
        assert!(p.files.contains(&"agentee/SKILL.md".to_string()), "{:?}", p.files);
        assert!(!p.files.iter().any(|f| f.starts_with("notes") || f.starts_with("docs")), "{:?}", p.files);
        assert!(!String::from_utf8_lossy(&p.bytes).contains("hunter2"));
        assert!(p.skipped.iter().any(|s| s.contains("notes")) && p.skipped.iter().any(|s| s.contains("docs")), "{:?}", p.skipped);
    }

    #[cfg(unix)]
    #[test]
    fn shims_are_added_as_executables_and_win_over_a_real_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("gh"), "real").unwrap();
        fs::write(d.path().join("keep"), "x").unwrap();
        let p = pack_shims(d.path(), &["gh".to_string(), "ssh".to_string()]);
        assert_eq!(p.files, vec!["keep", "gh", "ssh"]);
        let out = tempfile::tempdir().unwrap();
        let to = out.path().join("bin");
        unpack(&to, &p.version, &p.bytes).unwrap();
        assert_eq!(fs::read_to_string(to.join("gh")).unwrap(), SHIM);
        assert_eq!(fs::read_to_string(to.join("ssh")).unwrap(), SHIM);
        assert_eq!(fs::metadata(to.join("ssh")).unwrap().permissions().mode() & 0o111, 0o111);
        unlock(out.path());
    }

    #[cfg(unix)]
    #[test]
    fn the_docker_shim_runs_the_nodes_own_docker_and_proxies_only_without_one() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (shims, bin) = (d.path().join("shims"), d.path().join("bin"));
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let script = |path: PathBuf, body: &str| {
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(shims.join("docker"), SHIM.trim_start_matches("#!/bin/sh\n"));
        script(shims.join("gh"), SHIM.trim_start_matches("#!/bin/sh\n"));
        script(bin.join("agentbench-server"), "echo proxy \"$@\"");
        script(bin.join("gh"), "echo local");
        script(bin.join("id"), "case $1 in -un) echo me;; *) echo me $GROUPS_OF_ME;; esac");
        script(bin.join("sg"), "IN_GROUP=1 exec sh -c \"$3\"");
        let run = |name: &str, needs_group: bool, groups: &str, up: bool| {
            let ready = match (up, needs_group) {
                (false, _) => "false",
                (true, false) => "true",
                (true, true) => "[ -n \"$IN_GROUP\" ]",
            };
            script(bin.join("docker"), &format!("[ \"$1\" = version ] && {{ {ready}; exit; }}\nfor a; do printf '<%s>' \"$a\"; done"));
            let out = std::process::Command::new(name)
                .args(["run", "a b", "it's $HOME *", ""])
                .env_remove("AGENTBENCH_PROXY_BIN")
                .env("GROUPS_OF_ME", groups)
                .env("PATH", format!("{}:{}:/usr/bin:/bin", shims.display(), bin.display()))
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let local = "<run><a b><it's $HOME *><>";
        let proxied = |name: &str| format!("proxy node-proxy {name} run a b it's $HOME *");
        assert_eq!(run("docker", false, "", true), local);
        assert_eq!(run("docker", true, "docker", true), local);
        assert_eq!(run("docker", true, "video", true), proxied("docker"));
        assert_eq!(run("docker", false, "docker", false), proxied("docker"));
        assert_eq!(run("gh", false, "", true), proxied("gh"));
    }

    #[cfg(unix)]
    #[test]
    fn a_shim_whose_binary_is_gone_falls_back_to_agentbench_server_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("agentbench-server");
        fs::write(&fake, "#!/bin/sh\necho \"$@\"\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let shim = d.path().join("gh");
        fs::write(&shim, SHIM).unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new(&shim)
            .args(["pr", "view"])
            .env("AGENTBENCH_PROXY_BIN", d.path().join("agentbench-server (deleted)").to_string_lossy().as_ref())
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "node-proxy gh pr view");
        let kept = std::process::Command::new(&shim)
            .env("AGENTBENCH_PROXY_BIN", fake.to_string_lossy().as_ref())
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(kept.status.success(), "{:?}", String::from_utf8_lossy(&kept.stderr));
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), "node-proxy gh");
    }

    #[test]
    fn the_version_follows_the_content() {
        let d = tempfile::tempdir().unwrap();
        tree(d.path());
        let first = pack(d.path());
        assert_eq!(first.version, pack(d.path()).version);
        fs::write(d.path().join("a/SKILL.md"), "two").unwrap();
        assert_ne!(first.version, pack(d.path()).version);
    }

    #[test]
    fn secrets_and_ignored_files_are_not_packed() {
        let d = tempfile::tempdir().unwrap();
        tree(d.path());
        fs::create_dir_all(d.path().join("a/secrets")).unwrap();
        fs::write(d.path().join("a/secrets/token"), "hunter2").unwrap();
        fs::write(d.path().join(".env"), "K=V").unwrap();
        fs::write(d.path().join("deploy.pem"), "k").unwrap();
        fs::write(d.path().join(".gitignore"), "local.txt\n").unwrap();
        fs::write(d.path().join("local.txt"), "mine").unwrap();
        let p = pack(d.path());
        assert!(p.files.contains(&"a/SKILL.md".to_string()) && p.files.contains(&"tool".to_string()));
        assert!(!p.files.iter().any(|f| f.contains("secrets") || f.contains("env") || f.ends_with(".pem") || f == "local.txt"), "{:?}", p.files);
        assert!(!String::from_utf8_lossy(&p.bytes).contains("hunter2"));
    }

    #[cfg(unix)]
    #[test]
    fn unpacking_is_read_only_and_replaces_the_old_copy() {
        let src = tempfile::tempdir().unwrap();
        tree(src.path());
        let dest = tempfile::tempdir().unwrap();
        let to = dest.path().join("agents").join("skills");
        let p = pack(src.path());
        unpack(&to, &p.version, &p.bytes).unwrap();
        assert_eq!(held(&to).as_deref(), Some(p.version.as_str()));
        assert_eq!(fs::read_to_string(to.join("a/SKILL.md")).unwrap(), "one");
        assert!(fs::write(to.join("a/SKILL.md"), "x").is_err());
        assert!(fs::write(to.join("new"), "x").is_err());
        fs::write(src.path().join("a/SKILL.md"), "two").unwrap();
        let q = pack(src.path());
        unpack(&to, &q.version, &q.bytes).unwrap();
        assert_eq!(fs::read_to_string(to.join("a/SKILL.md")).unwrap(), "two");
        unlock(dest.path());
    }

    #[test]
    fn a_tampered_or_escaping_archive_is_refused() {
        let dest = tempfile::tempdir().unwrap();
        let to = dest.path().join("skills");
        assert!(unpack(&to, "deadbeef", b"x").is_err());
        let mut bytes = Vec::new();
        let name = "../evil";
        bytes.extend_from_slice(&(name.len() as u32).to_be_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&1u64.to_be_bytes());
        bytes.push(b'x');
        assert!(unpack(&to, &version_of(&bytes), &bytes).is_err());
        assert!(!dest.path().join("evil").exists());
    }
}
