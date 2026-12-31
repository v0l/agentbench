#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

const JAR_SHA256: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
const CENTRAL: &str = "repo1.maven.org/maven2/a/b/1/b-1.jar";

fn fetch(dir: &Path, path: &str, curl: &str) -> Output {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("curl");
    fs::write(
        &fake,
        format!(
            "#!/usr/bin/env bash\nfor url; do :; done\nwhile [ \"$1\" != -o ]; do shift; done\nout=$2\necho \"$url\" >> '{}'\n{curl}\n",
            dir.join("urls").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let list = dir.join("list");
    fs::write(&list, format!("{JAR_SHA256}  {path}\n")).unwrap();
    Command::new("bash")
        .arg(root.join("packaging/android/fetch-jars.sh"))
        .arg(&list)
        .arg(dir.join("maven"))
        .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
        .output()
        .unwrap()
}

fn urls(dir: &Path) -> usize {
    fs::read_to_string(dir.join("urls")).unwrap().lines().count()
}

#[test]
fn a_rate_limited_maven_central_falls_back_to_the_mirror() {
    let dir = tempfile::tempdir().unwrap();
    let curl = "case $url in https://repo1.maven.org/*) exit 22 ;; esac\nprintf hello > \"$out\"";
    let got = fetch(dir.path(), CENTRAL, curl);
    assert!(got.status.success(), "{}", String::from_utf8_lossy(&got.stderr));
    assert_eq!(fs::read_to_string(dir.path().join("maven").join(CENTRAL)).unwrap(), "hello");
    assert_eq!(urls(dir.path()), 2);
    assert!(fetch(dir.path(), CENTRAL, "exit 22").status.success());
    assert_eq!(urls(dir.path()), 2, "a cached jar was fetched again");
}

#[test]
fn a_jar_with_the_wrong_hash_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!fetch(dir.path(), CENTRAL, "printf evil > \"$out\"").status.success());
    assert!(!dir.path().join("maven").join(CENTRAL).exists());
}

#[test]
fn a_host_with_no_mirror_that_refuses_fails_the_build() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!fetch(dir.path(), "maven.google.com/a/b/1/b-1.jar", "exit 22").status.success());
    assert_eq!(urls(dir.path()), 1);
}
