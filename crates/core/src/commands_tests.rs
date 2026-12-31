use super::*;

const NARROW: [&str; 10] = [
    r#"cd ~/git/glass_bench-uefi/ui && RUSTC_WRAPPER= CARGO_TARGET_DIR=/tmp/gb-target timeout 500 cargo test --test chart 2>&1 | grep -E "^test |test result|^error|panicked" -A5 | tail -25"#,
    r#"cd ~/git/.worktrees/diagbench/diagbench-issue-1850*; systemd-run --user --wait --collect -P -q -p MemoryMax=8G --working-directory=$PWD env CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=$HOME/scratch/t1850 cargo test --locked -p link --features ble --lib ble::tests 2>&1 | grep -E '^test |panicked|result|error' | head -20"#,
    r#"systemd-run --user --wait --collect -P -q -p MemoryMax=8G env CARGO_BUILD_JOBS=4 cargo test --locked -p elm --test parse_fixtures dots 2>&1 | grep -E '^test |result|panicked'"#,
    r#"$R cargo test --locked -p vehiclebench-app --test ui no_car_answering 2>&1 | grep -B2 -A6 'panicked'"#,
    r#"cd /mnt/data/supw/egui-pr8850 && export CARGO_BUILD_JOBS=3; nice -n 19 systemd-run --user --scope -q -p MemoryMax=12G cargo check -p eframe --no-default-features --features wgpu,wayland,x11 2>&1 | tail -5"#,
    r#"bun test src/pages/link-handler.test.tsx src/hooks/stream-link.test.ts 2>&1 | tail -6"#,
    r#"cargo test -p tv-core -- chooser_picks 2>&1 | tail -5"#,
    r#"rustfmt --edition 2024 --check crates/agent-native/src/native.rs"#,
    r#"cargo nextest run -E 'test(a_command_can_run)' 2>&1 | tail -5"#,
    r#"python3 -m pytest tests/test_x.py::test_a -q"#,
];

#[test]
fn a_nextest_flag_value_is_not_a_test_filter() {
    for flag in NEXTEST_VALUE_FLAGS {
        let command = format!("set -o pipefail; echo start; nice -n 19 cargo nextest run -p elm {flag} 1 2>&1 | tee $TMPDIR/t.log");
        assert_eq!(test_coverage(&command), vec![Coverage::Packages(vec!["elm".into()])], "{flag}");
    }
    assert_eq!(test_coverage("cargo nextest run -p elm --run-ignored all"), vec![Coverage::Packages(vec!["elm".into()])]);
    for narrowed in ["--partition count:1/2", "--rerun abc", "-R latest", "--run-ignored only", "--run-ignored=ignored-only", "--platform-filter host", "--status-level fail name"] {
        assert_eq!(test_coverage(&format!("cargo nextest run -p elm {narrowed}")), vec![], "{narrowed}");
    }
}

const NEXTEST_VALUE_FLAGS: [&str; 33] = [
    "--build-jobs", "--cargo-profile", "--cargo-message-format", "--test-threads", "--retries", "--flaky-result", "--max-fail", "--debugger",
    "--tracer", "--no-tests", "--stress-count", "--stress-duration", "--failure-output", "--success-output", "--status-level",
    "--final-status-level", "--show-progress", "--max-progress-running", "--message-format", "--message-format-version", "--archive-file",
    "--archive-format", "--extract-to", "--cargo-metadata", "--workspace-remap", "--binaries-metadata", "--target-dir-remap",
    "--build-dir-remap", "--config-file", "--user-config-file", "--tool-config-file", "-P", "--profile",
];

