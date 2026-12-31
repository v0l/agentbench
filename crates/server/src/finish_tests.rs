use super::*;
use crate::gatescope::Whole;
use agentbench_core::work::Sample;

fn run(command: &str, output: &str, failed: bool) -> Run {
    Run { command: command.into(), output: output.into(), failed, edit: false, running: false }
}

fn edit() -> Run {
    Run { command: "edit_file".into(), output: String::new(), failed: false, edit: true, running: false }
}

fn green() -> Run {
    run("cargo test --workspace", "running 3 tests\ntest result: ok. 3 passed; 0 failed", false)
}

fn input<'a>(runs: &'a [Run], reply: &'a str) -> Input<'a> {
    Input { gate: Some("cargo test"), waived: false, bug_fix: false, runs, reply, duplicate_script: false, new_file_lines: 0, scope: None, whole: &NO_CRATES, merge_base: None }
}

static NO_CRATES: Whole = Whole { crates: Vec::new(), ignored: 0 };

const BASE: &str = "fa6ac10c7e1d4b0e9a2f3c5d8e7b6a1f0c9d8e7f";

fn red_output(names: &[&str]) -> String {
    let lines: String = names.iter().map(|n| format!("test {n} ... FAILED\n")).collect();
    format!("{lines}test result: FAILED. 5 passed; {} failed; 0 ignored\nerror: 1 target failed:\n    `--test e2e`", names.len())
}

fn branch_run(names: &[&str]) -> Entry {
    bash("cargo test --no-fail-fast", &red_output(names), true)
}

fn base_run(names: &[&str]) -> Entry {
    bash("git worktree add --detach /tmp/base fa6ac10 && cd /tmp/base && cargo test --no-fail-fast", &red_output(names), true)
}

fn judged(entries: Vec<Entry>, merge_base: Option<&str>) -> Finish {
    let runs = runs_from(entries);
    let mut i = input(&runs, "DONE #1");
    i.merge_base = merge_base;
    evaluate(&i)
}

#[test]
fn failures_the_merge_base_has_too_let_the_worker_finish_and_are_named() {
    for entries in [vec![base_run(&["pay", "bill"]), branch_run(&["pay", "bill"])], vec![branch_run(&["pay"]), base_run(&["pay", "bill"])]] {
        let f = judged(entries, Some(BASE));
        assert_eq!(f.missing(), Vec::<String>::new());
        assert!(f.report().contains("also failing on merge base fa6ac10c7e1d: "), "{}", f.report());
        assert!(f.report().contains("pay"), "{}", f.report());
    }
}

#[test]
fn a_nextest_failure_printed_twice_is_matched_against_the_base_once() {
    let fail = "        FAIL [   0.1s] (1/5) server::e2e pay\n";
    let output = format!("{fail}     Summary [  1.0s] 5 tests run: 4 passed, 1 failed, 0 skipped\n{fail}error: test run failed");
    let base = bash("git checkout --detach fa6ac10c7e1d && cargo nextest run --no-fail-fast", &output, true);
    let mine = bash("git switch - && cargo nextest run --no-fail-fast", &output, true);
    let f = judged(vec![base, mine], Some(BASE));
    assert_eq!(f.missing(), Vec::<String>::new());
    assert!(f.report().contains("server::e2e pay"), "{}", f.report());
}

#[test]
fn a_failure_the_merge_base_does_not_have_is_sent_back() {
    let short = bash("cargo test --no-fail-fast", "test pay ... FAILED\ntest result: FAILED. 5 passed; 2 failed", true);
    let fail_fast = bash("cargo test", &red_output(&["pay"]), true);
    let broken = bash("cargo test --no-fail-fast", &format!("{}\nerror[E0425]: nope", red_output(&["pay"])), true);
    let on_branch = bash("git log fa6ac10..HEAD && cargo test --no-fail-fast", &red_output(&["pay"]), true);
    let on = |setup: &str| bash(&format!("{setup} && cargo test --no-fail-fast"), &red_output(&["pay"]), true);
    let cases = [
        ("reset keeps the changes", vec![on("git reset fa6ac10"), branch_run(&["pay"])]),
        ("only some paths are on the base", vec![on("git checkout fa6ac10 -- tests"), branch_run(&["pay"])]),
        ("detached with a pathspec", vec![on("git checkout --detach fa6ac10 -- tests"), branch_run(&["pay"])]),
        ("new failure", vec![base_run(&["pay"]), branch_run(&["pay", "mine"])]),
        ("no base run", vec![branch_run(&["pay"])]),
        ("base run is not on the base", vec![on_branch, branch_run(&["pay"])]),
        ("a name is not shown", vec![base_run(&["pay"]), short]),
        ("stopped at the first failing binary", vec![base_run(&["pay"]), fail_fast]),
        ("does not compile", vec![base_run(&["pay"]), broken]),
        ("edited after", vec![base_run(&["pay"]), branch_run(&["pay"]), tool("edit_file", serde_json::json!({"path": "src/a.rs"}), "ok", false)]),
    ];
    for (case, entries) in cases {
        assert_eq!(judged(entries, Some(BASE)).missing().len(), 1, "{case}");
    }
    assert_eq!(judged(vec![base_run(&["pay"]), branch_run(&["pay"])], None).missing().len(), 1);
    let hint = judged(vec![branch_run(&["pay"])], Some(BASE)).missing().remove(0);
    assert!(hint.contains("git worktree add --detach") && hint.contains("fa6ac10c7e1d"), "{hint}");
}

