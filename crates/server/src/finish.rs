use crate::gatescope::{self, Needed, Scope, Whole};
use crate::store::Store;
use agentbench_core::commands::{self, Coverage, Weight};
use agentbench_core::work::{self, Sample};
use agentbench_core::{Entry, Id, Issue, Session};
use std::collections::HashMap;
use std::path::Path;

pub const GATE_SETTING_PREFIX: &str = "finish_gate/";
const WAIVED_SETTING_PREFIX: &str = "finish_gate_waived/";
const NOT_RUN: [&str; 7] = ["did not run", "didn't run", "was not run", "were not run", "could not run", "not run:", "never ran"];
const SIZE_MIN_SAMPLES: usize = 8;
const NEAREST: usize = 8;
pub const DUPLICATE_CHECK_LINES: u64 = 420;
const DUPLICATE_SCRIPT: &str = "check-duplicates.sh";

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub command: String,
    pub output: String,
    pub failed: bool,
    pub edit: bool,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    Passed(String),
    Missing(String),
    NotRequired(String),
}

impl Check {
    pub fn missing(&self) -> Option<&str> {
        match self {
            Check::Missing(m) => Some(m),
            _ => None,
        }
    }

    fn line(&self) -> String {
        match self {
            Check::Passed(s) => format!("verified, {s}"),
            Check::Missing(s) => format!("MISSING, {s}"),
            Check::NotRequired(s) => format!("not required, {s}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finish {
    pub summary: Check,
    pub red_then_green: Check,
    pub duplicates: Check,
    pub no_skipped_gate: Check,
}

impl Finish {
    pub fn missing(&self) -> Vec<String> {
        [&self.summary, &self.red_then_green, &self.duplicates, &self.no_skipped_gate].iter().filter_map(|c| c.missing().map(str::to_string)).collect()
    }

    pub fn report(&self) -> String {
        format!(
            "(a) gate command and its summary line: {}\n(b) bug fix test run red then green: {}\n(c) duplicate check: {}\n(d) no gate left unrun in the reply: {}",
            self.summary.line(),
            self.red_then_green.line(),
            self.duplicates.line(),
            self.no_skipped_gate.line()
        )
    }
}

pub struct Input<'a> {
    pub gate: Option<&'a str>,
    pub waived: bool,
    pub bug_fix: bool,
    pub runs: &'a [Run],
    pub reply: &'a str,
    pub duplicate_script: bool,
    pub new_file_lines: u64,
    pub scope: Option<&'a Scope>,
    pub whole: &'a Whole,
    pub merge_base: Option<&'a str>,
}

fn is_summary(line: &str) -> bool {
    let l = line.trim();
    l.starts_with("test result:") || l.contains(" passed") || l.contains("tests passed") || l.starts_with("Tests:") || l.contains(" failed")
}

fn summary_of(run: &Run) -> Option<String> {
    run.output.lines().rev().find(|l| is_summary(l)).map(|l| l.trim().chars().take(160).collect())
}

fn weight(run: &Run) -> Weight {
    agentbench_core::commands::classify(&run.command)
}

fn is_test_run(run: &Run) -> bool {
    !run.running && weight(run) >= Weight::Narrow && summary_of(run).is_some()
}

fn clippy_part(gate: &str) -> Option<&str> {
    gate.split("&&").map(str::trim).find(|p| p.contains("clippy"))
}

fn clippy_check(gate: &str, runs: &[Run]) -> Option<Check> {
    let part = clippy_part(gate)?;
    let last = runs.iter().rfind(|r| (r.command.contains("clippy") || (r.output.contains("clippy") && weight(r) == Weight::Broad)) && weight(r) >= Weight::Narrow && !r.running);
    match last {
        Some(r) if !r.failed => None,
        Some(_) => Some(Check::Missing(format!("the last clippy run failed; fix the warnings and run `{part}` again until it passes"))),
        None => Some(Check::Missing(format!("no clippy run appears in your transcript; the project gate includes `{part}`, run it and show it passing"))),
    }
}

fn waived_check(runs: &[Run]) -> Check {
    let Some((last_at, last)) = runs.iter().enumerate().rfind(|(_, r)| is_test_run(r)) else {
        return Check::Missing("the parent waived the whole project run, but no targeted test run with a summary line appears in your transcript; run one and quote its summary line".into());
    };
    if last.failed {
        return Check::Missing("the last test run failed; fix it and run it again until it passes".into());
    }
    if runs.iter().rposition(|r| r.edit).is_some_and(|edit_at| edit_at > last_at) {
        return Check::Missing("files were edited after the last test run; run the targeted tests again".into());
    }
    Check::Passed(format!("whole project run waived by the parent, `{}`: {}", last.command.chars().take(100).collect::<String>(), summary_of(last).unwrap_or_default()))
}

fn printed_header(line: &str) -> Option<String> {
    if line.starts_with("Doc-tests ") {
        return Some(line.to_string());
    }
    let path = line.strip_prefix("Running ")?.strip_suffix(')')?.rsplit_once('(')?.1;
    let file = path.rsplit(['/', '\\']).next()?.trim_end_matches(".exe");
    Some(format!("Running {}", file.rsplit_once('-')?.0.replace('-', "_")))
}

fn filtered(result: &str) -> bool {
    result.split_once(" filtered out").is_some_and(|(head, _)| head.rsplit(' ').next() != Some("0"))
}

fn proven(crates: &[Needed], output: &str, failed: bool) -> Vec<String> {
    let lines = || output.lines().map(str::trim);
    let results: Vec<&str> = lines().filter(|l| l.starts_with("test result:")).collect();
    if !failed && (results.is_empty() || results.iter().any(|r| filtered(r))) {
        return Vec::new();
    }
    let ran: Vec<String> = lines().filter_map(printed_header).collect();
    let seen = |h: &String| ran.contains(h);
    crates.iter().filter(|c| if failed { c.headers.iter().any(seen) } else { c.headers.iter().all(seen) }).map(|c| c.name.clone()).collect()
}

fn skipped_tests(summary: &str) -> Option<usize> {
    summary.split_once(" skipped")?.0.rsplit(' ').next()?.parse().ok()
}

fn nextest_proves_all(whole: &Whole, output: &str) -> bool {
    let lines = || output.lines().map(str::trim);
    let summaries: Vec<&str> = lines().filter(|l| l.starts_with("Summary [")).collect();
    let binaries = lines()
        .filter(|l| l.starts_with("Starting "))
        .filter_map(|l| l.split_once(" across ")?.1.split_once(" binar")?.0.parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    let targets = whole.crates.iter().flat_map(|c| &c.headers).filter(|h| h.starts_with("Running ")).count();
    let only_ignored = summaries.iter().all(|s| skipped_tests(s).is_some_and(|n| n <= whole.ignored));
    !whole.crates.is_empty() && !summaries.is_empty() && only_ignored && binaries >= targets.max(1)
}

fn coverage(run: &Run, needed: &[Needed], whole: &Whole) -> Vec<Coverage> {
    let mut covered = commands::test_coverage(&run.command);
    if !commands::scripts_run(&run.command).is_empty() {
        if nextest_proves_all(whole, &run.output) {
            covered.push(Coverage::Workspace { excluded: Vec::new() });
        }
        let names = proven(needed, &run.output, run.failed);
        if !names.is_empty() {
            covered.push(Coverage::Packages(names));
        }
    }
    covered
}

fn counts_whole(run: &Run, whole: &Whole) -> bool {
    let broad = weight(run) == Weight::Broad;
    let scripts = commands::scripts_run(&run.command);
    if whole.crates.is_empty() || scripts.is_empty() || !commands::test_coverage(&run.command).is_empty() {
        return broad;
    }
    let own_script = scripts.iter().any(|s| s.starts_with(['/', '$', '~']));
    let covered = coverage(run, &whole.crates, whole);
    let ran = |c: &Needed| covered.iter().any(|v| v.covers(&c.name));
    if run.failed { broad || whole.crates.iter().any(ran) } else { broad && !own_script || whole.crates.iter().all(ran) }
}

fn script_hint(whole: &Whole, runs: &[Run]) -> &'static str {
    if whole.crates.is_empty() || runs.iter().all(|r| commands::scripts_run(&r.command).is_empty()) {
        return "";
    }
    ". A run made through a script counts only when its own output shows it: keep cargo's `Running`, `Doc-tests`, `test result:` and `error` lines for every crate (nextest: its `Starting` and `Summary` lines), with nothing filtered out, or run the gate command directly"
}

fn scope_check(gate: &str, scope: &Scope, whole: &Whole, runs: &[Run]) -> Check {
    if scope.crates.is_empty() {
        return Check::Passed(format!("{}; the whole run happens before the merge", scope.describe()));
    }
    let after = runs.iter().rposition(|r| r.edit).map_or(0, |at| at + 1);
    let tests: Vec<(&Run, Vec<Coverage>)> = runs[after..]
        .iter()
        .filter(|r| !r.running && summary_of(r).is_some())
        .map(|r| (r, coverage(r, &scope.crates, whole)))
        .filter(|(_, c)| !c.is_empty())
        .collect();
    let latest = |name: &str| tests.iter().rfind(|(_, c)| c.iter().any(|c| c.covers(name))).map(|(r, _)| *r);
    let mut missing = Vec::new();
    let mut red = Vec::new();
    let mut used: Vec<&Run> = Vec::new();
    for c in &scope.crates {
        match latest(&c.name) {
            None => missing.push(c.name.as_str()),
            Some(r) if r.failed => red.push(c.name.as_str()),
            Some(r) if !used.iter().any(|u| std::ptr::eq(*u, r)) => used.push(r),
            Some(_) => {}
        }
    }
    let need = format!("crates to test: {}. Run `{}`", scope.describe(), scope.command(gate));
    if !red.is_empty() {
        return Check::Missing(format!("the last test run of {} failed; fix it and run it again; {need}", red.join(", ")));
    }
    if !missing.is_empty() {
        return Check::Missing(format!(
            "no test run after the last edit, with a summary line, covers {}; {need}. Commands looked at: {}{}",
            missing.join(", "),
            looked_at(runs, whole),
            script_hint(whole, runs)
        ));
    }
    let lines: Vec<String> = used.iter().map(|r| format!("`{}`: {}", r.command.chars().take(100).collect::<String>(), summary_of(r).unwrap_or_default())).collect();
    Check::Passed(format!("{}; covers {}; the whole run happens before the merge", lines.join("; "), scope.describe()))
}

fn summary_check(gate: Option<&str>, waived: bool, scope: Option<&Scope>, whole: &Whole, runs: &[Run]) -> Check {
    let Some(gate) = gate else { return Check::NotRequired("the project defines no gate command".into()) };
    if let Some(missing) = clippy_check(gate, runs) {
        return missing;
    }
    if waived {
        return waived_check(runs);
    }
    if let Some(scope) = scope {
        return scope_check(gate, scope, whole, runs);
    }
    let mine: Vec<(usize, &Run)> = runs.iter().enumerate().filter(|(_, r)| !r.running && summary_of(r).is_some() && counts_whole(r, whole)).collect();
    let Some(&(last_at, last)) = mine.last() else {
        return Check::Missing(format!(
            "no whole project gate run (`{gate}`) with a summary line appears in your transcript; run it and quote its summary line. Commands looked at: {}{}",
            looked_at(runs, whole),
            script_hint(whole, runs)
        ));
    };
    if last.failed {
        return Check::Missing(format!("the last whole project run failed (a FAILED line comes after the last ok run); fix it and run `{gate}` again until it passes"));
    }
    if runs.iter().rposition(|r| r.edit).is_some_and(|edit_at| edit_at > last_at) {
        return Check::Missing(format!("files were edited after the last whole project run; run the tests again after the last edit (`{gate}`)"));
    }
    match summary_of(last) {
        Some(line) => Check::Passed(format!("`{}`: {line}", last.command.chars().take(100).collect::<String>())),
        None => Check::Missing(format!("run `{gate}` so the summary shows")),
    }
}

fn listed<'a>(runs: impl DoubleEndedIterator<Item = &'a Run>, why: impl Fn(&Run) -> &'static str) -> String {
    let seen: Vec<String> = runs.rev().filter(|r| !r.edit).take(6).map(|r| format!("`{}` ({})", r.command.chars().take(80).collect::<String>(), why(r))).collect();
    if seen.is_empty() {
        return "none".into();
    }
    seen.join(", ")
}

fn unusable(run: &Run) -> Option<&'static str> {
    if run.running {
        Some("still running or its result was never read")
    } else if summary_of(run).is_none() {
        Some("no summary line in its output")
    } else {
        None
    }
}

