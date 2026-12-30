use crate::work::ToolSplit;
use std::collections::HashMap;

pub const SLOW_SECS: u64 = 60;
pub const CYCLE_SHARE_PCT: u32 = 50;
pub const SHARE_REPEAT_STEP_PCT: u32 = 10;
pub const MIN_SESSION_SECS: u64 = 180;
pub const SLOW_TURN_LIMIT: u32 = 3;
pub const COMMAND_HEAVY_LABEL: &str = "command-heavy";
pub const COUNTED_KEPT: usize = 50;
pub const COUNTED_WIDTH: usize = 120;

pub const EDIT_TOOLS: [&str; 8] = ["edit_file", "write_file", "replace_in_files", "save_file", "Edit", "Write", "MultiEdit", "NotebookEdit"];

pub fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.iter().any(|n| name.eq_ignore_ascii_case(n))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    Other,
    Narrow,
    Broad,
}

enum Tok {
    Word(String),
    Split,
}

fn tokens(text: &str) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut has = false;
    let mut i = 0;
    let flush = |out: &mut Vec<Tok>, word: &mut String, has: &mut bool| {
        if *has {
            out.push(Tok::Word(std::mem::take(word)));
            *has = false;
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => {
                has = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '"' => {
                has = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '\\' if i + 1 < chars.len() => {
                has = true;
                i += 1;
                word.push(chars[i]);
            }
            ' ' | '\t' => flush(&mut out, &mut word, &mut has),
            '\n' | ';' | '|' | '(' | ')' => {
                flush(&mut out, &mut word, &mut has);
                out.push(Tok::Split);
            }
            '&' if (has && word.ends_with('>')) || chars.get(i + 1) == Some(&'>') => {
                has = true;
                word.push(c);
            }
            '&' => {
                flush(&mut out, &mut word, &mut has);
                out.push(Tok::Split);
            }
            _ => {
                has = true;
                word.push(c);
            }
        }
        i += 1;
    }
    flush(&mut out, &mut word, &mut has);
    out
}

fn segments(text: &str) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    let mut current = Vec::new();
    for t in tokens(text) {
        match t {
            Tok::Word(w) => current.push(w),
            Tok::Split => all.push(std::mem::take(&mut current)),
        }
    }
    all.push(current);
    all.into_iter().filter(|s| !s.is_empty()).collect()
}

fn is_redirect(w: &str) -> bool {
    let rest = w.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.starts_with('>') || rest.starts_with('<') || rest.starts_with("&>")
}

fn clean(words: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut skip = false;
    for w in words {
        if skip {
            skip = false;
            continue;
        }
        if is_redirect(w) {
            let rest = w.trim_start_matches(|c: char| c.is_ascii_digit());
            skip = matches!(rest, ">" | ">>" | "<" | "&>");
            continue;
        }
        out.push(w.as_str());
    }
    out
}

fn is_assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((k, _)) => !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

fn base(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

fn skip_flags<'a, 'b>(mut w: &'b [&'a str], with_value: &[&str]) -> &'b [&'a str] {
    while let Some(first) = w.first() {
        if !first.starts_with('-') || *first == "--" {
            break;
        }
        let takes = with_value.contains(first);
        w = &w[1..];
        if takes && !w.is_empty() {
            w = &w[1..];
        }
    }
    w
}

fn weight_of_script(name: &str) -> Weight {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s).to_ascii_lowercase();
    let parts: Vec<&str> = stem.split(['-', '_']).collect();
    let tool = parts.iter().any(|p| matches!(*p, "test" | "tests" | "check" | "ci" | "gate" | "build"));
    let qemu = parts.first() == Some(&"run") && parts.last() == Some(&"qemu");
    if tool || qemu { Weight::Broad } else { Weight::Other }
}

#[derive(Default)]
struct Cargo<'a> {
    sub: &'a str,
    packages: Vec<&'a str>,
    excluded: Vec<&'a str>,
    workspace: bool,
    targeted: bool,
    partial: bool,
    broad_flag: bool,
    filters: usize,
}