#[test]
fn a_waived_gate_accepts_targeted_tests_and_still_wants_clippy() {
    let narrow = || run("cargo test -p x --lib one", "test result: ok. 1 passed; 0 failed", false);
    let clippy = || run("cargo clippy -p x", "Finished dev profile", false);
    let reply = "The full suite was not run, the parent said so.\nDONE #1";
    let check = |runs: &[Run], waived| {
        let mut i = input(runs, reply);
        i.gate = Some("cargo test && cargo clippy");
        i.waived = waived;
        evaluate(&i).missing()
    };
    assert_eq!(check(&[clippy(), narrow()], false).len(), 2);
    assert_eq!(check(&[clippy(), narrow()], true), Vec::<String>::new());
    assert!(check(&[narrow()], true)[0].contains("clippy"));
    assert!(check(&[clippy()], true)[0].contains("targeted"));
    assert!(check(&[clippy(), run("cargo test -p x", "test result: FAILED. 0 passed; 1 failed", true)], true)[0].contains("failed"));
    assert!(check(&[clippy(), narrow(), edit()], true)[0].contains("edited after"));
}

#[test]
fn a_gate_with_clippy_needs_a_green_clippy_run() {
    let gate = "cargo test && cargo clippy --locked --workspace --all-targets -- -D warnings";
    let clippy = "cargo clippy --locked --workspace --all-targets -- -D warnings";
    let mut i = input(&[], "DONE #1");
    i.gate = Some(gate);
    let only_tests = [green()];
    i.runs = &only_tests;
    assert!(evaluate(&i).summary.missing().unwrap().contains("clippy"));
    let red = [green(), run(clippy, "error: very complex type used", true)];
    i.runs = &red;
    assert!(evaluate(&i).summary.missing().unwrap().contains("failed"));
    let both = [run(clippy, "Finished dev profile", false), green()];
    i.runs = &both;
    assert!(evaluate(&i).summary.missing().is_none());
}

fn tool(name: &str, input: serde_json::Value, output: &str, error: bool) -> Entry {
    Entry::Tool { call_id: "c".into(), name: name.into(), input, output: Some(output.into()), error, live: None, media: Vec::new() }
}

fn bash(command: &str, output: &str, error: bool) -> Entry {
    tool("bash", serde_json::json!({"command": command}), output, error)
}

fn background(command: &str, handle: &str) -> Entry {
    let started = format!("started in the background as {handle}. bash_output {handle} reads what it prints");
    tool("bash", serde_json::json!({"command": command, "background": true}), &started, false)
}

fn job_read(handle: &str, output: &str) -> Entry {
    tool("bash_output", serde_json::json!({"handle": handle, "until": "exit"}), output, false)
}

fn edited() -> Entry {
    tool("edit_file", serde_json::json!({"path": "a.rs"}), "ok", false)
}

const OK: &str = "test result: ok. 3 passed; 0 failed";
const RED: &str = "test result: FAILED. 0 passed; 1 failed";

fn summary(entries: Vec<Entry>) -> Check {
    summary_check(Some("cargo test"), false, None, &NO_CRATES, &runs_from(entries))
}

fn assert_passed(entries: Vec<Entry>) {
    let check = summary(entries);
    assert!(matches!(check, Check::Passed(_)), "{check:?}");
}

fn assert_sent_back(entries: Vec<Entry>, why: &str) {
    let check = summary(entries);
    assert!(check.missing().is_some_and(|m| m.contains(why)), "{check:?}");
}

const SCRIPT_GATE: &str = "TMPDIR=$TMPDIR nice -n 19 $TMPDIR/gate.sh";

#[test]
fn a_script_in_a_variable_path_counts_where_the_repo_has_no_crates_to_name() {
    let out = "     Summary [  12s] 2677 tests run: 2677 passed, 3 skipped";
    assert_passed(vec![bash(SCRIPT_GATE, out, false)]);
}

fn krate(name: &str, headers: &[&str]) -> crate::gatescope::Needed {
    crate::gatescope::Needed { name: name.into(), why: "changed".into(), lib: true, own: true, headers: headers.iter().map(|h| h.to_string()).collect() }
}

fn two_crates() -> Whole {
    let crates = vec![
        krate("video", &["Running video", "Doc-tests video"]),
        krate("video-core", &["Running video_core", "Running decode", "Doc-tests video_core"]),
    ];
    Whole { crates, ignored: 2 }
}

const VIDEO: &str = "     Running unittests src/lib.rs (/t/debug/deps/video-0a1b)\ntest result: ok. 9 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n   Doc-tests video\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
const CORE: &str = "     Running unittests src/lib.rs (/t/debug/build/video-core/9f/out/video_core-9f)\n     Running tests/decode.rs (/t/debug/deps/decode-77aa)\ntest result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n   Doc-tests video_core\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";

fn scoped(output: &str) -> Check {
    let scope = Scope { crates: two_crates().crates, ..Default::default() };
    summary_check(Some("cargo test"), false, Some(&scope), &two_crates(), &runs_from(vec![bash(SCRIPT_GATE, output, false)]))
}

fn whole(command: &str, output: &str, failed: bool) -> Check {
    summary_check(Some("cargo test"), false, None, &two_crates(), &runs_from(vec![bash(command, output, failed)]))
}

#[test]
fn a_script_run_covers_the_crates_cargo_names_in_its_output() {
    let both = format!("{VIDEO}\n{CORE}\ntotal: 14 passed; 0 failed");
    for check in [scoped(&both), whole(SCRIPT_GATE, &both, false), whole("bash /tmp/x/full.sh", &both, false)] {
        assert!(matches!(check, Check::Passed(_)), "{check:?}");
    }
}

#[test]
fn a_script_run_that_is_narrow_or_only_claimed_is_sent_back() {
    let filtered = format!("{VIDEO}\n{CORE}").replace("1 ignored; 0 measured; 0 filtered out", "1 ignored; 0 measured; 300 filtered out");
    let no_doc = format!("{VIDEO}\n{CORE}").replace("Doc-tests video_core", "");
    let no_integration = format!("{VIDEO}\n{CORE}").replace("Running tests/decode.rs", "");
    let cases = [
        ("one crate", VIDEO.to_string()),
        ("filtered", filtered),
        ("no doc tests", no_doc),
        ("no integration test", no_integration),
        ("summed line only", "test result: ok. 1500 passed; 0 failed".to_string()),
        ("claim only", "all tests passed".to_string()),
    ];
    for (case, output) in cases {
        for check in [scoped(&output), whole(SCRIPT_GATE, &output, false)] {
            assert!(check.missing().is_some_and(|m| m.contains("`Doc-tests`")), "{case}: {check:?}");
        }
    }
    let red = whole(SCRIPT_GATE, "test result: FAILED. 0 passed; 1 failed", false);
    assert!(red.missing().is_some_and(|m| m.contains("failed")), "{red:?}");
}

