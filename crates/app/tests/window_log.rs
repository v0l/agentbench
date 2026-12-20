use std::time::{Duration, Instant};

fn read_log(dir: &std::path::Path) -> String {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
        .collect()
}

#[test]
fn the_window_start_writes_startup_limit_and_descriptor_lines_to_the_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let first = agentbench::begin_window(dir.path());
    let second = agentbench::begin_window(&dir.path().join("other"));
    assert!(first.is_some(), "the first call owns the file log");
    assert!(second.is_none(), "a second call must not replace the first subscriber");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        text = read_log(dir.path());
        if text.contains("descriptors: ") {
            break;
        }
    }
    drop(first);
    let text = if text.contains("descriptors: ") { text } else { read_log(dir.path()) };
    assert!(text.contains("startup "), "no startup block in:\n{text}");
    assert!(text.contains("descriptors: "), "no descriptor line in:\n{text}");
    assert!(text.contains("of soft ") && text.contains("hard "), "no limit in the descriptor line:\n{text}");
}