fn cargo_args<'a>(args: &[&'a str]) -> Option<Cargo<'a>> {
    const VALUE: [&str; 57] = [
        "-p", "--package", "--test", "--bin", "--example", "--bench", "--features", "-F", "--target", "--config", "-Z",
        "--manifest-path", "-j", "--jobs", "--profile", "--target-dir", "--color", "--exclude", "-E", "--filterset",
        "--build-jobs", "--cargo-profile", "--cargo-message-format", "--test-threads", "--retries", "--flaky-result", "--max-fail", "--debugger",
        "--tracer", "--no-tests", "--stress-count", "--stress-duration", "--failure-output", "--success-output", "--status-level",
        "--final-status-level", "--show-progress", "--max-progress-running", "--message-format", "--message-format-version", "--archive-file",
        "--archive-format", "--extract-to", "--cargo-metadata", "--workspace-remap", "--binaries-metadata", "--target-dir-remap",
        "--build-dir-remap", "--config-file", "--user-config-file", "--tool-config-file", "-P",
        "-R", "--rerun", "--partition", "--platform-filter", "--run-ignored",
    ];
    let mut i = 0;
    while i < args.len() && (args[i].starts_with('+') || args[i].starts_with('-')) {
        i += if VALUE.contains(&args[i]) { 2 } else { 1 };
    }
    let sub = *args.get(i)?;
    if matches!(sub, "ndk" | "apk") {
        let inner = args[i + 1..].iter().position(|a| matches!(*a, "build" | "b" | "check" | "clippy" | "test" | "run"))?;
        return cargo_args(&args[i + 1 + inner..]);
    }
    let mut c = Cargo { sub, ..Default::default() };
    let mut after_dd = false;
    let mut skipped_nextest_sub = sub != "nextest";
    let mut j = i + 1;
    while j < args.len() {
        let a = args[j];
        j += 1;
        if after_dd {
            if !a.starts_with('-') {
                c.filters += 1;
            }
            continue;
        }
        if a == "--" {
            after_dd = true;
            continue;
        }
        if a.starts_with('-') {
            let name = a.split('=').next().unwrap_or(a);
            let value = a.split_once('=').map(|(_, v)| v).or_else(|| args.get(j).copied()).unwrap_or_default();
            match name {
                "-p" | "--package" => c.packages.push(value),
                "--exclude" => c.excluded.push(value),
                "--test" | "--bin" | "--example" | "--bench" | "-E" | "--filterset" => c.targeted = true,
                "--lib" | "--bins" | "--tests" | "--examples" | "--benches" | "--doc" | "--no-run" => c.partial = true,
                "-R" | "--rerun" | "--partition" | "--platform-filter" => c.partial = true,
                "--run-ignored" => c.partial |= value != "all",
                "--workspace" | "--all" => {
                    c.workspace = true;
                    c.broad_flag = true;
                }
                "--all-targets" | "--release" => c.broad_flag = true,
                _ => {}
            }
            if VALUE.contains(&name) && !a.contains('=') {
                j += 1;
            }
            continue;
        }
        if !skipped_nextest_sub {
            skipped_nextest_sub = true;
            continue;
        }
        c.filters += 1;
    }
    Some(c)
}

