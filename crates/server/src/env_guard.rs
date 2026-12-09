use std::path::{Path, PathBuf};

const ALLOWED: &[&str] = &["cli.rs", "git.rs", "github.rs", "search.rs", "tui/net.rs", "env_guard.rs"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn reads_the_environment(text: &str) -> Vec<usize> {
    let needle = ["std::env::var(\"", "AGENTBENCH_"].concat();
    text.lines().enumerate().filter(|(_, l)| l.contains(&needle)).map(|(i, _)| i + 1).collect()
}

#[test]
fn only_the_allowed_files_read_agentbench_variables_from_the_environment() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut bad = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        for line in reads_the_environment(&std::fs::read_to_string(&f).unwrap()) {
            bad.push(format!("{rel}:{line}"));
        }
    }
    assert!(bad.is_empty(), "pass the value in as an argument instead: {bad:?}");
}

fn function_body<'a>(text: &'a str, signature: &str) -> &'a str {
    let start = text.find(signature).unwrap();
    let rest = &text[start..];
    let end = rest.find("\n}\r\n").or_else(|| rest.find("\n}\n")).unwrap();
    &rest[..end]
}

#[test]
fn a_function_body_is_found_in_text_with_windows_line_endings() {
    let text = "fn a() {\r\n    1\r\n}\r\n\r\npub async fn b() {\r\n    2\r\n}\r\n";
    assert!(function_body(text, "pub async fn b").contains('2'));
    assert!(!function_body(&text.replace("\r\n", "\n"), "fn a").contains('2'));
}

#[test]
fn the_restart_request_takes_its_session_from_the_caller() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli.rs")).unwrap();
    let body = function_body(&text, "pub async fn ask_restart");
    assert!(!body.contains("std::env"), "{body}");
}
