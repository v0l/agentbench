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

#[cfg(target_os = "linux")]
#[test]
fn a_gate_run_first_deletes_its_build_dir_when_over_the_cap() {
    use std::os::fd::AsRawFd;
    let exe = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    store.set_setting(crate::disk::MERGE_MAX_GB, "1").unwrap();
    let target = dir.path().join("demo-merge");
    std::fs::create_dir(&target).unwrap();
    let big = std::fs::File::create(target.join("big")).unwrap();
    assert_eq!(unsafe { libc::posix_fallocate(big.as_raw_fd(), 0, (1 << 30) + 4096) }, 0);
    drop(big);
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let gate = finished(&store, &merge, "true");
    assert!(matches!(gate, Gate::Green(_)), "{gate:?}");
    assert!(!target.join("big").exists());
    let feed = store.autopilot_log(10).unwrap();
    assert!(feed.iter().any(|e| e.text.contains("merge gate cap")), "{feed:?}");
}

#[test]
fn a_ci_lint_step_that_fails_only_on_the_branch_makes_the_gate_red() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, _) = branch_to_merge(dir.path());
    std::fs::write(repo.join("cargo"), "#!/bin/sh\n[ ! -f b ] || { echo 'error[fmt]: b is not formatted'; exit 1; }\n").unwrap();
    assert!(std::process::Command::new("chmod").arg("+x").arg(repo.join("cargo")).status().unwrap().success());
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "cargo"]);
    git(&repo, &["checkout", "-q", "work"]);
    git(&repo, &["merge", "-q", "--no-edit", "main"]);
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(
        repo.join(".github/workflows/ci.yml"),
        "on: [push]\nenv:\n  PATH: .:/usr/bin:/bin\njobs:\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo fmt --check\n  win:\n    runs-on: windows-latest\n    steps: []\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "ci"]);
    git(&repo, &["checkout", "-q", "main"]);
    let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let gate = finished(&store, &merge, "true");
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("cargo fmt --check") && why.contains("b is not formatted"), "{why}");
    let feed = store.autopilot_log(10).unwrap();
    assert!(feed.iter().any(|l| l.text.contains("windows-latest") && l.text.contains("cannot cover")), "{feed:?}");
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

const CARGO_RED: &str = "running 4 tests
test tests::calm - should panic ... FAILED
test tests::equal ... FAILED
test tests::model ... FAILED
test tests::fine ... ok

failures:

---- tests::calm stdout ----
note: test did not panic as expected at src/lib.rs:16:8
---- tests::equal stdout ----
some output

thread 'tests::equal' (1335812) panicked at src/lib.rs:6:9:
assertion `left == right` failed: the sum is off
  left: 2
 right: 3
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

---- tests::model stdout ----
Error: \"no model file\"


failures:
    tests::calm
    tests::equal
    tests::model

test result: FAILED. 1 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

const NEXTEST_RED: &str = "    Starting 4 tests across 1 binary
        FAIL [   0.009s] (1/4) demo tests::calm
  stdout ───

    running 1 test
    test tests::calm - should panic ... FAILED

    failures:

    ---- tests::calm stdout ----
    note: test did not panic as expected at src/lib.rs:16:8

    failures:
        tests::calm

    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s


        PASS [   0.011s] (2/4) demo tests::fine
        FAIL [   0.011s] (3/4) demo tests::model
  stdout ───

    running 1 test
    test tests::model ... FAILED

    failures:

    failures:
        tests::model

    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s

  stderr ───
    Error: \"no model file\"

        FAIL [   0.011s] (4/4) demo tests::equal
  stdout ───

    running 1 test
    some output
    test tests::equal ... FAILED

    failures:

    failures:
        tests::equal

    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s

  stderr ───

    thread 'tests::equal' (1335933) panicked at src/lib.rs:6:9:
    assertion `left == right` failed: the sum is off
      left: 2
     right: 3
    note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

