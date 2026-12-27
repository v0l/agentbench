use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agentbench_core::commands::{self, Coverage};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Member {
    pub name: String,
    pub dir: String,
    pub deps: Vec<String>,
    pub lib: bool,
    pub default: bool,
    pub headers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Needed {
    pub name: String,
    pub why: String,
    pub lib: bool,
    pub own: bool,
    #[serde(skip)]
    pub headers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Scope {
    pub crates: Vec<Needed>,
    pub base: String,
    pub changed: usize,
    pub left_out: Vec<String>,
}

const WHOLE: [&str; 3] = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"];

fn skipped(file: &str) -> bool {
    file.ends_with(".md") || file == "LICENSE" || file == ".gitignore"
}

pub fn plan(members: &[Member], changed: &[String]) -> Vec<Needed> {
    let mut why: BTreeMap<&str, String> = BTreeMap::new();
    let mut own: BTreeSet<&str> = BTreeSet::new();
    for file in changed {
        let owner = members
            .iter()
            .filter(|m| !m.dir.is_empty() && file.strip_prefix(&m.dir).is_some_and(|r| r.starts_with('/')))
            .max_by_key(|m| m.dir.len())
            .or_else(|| members.iter().find(|m| m.dir.is_empty() && !WHOLE.contains(&file.as_str())));
        match owner {
            Some(m) => {
                own.insert(&m.name);
                why.entry(&m.name).or_insert_with(|| format!("changed {file}"));
            }
            None if skipped(file) => {}
            None => {
                for m in members {
                    why.entry(&m.name).or_insert_with(|| format!("{file} is outside every crate, so all of them run"));
                }
            }
        }
    }
    loop {
        let next: Vec<(&str, String)> = members
            .iter()
            .filter(|m| !why.contains_key(m.name.as_str()))
            .filter_map(|m| m.deps.iter().find(|d| why.contains_key(d.as_str())).map(|d| (m.name.as_str(), format!("depends on {d}"))))
            .collect();
        if next.is_empty() {
            break;
        }
        why.extend(next);
    }
    why.into_iter()
        .map(|(name, why)| {
            let member = members.iter().find(|m| m.name == name);
            Needed { name: name.to_string(), lib: member.is_some_and(|m| m.lib), own: own.contains(name), why, headers: member.map(|m| m.headers.clone()).unwrap_or_default() }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Whole {
    pub crates: Vec<Needed>,
    pub ignored: usize,
}

const IGNORE_ATTR: &str = r"^[[:space:]]*#\[(ignore|cfg_attr\(.*[ ,]ignore)";

fn ignored_tests(tree: &Path) -> usize {
    crate::git::log_one(tree, &["grep", "--untracked", "-h", "-E", IGNORE_ATTR, "--", "*.rs"]).map_or(0, |found| found.lines().count())
}

pub fn whole(tree: &Path, gate: &str) -> Result<Whole, String> {
    let coverage = commands::test_coverage(gate);
    let flagged = commands::test_segments(gate).iter().any(|s| !commands::test_coverage(s).is_empty() && s.split(' ').any(|w| w == "--workspace" || w == "--all"));
    let crates = members(tree)?
        .into_iter()
        .filter(|m| {
            coverage.iter().any(|c| match c {
                Coverage::Workspace { .. } => c.covers(&m.name) && (flagged || m.default),
                Coverage::Packages(_) => c.covers(&m.name),
            })
        })
        .map(|m| Needed { name: m.name, why: "in the gate".into(), lib: m.lib, own: false, headers: m.headers })
        .collect();
    Ok(Whole { crates, ignored: ignored_tests(tree) })
}

fn headers(targets: &[cargo_metadata::Target]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in targets.iter().filter(|t| t.required_features.is_empty()) {
        let name = t.name.replace('-', "_");
        out.extend(t.test.then(|| format!("Running {name}")));
        out.extend(t.doctest.then(|| format!("Doc-tests {name}")));
    }
    out
}

fn members(root: &Path) -> Result<Vec<Member>, String> {
    let meta = cargo_metadata::MetadataCommand::new()
        .current_dir(root)
        .no_deps()
        .other_options(vec!["--offline".to_string()])
        .exec()
        .map_err(|e| format!("cargo metadata failed in {}: {e}", root.display()))?;
    let base = meta.workspace_root.clone().into_std_path_buf();
    let packages = meta.workspace_packages();
    let names: Vec<String> = packages.iter().map(|p| p.name.to_string()).collect();
    let default: Vec<_> = meta.workspace_default_packages().iter().map(|p| &p.id).collect();
    Ok(packages
        .iter()
        .map(|p| Member {
            name: p.name.to_string(),
            dir: p
                .manifest_path
                .as_std_path()
                .parent()
                .and_then(|d| d.strip_prefix(&base).ok())
                .map(|d| d.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
                .unwrap_or_default(),
            lib: p.targets.iter().any(|t| t.doctest),
            default: default.contains(&&p.id),
            headers: headers(&p.targets),
            deps: p.dependencies.iter().map(|d| d.name.to_string()).filter(|d| names.contains(d) && *d != p.name.as_str()).collect(),
        })
        .collect())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    crate::git::log_one(dir, args).ok_or_else(|| format!("git {} failed in {}", args.join(" "), dir.display()))
}

fn changed_files(tree: &Path, main_branch: &str) -> Result<(String, Vec<String>), String> {
    let base = git(tree, &["merge-base", main_branch, "HEAD"])?;
    let tracked = git(tree, &["diff", "--name-only", "--no-renames", &base])?;
    let new = git(tree, &["ls-files", "--others", "--exclude-standard"])?;
    let mut files: Vec<String> = tracked.lines().chain(new.lines()).filter(|l| !l.is_empty()).map(str::to_string).collect();
    files.sort();
    files.dedup();
    Ok((base, files))
}

pub fn applies(root: &Path, gate: &str) -> bool {
    root.join("Cargo.toml").exists() && !commands::test_coverage(gate).is_empty()
}

pub fn of_tree(tree: &Path, main_branch: &str) -> Result<Scope, String> {
    let (base, files) = changed_files(tree, main_branch)?;
    let members = members(tree)?;
    let mut scope = Scope { crates: plan(&members, &files), base, changed: files.len(), left_out: Vec::new() };
    scope.leave_out_untested(&crate::github::review::workflow_runs(tree));
    if !scope.left_out.is_empty() {
        tracing::info!("gate scope: {} left out, CI never tests them and {} changed none of their files", scope.left_out.join(", "), tree.display());
    }
    Ok(scope)
}

impl Scope {
    fn leave_out_untested(&mut self, ci: &[String]) {
        let tested: Vec<Coverage> = ci.iter().flat_map(|c| commands::tested_packages(c)).collect();
        if tested.is_empty() {
            return;
        }
        let (kept, out): (Vec<Needed>, Vec<Needed>) =
            std::mem::take(&mut self.crates).into_iter().partition(|c| c.own || tested.iter().any(|t| t.covers(&c.name)));
        self.crates = kept;
        self.left_out = out.into_iter().map(|c| c.name).collect();
    }

    pub fn command(&self, gate: &str) -> String {
        if self.crates.is_empty() {
            return "no test run".into();
        }
        let tool = if gate.contains("nextest") { "cargo nextest run" } else { "cargo test" };
        let packages: Vec<String> = self.crates.iter().map(|c| format!("-p {}", c.name)).collect();
        format!("{tool} {}", packages.join(" "))
    }

    pub fn gate(&self, gate: &str) -> String {
        gate.split("&&").map(|part| self.narrowed(part.trim())).collect::<Vec<_>>().join(" && ")
    }

    fn narrowed(&self, part: &str) -> String {
        let doc = part.split_whitespace().any(|w| w == "--doc");
        let bare: Vec<&str> = part.split_whitespace().filter(|w| !matches!(*w, "--workspace" | "--all" | "--doc")).collect();
        let head = ["cargo nextest run", "cargo test"].into_iter().find(|h| bare.join(" ").starts_with(h));
        let whole = matches!(commands::test_coverage(&bare.join(" ")).as_slice(), [Coverage::Workspace { excluded }] if excluded.is_empty());
        let Some(head) = head.filter(|_| whole) else { return part.to_string() };
        let packages: Vec<String> = self.crates.iter().filter(|c| c.lib || !doc).map(|c| format!("-p {}", c.name)).collect();
        if packages.is_empty() {
            return "true".into();
        }
        let mut out = format!("{head} {}{}", packages.join(" "), &bare.join(" ")[head.len()..]);
        if doc {
            out.push_str(" --doc");
        } else if head.contains("nextest") {
            out.push_str(" --no-tests=pass");
        }
        out
    }

    pub fn describe(&self) -> String {
        let mut out = if self.crates.is_empty() {
            format!("no crate is affected by the {} changed files", self.changed)
        } else {
            self.crates.iter().map(|c| format!("{} ({})", c.name, c.why)).collect::<Vec<_>>().join(", ")
        };
        if !self.left_out.is_empty() {
            out.push_str(&format!("; left out as CI never tests them: {}", self.left_out.join(", ")));
        }
        out
    }

    pub fn uncovered(&self, runs: &[Coverage]) -> Vec<&str> {
        self.crates.iter().map(|c| c.name.as_str()).filter(|n| !runs.iter().any(|r| r.covers(n))).collect()
    }
}

pub fn report(dir: &Path, gate: &str, base: Option<&str>, json: bool) -> Result<String, String> {
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?);
    let base = base
        .map(str::to_string)
        .or_else(|| crate::git::default_branch(&root, None))
        .ok_or("no default branch found, pass --base")?;
    let scope = of_tree(&root, &base)?;
    if json {
        return serde_json::to_string(&scope).map_err(|e| e.to_string());
    }
    Ok(format!("{}\nrun: {}", scope.describe(), scope.command(gate)))
}

#[cfg(test)]
#[path = "gatescope_tests.rs"]
mod tests;
