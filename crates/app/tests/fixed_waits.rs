use std::path::{Path, PathBuf};

const NOTHING_HAPPENS_OR_TIMED: &[(&str, &str, &str)] = &[
    (
        "questions.rs",
        "assert!(h.state().reply_target(s.boss).is_none(), \"a short press is not a reply\");",
        "a long press is timed by the wall clock: settling would age the short press into a long one",
    ),
    (
        "nodes.rs",
        "assert_eq!(h.state().nodes_shown(), 0);",
        "asserts that nothing appears: the missing endpoint is polled forever so no wait can end, and a fixed look cannot hide a failure",
    ),
    (
        "font_stills.rs",
        "assert_eq!(h.state().header_bottoms()[0], 0.0, \"the header painted before the fonts arrived\");",
        "asserts that nothing paints while the font scan is held by the test: no state can end the wait",
    ),
    (
        "client.rs",
        "assert!(client.overview_state.lock().unwrap().0, \"released with the body not yet cached\");",
        STAYS,
    ),
    ("runner.rs", "assert!(runner.is_running(s.id));", STAYS),
    ("runner.rs", "assert!(runner.is_running(s.id), \"the model is still blocked\");", STAYS),
    ("runner.rs", "assert!(runner.is_running(worker.id));", STAYS),
    ("runner.rs", "assert_eq!(runner.store().session(s.id).unwrap().title, \"t\");", STAYS),
    ("runner.rs", "assert_eq!(r.store.session(r.worker.id).unwrap().status, SessionStatus::Stopped);", STAYS),
    ("runner.rs", "assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some(\"supervisor\"));", STAYS),
    ("runner.rs", "assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some(expected));", STAYS),
    ("runner.rs", "assert_eq!(r.store.session(r.worker.id).unwrap().stopped_by.as_deref(), Some(\"user\"));", STAYS),
    ("git.rs", "for _ in 0..3 {", "retries a git command that must succeed; it is not a wait for state"),
];

const STAYS: &str = "asserts that a state already reached did not change: a slower host cannot make it false";

fn allowed(file: &str, source_line: &str) -> bool {
    NOTHING_HAPPENS_OR_TIMED.iter().any(|(f, text, _)| *f == file && source_line.trim() == *text)
}

fn reads_the_window_or_the_store(next: &str) -> bool {
    let read = ["state()", "store.", "h.query", "h.get_"].iter().any(|r| next.contains(r));
    let asserts = next.starts_with("assert") && read;
    let needs_value = next.starts_with("let ")
        && next.contains("state()")
        && (next.contains(".unwrap()") || next.contains(".expect("));
    asserts || needs_value || next.contains(".get_by_label")
}

fn fixed_wait_then_state_reads(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains(".run_steps(") {
            continue;
        }
        let next = lines.iter().enumerate().skip(i + 1).find(|(_, l)| {
            let l = l.trim_start();
            !l.is_empty() && !l.starts_with("//") && !l.starts_with("shot(")
        });
        if let Some((n, next)) = next
            && reads_the_window_or_the_store(next.trim_start())
        {
            found.push(n + 1);
        }
    }
    found
}

fn condition(line: &str) -> Option<&str> {
    let rest = &line[line.find("assert!(")? + "assert!(".len()..];
    let mut depth = 0i32;
    for (at, c) in rest.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return Some(&rest[..at]),
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => return Some(&rest[..at]),
            _ => {}
        }
    }
    Some(rest)
}

fn bound_to_elapsed(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter(|l| l.trim_end().ends_with(".elapsed();"))
        .filter_map(|l| l.trim_start().strip_prefix("let ")?.split_once(" = "))
        .map(|(name, _)| name)
        .collect()
}

fn measured_duration_bounds(source: &str) -> Vec<usize> {
    let durations = bound_to_elapsed(source);
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let Some(condition) = condition(line) else { return false };
            let Some((measured, bound)) = condition.split_once(" < ").or_else(|| condition.split_once(" <= ")) else {
                return false;
            };
            let timed = measured.contains("elapsed()") || durations.contains(&measured) || measured == "median";
            let generous = bound.contains("LOADED_CEILING") || bound.contains("wait_ceiling()");
            timed && !generous
        })
        .map(|(i, _)| i + 1)
        .collect()
}

