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
];

fn allowed(file: &str, source_line: &str) -> bool {
    NOTHING_HAPPENS_OR_TIMED.iter().any(|(f, text, _)| *f == file && source_line.trim() == *text)
}

fn fixed_wait_then_state_reads(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    lines
        .windows(2)
        .enumerate()
        .filter(|(_, w)| {
            let next = w[1].trim_start();
            let asserts = next.starts_with("assert") && (next.contains("state()") || next.contains("store."));
            let needs_value = next.starts_with("let ")
                && next.contains("state()")
                && (next.contains(".unwrap()") || next.contains(".expect("));
            w[0].contains(".run_steps(") && (asserts || needs_value || next.contains(".get_by_label"))
        })
        .map(|(i, _)| i + 2)
        .collect()
}

fn rust_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

fn test_files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    files.sort();
    files
}

#[test]
fn no_test_reads_app_state_right_after_a_fixed_frame_wait() {
    let mut bad = Vec::new();
    let files = test_files();
    assert!(files.len() > 10, "the test files were not found: {files:?}");
    for file in &files {
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        let source = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for line in fixed_wait_then_state_reads(&source) {
            if !allowed(&name, lines[line - 1]) {
                bad.push(format!("{name}:{line}"));
            }
        }
    }
    assert!(bad.is_empty(), "use run_settled, until_label or until instead of a fixed wait: {bad:?}");
}

#[test]
fn the_scan_flags_the_autoscroll_chip_file_from_the_failing_commit() {
    let before = include_str!("fixtures/scan/autoscroll_chip_cd4333f0.txt");
    assert_eq!(fixed_wait_then_state_reads(before), vec![27, 33]);
}

#[test]
fn the_scan_flags_the_autoscroll_chip_test_as_it_was_before_the_fix() {
    let before = "        h.run_steps(6);\n        assert!(!h.state().follows(s.id), \"scrolled up\");\n        h.run_steps(30);\n        assert!(h.state().follows(s.id), \"back\");\n";
    assert_eq!(fixed_wait_then_state_reads(before), vec![2, 4]);
    let label = "    h.run_steps(3);\n    let key = h.get_by_label(\"speak\");\n";
    assert_eq!(fixed_wait_then_state_reads(label), vec![2]);
    let render_only = "    h.run_steps(3);\n    shot(&mut h, \"x\");\n";
    assert!(fixed_wait_then_state_reads(render_only).is_empty());
    let onboarding = "    click_label(&mut h, \"finish\");\n    h.run_steps(3);\n    assert!(!h.state().onboarding_open());\n";
    assert_eq!(fixed_wait_then_state_reads(onboarding), vec![3]);
}
