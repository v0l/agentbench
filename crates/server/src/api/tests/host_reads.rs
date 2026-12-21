use std::path::{Path, PathBuf};

const HOST_READS: [&str; 6] = ["dirs::home_dir", "env::var", "env_var(", "\"/proc", "\"/sys", "current_dir("];

const ALLOWED: [(&str, &str, &str); 0] = [];

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if name != "tests" {
                sources(&path, into);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" {
            into.push(path);
        }
    }
}

#[test]
fn no_route_handler_reads_the_host_outside_the_api_state() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() > 5, "found only {} api sources", files.len());
    let mut found = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&root).unwrap().display().to_string();
        let text = std::fs::read_to_string(&file).unwrap();
        for (n, line) in text.lines().enumerate() {
            for needle in HOST_READS {
                if line.contains(needle) && !ALLOWED.iter().any(|(f, n2, _)| *f == rel && *n2 == needle) {
                    found.push(format!("{rel}:{}: {needle}", n + 1));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "a handler reads the host directly, take it from Api (like Api.home) or allow it in ALLOWED with a reason: {found:#?}"
    );
}