const BROAD: [&str; 10] = [
    r#"cd os-poc && cargo build --release --target x86_64-unknown-none -Z build-std=core,alloc,panic_abort 2>&1 | tail -40"#,
    r#"systemd-run --user --wait --collect -P -q -p MemoryMax=8G env CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=$HOME/scratch/t1850 cargo test --locked -p elm 2>&1 | grep -E 'FAILED|result|panicked'"#,
    r#"git stash list | wc -l; systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/pool CARGO_BUILD_JOBS=3 nice -n 19 cargo clippy --release --all-targets -- -D warnings 2>&1 | tail -3"#,
    r#"cd /mnt/data/tmp/tv-2014 && export CARGO_TARGET_DIR=/mnt/data/cargo-target/tvbench-supervisor; nice -n 19 cargo clippy -p tv-core --all-targets -- -D warnings 2>&1 | grep -A8 "^error" | head -14"#,
    r#"cd ~/git/scruple-issue-2605 && systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/miner nice -n 19 cargo clippy --release --workspace --all-targets -- -D warnings 2>&1 | head -50"#,
    r#"cd ~/git/glass_bench-uefi/uefi && RUSTC_WRAPPER= CARGO_TARGET_DIR=/tmp/gb-target timeout 500 cargo test 2>&1 | tail -25"#,
    r#"bun run test 2>&1 | tail -5"#,
    r#"bunx tsc --noEmit 2>&1 | tail -5; bun test 2>&1 | tail -5"#,
    r#"cd /mnt/data/supw/zz-scru && nice -n 19 docker build --label org.opencontainers.image.revision=10b1857 -t scrupool:10b1857 . 2>&1 | tail -6"#,
    r#"cd ~/git/scruple-os/tools/testpool && RUSTC_WRAPPER= cargo +stable test --release --target x86_64-unknown-linux-gnu --config 'unstable.build-std=[]' 2>&1 | grep -E "^test |test result""#,
];

const OTHER: [&str; 10] = [
    r#"git status -sb | head -3 && git log --oneline -1"#,
    r#"curl -s -m 5 -w "\nhttp %{http_code}\n" -H "Authorization: Bearer $AGENTBENCH_TOKEN" http://127.0.0.1:7420/api/version 2>&1 | head -3"#,
    r#"ssh -i ~/.ssh/agents -o BatchMode=yes root@10.100.2.219 'journalctl -u tvbench -b --no-pager | tail -25'"#,
    r#"gh run view 47101461955 -R v0l/bench-suite --log-failed 2>&1 | grep -E "^test" | head -30"#,
    r#"cd ~/git && cargo search acpi --limit 3 2>&1 | head -4"#,
    r#"bun install 2>&1 | tail -3"#,
    r#"sleep 25; curl -s -H "Authorization: Bearer $AGENTBENCH_TOKEN" $AGENTBENCH_URL/api/sessions -m 20 | python3 -c "import json,sys; print(1)""#,
    r#"docker exec homeassistant sh -c 'ls /config/.storage | grep -i auth | head -2'"#,
    r#"cargo fmt --check 2>&1 | head"#,
    r#"for id in 47101457811 47101461955; do echo "== $id"; gh run view $id -R v0l/bench-suite --json status; done"#,
];