fn cargo_weight(args: &[&str]) -> Weight {
    let Some(c) = cargo_args(args) else { return Weight::Other };
    let is_test = matches!(c.sub, "test" | "t" | "nextest" | "bench");
    let is_build = matches!(c.sub, "build" | "b" | "check" | "c" | "clippy" | "run" | "r" | "rustc" | "doc");
    if !is_test && !is_build {
        return Weight::Other;
    }
    let narrow = if is_test { c.filters > 0 || c.targeted } else { !c.packages.is_empty() && !c.broad_flag };
    if narrow { Weight::Narrow } else { Weight::Broad }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Coverage {
    Workspace { excluded: Vec<String> },
    Packages(Vec<String>),
}

impl Coverage {
    pub fn covers(&self, package: &str) -> bool {
        match self {
            Coverage::Workspace { excluded } => !excluded.iter().any(|e| e == package),
            Coverage::Packages(p) => p.iter().any(|p| p == package),
        }
    }
}

pub fn test_coverage(command: &str) -> Vec<Coverage> {
    test_runs(command, true)
}

pub fn tested_packages(command: &str) -> Vec<Coverage> {
    test_runs(command, false)
}

fn test_runs(command: &str, whole_only: bool) -> Vec<Coverage> {
    let owned = |names: Vec<&str>| names.into_iter().map(str::to_string).collect();
    segments(command)
        .iter()
        .flat_map(|s| {
            let cleaned = clean(s);
            let w = bare(&cleaned);
            if let Some(script) = shell_script(w) {
                return test_runs(script, whole_only);
            }
            if w.first().is_none_or(|p| base(p) != "cargo") {
                return Vec::new();
            }
            let Some(c) = cargo_args(&w[1..]) else { return Vec::new() };
            let tests = matches!(c.sub, "test" | "t" | "nextest") && !w.contains(&"list");
            let narrowed = whole_only && (c.targeted || c.partial || c.filters > 0);
            if !tests || narrowed || w.contains(&"--no-run") {
                return Vec::new();
            }
            let unknown = c.packages.iter().any(|p| p.contains('$'));
            vec![if c.workspace || c.packages.is_empty() || unknown {
                Coverage::Workspace { excluded: owned(c.excluded) }
            } else {
                Coverage::Packages(owned(c.packages))
            }]
        })
        .collect()
}

fn shell_script<'a>(w: &[&'a str]) -> Option<&'a str> {
    if !matches!(base(w.first()?), "sh" | "bash" | "zsh" | "dash") {
        return None;
    }
    let mut script = false;
    for a in &w[1..] {
        if !a.starts_with('-') {
            return script.then_some(*a);
        }
        script |= !a.starts_with("--") && a.contains('c');
    }
    None
}

pub fn scripts_run(command: &str) -> Vec<String> {
    segments(command)
        .iter()
        .flat_map(|s| {
            let cleaned = clean(s);
            let w = bare(&cleaned);
            let Some(first) = w.first() else { return Vec::new() };
            match base(first) {
                "sh" | "bash" | "zsh" | "dash" => shell_script(w).map_or_else(|| w[1..].iter().find(|a| !a.starts_with('-')).map(|a| a.to_string()).into_iter().collect(), scripts_run),
                "cargo" | "make" | "gmake" | "gradle" | "gradlew" => Vec::new(),
                _ => first.contains('/').then(|| first.to_string()).into_iter().collect(),
            }
        })
        .collect()
}

fn is_source_file(w: &str) -> bool {
    [".ts", ".tsx", ".js", ".jsx", ".mjs"].iter().any(|e| w.ends_with(e))
}

fn js_weight(prog: &str, args: &[&str]) -> Weight {
    let args = skip_flags(args, &[]);
    let Some(sub) = args.first() else { return Weight::Other };
    let rest = &args[1..];
    match (prog, *sub) {
        (_, "x" | "exec" | "dlx") => js_runner_weight(rest),
        (_, "test") if prog == "bun" => js_test_weight(rest),
        (_, "test") => Weight::Broad,
        (_, "run") => match rest.split_first() {
            Some((s, more)) if s.starts_with("test:") => js_test_weight(more),
            Some((&"test" | &"build" | &"check" | &"lint" | &"typecheck" | &"tsc", _)) => Weight::Broad,
            _ => Weight::Other,
        },
        (_, s) if s.starts_with("test:") => js_test_weight(rest),
        _ => js_runner_weight(args),
    }
}