#[test]
fn a_nextest_script_run_counts_only_with_every_binary_and_nothing_skipped() {
    let out = |binaries: usize, skipped: usize| format!("    Starting 9 tests across {binaries} binaries\n     Summary [   0.003s] 9 tests run: 9 passed, {skipped} skipped");
    for full in [out(3, 0), out(3, 2)] {
        for check in [scoped(&full), whole(SCRIPT_GATE, &full, false)] {
            assert!(matches!(check, Check::Passed(_)), "{full}: {check:?}");
        }
    }
    for narrow in [out(2, 0), out(3, 3), "     Summary [ 1s] 9 tests run: 9 passed, 0 skipped".to_string()] {
        for check in [scoped(&narrow), whole(SCRIPT_GATE, &narrow, false)] {
            assert!(check.missing().is_some(), "{narrow}: {check:?}");
        }
    }
}

#[test]
fn a_red_script_run_after_a_green_one_is_not_hidden() {
    let green = format!("{VIDEO}\n{CORE}");
    let crashed = format!("{green}\nerror: test failed, to rerun pass `-p video --lib`");
    for red in [crashed, green.replace("ok. 4 passed; 0 failed", "FAILED. 3 passed; 1 failed")] {
        let runs = runs_from(vec![bash(SCRIPT_GATE, &green, false), bash(SCRIPT_GATE, &red, false)]);
        let scope = Scope { crates: two_crates().crates, ..Default::default() };
        for scope in [None, Some(&scope)] {
            let check = summary_check(Some("cargo test"), false, scope, &two_crates(), &runs);
            assert!(check.missing().is_some_and(|m| m.contains("failed")), "{check:?}");
        }
    }
}

#[test]
fn a_script_that_dies_partway_is_a_red_run_whatever_its_name() {
    let green = format!("{VIDEO}\n{CORE}");
    let partway = format!("{VIDEO}\nerror: test failed, to rerun pass `-p video --lib`");
    let full = "bash /tmp/x/full.sh";
    let runs = runs_from(vec![bash(full, &green, false), bash(full, &partway, true)]);
    let check = summary_check(Some("cargo test"), false, None, &two_crates(), &runs);
    assert!(check.missing().is_some_and(|m| m.contains("failed")), "{check:?}");
}

#[test]
fn a_stored_sessions_script_run_is_checked_against_the_projects_own_crates() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("demo");
    crate::git::testing::repo(&repo);
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "").unwrap();
    let store = Store::memory().unwrap();
    let project = crate::projects::add(&store, &repo, None, false).unwrap();
    let tree = store.main_worktree(project.id).unwrap();
    let ran = |output: &str| {
        let session = store.add_session(tree.id, "native", "worker", None, None).unwrap();
        store.add_message(session.id, &bash("nice -n 19 $TMPDIR/full.sh", output, false)).unwrap();
        for_session(&store, &session, "DONE #1").unwrap().summary
    };
    let full = ran("     Running unittests src/lib.rs (/t/debug/deps/demo-1f)\n   Doc-tests demo\ntest result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    assert!(matches!(full, Check::Passed(_)), "{full:?}");
    let claimed = ran("test result: ok. 3 passed; 0 failed");
    assert!(claimed.missing().is_some_and(|m| m.contains("`Doc-tests`")), "{claimed:?}");
}

#[test]
fn a_script_log_read_back_shows_what_the_script_ran() {
    let command = "bash /tmp/x/full.sh > /tmp/x/full.log 2>&1";
    let read = bash("cat /tmp/x/full.log", &format!("{VIDEO}\n{CORE}"), false);
    let runs = runs_from(vec![bash(command, "", false), read]);
    let check = summary_check(Some("cargo test"), false, None, &two_crates(), &runs);
    assert!(matches!(check, Check::Passed(_)), "{check:?}");
}

#[test]
fn the_headers_of_a_real_workspace_match_what_cargo_test_prints() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    file("Cargo.toml", "[workspace]\nmembers = [\"a-lib\", \"tool\"]\ndefault-members = [\"a-lib\"]\nresolver = \"2\"\n");
    file("a-lib/Cargo.toml", "[package]\nname = \"a-lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[example]]\nname = \"demo\"\n");
    file("a-lib/src/lib.rs", "");
    file("a-lib/tests/my-it.rs", "");
    file("a-lib/examples/demo.rs", "fn main() {}");
    file("tool/Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    file("tool/src/main.rs", "fn main() {}");

    file("a-lib/tests/slow.rs", "#[test]\n#[ignore = \"gpu\"]\nfn a() {}\n#[test]\n#[cfg_attr(windows, ignore)]\nfn b() {}\nconst NOT_ONE: &str = \"#[ignore]\";\n");
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().unwrap().success());

    let names = |gate: &str| crate::gatescope::whole(dir.path(), gate).unwrap().crates.into_iter().map(|c| c.name).collect::<Vec<_>>();
    assert_eq!(names("cargo test"), ["a-lib"]);
    assert_eq!(names("cargo test --workspace"), ["a-lib", "tool"]);

    let out = "     Running unittests src/lib.rs (/t/debug/build/a-lib/f3/out/a_lib-f3)\n     Running tests/my-it.rs (/t/debug/build/a-lib/28/out/my_it-28)\n     Running tests/slow.rs (/t/debug/build/a-lib/31/out/slow-31)\n   Doc-tests a_lib\n     Running unittests src/main.rs (C:\\t\\debug\\deps\\tool-9c.exe)\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
    let found = crate::gatescope::whole(dir.path(), "cargo test --workspace").unwrap();
    assert_eq!(found.ignored, 2);
    assert_eq!(proven(&found.crates, out, false), ["a-lib", "tool"]);
}