fn looked_at(runs: &[Run], whole: &Whole) -> String {
    listed(runs.iter(), |r| if !counts_whole(r, whole) { "not a whole project run" } else { unusable(r).unwrap_or("ok") })
}

fn failed_test_names(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if let Some(rest) = l.strip_prefix("test ") {
                return rest.strip_suffix(" ... FAILED").map(str::to_string);
            }
            nextest_name(l, "FAIL ").map(str::to_string)
        })
        .collect()
}

fn nextest_name<'a>(line: &'a str, status: &str) -> Option<&'a str> {
    let name = line.strip_prefix(status)?.split_once(']')?.1.trim();
    let counted = name.strip_prefix('(').and_then(|r| r.split_once(')'));
    Some(counted.map_or(name, |(_, n)| n.trim()))
}

fn passes_test(output: &str, name: &str) -> bool {
    output.lines().any(|l| {
        let l = l.trim();
        l.strip_prefix("test ").and_then(|r| r.strip_suffix(" ... ok")) == Some(name)
            || nextest_name(l, "PASS ") == Some(name)
    })
}

fn distinct(mut segments: Vec<String>) -> Vec<String> {
    segments.sort();
    segments.dedup();
    segments
}

fn same_test_command(a: &str, b: &str) -> bool {
    let tests = distinct(commands::test_segments(a));
    a == b || !tests.is_empty() && tests == distinct(commands::test_segments(b))
}