fn js_runner_weight(words: &[&str]) -> Weight {
    let Some((first, rest)) = words.split_first() else { return Weight::Other };
    match (base(first), rest.first()) {
        ("playwright", Some(&"test")) => js_test_weight(&rest[1..]),
        ("vitest" | "jest", _) => js_test_weight(rest.strip_prefix(&["run"]).unwrap_or(rest)),
        _ => Weight::Other,
    }
}

fn js_test_weight(args: &[&str]) -> Weight {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.split('=').next().unwrap_or(a) {
            "-c" | "--config" if !a.contains('=') => _ = args.next(),
            "-c" | "--config" => {}
            "-t" | "-g" | "--grep" | "--testNamePattern" | "--test-name-pattern" => return Weight::Narrow,
            _ if is_source_file(a) => return Weight::Narrow,
            _ => {}
        }
    }
    Weight::Broad
}

fn bare<'a, 'b>(words: &'b [&'a str]) -> &'b [&'a str] {
    let mut w = words;
    loop {
        let Some(&first) = w.first() else { return w };
        if is_assignment(first) || first.starts_with('$') && !first.contains('/') || matches!(first, "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "{" | "}" | "time" | "exec" | "command" | "builtin" | "nohup" | "setsid" | "sudo" | "bunx" | "npx") {
            w = &w[1..];
            continue;
        }
        match base(first) {
            "nice" | "ionice" => w = skip_flags(&w[1..], &["-n", "-c", "--adjustment"]),
            "env" => {
                let mut rest = skip_flags(&w[1..], &["-u", "-C", "-S"]);
                while rest.first().is_some_and(|a| is_assignment(a)) {
                    rest = &rest[1..];
                }
                w = rest;
            }
            "timeout" => {
                let rest = skip_flags(&w[1..], &["-k", "-s", "--kill-after", "--signal"]);
                w = rest.get(1..).unwrap_or(&[]);
            }
            "systemd-run" => {
                w = skip_flags(
                    &w[1..],
                    &["-p", "--property", "-E", "--setenv", "-u", "--unit", "--working-directory", "--slice", "-M", "--machine", "--description", "--uid", "--gid", "--nice"],
                )
            }
            "gpu-run" => w = w.iter().position(|a| *a == "--").map_or(&[][..], |p| &w[p + 1..]),
            _ => return w,
        }
    }
}

fn weight_of(words: &[&str]) -> Weight {
    let w = bare(words);
    let Some(first) = w.first() else { return Weight::Other };
    let prog = base(first);
    let args = &w[1..];
    match prog {
        "sh" | "bash" | "zsh" | "dash" => match shell_script(w) {
            Some(text) => classify(text),
            None => args.iter().find(|a| !a.starts_with('-')).map_or(Weight::Other, |path| weight_of_script(base(path))),
        },
        "cargo" => cargo_weight(args),
        "rustfmt" => Weight::Narrow,
        "bun" | "npm" | "pnpm" | "yarn" => js_weight(prog, args),
        "playwright" | "vitest" | "jest" => js_runner_weight(w),
        "tsc" => {
            if args.iter().any(|a| is_source_file(a)) { Weight::Narrow } else { Weight::Broad }
        }
        "pytest" | "py.test" => pytest_weight(args),
        "python" | "python3" => match args.iter().position(|a| *a == "-m") {
            Some(p) if args.get(p + 1) == Some(&"pytest") => pytest_weight(&args[p + 2..]),
            _ => Weight::Other,
        },
        "go" => match args.first() {
            Some(&"test") => {
                if args.iter().any(|a| *a == "-run" || a.starts_with("-run=")) { Weight::Narrow } else { Weight::Broad }
            }
            Some(&"build") | Some(&"vet") => Weight::Broad,
            _ => Weight::Other,
        },
        "make" | "gmake" | "gradle" | "gradlew" => Weight::Broad,
        "docker" => match skip_flags(args, &[]).first() {
            Some(&"build") | Some(&"buildx") => Weight::Broad,
            _ => Weight::Other,
        },
        _ if w[0].contains('/') => weight_of_script(prog),
        _ => Weight::Other,
    }
}