fn code_after<'a>(lines: &[&'a str], i: usize) -> Option<(usize, &'a str)> {
    lines.iter().enumerate().skip(i + 1).map(|(n, l)| (n, l.trim_start())).find(|(_, l)| !l.is_empty() && !l.starts_with("//"))
}

fn absence(condition: &str) -> bool {
    condition.starts_with('!') || condition.contains("is_empty()") || condition.contains("is_none()")
}

fn fixed_sleep_then_expect(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    (0..lines.len())
        .filter(|&i| lines[i].contains("sleep(") && lines[i].contains("Duration::from_") && lines[i].trim_end().ends_with(';'))
        .filter_map(|i| code_after(&lines, i))
        .filter(|(_, next)| next.starts_with("assert") && !condition(next).is_some_and(absence))
        .map(|(n, _)| n + 1)
        .collect()
}

fn loop_body<'a>(lines: &[&'a str], i: usize) -> Vec<&'a str> {
    let indent = lines[i].len() - lines[i].trim_start().len();
    lines[i + 1..].iter().take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() > indent).copied().collect()
}

fn leaves(body: &[&str]) -> bool {
    body.iter().any(|l| l.contains("break") || l.contains("return"))
}

fn polls_that_never_leave(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    (0..lines.len())
        .filter(|&i| lines[i].trim_start().starts_with("for _ in agent_core::testing::polls()") && !leaves(&loop_body(&lines, i)))
        .map(|i| i + 1)
        .collect()
}

fn counted_polls(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    (0..lines.len())
        .filter(|&i| {
            let head = lines[i].trim_start();
            if !head.starts_with("for _ in 0..") || !head.ends_with('{') {
                return false;
            }
            let body = loop_body(&lines, i);
            body.iter().any(|l| l.contains("sleep(")) && leaves(&body)
        })
        .map(|i| i + 1)
        .collect()
}

fn test_code(path: &Path, source: &str) -> String {
    let name = path.file_name().unwrap().to_string_lossy();
    let whole = path.components().any(|c| c.as_os_str() == "tests") || name.ends_with("tests.rs");
    let mut inside = whole;
    source
        .lines()
        .map(|l| {
            inside |= l.starts_with("mod tests") || l.starts_with("#[cfg(test)]") || l.starts_with("#[cfg(all(test");
            if inside { l } else { "" }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("app/tests/fixed_waits.rs") {
            into.push(path);
        }
    }
}

fn crate_files(folders: &[&str]) -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for member in std::fs::read_dir(crates).unwrap().flatten() {
        for folder in folders {
            rust_files(&member.path().join(folder), &mut files);
        }
    }
    files.sort();
    files
}

fn offenders(files: &[PathBuf], scan: fn(&str) -> Vec<usize>) -> Vec<String> {
    assert!(files.len() > 10, "the test files were not found: {files:?}");
    let mut bad = Vec::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        let source = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for line in scan(&test_code(file, &source)) {
            if !allowed(&name, lines[line - 1]) {
                bad.push(format!("{}:{line}", file.display()));
            }
        }
    }
    bad
}

#[test]
fn no_test_reads_app_state_right_after_a_fixed_frame_wait() {
    let bad = offenders(&crate_files(&["tests"]), fixed_wait_then_state_reads);
    assert!(bad.is_empty(), "use run_settled, until_label or until instead of a fixed wait:\n{}", bad.join("\n"));
}

#[test]
fn no_test_bounds_a_measured_duration_tighter_than_a_loaded_host() {
    let bad = offenders(&crate_files(&["src", "tests"]), measured_duration_bounds);
    assert!(
        bad.is_empty(),
        "assert the state that was reached, or bound a hang with LOADED_CEILING or wait_ceiling():\n{}",
        bad.join("\n")
    );
}

#[test]
fn no_test_expects_something_to_have_happened_after_a_fixed_sleep() {
    let bad = offenders(&crate_files(&["src", "tests"]), fixed_sleep_then_expect);
    assert!(bad.is_empty(), "poll for the state up to LOADED_CEILING instead of sleeping:\n{}", bad.join("\n"));
}