#[test]
fn an_edit_that_changed_no_repo_file_is_not_an_edit_after_the_tests() {
    let outside = tempfile::tempdir().unwrap();
    let script = outside.path().join("gate.sh").display().to_string();
    let green = || bash("cargo test", OK, false);
    for name in agentbench_core::commands::EDIT_TOOLS {
        let key = if name == "save_file" { "to" } else { "file_path" };
        assert_passed(vec![green(), tool(name, serde_json::json!({key: script}), "written", false)]);
        assert_passed(vec![green(), tool(name, serde_json::json!({key: "a.rs"}), "no match for oldText", true)]);
        assert_sent_back(vec![green(), tool(name, serde_json::json!({key: "a.rs"}), "ok", false)], "edited after");
    }
    for output in ["would replace 1 match in 1 file\na.rs: 1 replacement", "no match for \"x\" (3 files searched), nothing changed"] {
        assert_passed(vec![green(), tool("replace_in_files", serde_json::json!({"pattern": "x"}), output, false)]);
    }
    assert_passed(vec![green(), tool("edit_file", serde_json::json!({"files": [{"path": script}]}), "ok", false)]);

    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join(".git"), "gitdir: elsewhere").unwrap();
    let other = repo.path().join("src/new.rs").display().to_string();
    assert_sent_back(vec![green(), tool("write_file", serde_json::json!({"path": other}), "ok", false)], "edited after");
    assert_sent_back(vec![green(), tool("edit_file", serde_json::json!({"files": [{"path": script}, {"path": "a.rs"}]}), "ok", false)], "edited after");
    let then_failed = tool("edit_file", serde_json::json!({"path": "a.rs", "then": "false"}), "-a\n+b\n\n$ false\n[exit 1]", true);
    assert_sent_back(vec![green(), then_failed], "edited after");
}

#[test]
fn a_background_run_read_with_bash_output_counts_from_its_start() {
    let gate = "cargo test && cargo clippy";
    assert_passed(vec![
        bash(gate, &format!("{RED}\n[exit 101 in 1.0s]"), true),
        edited(),
        background(gate, "job-1"),
        job_read("job-1", "Compiling\n[job-1 still running after 5s]"),
        job_read("job-1", &format!("{OK}\n[job-1 exited 0]")),
    ]);
    assert_sent_back(vec![background(gate, "job-1"), edited(), job_read("job-1", &format!("{OK}\n[job-1 exited 0]"))], "edited after");
    assert_sent_back(vec![background(gate, "job-1"), job_read("job-1", &format!("{OK}\n[job-1 exited 101]"))], "failed");
    assert_sent_back(vec![background(gate, "job-1"), job_read("job-1", &format!("{OK}\n[job-1 still running after 5s]"))], "still running");
    assert_passed(vec![
        background(gate, "job-1"),
        job_read("job-1", OK),
        job_read("job-1", "Finished\n[job-1 exited 0]"),
    ]);
}

#[test]
fn a_redirected_or_detached_run_counts_when_its_log_is_read() {
    let gate = "cargo test && cargo clippy";
    let red = bash(gate, &format!("{RED}\n[exit 101 in 1.0s]"), true);
    let read = |command: &str| bash(command, &format!("{OK}\n[exit 0 in 0.1s]"), false);
    for (launch, later) in [
        ("(cargo test && cargo clippy) > /tmp/t.log 2>&1", read("tail -5 /tmp/t.log")),
        ("setsid nohup cargo test >/tmp/t.log 2>&1 &", read("grep 'test result' /tmp/t.log | head")),
        ("setsid bash -c 'cargo test &> /tmp/t.log' &", read("cat /tmp/t.log")),
        ("cargo test 2>&1 | tee /tmp/t.log | tail -1", read("tail /tmp/t.log")),
        ("cargo test >> /tmp/t.log", tool("read_file", serde_json::json!({"path": "/tmp/t.log"}), OK, false)),
    ] {
        let entries = vec![red.clone(), edited(), bash(launch, "[exit 0 in 0.1s]", false), later.clone()];
        assert_passed(entries);
        assert_sent_back(vec![bash(launch, "[exit 0 in 0.1s]", false), edited(), later], "edited after");
    }
    assert_passed(vec![background("cargo test > /tmp/t.log", "job-2"), read("tail /tmp/t.log")]);
    assert_sent_back(
        vec![bash("cargo test > /tmp/t.log", "", false), bash("tail /tmp/t.log", RED, false)],
        "failed",
    );
}

#[test]
fn a_background_gate_with_clippy_passes_once_it_exits_cleanly() {
    let gate = "cargo test && cargo clippy";
    let runs = runs_from(vec![
        bash(gate, &format!("{RED}\n[exit 101 in 1.0s]"), true),
        background(gate, "job-1"),
        job_read("job-1", &format!("{OK}\n[job-1 exited 0]")),
    ]);
    let check = summary_check(Some(gate), false, None, &NO_CRATES, &runs);
    assert!(matches!(check, Check::Passed(_)), "{check:?}");
}

#[test]
fn a_run_chained_to_an_edit_counts_after_the_edit() {
    let then = |out: &str, error| tool("edit_file", serde_json::json!({"path": "a.rs", "then": "cargo test && cargo clippy"}), out, error);
    assert_passed(vec![then(OK, false)]);
    assert_sent_back(vec![then(RED, true)], "failed");
}

#[test]
fn a_clean_transcript_passes() {
    let runs = [green()];
    let f = evaluate(&input(&runs, "All done.\nDONE #1 tests:pass ok"));
    assert!(f.missing().is_empty(), "{:?}", f.missing());
    assert!(f.report().contains("test result: ok. 3 passed"));
}