fn pytest_weight(args: &[&str]) -> Weight {
    let named = args.iter().any(|a| a.contains("::") || a.ends_with(".py") || *a == "-k");
    if named { Weight::Narrow } else { Weight::Broad }
}

pub fn words(command: &str) -> Vec<String> {
    segments(command).concat()
}

pub fn output_files(command: &str) -> Vec<String> {
    let mut files = Vec::new();
    for segment in segments(command) {
        let tee = segment.iter().position(|w| base(w) == "tee");
        let mut words = segment.iter().enumerate();
        while let Some((at, word)) = words.next() {
            if let Some(script) = word.contains(' ').then(|| output_files(word)) {
                files.extend(script);
                continue;
            }
            if is_redirect(word) {
                let rest = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
                if rest.starts_with('>') {
                    let target = rest.trim_start_matches('>');
                    let target = if target.is_empty() { words.next().map_or("", |(_, w)| w) } else { target };
                    files.push(target.to_string());
                }
            } else if tee.is_some_and(|t| at > t) && !word.starts_with('-') {
                files.push(word.clone());
            }
        }
    }
    files.retain(|f| !f.is_empty() && !f.starts_with('&') && f != "/dev/null");
    files
}

pub fn made_dirs(command: &str, cwd: &str) -> Vec<String> {
    let mut at = Some(cwd.to_string());
    let mut out = Vec::new();
    for segment in segments(command) {
        let words = clean(&segment);
        let Some(start) = words.iter().position(|w| !is_prefix_word(w)) else { continue };
        let (program, args) = (base(words[start]), &words[start + 1..]);
        match program {
            "cd" | "pushd" => at = args.iter().find(|a| !a.starts_with('-')).map_or(Some("~".into()), |d| resolve_dir(d, at.as_deref())),
            "mkdir" => out.extend(positionals(args, &["-m", "--mode"]).iter().filter_map(|d| resolve_dir(d, at.as_deref()))),
            "mktemp" => out.extend(mktemp_dir(args).and_then(|d| resolve_dir(&d, at.as_deref()))),
            "git" => out.extend(git_dir(args, at.clone())),
            "bash" | "sh" | "zsh" => {
                if let Some(script) = args.iter().position(|a| a.starts_with('-') && a.ends_with('c')).and_then(|p| args.get(p + 1))
                    && let Some(dir) = &at
                {
                    out.extend(made_dirs(script, dir));
                }
            }
            _ => {}
        }
    }
    out
}

fn is_prefix_word(w: &str) -> bool {
    is_assignment(w)
        || w.starts_with('-')
        || w.starts_with(|c: char| c.is_ascii_digit())
        || matches!(base(w), "sudo" | "env" | "nice" | "ionice" | "time" | "timeout" | "nohup" | "setsid" | "command" | "exec" | "then" | "do" | "else" | "if" | "{" | "!")
}

fn positionals<'a>(args: &[&'a str], with_value: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if with_value.contains(word) {
            words.next();
        } else if !word.starts_with('-') {
            out.push(*word);
        }
    }
    out
}

fn mktemp_dir(args: &[&str]) -> Option<String> {
    let named = args.iter().enumerate().find_map(|(i, a)| {
        if *a == "-p" {
            return args.get(i + 1).map(|d| d.to_string());
        }
        a.strip_prefix("--tmpdir=").or_else(|| a.strip_prefix("-p")).map(str::to_string)
    });
    named.or_else(|| {
        if args.iter().any(|a| *a == "-t" || *a == "--tmpdir") {
            return None;
        }
        let template = *positionals(args, &["--suffix"]).first()?;
        Some(template.rsplit_once('/').map_or(".", |(dir, _)| dir).to_string())
    })
}