fn red_then_green_in_one_call(run: &Run) -> bool {
    let segments = commands::test_segments(&run.command);
    let invocations = segments.len();
    if invocations < 2 {
        return false;
    }
    let lines: Vec<&str> = run.output.lines().collect();
    let by_name = lines.iter().enumerate().any(|(i, l)| {
        let rest = lines[i + 1..].join("\n");
        failed_test_names(l).iter().any(|n| passes_test(&rest, n))
    });
    if by_name {
        return true;
    }
    let summaries: Vec<bool> = lines.iter().map(|l| l.trim_start()).filter(|l| l.starts_with("test result:") || l.starts_with("Summary [")).map(is_red).collect();
    distinct(segments).len() == 1 && summaries.len() == invocations && summaries.last() == Some(&false) && summaries.contains(&true)
}

fn is_compile_error(line: &str) -> bool {
    let l = line.trim_start();
    ["error[", "error: could not compile", "BUILD FAILED", "e: file://"].iter().any(|p| l.starts_with(p)) || l.contains(": error TS") || l.contains(": error: ")
}

fn failed_to_compile(run: &Run) -> bool {
    !run.running && !run.output.contains("test result: ok") && run.output.lines().any(is_compile_error)
}

fn runs_cargo_tests(command: &str) -> bool {
    commands::test_segments(command).iter().any(|s| s.starts_with("cargo test") || s.starts_with("cargo nextest"))
}