#[test]
fn a_done_with_no_gate_run_is_sent_back() {
    let runs = [run("ls", "a", false)];
    let f = evaluate(&input(&runs, "DONE #1 tests:pass ok"));
    assert_eq!(f.missing().len(), 1);
    assert!(f.missing()[0].contains("cargo test"));
}

#[test]
fn a_failed_last_gate_run_is_sent_back() {
    let runs = [green(), run("cargo test --workspace", "test result: FAILED. 1 failed", true)];
    assert!(evaluate(&input(&runs, "DONE #1 tests:pass")).summary.missing().is_some());
}

#[test]
fn a_gate_run_without_a_summary_line_is_sent_back() {
    let runs = [run("cargo test", "Compiling x", false)];
    assert!(evaluate(&input(&runs, "DONE #1")).summary.missing().is_some());
}

#[test]
fn a_reply_that_says_a_gate_did_not_run_is_sent_back() {
    let runs = [green()];
    let f = evaluate(&input(&runs, "The full suite did not run because the host was busy.\nDONE #1 tests:pass"));
    assert!(f.no_skipped_gate.missing().is_some());
    assert!(send_back_text(&f, 1).contains("did not run"));
}

#[test]
fn a_not_run_note_about_something_else_is_not_the_gate() {
    let runs = [green()];
    for reply in [
        "qemu guest dpkg --audit not run (no arm64 kernel here)\nDONE #1 tests:pass",
        "- **Not run:** the workflow has no dry-run mode, so the full workflow was not run.\nDONE #1 tests:pass",
        "Pi, iOS and a repeat of the held comparison not run. DONE #1 tests:pass",
    ] {
        assert!(evaluate(&input(&runs, reply)).no_skipped_gate.missing().is_none(), "{reply}");
    }
}

#[test]
fn a_bug_fix_needs_the_same_test_red_then_green() {
    let mut i = input(&[], "DONE #1");
    let only_green = [green(), run("cargo test fixes_it", "test result: ok. 1 passed", false)];
    i.runs = &only_green;
    i.bug_fix = true;
    assert!(evaluate(&i).red_then_green.missing().is_some());
    let red_green = [
        run("cargo test fixes_it", "test fixes_it ... FAILED\ntest result: FAILED. 0 passed; 1 failed", true),
        run("cargo test fixes_it", "test result: ok. 1 passed", false),
        green(),
    ];
    i.runs = &red_green;
    assert!(evaluate(&i).red_then_green.missing().is_none());
    i.bug_fix = false;
    assert!(matches!(evaluate(&i).red_then_green, Check::NotRequired(_)));
}

#[test]
fn playwright_and_other_js_runs_count_as_red_then_green() {
    let red = "  4 failed\n    [chromium] › e2e/relay.e2e.ts:3:1 › relay\n  11 passed (30.1s)";
    let green = "  15 passed (28.0s)";
    let cases = [
        ("bun run test:e2e -c pw-tmp.config.ts -g relay --reporter=dot", red, green, true),
        ("cd packages/app && bunx playwright test -g relay 2>&1 | tail -20", red, green, false),
        ("bunx vitest run src/a.test.ts 2>&1 | tail -5", "      Tests  1 failed | 2 passed (3)", "      Tests  3 passed (3)", false),
        ("npx jest a.test.ts | tail -5", "Tests:       1 failed, 2 passed, 3 total", "Tests:       3 passed, 3 total", false),
    ];
    for (command, red, green, error) in cases {
        let runs = runs_from(vec![bash(command, red, error), bash(command, green, false)]);
        assert!(bug_fix_check(&runs).missing().is_none(), "{command}: {:?}", bug_fix_check(&runs));
        let never_green = runs_from(vec![bash(command, red, error), bash(command, red, error)]);
        assert!(bug_fix_check(&never_green).missing().is_some(), "{command}");
    }
}

const NEXTEST: &str = "cargo nextest run -p tv-store --test guard";
const NEXTEST_RED: &str = "        FAIL [   0.010s] (1/2) tv-store::guard marks_root\n     Summary [   0.020s] 2 tests run: 1 passed, 1 failed, 0 skipped";
const NEXTEST_GREEN: &str = "        PASS [   0.010s] (2/2) tv-store::guard marks_root\n     Summary [   0.020s] 2 tests run: 2 passed, 0 skipped";
const QUIET_RED: &str = "     Summary [   0.020s] 2 tests run: 0 passed, 2 failed, 0 skipped";
const QUIET_GREEN: &str = "     Summary [   0.020s] 5 tests run: 5 passed, 0 skipped";

fn bug_fix_check(runs: &[Run]) -> Check {
    let mut i = input(runs, "DONE #1");
    i.bug_fix = true;
    evaluate(&i).red_then_green
}

#[test]
fn red_then_green_is_seen_however_the_two_runs_were_typed() {
    let both = format!("{NEXTEST} 2>&1 | head -30; git stash pop; {NEXTEST} 2>&1 | head -30");
    let piped = format!("cd /tmp/w && {NEXTEST} 2>&1 | head -30");
    let cases = [
        ("redirect and pipe added", vec![run(NEXTEST, QUIET_RED, true), run(&piped, QUIET_GREEN, false)]),
        ("one call, names shown", vec![run(&both, &format!("{NEXTEST_RED}\n{NEXTEST_GREEN}"), true)]),
        ("one call, summaries only", vec![run(&both, &format!("{QUIET_RED}\n{QUIET_GREEN}"), true)]),
        ("test number differs", vec![run("cargo nextest run -p tv-store", NEXTEST_RED, true), run(NEXTEST, NEXTEST_GREEN, false)]),
    ];
    for (name, runs) in cases {
        assert!(bug_fix_check(&runs).missing().is_none(), "{name}");
    }
}