────────────
     Summary [   0.012s] 4 tests run: 1 passed, 3 failed, 0 skipped
        FAIL [   0.009s] (1/4) demo tests::calm
        FAIL [   0.011s] (3/4) demo tests::model
        FAIL [   0.011s] (4/4) demo tests::equal
error: test run failed
";

#[test]
fn each_failed_test_is_found_once_with_what_it_said() {
    for (text, binary) in [(CARGO_RED, ""), (NEXTEST_RED, "demo ")] {
        let tests = failed_tests(text);
        assert_eq!(tests.len(), 3, "{tests:?}");
        let said = assertions(tests.iter().map(|t| (t, text)));
        for (name, line) in [
            ("calm", "note: test did not panic as expected at src/lib.rs:16:8"),
            ("model", "Error: \"no model file\""),
        ] {
            assert!(said.contains(&format!("{binary}tests::{name} said:\n{line}\n")), "{said}");
        }
        let equal = said.split(&format!("{binary}tests::equal said:\n")).nth(1).unwrap();
        assert!(equal.contains("panicked at src/lib.rs:6:9:\nassertion `left == right` failed: the sum is off\nleft: 2\nright: 3\n"), "{said}");
        assert!(!said.contains("RUST_BACKTRACE") && !said.contains("some output"), "{said}");
    }
}

#[test]
fn a_failed_test_that_never_panicked_shows_the_end_of_its_output() {
    let text = "     TIMEOUT [ 300.007s] ( 7/12) demo::it a::stuck\n  stdout ───\n    waiting for the lock\n────────────\n";
    let said = assertions(failed_tests(text).iter().map(|t| (t, text)));
    assert!(said.contains("demo::it a::stuck said:\n") && said.contains("waiting for the lock"), "{said}");
}

#[test]
fn many_failed_tests_each_keep_their_assertion() {
    let names: Vec<String> = (0..60).map(|n| format!("a::t{n}")).collect();
    let text: String = names
        .iter()
        .map(|n| format!("test {n} ... FAILED\n"))
        .chain(names.iter().map(|n| format!("---- {n} stdout ----\nthread '{n}' (1) panicked at a.rs:1:1:\nwrong in {n}\n{}", "more\n".repeat(100))))
        .collect();
    let said = assertions(failed_tests(&text).iter().map(|t| (t, text.as_str())));
    assert!(names.iter().all(|n| said.contains(&format!("wrong in {n}\n"))), "{said}");
    assert!(said.lines().count() <= names.len() * (LEAST_SAID + 1), "{}", said.lines().count());
}

#[test]
fn a_red_gate_carries_the_assertion_even_when_it_is_far_from_the_end_of_the_log() {
    let panic = "echo '---- a::broken stdout ----'; echo \"thread 'a::broken' (7) panicked at src/a.rs:6:9:\"; echo 'the desk is empty'";
    let noise = "i=0; while [ $i -lt 100 ]; do echo noise; i=$((i+1)); done";
    let red = format!("echo 'test a::broken ... FAILED'; {panic}; {noise}");
    let real = fake_cargo(&red, &format!("if [ -f b ]; then {red}; false; else echo 'test a::broken ... ok'; fi"));
    let crashed = fake_cargo(&format!("{red}; echo \"  process didn't exit successfully\""), "false");
    for cargo in [real, crashed] {
        let (gate, ..) = gate_of(&format!("{cargo}cargo test"));
        let Gate::Red(why) = gate else { panic!("{gate:?}") };
        assert!(why.contains("a::broken said:\nthread 'a::broken' (7) panicked at src/a.rs:6:9:\nthe desk is empty\n"), "{why}");
        assert!(why.contains("not readable from a worker node"), "{why}");
    }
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
        assert!(why.contains("setup error") && why.contains("a::db"), "{why}");
        assert!(store.issues().unwrap().is_empty(), "{said}: no issue for a missing database");
    }
}

