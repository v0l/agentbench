use serde_yaml_ng::Value;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub lint: Vec<String>,
    pub uncovered: Vec<String>,
    pub drivers: Vec<(String, String)>,
}

const VULKAN_DRIVER_LISTS: [&str; 2] = ["VK_ICD_FILENAMES", "VK_DRIVER_FILES"];
const GL_DRIVER_CHOICES: [&str; 3] = ["__EGL_VENDOR_LIBRARY_FILENAMES", "LIBGL_ALWAYS_SOFTWARE", "GALLIUM_DRIVER"];

fn installed_as(asked: &Path) -> Option<std::path::PathBuf> {
    if asked.is_file() {
        return Some(asked.to_path_buf());
    }
    let driver = |p: &Path| p.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()).map(str::to_string);
    let wanted = driver(asked)?;
    let mut same: Vec<_> = std::fs::read_dir(asked.parent()?)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json") && driver(p).as_ref() == Some(&wanted))
        .collect();
    same.sort();
    same.into_iter().next()
}

pub fn installed_drivers(mut drivers: Vec<(String, String)>) -> Vec<(String, String)> {
    for (name, list) in drivers.iter_mut().filter(|(name, _)| VULKAN_DRIVER_LISTS.contains(&name.as_str())) {
        let here: Vec<_> = std::env::split_paths(list.as_str()).filter_map(|p| installed_as(&p)).collect();
        match std::env::join_paths(&here) {
            Ok(found) if !here.is_empty() => *list = found.to_string_lossy().into_owned(),
            _ => {
                tracing::warn!("merge gate: CI tests with {name}={list}, which is not installed here, so the tests use this machine's own graphics driver");
                return Vec::new();
            }
        }
    }
    drivers
}

pub fn of(repo: &Path, rev: &str) -> Plan {
    let list = |dir: &str| crate::git::log_one(repo, &["ls-tree", "--name-only", rev, dir]).unwrap_or_default();
    let pinned = !list("rust-toolchain").is_empty() || !list("rust-toolchain.toml").is_empty();
    let mut plan = Plan::default();
    for file in list(".github/workflows/").lines().filter(|f| f.ends_with(".yml") || f.ends_with(".yaml")) {
        let Some(text) = crate::git::log_one(repo, &["show", &format!("{rev}:{file}")]) else { continue };
        match serde_yaml_ng::from_str::<Value>(&text) {
            Ok(workflow) => add(&mut plan, &workflow, pinned, std::env::consts::OS),
            Err(e) => tracing::warn!("merge gate: {file} could not be read: {e}"),
        }
    }
    plan.uncovered.sort();
    plan.uncovered.dedup();
    plan
}

fn runs_on_pushes(workflow: &Value) -> bool {
    match workflow.get("on") {
        Some(Value::String(event)) => event == "push" || event == "pull_request",
        Some(Value::Sequence(events)) => events.iter().any(|e| matches!(e.as_str(), Some("push" | "pull_request"))),
        Some(Value::Mapping(events)) => {
            events.contains_key("pull_request")
                || events.get("push").is_some_and(|push| push.get("tags").is_none() || push.get("branches").is_some())
        }
        _ => false,
    }
}

fn platforms(job: &Value) -> Vec<String> {
    let strings = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => vec![s.clone()],
            Value::Sequence(all) => all.iter().filter_map(|s| s.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    };
    let named = job.get("runs-on").map(strings).unwrap_or_default();
    let Some(axis) = named.iter().find_map(|n| n.split_once("matrix.")).map(|(_, a)| a.trim_end_matches(['}', ' '])) else {
        return named;
    };
    let matrix = job.get("strategy").and_then(|s| s.get("matrix"));
    let mut all = matrix.and_then(|m| m.get(axis)).map(strings).unwrap_or_default();
    let included = matrix.and_then(|m| m.get("include")).and_then(Value::as_sequence);
    all.extend(included.into_iter().flatten().filter_map(|row| row.get(axis)?.as_str().map(str::to_string)));
    all
}

fn os_of(runner: &str) -> &'static str {
    let runner = runner.to_ascii_lowercase();
    if runner.contains("windows") {
        "windows"
    } else if runner.contains("macos") {
        "macos"
    } else {
        "linux"
    }
}