#[test]
fn one_call_that_never_went_green_is_not_red_then_green() {
    let both = format!("{NEXTEST}; {NEXTEST}");
    let cases = [
        ("both red", run(&both, &format!("{QUIET_RED}\n{QUIET_RED}"), true)),
        ("green then red", run(&both, &format!("{QUIET_GREEN}\n{QUIET_RED}"), true)),
        ("two different commands", run(&format!("{NEXTEST}; cargo nextest run -p other"), &format!("{QUIET_RED}\n{QUIET_GREEN}"), true)),
    ];
    for (name, r) in cases {
        assert!(bug_fix_check(&[r]).missing().is_some(), "{name}");
    }
}

#[test]
fn a_missing_red_green_pair_names_the_runs_it_saw() {
    let runs = [run("cargo test a", "test result: FAILED. 0 passed; 1 failed", true), run("cargo test b", "test result: ok. 1 passed", false), run("cargo test c", "cut", false)];
    let check = bug_fix_check(&runs);
    let message = check.missing().unwrap();
    for seen in ["`cargo test a` (red)", "`cargo test b` (green)", "`cargo test c` (no summary line in its output)", "same test command"] {
        assert!(message.contains(seen), "{seen}: {message}");
    }
}

#[test]
fn big_new_files_need_the_duplicate_check_when_the_repo_has_one() {
    let runs = [green()];
    let mut i = input(&runs, "DONE #1");
    i.duplicate_script = true;
    i.new_file_lines = DUPLICATE_CHECK_LINES + 1;
    assert!(evaluate(&i).duplicates.missing().is_some());
    i.new_file_lines = DUPLICATE_CHECK_LINES;
    assert!(evaluate(&i).duplicates.missing().is_none());
    let with_check = [green(), run("scripts/check-duplicates.sh", "no duplicates", false)];
    i.runs = &with_check;
    i.new_file_lines = 2000;
    assert!(evaluate(&i).duplicates.missing().is_none());
    i.duplicate_script = false;
    i.runs = &runs;
    assert!(evaluate(&i).duplicates.missing().is_none());
}

#[test]
fn transcripts_shaped_like_the_many_round_issues_are_all_sent_back() {
    let shapes: Vec<(&str, Vec<Run>, &str, bool)> = vec![
        ("gate never run", vec![run("git status", "clean", false)], "DONE #1 tests:pass", false),
        ("gates not run", vec![green()], "Part of the gates were not run here.\nDONE #1 tests:pass", false),
        ("bug fix with no red run", vec![green()], "DONE #1 tests:pass", true),
        ("gate left red", vec![run("cargo test", "test result: FAILED. 2 failed", true)], "DONE #1 tests:fail", false),
    ];
    for (name, runs, reply, bug_fix) in shapes {
        let mut i = input(&runs, reply);
        i.bug_fix = bug_fix;
        assert!(!evaluate(&i).missing().is_empty(), "{name} was not sent back");
    }
}

#[test]
fn only_a_done_reply_is_gated() {
    assert!(ends_with_done("text\nDONE #1 tests:pass ok\n"));
    assert!(!ends_with_done("Pushed. Let me know."));
}

fn sample(issue: u64, body: usize, lines: u64) -> Sample {
    Sample { issue_id: issue as _, project_id: 1, body_len: body, diff_size: Some(lines), ..Default::default() }
}

fn issue(id: i64, body: &str) -> Issue {
    serde_json::from_value(serde_json::json!({"id": id, "project_id": 1, "title": "t", "body": body, "state": "todo", "priority": 0, "labels": [], "created_at": 0, "updated_at": 0})).unwrap()
}

#[test]
fn a_big_issue_gets_a_split_warning_with_its_three_biggest_steps() {
    let samples: Vec<Sample> = (0..12).map(|n| sample(100 + n, 200 + n as usize, 50 + 10 * n)).collect();
    let big: Vec<Sample> = (0..4).map(|n| sample(200 + n, 5000, 4000)).collect();
    let all: Vec<Sample> = samples.into_iter().chain(big).collect();
    let body = format!("{}\n1) short\n2) a much longer second step that goes on\n- third step is of middle size\n- tiny\n", "x".repeat(5000));
    let text = size_warning(&all, 1, &issue(1, &body)).expect("large");
    assert!(text.contains("large, consider splitting"));
    assert!(text.contains("a much longer second step"));
    assert!(!text.contains("tiny"));
}

#[test]
fn a_small_issue_or_thin_history_gets_no_warning() {
    let samples: Vec<Sample> = (0..12).map(|n| sample(100 + n, 200 + n as usize, 50 + 10 * n)).collect();
    assert!(size_warning(&samples, 1, &issue(1, "short")).is_none());
    assert!(size_warning(&samples[..3], 1, &issue(1, &"x".repeat(9000))).is_none());
}

#[test]
#[ignore]
fn replay_recorded_issues() {
    let Ok(path) = std::env::var("AB_REPLAY_DB") else { return };
    let store = crate::store::Store::open(std::path::Path::new(&path)).unwrap();
    let db = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = db
        .prepare("SELECT v.issue, v.reply FROM verdicts v WHERE v.id IN (SELECT max(id) FROM verdicts WHERE issue IN (SELECT issue_id FROM issue_record ORDER BY completed_at DESC LIMIT 100) GROUP BY issue)")
        .unwrap();
    let replies: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
    let mut d_back = 0;
    for (id, reply) in &replies {
        if let Some(m) = skipped_check(Some("cargo test"), reply).missing() {
            d_back += 1;
            println!("REPLAY_D #{id} {m}\n   TAIL {:?}", reply.chars().rev().take(260).collect::<String>().chars().rev().collect::<String>());
        }
    }
    println!("REPLAY_D replies {} sent back {d_back}", replies.len());
    let sessions = store.sessions().unwrap();
    let (mut seen, mut back) = (0, 0);
    for s in sessions.iter().filter(|s| s.issue_id.is_some()) {
        let id = s.issue_id.unwrap();
        let reply = crate::autopilot::last_reply(&store, s.id);
        let runs = runs_of(&store, s.id);
        let bug = store.issue(id).map(|i| is_bug_fix(&i)).unwrap_or(false);
        let gate = store.project(s.project_id).ok().and_then(|p| gate_command(&store, p.id, std::path::Path::new(&p.path)));
        let f = evaluate(&Input { gate: gate.as_deref(), waived: false, bug_fix: bug, runs: &runs, reply: &reply, duplicate_script: false, new_file_lines: 0, scope: None, whole: &NO_CRATES, merge_base: None });
        seen += 1;
        if !ends_with_done(&reply) {
            println!("REPLAY #{id} nodone runs={}", runs.len());
            continue;
        }
        let m = f.missing();
        if !m.is_empty() {
            back += 1;
            println!("REPLAY #{id} BACK runs={} {:?}", runs.len(), m);
        } else {
            println!("REPLAY #{id} ok");
        }
    }
    println!("REPLAY seen {seen} back {back}");
}