fn is_green_summary(line: &str) -> bool {
    let l = line.trim_start();
    (l.starts_with("test result:") || l.starts_with("Summary [")) && !is_red(l)
}

fn is_built(line: &str) -> bool {
    let l = line.trim();
    l.starts_with("Finished `") || l.starts_with("BUILD SUCCESSFUL")
}

fn exited_cleanly(line: &str) -> bool {
    let l = line.trim();
    is_built(l) || l.starts_with("[exit 0 ") || l.ends_with(" exited 0]")
}

fn builds_cleanly(command: &str, output: &str) -> bool {
    let cargo = commands::test_segments(command).iter().any(|s| s.starts_with("cargo "));
    let proof: fn(&str) -> bool = match () {
        _ if runs_cargo_tests(command) => is_green_summary,
        _ if cargo => is_built,
        _ => exited_cleanly,
    };
    !output.lines().any(|l| is_compile_error(l) || is_red(l)) && output.lines().any(proof)
}

fn compile_red_then_green_in_one_call(run: &Run) -> bool {
    let segments = commands::test_segments(&run.command);
    let lines: Vec<&str> = run.output.lines().collect();
    segments.len() > 1
        && distinct(segments).len() == 1
        && lines.iter().rposition(|l| is_compile_error(l)).is_some_and(|at| builds_cleanly(&run.command, &lines[at + 1..].join("\n")))
}

fn compile_red_then_green(runs: &[Run]) -> Option<&Run> {
    let builds: Vec<&Run> = runs.iter().filter(|r| !r.edit && weight(r) >= Weight::Narrow).collect();
    builds.iter().enumerate().find_map(|(i, red)| {
        let fixed = |g: &&Run| !g.failed && !g.running && same_test_command(&red.command, &g.command) && builds_cleanly(&g.command, &g.output);
        (compile_red_then_green_in_one_call(red) || failed_to_compile(red) && builds[i + 1..].iter().any(fixed)).then_some(*red)
    })
}

fn red_then_green_check(bug_fix: bool, runs: &[Run]) -> Check {
    if !bug_fix {
        return Check::NotRequired("not a bug fix".into());
    }
    let tests: Vec<&Run> = runs.iter().filter(|r| is_test_run(r)).collect();
    for (i, red) in tests.iter().enumerate().filter(|(_, r)| r.failed) {
        if red_then_green_in_one_call(red) || tests.iter().skip(i + 1).any(|g| !g.failed && same_test_command(&red.command, &g.command)) {
            return Check::Passed(format!("`{}` failed first, then passed", red.command.chars().take(120).collect::<String>()));
        }
        if let Some(name) = failed_test_names(&red.output).into_iter().find(|n| tests.iter().skip(i + 1).any(|g| passes_test(&g.output, n))) {
            return Check::Passed(format!("test {name} failed first, then passed"));
        }
    }
    if let Some(red) = compile_red_then_green(runs) {
        return Check::Passed(format!("`{}` failed to compile first, then built", red.command.chars().take(120).collect::<String>()));
    }
    let seen = listed(runs.iter().filter(|r| weight(r) >= Weight::Narrow), |r| unusable(r).unwrap_or(if r.failed { "red" } else { "green" }));
    Check::Missing(format!(
        "a bug fix needs a test that you ran failing first and then passing with the same command; show that red run and the green run (a compile error is a red run too). None counted: no red run is followed by a green run of the same test command (redirects, pipes and `cd` are ignored) or by a passing line for a test it failed. Runs seen, latest first: {seen}"
    ))
}

