use super::*;

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(ok.success(), "{args:?}");
}

fn finished(store: &Store, merge: &Merge, command: &str) -> Gate {
    loop {
        match check(store, merge, command).unwrap() {
            Gate::Running(_) => std::thread::sleep(Duration::from_millis(20)),
            done => return done,
        }
    }
}

#[test]
fn the_gate_tests_only_the_crates_the_branch_changed() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let write = |file: &str, text: &str| {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"low\", \"other\"]\n");
    for name in ["low", "other"] {
        write(&format!("{name}/Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"));
        write(&format!("{name}/src/lib.rs"), "");
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["checkout", "-qb", "work"]);
    write("low/src/new.rs", "");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "new"]);
    git(&repo, &["checkout", "-q", "main"]);
    let store = Store::open(&dir.path().join("db")).unwrap();
    store.set_setting(crate::target_dirs::ROOT_SETTING, &dir.path().to_string_lossy()).unwrap();
    let project = store.add_project("demo", &repo.to_string_lossy(), Some("main"), None).unwrap();
    let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let ran = dir.path().join("ran");
    let command = format!("cargo() {{ echo \"$*\" >> {}; }}; true && cargo test --workspace", ran.display());

    assert_eq!(finished(&store, &merge, &command), Gate::Green);
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "test -p low\n");
}

#[test]
fn the_gate_runs_once_on_the_merged_result_and_reports_red() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    std::fs::write(repo.join("a"), "a").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "a"]);
    git(&repo, &["checkout", "-qb", "work"]);
    std::fs::write(repo.join("b"), "b").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "b"]);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("c"), "c").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "c"]);
    let store = Store::open(&dir.path().join("db")).unwrap();
    store.set_setting(crate::target_dirs::ROOT_SETTING, &dir.path().to_string_lossy()).unwrap();
    let project = store.add_project("demo", &repo.to_string_lossy(), Some("main"), None).unwrap();
    let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let ran = dir.path().join("ran");
    let command = format!("test -f b && test -f c && echo x >> {}", ran.display());

    assert!(matches!(check(&store, &merge, &command).unwrap(), Gate::Running(_)));
    assert_eq!(finished(&store, &merge, &command), Gate::Green);
    assert_eq!(finished(&store, &merge, &command), Gate::Green);
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n");

    std::fs::write(repo.join("d"), "d").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "d"]);
    let Gate::Red(why) = finished(&store, &merge, "echo 'FAIL [ 1.0s] demo it_breaks'; false") else { panic!("red") };
    assert!(why.contains("it_breaks"), "{why}");
}