#[test]
fn a_clippy_fix_after_the_last_test_run_asks_for_the_tests_again() {
    let clippy = "cargo clippy --workspace -- -D warnings";
    let mut i = input(&[], "DONE #1");
    i.gate = Some("cargo test && cargo clippy --workspace -- -D warnings");
    let runs = [green(), edit(), run(clippy, "Finished dev profile", false)];
    i.runs = &runs;
    assert!(evaluate(&i).summary.missing().unwrap().contains("run the tests again after the last edit"));
    let rerun = [green(), edit(), run(clippy, "Finished dev profile", false), green()];
    i.runs = &rerun;
    assert!(evaluate(&i).summary.missing().is_none());
}

#[test]
fn a_failed_line_after_the_last_ok_run_says_so() {
    let failed = run("cargo test --workspace", "test a ... FAILED\ntest result: FAILED. 1 passed; 1 failed", true);
    let runs = [green(), failed];
    let text = evaluate(&input(&runs, "DONE #1")).summary.missing().unwrap().to_string();
    assert!(text.contains("FAILED line comes after the last ok run"), "{text}");
}

#[test]
fn real_replies_flagged_this_week_pass() {
    let gate = "cargo test && cargo clippy --locked --workspace --all-targets -- -D warnings";
    let clippy = "cargo clippy --locked --workspace --all-targets -- -D warnings; echo EXIT=$?";
    let cases = [
        (
            "test result: ok. 1312 passed; 0 failed; 5 ignored\nEXIT=0",
            "Finished `dev` profile [optimized + debuginfo] target(s) in 6.63s\nEXIT=0",
        ),
        ("test result: ok. 1311 passed; 0 failed; 5 ignored\nEXIT 0", "Finished `dev` profile target(s) in 7.10s\nEXIT 0"),
    ];
    for (tests, lint) in cases {
        let runs = [run("cargo test --lib -p agentbench-server --workspace; echo EXIT=$?", tests, false), run(clippy, lint, false)];
        let mut i = input(&runs, "DONE #1");
        i.gate = Some(gate);
        assert!(evaluate(&i).summary.missing().is_none(), "{tests}: {:?}", evaluate(&i).summary);
    }
}

#[test]
fn red_then_green_in_a_scratch_worktree_counts() {
    let mut i = input(&[], "DONE #1");
    i.bug_fix = true;
    let runs = [
        run("git worktree add /tmp/scratch-2760 master", "Preparing worktree", false),
        run("cd /tmp/scratch-2760 && cargo test -p agentbench-server --lib finish::tests::fixes_it", "test finish::tests::fixes_it ... FAILED\ntest result: FAILED. 0 passed; 1 failed", true),
        run("cargo test -p agentbench-server --lib finish::tests::fixes_it", "test finish::tests::fixes_it ... ok\ntest result: ok. 1 passed; 0 failed", false),
        green(),
    ];
    i.runs = &runs;
    assert!(evaluate(&i).red_then_green.missing().is_none());
}

#[test]
fn separate_test_and_clippy_runs_pass_a_combined_gate() {
    let gate = "cargo test && cargo clippy --workspace -- -D warnings";
    let runs = [green(), run("cargo clippy --workspace -- -D warnings", "Finished dev profile", false)];
    let mut i = input(&runs, "DONE #1");
    i.gate = Some(gate);
    assert!(evaluate(&i).summary.missing().is_none());
}

#[test]
fn a_ci_script_that_runs_nextest_and_clippy_passes() {
    let out = "Checking x\nclippy ok\n     Summary [  12s] 2677 tests run: 2677 passed, 0 skipped";
    let runs = [run("scripts/ci-local.sh", out, false)];
    let mut i = input(&runs, "DONE #1");
    i.gate = Some("cargo test && cargo clippy --workspace");
    assert!(evaluate(&i).summary.missing().is_none(), "{:?}", evaluate(&i).summary);
}

#[test]
fn a_repo_set_up_for_nextest_is_gated_on_nextest() {
    let store = Store::memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]").unwrap();
    assert_eq!(gate_command(&store, 1, dir.path()).as_deref(), Some("cargo test"));
    std::fs::create_dir(dir.path().join(".config")).unwrap();
    std::fs::write(dir.path().join(".config/nextest.toml"), "").unwrap();
    assert_eq!(gate_command(&store, 1, dir.path()).as_deref(), Some("cargo nextest run --workspace"));
    store.set_setting(&format!("{GATE_SETTING_PREFIX}1"), "make check").unwrap();
    assert_eq!(gate_command(&store, 1, dir.path()).as_deref(), Some("make check"));
}

#[test]
fn a_prefixed_nextest_run_is_judged_by_its_summary_line() {
    let command = "systemd-run --user --scope -p MemoryMax=8G nice -n 19 cargo nextest run --workspace --no-fail-fast -j 4 2>&1 | tail -3";
    let check = |summary: &str| {
        let runs = runs_from([tool("bash", serde_json::json!({"command": command}), summary, false)]);
        summary_check(Some("cargo nextest run --workspace"), false, None, &NO_CRATES, &runs)
    };
    let green = check("     Summary [ 61.2s] 1934 tests run: 1934 passed, 3 skipped");
    assert!(green.missing().is_none(), "{green:?}");
    for red in ["1933 passed, 1 failed, 3 skipped", "1933 passed, 1 timed out, 3 skipped"] {
        let got = check(&format!("     Summary [ 61.2s] 1934 tests run: {red}"));
        assert!(got.missing().is_some_and(|m| m.contains("failed")), "{red}: {got:?}");
    }
}