fn skipped_check(gate: Option<&str>, reply: &str) -> Check {
    let Some(gate) = gate else { return Check::NotRequired("the project defines no gate command".into()) };
    let gate_words = [gate.to_lowercase(), "suite".into(), "full run".into(), "all tests".into(), "the tests".into(), "gates were".into()];
    let lower = reply.to_lowercase();
    let found = lower
        .split(['\n', '.', ';'])
        .find_map(|part| NOT_RUN.iter().find(|p| part.contains(*p)).filter(|_| gate_words.iter().any(|g| part.contains(g.as_str()))));
    match found {
        Some(p) => Check::Missing(format!("your reply says \"{p}\" about the project gate (`{gate}`); run it and report it, then finish")),
        None => Check::Passed("the reply claims no gate was left unrun".into()),
    }
}

fn duplicate_check(script: bool, new_file_lines: u64, runs: &[Run]) -> Check {
    if !script {
        return Check::NotRequired(format!("the repo has no scripts/{DUPLICATE_SCRIPT}"));
    }
    if new_file_lines <= DUPLICATE_CHECK_LINES {
        return Check::NotRequired(format!("new files add {new_file_lines} lines, at most {DUPLICATE_CHECK_LINES}"));
    }
    match runs.iter().rfind(|r| r.command.contains(DUPLICATE_SCRIPT)) {
        Some(r) if !r.failed => Check::Passed(format!("scripts/{DUPLICATE_SCRIPT} ran for {new_file_lines} new file lines")),
        Some(_) => Check::Missing(format!("scripts/{DUPLICATE_SCRIPT} reported duplicates; remove the copy and run it again")),
        None => Check::Missing(format!("new files add {new_file_lines} lines; run scripts/{DUPLICATE_SCRIPT} and show its output")),
    }
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn runs_on(run: &Run, base: &str) -> bool {
    run.command.split([';', '&', '|', '\n', '(', ')']).any(|segment| {
        let words: Vec<&str> = segment.split(|c: char| c.is_whitespace() || "'\"".contains(c)).collect();
        let added = words.windows(2).any(|w| w == ["worktree", "add"]);
        let detached = words.iter().any(|w| ["checkout", "switch"].contains(w)) && words.contains(&"--detach") && !words.contains(&"--");
        words.contains(&"git") && (added || detached) && words.iter().any(|w| w.len() >= 7 && base.starts_with(w))
    })
}

fn counted_failures(output: &str) -> usize {
    output
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("test result:") || l.starts_with("Summary ["))
        .flat_map(|l| l.split([';', ',']))
        .filter_map(|part| {
            let part = part.trim().strip_suffix(" failed").or_else(|| part.trim().strip_suffix(" timed out"))?;
            part.rsplit(' ').next()?.parse::<usize>().ok()
        })
        .sum()
}

fn all_failures(run: &Run) -> Option<Vec<String>> {
    let unfinished = run.running
        || !run.command.contains("--no-fail-fast")
        || run.command.contains("clippy")
        || run.output.contains("process didn't exit successfully")
        || run.output.lines().any(|l| l.trim_start().starts_with("error["));
    let mut names = failed_test_names(&run.output);
    if run.output.lines().any(|l| l.trim_start().starts_with("Summary [")) {
        names = distinct(names);
    }
    (!unfinished && !names.is_empty() && names.len() == counted_failures(&run.output)).then_some(names)
}

fn without_base_failures(base: Option<&str>, runs: &[Run]) -> (Vec<Run>, Vec<String>) {
    let Some(base) = base else { return (runs.to_vec(), Vec::new()) };
    let (on_base, mut mine): (Vec<Run>, Vec<Run>) = runs.iter().cloned().partition(|r| !r.edit && runs_on(r, base));
    let known: Vec<String> = on_base.iter().filter(|r| !r.running).flat_map(|r| failed_test_names(&r.output)).collect();
    let mut excused = Vec::new();
    for run in mine.iter_mut().filter(|r| r.failed) {
        if let Some(names) = all_failures(run).filter(|names| names.iter().all(|n| known.contains(n))) {
            run.failed = false;
            excused.extend(names);
        }
    }
    (mine, distinct(excused))
}