fn panicking(name: &str, said: &str) -> String {
    format!("echo 'test {name} ... FAILED'; echo; echo '---- {name} stdout ----'; echo \"thread '{name}' (1) panicked at src/a.rs:1:1:\"; echo '{said}'")
}

#[test]
fn a_test_that_finds_the_gpu_full_or_lost_is_a_setup_failure_and_files_nothing() {
    let recorded = [
        "called `Result::unwrap()` on an `Err` value: RequestDeviceError { inner: Core(Device(OutOfMemory)) }",
        "a device: RequestDeviceError { inner: Core(Device(Lost)) }",
        "wgpu error: Out of Memory",
        "  left: Some(\"3D not drawn: the GPU is out of memory\")",
    ];
    for said in recorded.into_iter().chain(GPU_STARVED) {
        let fail = panicking("a::gpu", said);
        for on_base in ["echo 'test a::gpu ... ok'".to_string(), format!("{fail}; false")] {
            let cargo = fake_cargo(&fail, &format!("if [ -f b ]; then {fail}; false; else {on_base}; fi"));
            let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
            let Gate::SetupFailed(why) = gate else { panic!("{said}: {gate:?}") };
            assert!(why.contains("GPU was out of memory or lost") && why.contains("a::gpu") && why.contains(said.trim()), "{why}");
            assert!(store.issues().unwrap().is_empty(), "{said}: no issue for a full GPU");
        }
    }
}

#[test]
fn a_real_failure_beside_a_full_gpu_is_red_and_names_only_the_real_one() {
    let (gpu, broken) = (panicking("a::gpu", "Core(Device(OutOfMemory))"), panicking("a::broken", "left is not right"));
    let cargo = fake_cargo(
        &format!("{gpu}; {broken}"),
        &format!("case \"$*\" in *a::gpu*) {gpu}; false;; *) if [ -f b ]; then {broken}; false; else echo 'test a::broken ... ok'; fi;; esac"),
    );
    let (gate, ..) = gate_of(&format!("{cargo}cargo test"));
    let Gate::Red(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("real, failed alone too: a::broken\n"), "{why}");
    assert!(why.contains("not judged, the GPU was out of memory or lost: a::gpu\n"), "{why}");
}

#[test]
fn a_full_gpu_on_the_default_branch_neither_excuses_the_branch_nor_files_an_issue() {
    let (full, silent) = (panicking("a::silent", "Core(Device(OutOfMemory))"), panicking("a::silent", "alpha test requires GPU"));
    let cargo = fake_cargo(&silent, &format!("if [ -f b ]; then {silent}; else {full}; fi; false"));
    let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
    let Gate::SetupFailed(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("a::silent"), "{why}");
    assert!(store.issues().unwrap().is_empty());

    let gpu = panicking("a::gpu", "Core(Device(Lost))");
    let cargo = fake_cargo(&format!("{gpu}; {silent}"), &format!("case \"$*\" in *a::gpu*) {gpu};; *) {silent};; esac; false"));
    let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
    assert!(matches!(gate, Gate::SetupFailed(_)), "{gate:?}");
    assert!(store.issues().unwrap().is_empty(), "a test that failed while the GPU was full is not filed as broken");
}

#[test]
fn the_gate_tests_with_the_graphics_driver_ci_uses_unless_the_setup_says_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, _) = branch_to_merge(dir.path());
    let icd = dir.path().join("lvp.json");
    std::fs::write(&icd, "{}").unwrap();
    git(&repo, &["checkout", "-q", "work"]);
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let workflow = format!("on: [push]\nenv:\n  VK_ICD_FILENAMES: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n", icd.display());
    std::fs::write(repo.join(".github/workflows/ci.yml"), workflow.replace("ubuntu", std::env::consts::OS)).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "ci"]);
    git(&repo, &["checkout", "-q", "main"]);
    let tip = crate::git::log_one(&repo, &["rev-parse", "work"]).unwrap();
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let wants = |value: &str| format!("test \"$VK_ICD_FILENAMES\" = '{value}'");
    assert_eq!(finished(&store, &merge, &wants(&icd.to_string_lossy())), Gate::Green(Vec::new()));
    set_setup_command(&store, project.id, "echo 'export VK_ICD_FILENAMES=/own.json'").unwrap();
    store.set_setting(&format!("merge_gate/{}/work", project.id), "").unwrap();
    assert_eq!(finished(&store, &merge, &wants("/own.json")), Gate::Green(Vec::new()));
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

