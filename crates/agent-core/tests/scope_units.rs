use std::path::{Path, PathBuf};

const NOT_A_LAUNCH: [&str; 1] = ["agent-native/src/secrets.rs"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn every_file_that_starts_a_systemd_scope_goes_through_the_unit_helper() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let mut files = Vec::new();
    for krate in ["agent-core", "agent-native"] {
        sources(&crates.join(krate), &mut files);
    }
    assert!(files.len() > 10, "{}", files.len());
    let launch = "\"systemd-run\"";
    let mut bare = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&crates).unwrap().to_string_lossy().to_string();
        if rel.ends_with("tests/scope_units.rs") || NOT_A_LAUNCH.iter().any(|n| rel == *n) {
            continue;
        }
        let text = std::fs::read_to_string(f).unwrap();
        if text.contains(launch) && !text.contains("fresh_unit") && !text.contains("tracked_units") {
            bare.push(rel);
        }
    }
    assert!(bare.is_empty(), "these start systemd-run without scope::fresh_unit and scope::tracked_units, so a killed test scope stays failed in the user manager: {bare:?}");
}