fn gate_check(i: &Input) -> Check {
    let (runs, excused) = without_base_failures(i.merge_base, i.runs);
    match (summary_check(i.gate, i.waived, i.scope, i.whole, &runs), i.merge_base) {
        (Check::Passed(s), Some(base)) if !excused.is_empty() => Check::Passed(format!("{s}; also failing on merge base {}: {}", short(base), excused.join(", "))),
        (Check::Missing(m), Some(base)) if runs.iter().any(|r| r.failed && !failed_test_names(&r.output).is_empty()) => Check::Missing(format!(
            "{m}. If the same tests fail without your change, show it in one call, `git worktree add --detach <dir> {} && cd <dir> && cargo test --no-fail-fast <tests>`, and run your own tests with `--no-fail-fast` and the failing names in the output",
            short(base)
        )),
        (check, _) => check,
    }
}

pub fn evaluate(i: &Input) -> Finish {
    Finish {
        summary: gate_check(i),
        red_then_green: red_then_green_check(i.bug_fix, i.runs),
        duplicates: duplicate_check(i.duplicate_script, i.new_file_lines, i.runs),
        no_skipped_gate: if i.waived {
            Check::NotRequired("the parent waived the whole project run".into())
        } else if i.scope.is_some() {
            Check::NotRequired("the whole run happens before the merge".into())
        } else {
            skipped_check(i.gate, i.reply)
        },
    }
}

pub fn gate_command(store: &Store, project: Id, root: &Path) -> Option<String> {
    if let Some(c) = store.setting(&format!("{GATE_SETTING_PREFIX}{project}")).ok().flatten().filter(|c| !c.trim().is_empty()) {
        return Some(c.trim().to_string());
    }
    let nextest = root.join(".config/nextest.toml").exists();
    let command = if nextest { "cargo nextest run --workspace" } else { "cargo test" };
    root.join("Cargo.toml").exists().then(|| command.to_string())
}

pub fn gate_waived(store: &Store, session: agentbench_core::SessionId) -> bool {
    store.setting(&format!("{WAIVED_SETTING_PREFIX}{session}")).ok().flatten().is_some_and(|v| v == "1")
}

pub fn waive_gate(store: &Store, session: agentbench_core::SessionId, waived: bool) -> crate::store::Result<()> {
    store.set_setting(&format!("{WAIVED_SETTING_PREFIX}{session}"), if waived { "1" } else { "0" })
}

pub fn is_bug_fix(issue: &Issue) -> bool {
    issue.labels.iter().any(|l| l.eq_ignore_ascii_case("bug"))
}

pub(crate) fn runs_of(store: &Store, session: agentbench_core::SessionId) -> Vec<Run> {
    runs_from(agentbench_core::shown(&store.messages(session, 0).unwrap_or_default()).into_iter().map(|m| m.entry))
}

fn runs_from(entries: impl IntoIterator<Item = Entry>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut jobs: HashMap<String, usize> = HashMap::new();
    let mut logs: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let Entry::Tool { name, input, output, error, .. } = entry else { continue };
        let output = output.unwrap_or_default();
        let text = |key: &str| input.get(key).and_then(|v| v.as_str());
        let edit = commands::is_edit_tool(&name);
        if edit && changed_the_repo(&input, &output, error) {
            runs.push(Run { command: name.clone(), output: String::new(), failed: false, edit, running: false });
        }
        if name == "bash_output" {
            let Some(handle) = text("handle").or_else(|| text("id")) else { continue };
            if let Some(&at) = jobs.get(handle) {
                read_job(&mut runs[at], handle, &output);
            }
            continue;
        }
        if name == "read_file" {
            if let Some(&at) = text("path").and_then(|p| logs.get(p)) {
                read_log(&mut runs[at], &output);
            }
            continue;
        }
        let Some(command) = text(if edit { "then" } else { "command" }) else { continue };
        let writes = commands::output_files(command);
        if commands::classify(command) < Weight::Narrow && (writes.is_empty() || commands::scripts_run(command).is_empty()) {
            let mut read: Vec<usize> = commands::words(command).iter().filter_map(|w| logs.get(w).copied()).collect();
            read.dedup();
            for at in read {
                read_log(&mut runs[at], &output);
            }
            for file in &writes {
                logs.remove(file);
            }
        } else {
            logs.extend(writes.iter().map(|f| (f.clone(), runs.len())));
        }
        let handle = output.strip_prefix("started in the background as ").and_then(|r| r.split_once('.')).map(|(h, _)| h.to_string());
        let running = handle.is_some() || (!writes.is_empty() && commands::detaches(command));
        if let Some(handle) = handle {
            jobs.insert(handle, runs.len());
        }
        let failed = !edit && error || is_red(&output);
        runs.push(Run { command: command.to_string(), output, failed, edit: false, running });
    }
    runs
}