const TOOLCHAIN_SWAPPED: [&str; 8] = [
    "error[E0463]: can't find crate for `std`\n\nerror: could not compile `p` (bin \"p\") due to 1 previous error",
    "error[E0514]: found crate `serde` compiled by an incompatible version of rustc\n\nerror: could not compile `p` (bin \"p\") due to 1 previous error",
    "sccache: cannot find binary path",
    "error: the self-contained linker was requested, but it wasn't found in the target's sysroot, or in rustc's sysroot\n\nerror: could not compile `p` (bin \"p\") due to 1 previous error",
    "  = note: lld-wrapper: could not exec rust-lld: No such file or directory (os error 2)\n\nerror: could not compile `p` (bin \"p\") due to 1 previous error",
    "error: process didn't exit successfully: `rustc -vV` (exit status: 1)\n--- stderr\nerror: the 'rustc' binary, normally provided by the 'rustc' component, is not applicable to the 'stable-x86_64-unknown-linux-gnu' toolchain",
    "error: the 'cargo' binary, normally provided by the 'cargo' component, is not applicable to the 'stable-x86_64-unknown-linux-gnu' toolchain",
    "error: process didn't exit successfully: `/t/bin/rustc -vV` (exit status: 127)\n--- stderr\n/t/bin/rustc: error while loading shared libraries: librustc_driver-4f6ebaf8368ebbbd.so: cannot open shared object file: No such file or directory",
];

fn gate_that_says(text: &str, then: &str) -> (Gate, usize) {
    let dir = tempfile::tempdir().unwrap();
    let (said, runs, script) = (dir.path().join("said"), dir.path().join("runs"), dir.path().join("script"));
    std::fs::write(&said, text).unwrap();
    let body = format!("echo x >> '{1}'\n[ $(wc -l < '{1}') -gt 1 ] && {then} && exit 0\ncat '{0}'\nexit 101\n", said.display(), runs.display());
    std::fs::write(&script, body).unwrap();
    let (gate, ..) = gate_of(&format!("sh '{}'", script.display()));
    (gate, std::fs::read_to_string(&runs).unwrap().lines().count())
}

#[test]
fn a_toolchain_replaced_during_the_gate_is_run_once_more() {
    for said in TOOLCHAIN_SWAPPED {
        assert_eq!(gate_that_says(said, "true"), (Gate::Green(Vec::new()), 2), "{said}");
    }
}

#[test]
fn a_toolchain_still_missing_after_the_second_run_does_not_blame_the_branch() {
    for said in TOOLCHAIN_SWAPPED {
        let (gate, runs) = gate_that_says(said, "false");
        let Gate::SetupFailed(why) = gate else { panic!("{said}: {gate:?}") };
        assert!(why.contains("toolchain"), "{why}");
        assert_eq!(runs, 2, "{said}");
    }
}

fn lint_gate(here: &str, on_base: &str) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let (_store, _project, repo, _) = branch_to_merge(dir.path());
    let (work, log) = (dir.path().join("work"), dir.path().join("gate.log"));
    git(&repo, &["worktree", "add", "-q", &work.to_string_lossy(), "work"]);
    let lint = [format!("if [ -f b ]; then echo \"{here}\"; else echo \"{on_base}\"; fi; false")];
    let limit = Duration::from_secs(60);
    let required_vars: Vec<String> = Vec::new();
    Run { main: &repo, base: "main", dir: &work, target: dir.path(), log: &log, limit, deadline: Instant::now() + limit, setup: None, required_vars: &required_vars, lint: &lint, drivers: &[], toolchain: &RefCell::default() }.gate("")
}