fn toolchain(step: &Value) -> Option<String> {
    let (action, at) = step.get("uses")?.as_str()?.split_once('@')?;
    if !action.ends_with("rust-toolchain") {
        return None;
    }
    let asked = step.get("with").and_then(|w| w.get("toolchain")).and_then(Value::as_str);
    let from_ref = (action.starts_with("dtolnay/") && !(at.len() == 40 && at.bytes().all(|b| b.is_ascii_hexdigit()))).then_some(at);
    let name = asked.or(from_ref).filter(|t| *t != "master").unwrap_or("stable");
    name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)).then(|| name.to_string())
}

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn variables(holder: &Value) -> Vec<(String, String)> {
    let vars = holder.get("env").and_then(Value::as_mapping);
    vars.into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let value = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return None,
            };
            (!value.contains("${{")).then(|| (k.as_str().unwrap_or_default().to_string(), value))
        })
        .collect()
}

fn exports(holder: &Value) -> String {
    variables(holder).iter().map(|(name, value)| format!("export {name}={}; ", quoted(value))).collect()
}

fn runs_tests(script: &str) -> bool {
    ["cargo test", "cargo nextest run"].iter().any(|c| script.contains(c))
}

fn drivers(holders: [&Value; 3]) -> Vec<(String, String)> {
    let mut chosen = std::collections::BTreeMap::new();
    chosen.extend(holders.into_iter().flat_map(variables));
    chosen.retain(|name: &String, _| VULKAN_DRIVER_LISTS.iter().chain(&GL_DRIVER_CHOICES).any(|d| d == name));
    chosen.into_iter().collect()
}

fn lint_lines(script: &str) -> Vec<String> {
    script
        .replace("\\\n", " ")
        .lines()
        .map(str::trim)
        .filter(|l| (l.starts_with("cargo clippy") || l.starts_with("cargo fmt")) && !l.contains("${{"))
        .map(str::to_string)
        .collect()
}