fn changed_the_repo(input: &serde_json::Value, output: &str, error: bool) -> bool {
    let text = |v: &serde_json::Value, key: &str| v.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let ran_then = text(input, "then").is_some_and(|then| agent_call::split_chained(output, &then).is_some());
    if error && !ran_then || output.starts_with("would replace ") || output.starts_with("no match for ") {
        return false;
    }
    let files = input.get("files").and_then(|v| v.as_array()).into_iter().flatten();
    let paths: Vec<String> = std::iter::once(input).chain(files).flat_map(|v| ["path", "file_path", "filePath", "file", "notebook_path", "to"].iter().filter_map(move |k| text(v, k))).collect();
    paths.is_empty() || !paths.iter().all(|p| outside_any_repo(p))
}

fn outside_any_repo(path: &str) -> bool {
    let path = match path.strip_prefix("~/").zip(std::env::var_os("HOME")) {
        Some((rest, home)) => Path::new(&home).join(rest),
        None => Path::new(path).to_path_buf(),
    };
    let known_here = path.starts_with(std::env::temp_dir()) || path.parent().is_some_and(Path::is_dir);
    path.is_absolute() && known_here && !path.ancestors().any(|a| a.join(".git").exists())
}

pub(crate) fn is_red(output: &str) -> bool {
    output.contains("test result: FAILED") || output.contains("error: test failed") || output.lines().any(|l| l.trim_start().starts_with("error[") || l.trim_end().ends_with("FAILED") || is_red_nextest_summary(l) || is_red_js_summary(l))
}

fn is_red_js_summary(line: &str) -> bool {
    let mut words = line.split_whitespace();
    let first = words.next().unwrap_or_default();
    if matches!(first, "Tests" | "Tests:") {
        return words.next().is_some_and(|n| n != "0" && n.parse::<u64>().is_ok()) && words.next().is_some_and(|w| w.trim_end_matches(',') == "failed");
    }
    first != "0" && first.parse::<u64>().is_ok() && matches!(words.next(), Some("failed" | "fail")) && words.next().is_none()
}

fn is_red_nextest_summary(line: &str) -> bool {
    line.trim_start().starts_with("Summary [") && [" failed", " timed out"].iter().any(|w| line.contains(w))
}

fn read_log(run: &mut Run, output: &str) {
    run.output.push('\n');
    run.output.push_str(output);
    run.failed |= is_red(output);
    run.running = false;
}

fn read_job(run: &mut Run, handle: &str, output: &str) {
    let exited = format!("[{handle} exited ");
    let code = output.lines().rev().find_map(|l| l.strip_prefix(&exited)?.strip_suffix(']'));
    let ended = code.is_some() || output.contains(&format!("[{handle} ended]"));
    let running = !ended && output.contains(&format!("[{handle} still running"));
    run.output.push('\n');
    run.output.push_str(output);
    run.failed |= is_red(output) || ended && code != Some("0");
    run.running &= !ended;
    run.running |= running;
}

pub fn ends_with_done(reply: &str) -> bool {
    reply.lines().map(str::trim).rfind(|l| !l.is_empty()).is_some_and(|l| l.starts_with("DONE") || l.contains(" DONE #"))
}

pub fn for_session(store: &Store, session: &Session, reply: &str) -> Option<Finish> {
    let project = store.project(session.project_id).ok()?;
    let gate = gate_command(store, project.id, Path::new(&project.path));
    let issue = session.issue_id.and_then(|i| store.issue(i).ok());
    let runs = runs_of(store, session.id);
    let (duplicate_script, new_file_lines) = new_file_facts(store, session, &project);
    let scope = gate.as_deref().and_then(|g| scope_of(store, session, &project, g));
    let merge_base = merge_base_of(store, session, &project);
    let whole = gate.as_deref().map(|g| gate_crates(store, session, &project, g)).unwrap_or_default();
    Some(evaluate(&Input {
        merge_base: merge_base.as_deref(),
        scope: scope.as_ref(),
        whole: &whole,
        gate: gate.as_deref(),
        waived: gate_waived(store, session.id),
        bug_fix: issue.as_ref().is_some_and(is_bug_fix),
        runs: &runs,
        reply,
        duplicate_script,
        new_file_lines,
    }))
}

fn gate_crates(store: &Store, session: &Session, project: &agentbench_core::Project, gate: &str) -> Whole {
    let tree = store.worktree(session.worktree_id).ok().filter(|t| t.node == 0);
    let path = Path::new(tree.as_ref().map_or(&project.path, |t| &t.path));
    if !gatescope::applies(path, gate) {
        return Whole::default();
    }
    gatescope::whole(path, gate)
        .inspect_err(|e| tracing::warn!("finish gate: session {} judges script runs by name: {e}", session.id))
        .unwrap_or_default()
}