#[test]
fn a_toolchain_lost_only_on_the_default_branch_does_not_excuse_a_lint_failure() {
    let missing = "sccache: cannot find binary path";
    let ran = lint_gate("error: unused variable", missing);
    assert!(ran.unchecked.is_empty() && ran.setup_failed.is_some_and(|w| w.contains("unused variable")));
    let ran = lint_gate(missing, missing);
    assert!(ran.unchecked.len() == 1 && ran.setup_failed.is_none() && ran.red.is_none(), "a lint tool this machine never had must not block every merge");
}

#[test]
fn a_code_failure_is_not_run_again_as_a_toolchain_failure() {
    for said in [
        "error[E0308]: mismatched types\nerror: could not compile `p` (bin \"p\") due to 1 previous error".to_string(),
        format!("test a::broken ... FAILED\n{}", TOOLCHAIN_SWAPPED[0]),
    ] {
        let (gate, runs) = gate_that_says(&said, "true");
        assert!(matches!(gate, Gate::Red(_)), "{said}: {gate:?}");
        assert_eq!(runs, 1, "{said}");
    }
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
fn a_missing_test_database_url_on_both_trees_is_a_setup_failure_not_excused() {
    let alone = "echo 'test a::one ... FAILED'; echo 'test a::two ... FAILED'; echo 'test a::three ... FAILED'; echo '---- a::one stdout ----'; echo \"thread 'a::one' (1) panicked at src/db.rs:1:1:\"; echo 'called `Result::unwrap()` on an `Err` value: VarError(NotPresent)'; echo '---- a::two stdout ----'; echo \"thread 'a::two' (1) panicked at src/db.rs:1:1:\"; echo 'called `Result::unwrap()` on an `Err` value: VarError(NotPresent)'; echo '---- a::three stdout ----'; echo \"thread 'a::three' (1) panicked at src/db.rs:1:1:\"; echo 'called `Result::unwrap()` on an `Err` value: VarError(NotPresent)'; false";
    let full = "echo 'test a::one ... FAILED'; echo 'test a::two ... FAILED'; echo 'test a::three ... FAILED'";
    let cargo = fake_cargo(&full, &alone);
    let (gate, store, _) = gate_of(&format!("{cargo}cargo test"));
    let Gate::SetupFailed(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("setup error") && why.contains("a::one"), "{why}");
    assert!(store.issues().unwrap().is_empty(), "no issue for a missing variable");
}

#[test]
fn a_declared_test_variable_missing_after_setup_is_a_setup_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    let ran = dir.path().join("ran");
    set_required_test_vars(&store, project.id, "TEST_DATABASE_URL").unwrap();
    let gate = finished(&store, &merge, &format!("touch {}", ran.display()));
    let Gate::SetupFailed(why) = gate else { panic!("{gate:?}") };
    assert!(why.contains("TEST_DATABASE_URL"), "{why}");
    assert!(!ran.exists(), "the tests must not run without a declared variable");
}

#[test]
fn a_declared_test_variable_exported_by_setup_passes_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let (store, project, repo, tip) = branch_to_merge(dir.path());
    let merge = Merge { project: &project, main: &repo, main_name: "main", branch: "work", source: "refs/heads/work", tip: &tip };
    set_required_test_vars(&store, project.id, "TEST_DATABASE_URL").unwrap();
    set_setup_command(&store, project.id, "echo 'export TEST_DATABASE_URL=mysql://root:root@127.0.0.1:3307'").unwrap();
    let gate = finished(&store, &merge, "test \"$TEST_DATABASE_URL\" = mysql://root:root@127.0.0.1:3307");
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