fn git_dir(mut args: &[&str], mut at: Option<String>) -> Option<String> {
    while let [flag, value, rest @ ..] = args
        && (*flag == "-C" || *flag == "-c")
    {
        if *flag == "-C" {
            at = resolve_dir(value, at.as_deref());
        }
        args = rest;
    }
    match args {
        ["clone", rest @ ..] => {
            let found = positionals(rest, &["-b", "--branch", "--depth", "-o", "--origin", "--reference", "-j", "--jobs", "-c", "--config", "--filter"]);
            let dir = match found.get(1) {
                Some(dir) => dir.to_string(),
                None => base(found.first()?.trim_end_matches('/')).trim_end_matches(".git").to_string(),
            };
            resolve_dir(&dir, at.as_deref())
        }
        ["worktree", "add", rest @ ..] => resolve_dir(positionals(rest, &["-b", "-B", "--reason"]).first()?, at.as_deref()),
        _ => None,
    }
}

fn resolve_dir(dir: &str, at: Option<&str>) -> Option<String> {
    let strip = |names: [&str; 2]| names.iter().find_map(|n| dir.strip_prefix(n)).filter(|rest| rest.is_empty() || rest.starts_with('/'));
    let full = if let Some(rest) = strip(["$TMPDIR", "${TMPDIR}"]) {
        format!("/tmp/session{rest}")
    } else if let Some(rest) = strip(["$HOME", "${HOME}"]) {
        format!("~{rest}")
    } else if dir.contains(['$', '`']) {
        return None;
    } else if dir.starts_with(['/', '~']) {
        dir.to_string()
    } else {
        format!("{}/{dir}", at?)
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let root = if full.starts_with('/') { "/" } else { "" };
    Some(format!("{root}{}", parts.join("/")))
}

pub fn detaches(command: &str) -> bool {
    words(command).iter().any(|w| matches!(base(w), "setsid" | "nohup"))
        || command.replace("&&", "").replace(">&", "").replace("&>", "").contains('&')
}

pub fn test_segments(command: &str) -> Vec<String> {
    segments(command)
        .iter()
        .map(|s| clean(s))
        .filter(|words| weight_of(words) >= Weight::Narrow)
        .map(|words| words.iter().skip_while(|w| is_assignment(w)).copied().collect::<Vec<_>>().join(" "))
        .collect()
}

pub fn classify(command: &str) -> Weight {
    segments(command)
        .iter()
        .map(|s| weight_of(&clean(s)))
        .max()
        .unwrap_or(Weight::Other)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub slow_secs: u64,
    pub share_pct: u32,
    pub min_session_secs: u64,
    pub command_heavy: bool,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { slow_secs: SLOW_SECS, share_pct: CYCLE_SHARE_PCT, min_session_secs: MIN_SESSION_SECS, command_heavy: false }
    }
}

struct Job {
    command: String,
    started: u64,
    warned: bool,
}

#[derive(Default)]
pub struct Watch {
    limits: Limits,
    pub split: ToolSplit,
    now: u64,
    edited: bool,
    turn_slow: u32,
    turn_fired: bool,
    last_pct: Option<u32>,
    jobs: HashMap<String, Job>,
}

fn minutes(secs: u64) -> String {
    if secs < 60 { format!("{secs}s") } else { format!("{}m", secs / 60) }
}