#[test]
fn no_test_gives_up_after_a_counted_number_of_sleeps() {
    let bad = offenders(&crate_files(&["src", "tests"]), counted_polls);
    assert!(bad.is_empty(), "poll up to LOADED_CEILING instead of a counted loop:\n{}", bad.join("\n"));
}

#[test]
fn no_poll_runs_to_the_ceiling_without_a_way_out() {
    let bad = offenders(&crate_files(&["src", "tests"]), polls_that_never_leave);
    assert!(bad.is_empty(), "a polls() loop must break or return:\n{}", bad.join("\n"));
}

#[test]
fn a_hang_guard_fires_before_nextest_kills_the_test() {
    use agent_core::testing::{NEXTEST_PERIOD_SECS, NEXTEST_PERIODS};
    let config = include_str!("../../../.config/nextest.toml");
    let kill = format!("slow-timeout = {{ period = \"{NEXTEST_PERIOD_SECS}s\", terminate-after = {NEXTEST_PERIODS},");
    assert_eq!(config.matches(&kill).count(), config.matches("slow-timeout").count(), "{config}");
}

#[test]
fn the_scan_flags_sleeps_and_counted_polls() {
    let slept = "sleep(Duration::from_millis(100)).await;\nassert_eq!(title, \"t\");\nsleep(Duration::from_millis(100));\nassert!(!done);\nsleep(Duration::from_millis(100));\nassert!(seen.is_empty());\n";
    assert_eq!(fixed_sleep_then_expect(slept), vec![2]);
    let counted = "    for _ in 0..100 {\n        if up() {\n            break;\n        }\n        sleep(PAUSE);\n    }\n    for _ in 0..3 {\n        h.step();\n    }\n";
    assert_eq!(counted_polls(counted), vec![1]);
}

#[test]
fn the_scan_flags_the_autoscroll_chip_file_from_the_failing_commit() {
    let before = include_str!("fixtures/scan/autoscroll_chip_cd4333f0.txt");
    assert_eq!(fixed_wait_then_state_reads(before), vec![16, 27, 33]);
}

#[test]
fn the_scan_flags_the_autoscroll_chip_test_as_it_was_before_the_fix() {
    let before = "        h.run_steps(6);\n        assert!(!h.state().follows(s.id), \"scrolled up\");\n        h.run_steps(30);\n        assert!(h.state().follows(s.id), \"back\");\n";
    assert_eq!(fixed_wait_then_state_reads(before), vec![2, 4]);
    let label = "    h.run_steps(3);\n    let key = h.get_by_label(\"speak\");\n";
    assert_eq!(fixed_wait_then_state_reads(label), vec![2]);
    let past_a_still = "    h.run_steps(3);\n    shot(&mut h, \"x\");\n    assert!(h.query_all_by_label(\"choose font\").count() == 0);\n";
    assert_eq!(fixed_wait_then_state_reads(past_a_still), vec![3]);
    let render_only = "    h.run_steps(3);\n    shot(&mut h, \"x\");\n";
    assert!(fixed_wait_then_state_reads(render_only).is_empty());
    let onboarding = "    click_label(&mut h, \"finish\");\n    h.run_steps(3);\n    assert!(!h.state().onboarding_open());\n";
    assert_eq!(fixed_wait_then_state_reads(onboarding), vec![3]);
}

#[test]
fn the_scan_flags_upper_bounds_on_measured_time_only() {
    let tight = "assert!(median < Duration::from_millis(5), \"{median:?}\");\nassert!(started.elapsed() < Duration::from_secs(2));\nlet gui = started.elapsed();\nassert!(gui < full, \"{gui:?}\");\nassert!(start.elapsed().as_secs() < 30, \"no reply\");\n";
    assert_eq!(measured_duration_bounds(tight), vec![1, 2, 4, 5]);
    let fine = "assert!(begun.elapsed() >= Duration::from_secs(3));\nassert!(start.elapsed() < wait_ceiling(), \"x\");\nassert!(began.elapsed() < LOADED_CEILING);\nassert!(a < b, \"{:?}\", t.elapsed());\n";
    assert!(measured_duration_bounds(fine).is_empty());
}