fn add(plan: &mut Plan, workflow: &Value, pinned: bool, host: &str) {
    if !runs_on_pushes(workflow) {
        return;
    }
    let jobs = workflow.get("jobs").and_then(Value::as_mapping);
    for (_, job) in jobs.into_iter().flatten() {
        let on = platforms(job);
        plan.uncovered.extend(on.iter().filter(|r| os_of(r) != host).cloned());
        if !on.iter().any(|r| os_of(r) == host) {
            continue;
        }
        let mut chosen = None;
        for step in job.get("steps").and_then(Value::as_sequence).into_iter().flatten() {
            chosen = toolchain(step).or(chosen);
            if step.get("if").is_some() || step.get("continue-on-error").is_some() {
                continue;
            }
            let Some(script) = step.get("run").and_then(Value::as_str) else { continue };
            if plan.drivers.is_empty() && runs_tests(script) {
                plan.drivers = drivers([workflow, job, step]);
            }
            let dir = step.get("working-directory").and_then(Value::as_str).filter(|d| !d.contains("${{"));
            for line in lint_lines(script) {
                let (install, line) = match chosen.as_deref().filter(|_| !pinned) {
                    Some(t) => (
                        format!("{{ cargo +{t} clippy --version && cargo +{t} fmt --version; }} >/dev/null 2>&1 || rustup toolchain install {t} --profile minimal --component clippy,rustfmt --no-self-update || echo 'using the installed {t}'; "),
                        line.replacen("cargo ", &format!("cargo +{t} "), 1),
                    ),
                    None => (String::new(), line),
                };
                let cd = dir.map(|d| format!("cd {} && ", quoted(d))).unwrap_or_default();
                let all = format!("( {}{}{}{install}{cd}{line} )", exports(workflow), exports(job), exports(step));
                if !plan.lint.contains(&all) {
                    plan.lint.push(all);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(workflow: &str, pinned: bool) -> Plan {
        let mut plan = Plan::default();
        add(&mut plan, &serde_yaml_ng::from_str(workflow).unwrap(), pinned, "linux");
        plan
    }

    #[test]
    fn this_repos_workflow_gives_its_clippy_step_on_stable_and_names_windows() {
        let got = plan(include_str!("../../../.github/workflows/ci.yml"), false);
        let first = &got.lint[0];
        assert!(first.contains("cargo +stable clippy --locked --workspace --all-targets"), "{first}");
        assert!(first.contains("cargo +stable clippy --version && cargo +stable fmt --version; } >/dev/null 2>&1 || rustup toolchain install stable"), "an installed toolchain is shared with running builds and must not be updated: {first}");
        assert!( first.contains("export CARGO_TERM_COLOR='always'"), "{first}");
        assert!(got.uncovered.iter().any(|p| p.starts_with("windows")), "{:?}", got.uncovered);
    }

    #[test]
    fn a_matrix_names_every_platform_and_a_pinned_toolchain_file_wins() {
        let workflow = "
on: [push]
jobs:
  check:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest]
    steps:
      - uses: dtolnay/rust-toolchain@1.89.0
      - run: |
          echo hello
          cargo fmt --all -- --check
";
        assert_eq!(plan(workflow, false).uncovered, ["macos-latest"]);
        assert!(plan(workflow, false).lint[0].contains("cargo +1.89.0 fmt --all -- --check"));
        assert_eq!(plan(workflow, true).lint, ["( cargo fmt --all -- --check )"]);
    }

    #[test]
    fn the_graphics_driver_of_the_ci_test_step_is_read_from_every_level() {
        let icd = ("VK_ICD_FILENAMES".to_string(), "/lvp.json".to_string());
        let egl = ("__EGL_VENDOR_LIBRARY_FILENAMES".to_string(), "/mesa.json".to_string());
        let env = |pad: &str| format!("{pad}env:\n{pad}  CARGO_TERM_COLOR: always\n{pad}  VK_ICD_FILENAMES: /lvp.json\n{pad}  __EGL_VENDOR_LIBRARY_FILENAMES: /mesa.json\n");
        for level in 0..3 {
            let at = |l: usize, pad: &str| if l == level { env(pad) } else { String::new() };
            for test in ["cargo test --workspace", "xvfb-run -a cargo test", "cargo nextest run --locked"] {
                let workflow = format!(
                    "on: [push]\n{}jobs:\n  a:\n    runs-on: ubuntu-latest\n{}    steps:\n      - run: cargo build\n      - run: {test}\n{}",
                    at(0, ""),
                    at(1, "    "),
                    at(2, "        ")
                );
                assert_eq!(plan(&workflow, false).drivers, [icd.clone(), egl.clone()], "{workflow}");
            }
        }
        let elsewhere = format!("on: [push]\njobs:\n  a:\n    runs-on: windows-latest\n{}    steps:\n      - run: cargo test\n", env("    "));
        assert!(plan(&elsewhere, false).drivers.is_empty());
        let this_repo = plan(include_str!("../../../.github/workflows/ci.yml"), false).drivers;
        assert!(this_repo.iter().any(|(name, value)| name == "VK_ICD_FILENAMES" && value.contains("lvp")), "{this_repo:?}");
    }

    #[test]
    fn a_ci_vulkan_driver_this_machine_lacks_is_not_forced_on_the_tests() {
        let dir = tempfile::tempdir().unwrap();
        let icd = dir.path().join("lvp.json");
        let egl = ("__EGL_VENDOR_LIBRARY_FILENAMES".to_string(), "/nonexistent".to_string());
        let asked = vec![("VK_ICD_FILENAMES".to_string(), icd.to_string_lossy().into_owned()), egl];
        assert!(installed_drivers(asked.clone()).is_empty());
        std::fs::write(&icd, "{}").unwrap();
        assert_eq!(installed_drivers(asked.clone()), asked);
        let other_distro = vec![("VK_ICD_FILENAMES".to_string(), dir.path().join("lvp.x86_64.json").to_string_lossy().into_owned())];
        assert_eq!(installed_drivers(other_distro), asked[..1]);
    }

    #[test]
    fn a_tag_release_workflow_is_not_part_of_the_gate() {
        let workflow = "on:\n  push:\n    tags: ['v*']\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - run: cargo clippy\n";
        assert_eq!(plan(workflow, false), Plan::default());
    }
}
