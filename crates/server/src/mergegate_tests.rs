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
            Gate::Running(_) | Gate::Queued(_) => std::thread::sleep(Duration::from_millis(20)),
            done => return done,
        }
    }
}

fn branch_to_merge(dir: &Path) -> (Store, Project, PathBuf, String) {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    std::fs::write(repo.join("a"), "a").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "a"]);
    git(&repo, &["checkout", "-qb", "work"]);
    std::fs::write(repo.join("b"), dir.to_string_lossy().as_bytes()).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "b"]);
    git(&repo, &["checkout", "-q", "main"]);
    let store = Store::open(&dir.join("db")).unwrap();
    store.set_setting(crate::target_dirs::ROOT_SETTING, &dir.to_string_lossy()).unwrap();
    let project = store.add_project("demo", &repo.to_string_lossy(), Some("main"), None).unwrap();
    let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
    (store, project, repo, tip)
}

fn gate_of(command: &str) -> (Gate, Store, Project) {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let gate = finished(&store, &merge, command);
    (gate, store, project)
}

fn fake_cargo(full: &str, alone: &str) -> String {
    format!("cargo() {{ case \"$*\" in *--exact*|*' -E '*) {alone};; *) {full}; false;; esac; }}; ")
}

#[test]
fn a_test_that_passes_alone_is_load_flaky_and_does_not_send_the_branch_back() {
    let cargo = fake_cargo("echo 'test a::slow ... FAILED'", "echo 'test a::slow ... ok'");
    let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
    assert_eq!(gate, Gate::Green(Vec::new()));
    let feed = store.autopilot_log(10).unwrap();
    assert!(feed.iter().any(|l| l.text.contains("load flaky") && l.text.contains("a::slow")), "{feed:?}");
}

#[test]
fn a_nextest_timeout_that_passes_alone_is_load_flaky() {
    let cargo = fake_cargo(
        "echo '     TIMEOUT [ 300.007s] ( 7/12) demo::it a::stuck'",
        "case \"$*\" in *'binary_id(=demo::it) & test(=a::stuck)'*) echo ' PASS [ 0.1s] demo::it a::stuck';; *) false;; esac",
    );
    let (gate, ..) = gate_of(&format!("{cargo}cargo nextest run --workspace"));
    assert_eq!(gate, Gate::Green(Vec::new()));
}

#[test]
fn a_red_gate_names_the_real_failure_and_the_load_flaky_one() {
    let cargo = fake_cargo(
        "echo 'test a::broken ... FAILED'; echo 'test a::slow ... FAILED'",
        "case \"$*\" in *a::slow*) echo 'test a::slow ... ok';; *) if [ -f b ]; then echo 'test a::broken ... FAILED'; false; else echo 'test a::broken ... ok'; fi;; esac",
    );
    let (gate, ..) = gate_of(&format!("{cargo}cargo test"));
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("real, failed alone too: a::broken"), "{why}");
    assert!(why.contains("load flaky, passed alone: a::slow"), "{why}");
}

#[test]
fn a_test_that_already_fails_on_the_default_branch_merges_is_named_and_filed_once() {
    let cargo = fake_cargo("echo 'test a::old ... FAILED'", "echo 'test a::old ... FAILED'; false");
    let command = format!("{cargo}cargo test");
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let old = Gate::Green(vec!["a::old".into()]);
    assert_eq!(finished(&store, &merge, &command), old);
    std::fs::write(repo.join("d"), "d").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "d"]);
    assert_eq!(finished(&store, &merge, &command), old);
    let filed: Vec<String> = store.issues().unwrap().into_iter().map(|i| i.title).collect();
    assert_eq!(filed, ["Test fails on the default branch: a::old"]);
}

#[test]
fn the_old_failures_of_a_gate_run_share_one_issue_and_only_new_ones_are_filed_later() {
    let cargo = fake_cargo(
        "cat names | while read n; do echo \"test $n ... FAILED\"; done",
        "for n in a::one a::two a::three; do case \"$*\" in *$n*) echo \"test $n ... FAILED\";; esac; done; false",
    );
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, _) = branch_to_merge(dir.path());
    let run = |names: &str| {
        std::fs::write(repo.join("names"), names).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "names"]);
        let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
        let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
        finished(&store, &merge, &format!("{cargo}cargo test"));
        let mut filed = store.issues().unwrap();
        filed.sort_by_key(|i| i.id);
        filed
    };
    let filed = run("a::one\na::two\n");
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(filed[0].title, "2 tests fail on the default branch: a::one and 1 more");
    assert!(filed[0].body.contains("- `a::one`\n- `a::two`"), "{}", filed[0].body);
    assert_eq!(run("a::two\na::one\n").len(), 1);
    let filed = run("a::one\na::two\na::three\n");
    assert_eq!(filed.len(), 2, "{filed:?}");
    assert_eq!(filed[1].title, "Test fails on the default branch: a::three");
    assert!(!filed[1].body.contains("a::one"), "{}", filed[1].body);
}

#[test]
fn a_test_that_fails_only_with_the_branch_still_blocks() {
    let cargo = fake_cargo(
        "echo 'test a::old ... FAILED'; echo 'test a::new ... FAILED'",
        "case \"$*\" in *a::old*) echo 'test a::old ... FAILED'; false;; *) if [ -f b ]; then echo 'test a::new ... FAILED'; false; else echo 'test a::new ... ok'; fi;; esac",
    );
    let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("real, failed alone too: a::new\n"), "{why}");
    assert!(why.contains("already failing on the default branch: a::old"), "{why}");
    assert_eq!(store.issues().unwrap().len(), 1);
}

