use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn tells_to_run_systemctl_on_the_server_unit(line: &str) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find("systemctl") {
        let after = &rest[at + "systemctl".len()..];
        let words: Vec<&str> = after
            .split(|c: char| c.is_whitespace() || c == '`' || c == ')' || c == '"')
            .filter(|w| !w.is_empty() && !w.starts_with("--"))
            .take(2)
            .collect();
        if let [verb, unit] = words[..] {
            let unit = unit.trim_end_matches(['.', ',', ';']);
            let verb_hits = matches!(verb, "restart" | "stop" | "kill" | "try-restart");
            let unit_hits = unit == "agentbench" || unit == "agentbench.service";
            if verb_hits && unit_hits {
                return true;
            }
        }
        rest = after;
    }
    false
}

#[test]
fn the_detector_flags_the_old_rollback_text() {
    assert!(tells_to_run_systemctl_on_the_server_unit(
        "then call the restart_server tool (or: systemctl --user restart agentbench)"
    ));
    assert!(tells_to_run_systemctl_on_the_server_unit("systemctl stop agentbench.service"));
    assert!(!tells_to_run_systemctl_on_the_server_unit(
        "systemctl --user restart agentbench-worker.service"
    ));
    assert!(!tells_to_run_systemctl_on_the_server_unit(
        "use the command rather than `systemctl restart`:"
    ));
}

#[test]
fn no_script_or_doc_tells_the_reader_to_restart_or_stop_the_unit_with_systemctl() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    collect(&root.join("scripts"), &mut files);
    collect(&root.join("docs"), &mut files);
    files.push(root.join("README.md"));
    files.push(root.join("AGENTS.md"));
    let mut hits = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            if tells_to_run_systemctl_on_the_server_unit(line) {
                hits.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "restart only with the restart_server tool or `agentbench-server restart`:\n{}",
        hits.join("\n")
    );
}
