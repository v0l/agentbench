use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn has_platform_cfg(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        if line.starts_with("//") {
            return false;
        }
        ["cfg(", "cfg!(", "cfg_attr("].iter().any(|marker| {
            line.match_indices(marker).any(|(at, _)| {
                let rest = &line[at..];
                ["target_os", "windows", "macos", "unix"]
                    .iter()
                    .any(|word| rest.contains(word))
            })
        })
    })
}

fn tag_input_checkout_refs(dir: &Path) -> Vec<String> {
    let mut offenders = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if !path.extension().is_some_and(|e| e == "yml" || e == "yaml") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("ref:") && line.contains("inputs.tag") {
                offenders.push(format!(
                    "{}:{}: {}",
                    path.file_name().unwrap().to_string_lossy(),
                    n + 1,
                    line
                ));
            }
        }
    }
    offenders
}

#[test]
fn no_workflow_checks_out_a_ref_taken_from_the_tag_input() {
    let offenders = tag_input_checkout_refs(&root().join(".github/workflows"));
    assert!(
        offenders.is_empty(),
        "the tag input is a label, checkouts must use github.ref: {offenders:#?}"
    );
}

fn ci_files() -> Vec<(PathBuf, String)> {
    let github = root().join(".github");
    let mut paths: Vec<PathBuf> = fs::read_dir(github.join("workflows"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.extend(
        fs::read_dir(github.join("actions"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("action.yml")),
    );
    paths
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (path, text)
        })
        .collect()
}

fn env_name(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(text.len());
    &text[..end]
}

#[test]
fn every_env_expression_names_a_variable_the_file_declares() {
    let mut offenders = Vec::new();
    for (path, text) in ci_files() {
        for (at, _) in text.match_indices("env.") {
            if !text[..at].ends_with("{{ ") {
                continue;
            }
            let name = env_name(&text[at + 4..]);
            let declared = text
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{name}:")));
            if !declared {
                offenders.push(format!("{}: env.{name}", path.display()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "runner variables are not in the env context and expand to nothing: {offenders:?}"
    );
}

#[test]
fn system_libraries_are_installed_only_by_the_media_libs_action() {
    let offenders: Vec<String> = ci_files()
        .into_iter()
        .filter(|(path, _)| !path.ends_with("media-libs/action.yml"))
        .filter(|(_, text)| text.split_whitespace().any(|word| word.ends_with("-dev")))
        .map(|(path, _)| path.display().to_string())
        .collect();
    assert!(offenders.is_empty(), "second package list: {offenders:?}");
}

fn package_name(manifest: &str) -> String {
    manifest
        .lines()
        .find_map(|l| l.strip_prefix("name = "))
        .map(|n| n.trim().trim_matches('"').to_string())
        .expect("package name")
}

type Jobs = BTreeMap<String, (String, String)>;

fn jobs(ci: &str) -> Jobs {
    let mut jobs: Jobs = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut in_jobs = false;
    for line in ci.lines() {
        if line.starts_with("jobs:") {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 2 && line.trim_end().ends_with(':') {
            let id = line.trim().trim_end_matches(':').to_string();
            jobs.insert(id.clone(), (String::new(), String::new()));
            current = Some(id);
        } else if let Some(id) = &current {
            let entry = jobs.get_mut(id).unwrap();
            if let Some(runner) = line.trim().strip_prefix("runs-on:") {
                entry.0 = runner.trim().to_string();
            }
            if let Some(cmd) = line.trim().strip_prefix("run:") {
                entry.1.push_str(cmd);
                entry.1.push('\n');
            }
        }
    }
    jobs
}

fn covered_by(jobs: &Jobs, os: &str, package: &str) -> Option<String> {
    jobs.iter()
        .filter(|(_, (runner, _))| runner.contains(os))
        .find(|(_, (_, commands))| {
            commands.lines().any(|cmd| {
                let words: Vec<&str> = cmd.split_whitespace().collect();
                let compiles = words
                    .iter()
                    .any(|w| ["check", "clippy", "build", "test"].contains(w));
                let named = words.windows(2).any(|w| w[0] == "-p" && w[1] == package);
                compiles && (named || words.contains(&"--workspace"))
            })
        })
        .map(|(id, _)| id.clone())
}

#[test]
fn every_crate_with_a_platform_cfg_is_compiled_by_a_macos_and_a_windows_job() {
    let root = root();
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let jobs = jobs(&ci);
    assert!(jobs.values().any(|(r, _)| r.contains("macos")), "no macos job in ci.yml");
    assert!(jobs.values().any(|(r, _)| r.contains("windows")), "no windows job in ci.yml");

    let mut files_by_package: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in fs::read_dir(root.join("crates")).unwrap() {
        let dir = entry.unwrap().path();
        let manifest = dir.join("Cargo.toml");
        if !manifest.exists() {
            continue;
        }
        let package = package_name(&fs::read_to_string(&manifest).unwrap());
        let mut files = Vec::new();
        rust_files(&dir.join("src"), &mut files);
        let build = dir.join("build.rs");
        if build.exists() {
            files.push(build);
        }
        for file in files {
            if has_platform_cfg(&fs::read_to_string(&file).unwrap()) {
                let rel = file.strip_prefix(&root).unwrap().display().to_string();
                files_by_package.entry(package.clone()).or_default().insert(rel);
            }
        }
    }
    assert!(
        files_by_package.contains_key("agentbench"),
        "scan found no cfg files in the app crate"
    );

    let mut gaps = Vec::new();
    for (package, files) in &files_by_package {
        for os in ["macos", "windows"] {
            if covered_by(&jobs, os, package).is_none() {
                gaps.push(format!(
                    "no {os} job in ci.yml compiles `{package}` (cfg blocks in {} files, e.g. {}): add `-p {package}` to a cargo check there",
                    files.len(),
                    files.iter().next().unwrap()
                ));
            }
        }
    }
    assert!(gaps.is_empty(), "{}", gaps.join("\n"));
}
