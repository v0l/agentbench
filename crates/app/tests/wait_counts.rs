#[test]
fn no_transcript_wait_demands_an_exact_row_count() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut exact = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") || path.ends_with("wait_counts.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            if line.contains("until") && line.contains("transcript_len(") && line.contains(") == ") {
                exact.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        exact.is_empty(),
        "a row can arrive after the count the test expects, so wait for at least N:\n{}",
        exact.join("\n")
    );
}