const WRAPPED: [(&str, Weight); 10] = [
    (r#"for s in 1 2 3; do cargo test --workspace 2>&1 | tail -3; done"#, Weight::Broad),
    (r#"for i in 1 2; do env -u AGENTBENCH_SESSION CARGO_TARGET_DIR=/tmp/t nice -n 19 cargo test -p ib 2>&1 | tail -2; done"#, Weight::Broad),
    (r#"sh -c 'cd x && cargo test foo'"#, Weight::Narrow),
    (r#"bash -lc "cargo build --release""#, Weight::Broad),
    (r#"timeout 3000 ssh -o BatchMode=yes win 'powershell -NoProfile -Command "cargo test -p a"'"#, Weight::Other),
    (r#"nice -n 19 systemd-run --user --scope -q -p MemoryMax=12G cargo check -p eframe"#, Weight::Narrow),
    (r#"scripts/gate-check.sh"#, Weight::Broad),
    (r#"bash scripts/run-arm-qemu.sh 2>&1 | tail"#, Weight::Broad),
    (r#"cd a && (cargo clippy --workspace; cargo test --workspace)"#, Weight::Broad),
    (r#"if cargo check -p one 2>&1 | grep -q error; then echo bad; fi"#, Weight::Narrow),
];

const JS_RUNNERS: [(&str, Weight); 12] = [
    ("bun run test:e2e -c pw-tmp.config.ts -g relay --reporter=dot", Weight::Narrow),
    ("bun run test:e2e", Weight::Broad),
    ("yarn test:unit", Weight::Broad),
    ("cd packages/app; bunx playwright test -c pw-tmp.config.ts -g \"added relay loads\" > $TMPDIR/e2e.log 2>&1", Weight::Narrow),
    ("npx playwright test", Weight::Broad),
    ("pnpm exec playwright test e2e/relay.e2e.ts", Weight::Narrow),
    ("node_modules/.bin/playwright test --grep=relay", Weight::Narrow),
    ("bunx vitest run src/a.test.ts", Weight::Narrow),
    ("bun x vitest", Weight::Broad),
    ("yarn jest -t relay", Weight::Narrow),
    ("bunx playwright install chromium", Weight::Other),
    ("bun run dev", Weight::Other),
];

#[test]
fn js_test_runners_are_test_runs() {
    let wrong: Vec<String> = JS_RUNNERS.iter().filter(|(c, want)| classify(c) != *want).map(|(c, want)| format!("{want:?} expected, got {:?}: {c}", classify(c))).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const VERBATIM: [(&str, Weight); 26] = [
    (r#"TMPDIR=$TMPDIR nice -n 19 $TMPDIR/gate.sh"#, Weight::Broad),
    (r#"$HOME/.agents/bin/gpu-run any --min-free 4000 -- cargo test -p a"#, Weight::Broad),
    (r#"$R cargo test --locked -p vehiclebench-app --test ui no_car_answering 2>&1 | grep -B2 -A6 'panicked'"#, Weight::Narrow),
    (r#"cd os-poc && cargo rustc --release --target x86_64-unknown-none -Z build-std=core,alloc,panic_abort -- --edition 2021 -C link-arg=-Tlinker.ld -C link-arg=-nostartfiles -C link-arg=-no-pie -C link-arg=-static 2>&1 | tail -40"#, Weight::Broad),
    (r#"cd /tmp/t2605/redpool && systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/pool CARGO_BUILD_JOBS=3 LINK_SOAK_SECS=10 nice -n 19 cargo test --release --test link_liveness 2>&1 | grep -E "^test |test result|panicked|dropped|saw|error" | head -30"#, Weight::Narrow),
    (r#"bun test src/element/image-sinks.test.tsx 2>&1 | tail -20"#, Weight::Narrow),
    (r#"bun test --seed 4 src 2>&1 | grep -B2 -A8 -E '\(fail\)|^error' | head -40"#, Weight::Broad),
    (r#"for s in 1 2 3 4 5 6; do bun test --seed $s src 2>&1 | grep -E '^ *[0-9]+ fail|error: Export'; done; bun test --help 2>&1 | grep -iE 'isolat|random|seed'"#, Weight::Broad),
    (r#"cd os-poc && cargo build --release 2>&1 | tail -60"#, Weight::Broad),
    (r#"cd /tmp/rtls && RUSTC_WRAPPER= RUSTC_BOOTSTRAP=1 cargo +nightly build --release --target x86_64-uefi-sse.json -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem -Zjson-target-spec > build.log 2>&1; grep -E "^error" -A10 build.log | head -60; tail -3 build.log; ls target/*/release/*.efi"#, Weight::Broad),
    (r#"cd /tmp/rtls && RUSTC_WRAPPER= cargo +nightly tree -e features -i getrandom --target x86_64-unknown-linux-gnu 2>&1 | head -30; RUSTC_WRAPPER= cargo +nightly tree -e features -i rustls-pki-types --target x86_64-unknown-linux-gnu 2>&1 | head -20"#, Weight::Other),
    (r#"systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/pool nice -n 19 cargo test --release --lib liveness disconnects 2>&1 | grep -E "^test |test result""#, Weight::Narrow),
    (r#"systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/pool CARGO_BUILD_JOBS=3 nice -n 19 cargo test --release --lib 2>&1 | grep -E "test result|FAILED|panicked|failed|error" | head -20"#, Weight::Broad),
    (r#"cd os-poc && timeout 300 cargo build --release 2>&1 | tail -40"#, Weight::Broad),
    (r#"git diff --stat; cargo fmt --check 2>&1 | grep "^Diff in" | head -20"#, Weight::Other),
    (r#"pkill -f "cargo build" 2>/dev/null; sleep 1; ps aux | grep cargo | grep -v grep | head -3; echo done"#, Weight::Other),
    (r#"ps -eo pid,etimes,pcpu,args | grep -E "agentbench-2444|node_loss|cargo test" | grep -v grep | cut -c1-200 | head"#, Weight::Other),
    (r#"cd /tmp/t2605/redminer && grep -n "tungstenite\|serde_json" Cargo.toml | head -3; systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/miner CARGO_BUILD_JOBS=3 nice -n 19 cargo test --release --test pool_link_liveness 2>&1 | grep -E "^(error|warning)|^test |test result|panicked|dropped|Some" | head -20"#, Weight::Narrow),
    (r#"cd /tmp/zs-pw && timeout 100 bun login.ts"#, Weight::Other),
    (r#"timeout 100 bun e2etmp.ts http://localhost:5171 2>&1 | head -12"#, Weight::Other),
    (r#"gh pr checkout 102 --repo v0l/zap.stream -b pr-102 -f >/dev/null 2>&1; git log --oneline -1; docker build --target web -f Dockerfile.ssr -t zs-ssr-web:pr102 . 2>&1 | tail -4"#, Weight::Broad),
    (r#"bunx biome check $(git diff --name-only HEAD~1) 2>&1 | tail -25; bun run test 2>&1 | tail -5"#, Weight::Broad),
    (r#"cd os-poc && cargo build --release --target x86_64-unknown-none.json -Z build-std=core,alloc,panic_abort -Z json-target-spec 2>&1 | tail -80"#, Weight::Broad),
    (r#"sed -n 113,118p tests/payout_settlement.rs; systemd-run --user --scope -q -p MemoryMax=12G env CARGO_TARGET_DIR=/tmp/t2605/pool CARGO_BUILD_JOBS=3 nice -n 19 cargo build --release --all-targets 2>&1 | grep -E "^(error|warning)" -A8 | head -80"#, Weight::Broad),
    (r#"bun test --randomize --seed 7 src 2>&1 | grep -E 'Export named|\(fail\)|^src/(pages/link-handler|hooks/stream-link|.*\.test)' | grep -nE 'Export|link-handler|stream-link|fail' | head; echo; for s in $(seq 1 40); do bun test --randomize --seed $s src 2>&1 | grep -qE 'Export named' && echo -n "$s "; done; echo"#, Weight::Broad),
    (r#"sleep 2; timeout 100 bun e2etmp.ts http://localhost:5171 2>&1 | grep -E "^[a-z]+\s+imgs""#, Weight::Other),
];

#[test]
fn lines_taken_verbatim_from_stored_tool_calls_land_in_their_class() {
    let wrong: Vec<String> = VERBATIM
        .iter()
        .filter(|(c, want)| classify(c) != *want)
        .map(|(c, want)| format!("{want:?} expected, got {:?}: {c}", classify(c)))
        .collect();
    assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), VERBATIM.len(), wrong.join("\n"));
}

#[test]
fn every_real_command_line_lands_in_its_class() {
    let mut wrong = Vec::new();
    for (list, want) in [(&NARROW[..], Weight::Narrow), (&BROAD[..], Weight::Broad), (&OTHER[..], Weight::Other)] {
        for c in list {
            if classify(c) != want {
                wrong.push(format!("{want:?} expected, got {:?}: {c}", classify(c)));
            }
        }
    }
    for (c, want) in WRAPPED {
        if classify(c) != want {
            wrong.push(format!("{want:?} expected, got {:?}: {c}", classify(c)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn watch() -> Watch {
    let mut w = Watch::new(Limits::default());
    w.begin_turn();
    w
}

fn cycles(w: &mut Watch, commands: &[&str], took: u64, gap: u64, start: u64) -> Vec<String> {
    let mut lines = Vec::new();
    let mut at = start;
    for c in commands {
        at += gap;
        w.edit(at);
        at += took;
        lines.extend(w.run(c, took, at));
    }
    lines
}

fn share_lines(lines: &[String]) -> usize {
    lines.iter().filter(|l| l.contains("of this session so far")).count()
}

#[test]
fn twenty_different_commands_with_no_edit_never_fire() {
    let mut w = watch();
    let mut lines = Vec::new();
    for i in 0..20u64 {
        lines.extend(w.run(&format!("ssh box-{i} uptime"), 10, 20 + i * 20));
    }
    for i in 0..20u64 {
        lines.extend(w.run(&format!("cargo test -p crate{i} --lib"), 10, 420 + i * 20));
        lines.extend(w.run(&format!("cargo clippy --workspace --features f{i}"), 10, 430 + i * 20));
    }
    assert_eq!(share_lines(&lines), 0, "{lines:?}");
    assert_eq!(w.split.broad_cycle_secs, 0);
}

#[test]
fn twenty_reruns_with_an_edit_between_inside_400_seconds_fire_once() {
    let mut w = watch();
    let lines = cycles(&mut w, &["cargo test --workspace"; 20], 10, 10, 0);
    assert_eq!(share_lines(&lines), 1, "{lines:?}");
    let line = lines.iter().find(|l| l.contains("of this session so far")).unwrap();
    assert!(line.contains("percent") && line.contains("carry on") && line.contains("broad"), "{line}");
    assert_eq!((w.split.broad_cycle_secs, w.split.broad_runs), (200, 20));
}

#[test]
fn the_same_reruns_spread_over_2000_seconds_do_not_fire() {
    let mut w = watch();
    let lines = cycles(&mut w, &["cargo test --workspace"; 20], 10, 90, 0);
    assert_eq!(share_lines(&lines), 0, "{lines:?}");
    assert_eq!(w.split.broad_cycle_secs, 200);
}

#[test]
fn a_loop_of_three_different_broad_commands_with_an_edit_between_fires() {
    let mut w = watch();
    let round = ["cargo clippy --workspace --all-targets", "cargo test --workspace", "cargo build --release"];
    let mut lines = Vec::new();
    let mut at = 0;
    for _ in 0..4 {
        lines.extend(cycles(&mut w, &round, 10, 5, at));
        at = w.active_secs();
    }
    assert_eq!(share_lines(&lines), 1, "{lines:?}");
    assert!(w.split.counted.iter().any(|c| c.contains("clippy")) && w.split.counted.iter().any(|c| c.contains("build")));
    assert_eq!(w.split.broad_runs, 12);
}

#[test]
fn thirty_narrow_runs_never_fire_and_never_count() {
    let mut w = watch();
    let lines = cycles(&mut w, &["cargo test -p core -- one_test"; 30], 10, 1, 0);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(w.split.narrow_secs, 300);
    assert_eq!((w.split.broad_cycle_secs, w.split.broad_runs, w.split.slow_commands), (0, 0, 0));
}

#[test]
fn a_slow_narrow_run_counts_as_broad_and_warns() {
    let mut w = watch();
    w.run("cargo test -p core -- one_test", 5, 5);
    let first = w.run("cargo test -p core -- one_test", 61, 70);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].starts_with("[slow: this took 61s") && !first[0].contains("after each change"), "{first:?}");
    w.edit(71);
    let again = w.run("cargo test -p core -- one_test", 70, 150);
    assert!(
        again.iter().any(|l| l == "[slow: this took 70s. Do the rest of the edits first and run this once at the end, not after each change.]"),
        "{again:?}"
    );
    assert_eq!((w.split.narrow_secs, w.split.broad_runs, w.split.broad_cycle_secs), (5, 1, 70));
}

#[test]
fn a_long_first_run_gets_one_neutral_line_and_no_share_warning() {
    let mut w = watch();
    let lines = w.run("cargo build --release", 300, 400);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("[slow: this took 300s") && !lines[0].contains("after each change"), "{lines:?}");
    assert_eq!(w.split.broad_cycle_secs, 0);
}

#[test]
fn a_fast_command_gets_no_warning_and_a_slow_other_command_gets_none() {
    let mut w = watch();
    assert!(w.run("cargo test --workspace", 59, 59).is_empty());
    assert!(w.run("ssh box long-job", 500, 600).is_empty());
    assert_eq!(w.split.slow_commands, 0);
}

#[test]
fn the_third_slow_command_in_a_turn_adds_the_second_line_and_the_count_is_kept() {
    let mut w = watch();
    let mut at = 0;
    let mut seen = Vec::new();
    for turn in 0..2 {
        if turn == 1 {
            w.begin_turn();
        }
        for _ in 0..3 {
            w.edit(at);
            at += 100;
            seen.push(w.run("cargo test --workspace", 100, at).iter().any(|l| l == "[3 slow commands this turn. Stop running them between edits.]"));
        }
    }
    assert_eq!(seen, [false, false, true, false, false, true]);
    assert_eq!((w.split.slow_commands, w.split.slow_secs), (6, 600));
}

#[test]
fn the_share_repeats_only_after_ten_more_points_and_once_per_turn() {
    let mut w = watch();
    let first = cycles(&mut w, &["cargo test --workspace"; 20], 10, 10, 0);
    assert_eq!(share_lines(&first), 1, "once per turn: {first:?}");
    w.begin_turn();
    let at = w.active_secs();
    let same = cycles(&mut w, &["cargo test --workspace"; 3], 10, 10, at);
    assert_eq!(share_lines(&same), 0, "a new turn alone does not repeat before ten more points: {same:?}");
    let at = w.active_secs();
    let more = cycles(&mut w, &["cargo test --workspace"; 20], 10, 0, at);
    assert_eq!(share_lines(&more), 1, "ten more points in a new turn fire once: {more:?}");
}

#[test]
fn a_short_session_and_the_command_heavy_label_stay_quiet() {
    let mut w = watch();
    let lines = cycles(&mut w, &["cargo test --workspace"; 8], 10, 0, 0);
    assert_eq!(share_lines(&lines), 0, "an 80 second session is too short to mean anything: {lines:?}");
    let mut heavy = Watch::new(Limits { command_heavy: true, ..Limits::default() });
    heavy.begin_turn();
    let lines = cycles(&mut heavy, &["cargo test --workspace"; 20], 10, 0, 0);
    assert_eq!(share_lines(&lines), 0, "{lines:?}");
    assert_eq!(heavy.split.broad_cycle_secs, 200, "still recorded");
}

#[test]
fn the_limits_are_settings_not_literals() {
    let mut w = Watch::new(Limits { slow_secs: 1, ..Limits::default() });
    w.begin_turn();
    assert_eq!(w.run("cargo build --release", 2, 2).len(), 1);
    let mut low = Watch::new(Limits { share_pct: 20, min_session_secs: 10, ..Limits::default() });
    low.begin_turn();
    let lines = cycles(&mut low, &["cargo test --workspace"; 3], 10, 30, 0);
    assert_eq!(share_lines(&lines), 1, "{lines:?}");
}

#[test]
fn a_background_job_is_warned_once_while_running_and_counted_once_at_the_end() {
    let mut w = watch();
    w.start_job("job-1", "cargo build --release", 0);
    assert!(w.poll_running("job-1", 30).is_none());
    assert!(w.poll_running("job-1", 70).unwrap().contains("still running after 70s"));
    assert!(w.poll_running("job-1", 90).is_none());
    assert!(w.finish_job("job-1", 120).is_empty());
    assert!(w.finish_job("job-1", 121).is_empty());
    assert_eq!(w.split.other_secs, 120);
}

#[test]
fn shares_are_the_three_parts_of_the_active_time() {
    let split = crate::work::ToolSplit { broad_cycle_secs: 50, narrow_secs: 20, other_secs: 10, active_secs: 100, ..Default::default() };
    assert_eq!(shares(&split), Some((50, 20, 10)));
    assert_eq!(shares(&crate::work::ToolSplit::default()), None);
}

#[test]
fn output_files_and_detached_commands_are_read_from_the_command_line() {
    for command in ["t > /tmp/l", "t 2>>/tmp/l", "t &> /tmp/l", "t 2>&1 | tee -a /tmp/l | tail", "bash -c 't >/tmp/l 2>&1'"] {
        assert_eq!(output_files(command), ["/tmp/l"], "{command}");
    }
    assert!(output_files("t 2>&1 >/dev/null < in").is_empty());
    assert!(detaches("setsid t") && detaches("nohup t") && detaches("t & echo"));
    assert!(!detaches("a && b 2>&1 &> c"));
}