fn scope_of(store: &Store, session: &Session, project: &agentbench_core::Project, gate: &str) -> Option<Scope> {
    let tree = store.worktree(session.worktree_id).ok().filter(|t| !t.main && t.node == 0)?;
    let path = Path::new(&tree.path);
    if !gatescope::applies(path, gate) || crate::autopilot::level(store, project.id) < agentbench_core::Automation::Ship {
        return None;
    }
    let main = crate::git::default_branch(Path::new(&project.path), project.default_branch.as_deref())?;
    gatescope::of_tree(path, &main)
        .inspect_err(|e| tracing::warn!("finish gate: session {} needs the whole run: {e}", session.id))
        .ok()
}

fn merge_base_of(store: &Store, session: &Session, project: &agentbench_core::Project) -> Option<String> {
    let tree = store.worktree(session.worktree_id).ok().filter(|t| !t.main)?;
    let base = crate::git::default_branch(Path::new(&project.path), project.default_branch.as_deref())?;
    crate::git::merge_base(Path::new(&tree.path), &base, "HEAD").ok()
}

fn new_file_facts(store: &Store, session: &Session, project: &agentbench_core::Project) -> (bool, u64) {
    let Ok(tree) = store.worktree(session.worktree_id) else { return (false, 0) };
    let script = Path::new(&tree.path).join("scripts").join(DUPLICATE_SCRIPT).exists();
    if !script || tree.main {
        return (script, 0);
    }
    let Some(base) = crate::git::default_branch(Path::new(&project.path), project.default_branch.as_deref()) else { return (script, 0) };
    (script, crate::git::new_file_lines(Path::new(&tree.path), &base).unwrap_or(0))
}

pub fn send_back_text(finish: &Finish, issue: Id) -> String {
    format!(
        "Finish gate from the harness: your DONE was not accepted because it is missing:\n{}\n\nDo these now, then end with a conclusion and a final `DONE #{issue} tests:<pass|fail> <result>` line.",
        finish.missing().iter().map(|m| format!("- {m}")).collect::<Vec<_>>().join("\n")
    )
}

pub fn projected_lines(samples: &[Sample], project: Id, issue: &Issue) -> Option<(f64, f64)> {
    let mut mine: Vec<(&Sample, u64)> = samples.iter().filter(|s| s.project_id == project && s.issue_id != issue.id).filter_map(|s| s.diff_size.map(|d| (s, d))).collect();
    if mine.len() < SIZE_MIN_SAMPLES {
        return None;
    }
    let mut all: Vec<f64> = mine.iter().map(|(_, d)| *d as f64).collect();
    all.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p75 = work::percentile(&all, 0.75);
    let len = issue.body.chars().count();
    mine.sort_by_key(|(s, _)| s.body_len.abs_diff(len));
    let mut near: Vec<f64> = mine.iter().take(NEAREST).map(|(_, d)| *d as f64).collect();
    near.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some((work::percentile(&near, 0.5), p75))
}

pub fn biggest_steps(body: &str) -> Vec<String> {
    let mut steps: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| {
            let first = l.chars().next().unwrap_or(' ');
            first == '-' || first == '*' || (first.is_ascii_digit() && l.chars().take(4).any(|c| c == ')' || c == '.'))
        })
        .map(str::to_string)
        .collect();
    steps.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
    steps.into_iter().take(3).map(|s| s.chars().take(140).collect()).collect()
}

pub fn size_warning(samples: &[Sample], project: Id, issue: &Issue) -> Option<String> {
    let (projected, p75) = projected_lines(samples, project, issue)?;
    if projected <= p75 {
        return None;
    }
    let steps = biggest_steps(&issue.body);
    let steps = if steps.is_empty() {
        String::new()
    } else {
        format!(" Biggest steps: {}", steps.iter().enumerate().map(|(i, s)| format!("{}) {s}", i + 1)).collect::<Vec<_>>().join(" "))
    };
    Some(format!(
        "autopilot: large, consider splitting. Similar issues in this project changed about {projected:.0} lines, above the project's 75th percentile of {p75:.0}.{steps}"
    ))
}

pub fn judge_section(store: &Store, session: &Session, reply: &str) -> String {
    match for_session(store, session, reply) {
        Some(f) => format!("Finish gate the harness already checked:\n{}", f.report()),
        None => "Finish gate: not checked".into(),
    }
}

#[cfg(test)]
#[path = "finish_tests.rs"]
mod tests;