#[test]
fn a_crash_without_a_test_name_stays_red() {
    let cargo = fake_cargo(
        "echo 'test a::slow ... FAILED'; echo \"  process didn't exit successfully (signal: 11)\"",
        "echo 'test a::slow ... ok'",
    );
    let (gate, ..) = gate_of(&format!("{cargo}cargo test"));
    assert!(matches!(gate, Gate::Red(_)), "{gate:?}");
}

#[test]
fn a_step_after_a_load_flaky_one_still_runs_and_can_fail() {
    let cargo = fake_cargo("echo 'test a::slow ... FAILED'", "echo 'test a::slow ... ok'");
    let (gate, ..) = gate_of(&format!("{cargo}cargo test && echo 'error[E0001]: later'; false"));
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("E0001"), "{why}");
}

#[test]
fn the_gate_tests_only_the_crates_the_branch_changed() {
    let members = [("low", ""), ("other", "")];
    assert_eq!(gate_ran(&members, &[], "low/src/new.rs"), "test --no-fail-fast -p low\n");
}

#[test]
fn the_gate_leaves_out_a_dependent_that_ci_never_tests() {
    let members = [("lnvps_api", ""), ("lnvps_e2e", "lnvps_api = { path = \"../lnvps_api\" }\n")];
    let ci = [
        (".github/workflows/build.yml", "jobs:\n  t:\n    steps:\n      - run: cargo test --locked --package lnvps_api -- --test-threads=1\n"),
        (".github/workflows/e2e.yml", "jobs:\n  t:\n    steps:\n      - run: ./scripts/run-e2e.sh\n"),
    ];
    assert_eq!(gate_ran(&members, &ci, "lnvps_api/src/new.rs"), "test --no-fail-fast -p lnvps_api\n");
    assert_eq!(gate_ran(&members, &ci, "lnvps_e2e/src/new.rs"), "test --no-fail-fast -p lnvps_e2e\n");
    assert_eq!(gate_ran(&members, &ci, "scripts/x.sh"), "test --no-fail-fast -p lnvps_api\n");
    assert_eq!(gate_ran(&members, &[], "lnvps_api/src/new.rs"), "test --no-fail-fast -p lnvps_api -p lnvps_e2e\n");
}

fn gate_ran(members: &[(&str, &str)], files: &[(&str, &str)], change: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let write = |file: &str, text: &str| {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let names: Vec<String> = members.iter().map(|(name, _)| format!("\"{name}\"")).collect();
    write("Cargo.toml", &format!("[workspace]\nresolver = \"2\"\nmembers = [{}]\n", names.join(", ")));
    for (name, deps) in members {
        write(&format!("{name}/Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}"));
        write(&format!("{name}/src/lib.rs"), "");
    }
    for (file, text) in files {
        write(file, text);
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["checkout", "-qb", "work"]);
    write(change, "");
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

    assert_eq!(finished(&store, &merge, &command), Gate::Green(Vec::new()));
    std::fs::read_to_string(&ran).unwrap()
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
    assert_eq!(finished(&store, &merge, &command), Gate::Green(Vec::new()));
    assert_eq!(finished(&store, &merge, &command), Gate::Green(Vec::new()));
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n");

    std::fs::write(repo.join("d"), "d").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "d"]);
    let Gate::Red(why) = finished(&store, &merge, "echo 'FAIL [ 1.0s] demo it_breaks'; false") else { panic!("red") };
    assert!(why.contains("it_breaks"), "{why}");
}

#[test]
fn a_database_unreachable_on_both_trees_is_a_setup_failure_and_files_nothing() {
    for said in UNREACHABLE {
        let fail = format!("echo '{said}'; echo 'test a::db ... FAILED'; false");
        let cargo = fake_cargo(&fail, &fail);
        let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
        let Gate::SetupFailed(why) = gate else { panic!("{said}: {gate:?}") };
        assert!(why.contains("unreachable") && why.contains("a::db"), "{why}");
        assert!(store.issues().unwrap().is_empty(), "{said}: no issue for a missing database");
    }
}

#[test]
fn a_pool_timeout_only_the_branch_has_is_a_real_failure() {
    let cargo = fake_cargo(
        "echo 'test a::db ... FAILED'",
        "if [ -f b ]; then echo PoolTimedOut; echo 'test a::db ... FAILED'; false; else echo 'test a::db ... ok'; fi",
    );
    let (gate, ..) = gate_of(&format!("{cargo}cargo test"));
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("real, failed alone too: a::db"), "{why}");
}

#[test]
fn a_gate_whose_setup_fails_is_a_setup_failure_and_the_tests_do_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let ran = dir.path().join("ran");
    set_setup_command(&store, project.id, "echo 'db did not start' >&2; exit 1").unwrap();
    let gate = finished(&store, &merge, &format!("touch {}", ran.display()));
    let Gate::SetupFailed(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("db did not start") && why.contains("gate setup"), "{why}");
    assert!(!ran.exists(), "the tests must not run when setup fails");
}

#[test]
fn a_gate_setup_export_reaches_the_tests() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    set_setup_command(&store, project.id, "echo 'export YALR_TEST_DATABASE_URL=mysql://root:root@127.0.0.1:3307'").unwrap();
    let gate = finished(&store, &merge, "test \"$YALR_TEST_DATABASE_URL\" = mysql://root:root@127.0.0.1:3307");
    assert_eq!(gate, Gate::Green(Vec::new()));
}

#[test]
fn a_gate_setup_command_is_trimmed_and_cleared() {
    let store = Store::memory().unwrap();
    set_setup_command(&store, 1, "  scripts/test-db.sh  ").unwrap();
    assert_eq!(setup_command(&store, 1).as_deref(), Some("scripts/test-db.sh"));
    set_setup_command(&store, 1, "   ").unwrap();
    assert_eq!(setup_command(&store, 1), None);
}
