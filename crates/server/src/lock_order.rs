use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const GUARD_ENDS: &str = "into_inner());";

struct Function {
    file: String,
    name: String,
    lines: Vec<String>,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn function_name(line: &str) -> Option<String> {
    let t = line.trim_start();
    let t = t.strip_prefix("pub(crate) ").or_else(|| t.strip_prefix("pub ")).unwrap_or(t);
    let t = t.strip_prefix("async ").unwrap_or(t);
    let rest = t.strip_prefix("fn ")?;
    let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    (!name.is_empty()).then_some(name)
}

fn production_part(text: &str) -> &str {
    match text.find("\n#[cfg(test)]\nmod ") {
        Some(at) => &text[..at],
        None => text,
    }
}

fn functions(file: &str, text: &str) -> Vec<Function> {
    let lines: Vec<&str> = production_part(text).lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = function_name(lines[i]) else {
            i += 1;
            continue;
        };
        let base = indent(lines[i]);
        let mut j = i + 1;
        while j < lines.len()
            && !(indent(lines[j]) == base && lines[j].trim_start().starts_with('}'))
        {
            if lines[i].trim_end().ends_with(';') {
                break;
            }
            j += 1;
        }
        let end = j.min(lines.len() - 1);
        out.push(Function {
            file: file.to_string(),
            name,
            lines: lines[i..=end].iter().map(|l| l.to_string()).collect(),
        });
        i += 1;
    }
    out
}

fn takes_pressure(line: &str) -> bool {
    line.contains("pressure.lock()")
}

fn guard_binding(line: &str) -> Option<String> {
    if !takes_pressure(line)
        || !line.trim_end().ends_with(GUARD_ENDS)
        || !line.trim_start().starts_with("let ")
    {
        return None;
    }
    let rest = line.trim_start().strip_prefix("let ")?;
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    (!name.is_empty()).then_some(name)
}

fn calls_in(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '(' && i > 0 {
            let mut s = i;
            while s > 0 && (bytes[s - 1].is_alphanumeric() || bytes[s - 1] == '_') {
                s -= 1;
            }
            if s < i {
                let before: String = bytes[s.saturating_sub(6)..s].iter().collect();
                let named =
                    before.ends_with("::") || before.ends_with("self.") || before.ends_with(".ap.");
                if named || s == 0 || bytes[s - 1] == ' ' || bytes[s - 1] == '!' {
                    out.push(bytes[s..i].iter().collect());
                }
            }
        }
        i += 1;
    }
    out
}

fn lockers(all: &[Function]) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = all
        .iter()
        .filter(|f| f.lines.iter().any(|l| takes_pressure(l)))
        .map(|f| f.name.clone())
        .collect();
    loop {
        let before = set.len();
        for f in all {
            if f.lines
                .iter()
                .skip(1)
                .any(|l| calls_in(l).iter().any(|c| set.contains(c) && *c != f.name))
            {
                set.insert(f.name.clone());
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

fn violations(all: &[Function]) -> Vec<String> {
    let locking = lockers(all);
    let mut out = Vec::new();
    for f in all {
        let mut i = 0;
        while i < f.lines.len() {
            let Some(guard) = guard_binding(&f.lines[i]) else {
                i += 1;
                continue;
            };
            let base = indent(&f.lines[i]);
            for line in &f.lines[i + 1..] {
                if indent(line) < base && line.trim_start().starts_with('}') {
                    break;
                }
                if line.contains(&format!("drop({guard})")) {
                    break;
                }
                for call in calls_in(line) {
                    if locking.contains(&call) {
                        out.push(format!("{}: {} calls {call}, which takes the pressure lock, while holding the guard `{guard}`", f.file, f.name));
                    }
                }
                if takes_pressure(line) {
                    out.push(format!(
                        "{}: {} takes the pressure lock a second time while holding `{guard}`",
                        f.file, f.name
                    ));
                }
            }
            i += 1;
        }
    }
    out
}

fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|p| {
            (
                p.strip_prefix(&root).unwrap().display().to_string(),
                std::fs::read_to_string(&p).unwrap(),
            )
        })
        .collect()
}

fn all_functions() -> Vec<Function> {
    sources()
        .iter()
        .filter(|(file, _)| file != "lock_order.rs" && file != "liveness.rs")
        .flat_map(|(file, text)| functions(file, text))
        .collect()
}

#[test]
fn no_function_calls_a_pressure_locker_while_holding_the_pressure_guard() {
    let found = violations(&all_functions());
    assert!(found.is_empty(), "lock order broken:\n{}", found.join("\n"));
}

#[test]
fn the_scan_catches_the_state_for_deadlock_as_it_was() {
    let broken = r#"
pub fn state_for(runner: &Runner) -> AutopilotState {
    let monitor = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
    st.nodes = crate::placing::node_hosts(runner);
    st
}
"#;
    let placing = r#"
pub fn node_hosts(runner: &Runner) -> Vec<NodeHost> {
    let primary = {
        let m = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
        m.state()
    };
    primary
}
"#;
    let mut all = functions("autopilot.rs", broken);
    all.extend(functions("placing.rs", placing));
    let found = violations(&all);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("state_for calls node_hosts"), "{found:?}");
}

#[test]
fn a_guard_dropped_before_the_call_is_fine() {
    let fixed = r#"
pub fn state_for(runner: &Runner) -> AutopilotState {
    st.nodes = crate::placing::node_hosts(runner);
    let monitor = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
    let p = monitor.current();
    drop(monitor);
    st.waiting = crate::placing::node_hosts(runner);
    st
}
"#;
    let placing = r#"
pub fn node_hosts(runner: &Runner) -> Vec<NodeHost> {
    let m = runner.pressure.lock().unwrap_or_else(|e| e.into_inner());
    m.state()
}
"#;
    let mut all = functions("autopilot.rs", fixed);
    all.extend(functions("placing.rs", placing));
    assert_eq!(violations(&all), Vec::<String>::new());
}

#[test]
fn the_scan_sees_the_real_pressure_sites() {
    let all = all_functions();
    let by_file: BTreeMap<&str, usize> = all
        .iter()
        .filter(|f| f.lines.iter().any(|l| takes_pressure(l)))
        .fold(BTreeMap::new(), |mut m, f| {
            *m.entry(f.file.as_str()).or_default() += 1;
            m
        });
    assert!(by_file.get("autopilot.rs").copied().unwrap_or(0) >= 8, "{by_file:?}");
    assert!(by_file.get("placing.rs").copied().unwrap_or(0) >= 1, "{by_file:?}");
}