#[test]
fn a_nextest_run_behind_a_prefix_with_status_flags_is_a_whole_run() {
    let command = "set -o pipefail; echo start; nice -n 19 cargo nextest run --workspace --status-level fail --final-status-level fail 2>&1 | tee $TMPDIR/gate.log";
    let output = "start\n    Starting 2324 tests across 40 binaries\n     Summary [ 177.0s] 2324 tests run: 2324 passed, 0 skipped";
    let runs = runs_from([tool("bash", serde_json::json!({"command": command}), output, false)]);
    let check = summary_check(Some("cargo nextest run --workspace"), false, None, &NO_CRATES, &runs);
    assert!(check.missing().is_none(), "{check:?}");
}

#[test]
fn a_missing_gate_names_the_commands_it_looked_at() {
    let runs = [run("git status", "clean", false)];
    let text = evaluate(&input(&runs, "DONE #1")).summary.missing().unwrap().to_string();
    assert!(text.contains("`git status` (not a whole project run)"), "{text}");
}

fn compiled_check(runs: Vec<Entry>) -> Check {
    red_then_green_check(true, &runs_from(runs))
}

const COMPILE_ERRORS: [(&str, &str, &str); 7] = [
    ("cargo check -p a", "error[E0432]: unresolved import\n[exit 101 in 3.0s]", "    Finished `dev` profile in 3.0s\n[exit 0 in 3.0s]"),
    ("cargo build --release 2>&1 | head -30", "error: could not compile `a` (lib) due to 1 previous error\n[exit 0 in 3.0s]", "    Finished `release` profile in 3.0s\n[exit 0 in 3.0s]"),
    ("cargo ndk -t arm64-v8a build", "error[E0433]: failed to resolve\n[exit 101 in 3.0s]", "    Finished `dev` profile in 3.0s\n[exit 0 in 3.0s]"),
    ("cargo apk build", "error[E0433]: failed to resolve\n[exit 101 in 3.0s]", "    Finished `dev` profile in 3.0s\n[exit 0 in 3.0s]"),
    ("cargo test -p a fixes_it", "error[E0425]: cannot find function\n[exit 101 in 3.0s]", "test fixes_it ... ok\ntest result: ok. 1 passed\n[exit 0 in 3.0s]"),
    ("./gradlew assembleDebug", "BUILD FAILED in 9s\n[exit 1 in 9.0s]", "BUILD SUCCESSFUL in 9s\n[exit 0 in 9.0s]"),
    ("bun x tsc && tsc --noEmit", "src/a.ts(3,1): error TS2304: Cannot find name\n[exit 0 in 2.0s]", "[exit 0 in 2.0s]"),
];

#[test]
fn a_compile_error_then_the_same_command_building_is_red_then_green() {
    for (command, red, green) in COMPILE_ERRORS {
        let check = compiled_check(vec![bash(command, red, false), edited(), bash(command, green, false)]);
        assert!(matches!(check, Check::Passed(_)), "{command}: {check:?}");
    }
}

#[test]
fn a_compile_error_alone_or_fixed_under_another_command_is_sent_back() {
    for (command, red, green) in COMPILE_ERRORS {
        for runs in [vec![bash(command, red, false)], vec![bash(command, green, false), bash(command, red, false)], vec![bash(command, red, false), bash("cargo check -p other", green, false)]] {
            let check = compiled_check(runs);
            assert!(check.missing().is_some(), "{command}: {check:?}");
        }
    }
}

#[test]
fn a_compile_error_and_the_fixed_build_in_one_call_is_red_then_green() {
    let test = "git stash && cargo test fixes_it; git stash pop && cargo test fixes_it";
    let tested = "error[E0425]: nope\nerror: could not compile `a` (lib test)\n    Finished `test` profile\ntest result: ok. 1 passed";
    let check = "git stash && cargo check; git stash pop && cargo check";
    let built = "error[E0425]: nope\nerror: could not compile `a` (lib)\n    Finished `dev` profile";
    for (command, output) in [(test, tested), (check, built)] {
        let got = compiled_check(vec![bash(command, output, false)]);
        assert!(matches!(got, Check::Passed(_)), "{command}: {got:?}");
    }
}

#[test]
fn a_cut_off_cargo_build_that_only_exited_cleanly_is_not_green() {
    let command = "cargo build 2>&1 | head -1";
    let check = compiled_check(vec![bash(command, "error[E0425]: nope\n[exit 0 in 1.0s]", false), bash(command, "   Compiling a\n[exit 0 in 1.0s]", false)]);
    assert!(check.missing().is_some(), "{check:?}");
}

#[test]
fn a_failed_test_is_not_turned_green_by_a_build() {
    let command = "cargo test fixes_it";
    let check = compiled_check(vec![bash(command, RED, true), bash(command, "    Finished `test` profile\n[exit 0 in 1.0s]", false)]);
    assert!(check.missing().is_some(), "{check:?}");
}

#[test]
fn red_then_green_is_found_by_test_name_across_commands() {
    let mut i = input(&[], "DONE #1");
    i.bug_fix = true;
    let runs = [
        run("cargo test -p a fixes_it", "test fixes_it ... FAILED\ntest result: FAILED. 0 passed; 1 failed", true),
        run("cargo test -p a -- fixes_it --nocapture", "test fixes_it ... ok\ntest result: ok. 1 passed", false),
        green(),
    ];
    i.runs = &runs;
    assert!(evaluate(&i).red_then_green.missing().is_none());
}