impl Watch {
    pub fn new(limits: Limits) -> Watch {
        Watch { limits, ..Watch::default() }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn begin_turn(&mut self) {
        self.turn_slow = 0;
        self.turn_fired = false;
    }

    fn tick(&mut self, now: u64) {
        self.now = self.now.max(now);
        self.split.active_secs = self.now;
    }

    pub fn edit(&mut self, now: u64) {
        self.tick(now);
        self.edited = true;
    }

    pub fn active_secs(&self) -> u64 {
        self.now
    }

    pub fn run(&mut self, command: &str, took: u64, now: u64) -> Vec<String> {
        self.account(command, took, now, true)
    }

    fn account(&mut self, command: &str, took: u64, now: u64, say_slow: bool) -> Vec<String> {
        self.tick(now);
        let weight = match classify(command) {
            Weight::Narrow if took > self.limits.slow_secs => Weight::Broad,
            w => w,
        };
        let mut lines = Vec::new();
        match weight {
            Weight::Other => self.split.other_secs += took,
            Weight::Narrow => self.split.narrow_secs += took,
            Weight::Broad => {
                let cycle = std::mem::take(&mut self.edited);
                if cycle {
                    self.split.broad_runs += 1;
                    self.split.broad_cycle_secs += took;
                    if self.split.counted.len() < COUNTED_KEPT {
                        let shown: String = command.chars().take(COUNTED_WIDTH).collect();
                        self.split.counted.push(format!("{took}s broad: {shown}"));
                    }
                } else {
                    self.split.other_secs += took;
                }
                if took > self.limits.slow_secs {
                    self.split.slow_commands += 1;
                    self.split.slow_secs += took;
                    self.turn_slow += 1;
                    if say_slow {
                        lines.push(if cycle {
                            format!("[slow: this took {took}s. Do the rest of the edits first and run this once at the end, not after each change.]")
                        } else {
                            format!("[slow: this took {took}s. One long run is fine, but do not repeat it after every edit.]")
                        });
                        if self.turn_slow == SLOW_TURN_LIMIT {
                            lines.push(format!("[{SLOW_TURN_LIMIT} slow commands this turn. Stop running them between edits.]"));
                        }
                    }
                }
                if cycle && let Some(line) = self.share_line() {
                    lines.push(line);
                }
            }
        }
        lines
    }

    fn share_line(&mut self) -> Option<String> {
        let l = self.limits;
        if l.command_heavy || self.turn_fired || self.now < l.min_session_secs || self.now == 0 {
            return None;
        }
        let pct = (self.split.broad_cycle_secs * 100 / self.now) as u32;
        let above = self.last_pct.map_or(l.share_pct, |p| p + SHARE_REPEAT_STEP_PCT.max(1));
        if pct < l.share_pct.max(above) {
            return None;
        }
        self.turn_fired = true;
        self.last_pct = Some(pct);
        Some(format!(
            "[broad build, test and check runs that followed edits are {pct} percent of this session so far ({} of {}, {} broad runs). If this task is mostly commands (device, ops, investigation), carry on. Otherwise batch your edits and run checks once at the end.]",
            minutes(self.split.broad_cycle_secs),
            minutes(self.now),
            self.split.broad_runs
        ))
    }

    pub fn start_job(&mut self, handle: &str, command: &str, now: u64) {
        self.tick(now);
        self.jobs.insert(handle.to_string(), Job { command: command.to_string(), started: now, warned: false });
    }

    pub fn poll_running(&mut self, handle: &str, now: u64) -> Option<String> {
        self.tick(now);
        let slow = self.limits.slow_secs;
        let job = self.jobs.get_mut(handle)?;
        let secs = now.saturating_sub(job.started);
        if job.warned || secs <= slow || classify(&job.command) == Weight::Other {
            return None;
        }
        job.warned = true;
        Some(format!("[slow: {handle} is still running after {secs}s. Do the rest of the edits first and read it once at the end.]"))
    }

    pub fn finish_job(&mut self, handle: &str, now: u64) -> Vec<String> {
        let Some(job) = self.jobs.remove(handle) else { return Vec::new() };
        let took = now.saturating_sub(job.started);
        self.account(&job.command, took, now, !job.warned)
    }
}

pub fn shares(split: &ToolSplit) -> Option<(u32, u32, u32)> {
    if split.active_secs == 0 {
        return None;
    }
    let pct = |n: u64| (n * 100 / split.active_secs) as u32;
    Some((pct(split.broad_cycle_secs), pct(split.narrow_secs), pct(split.other_secs)))
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
