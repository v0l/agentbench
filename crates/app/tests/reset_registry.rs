use std::path::{Path, PathBuf};

struct Handler {
    declared_in: &'static str,
    field: &'static str,
    handler_file: &'static str,
    handler_start: &'static str,
    called_from_cancel: &'static str,
    clears: &'static str,
}

const fn cancel(declared_in: &'static str, field: &'static str, clears: &'static str) -> Handler {
    Handler {
        declared_in,
        field,
        handler_file: "app.rs",
        handler_start: "fn requests_cancelled",
        called_from_cancel: "",
        clears,
    }
}

const fn via(
    declared_in: &'static str,
    field: &'static str,
    handler_start: &'static str,
    called_from_cancel: &'static str,
    clears: &'static str,
) -> Handler {
    Handler {
        declared_in,
        field,
        handler_file: declared_in,
        handler_start,
        called_from_cancel,
        clears,
    }
}

const HANDLERS: &[Handler] = &[
    cancel("app.rs", "loading", "t.loading = false;"),
    cancel("app.rs", "older_loading", "t.older_loading = false;"),
    cancel("app.rs", "watching", "self.watching = false;"),
    cancel("app.rs", "asked", "t.asked = None;"),
    cancel("app.rs", "jobs_asked", "t.jobs_asked = None;"),
    cancel("app.rs", "prompts_asked", "self.prompts_asked.clear();"),
    cancel("app.rs", "nodes_asked", "self.nodes_asked = None;"),
    cancel("app.rs", "memory_asked", "self.memory_asked = None;"),
    via("hub.rs", "watching", "Reply::Reset => {", "", "l.watching = false;"),
    via(
        "app/issue_store.rs",
        "asked",
        "fn forget_in_flight",
        "forget_in_flight(",
        "self.asked.clear();",
    ),
    via(
        "app/issue_store.rs",
        "loading",
        "fn forget_in_flight",
        "forget_in_flight(",
        "page.loading = false;",
    ),
    via("app/questions.rs", "in_flight", "fn forget_in_flight", "questions.forget_in_flight(", "self.in_flight = false;"),
    via("app/github.rs", "asked", "fn github_cancelled", "github_cancelled(", "v.asked = None;"),    via(
        "app/github.rs",
        "status_asked",
        "fn github_cancelled",
        "github_cancelled(",
        "v.status_asked = None;",
    ),
    via(
        "app/github.rs",
        "syncing",
        "fn github_cancelled",
        "github_cancelled(",
        "v.syncing = false;",
    ),
];

const NOT_A_REQUEST: &[(&str, &str, &str)] = &[
    (
        "app/questions.rs",
        "asked",
        "a poll marker that expires by itself after REFRESH, so a lost reply is asked again within seconds",
    ),
    ("app.rs", "restart_asked", "a confirm button state, no request waits on it"),
    ("app.rs", "disk_asked", "a confirm button state, no request waits on it"),
    ("app/nodes.rs", "asked", "a link form state shown until the next click"),
    ("system.rs", "asked", "the on screen keyboard request, not a client request"),
    ("app/onboarding.rs", "asked", "the sign in terminal poll, runs before any client exists"),
];

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn is_flag_name(name: &str) -> bool {
    ["loading", "asked", "watching", "syncing", "in_flight"].iter().any(|k| name.contains(k))
}

fn declared_flags(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let l = ["pub(super) ", "pub(crate) ", "pub "]
                .iter()
                .find_map(|p| l.strip_prefix(p))
                .unwrap_or(l);
            let (name, ty) = l.split_once(": ")?;
            let plain =
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            let field_type = ty == "bool,"
                || ["Option<", "HashMap<", "HashSet<"].iter().any(|p| ty.starts_with(p));
            (plain && field_type && ty.ends_with(',') && is_flag_name(name))
                .then(|| name.to_string())
        })
        .collect()
}

fn block_from(text: &str, start: &str) -> String {
    let at = text.find(start).unwrap_or_else(|| panic!("`{start}` not found"));
    let rest = &text[at..];
    let open = rest.find('{').unwrap();
    let mut depth = 0;
    for (i, c) in rest[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return rest[..open + i + 1].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("`{start}` has no closing brace");
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(src().join(rel)).unwrap()
}

#[test]
fn every_in_flight_flag_of_the_app_is_cleared_when_the_client_resets() {
    let mut files = Vec::new();
    rs_files(&src(), &mut files);
    let mut found: Vec<(String, String)> = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(src()).unwrap().to_string_lossy().replace('\\', "/");
        for name in declared_flags(&std::fs::read_to_string(f).unwrap()) {
            let entry = (rel.clone(), name);
            if !found.contains(&entry) {
                found.push(entry);
            }
        }
    }
    let mut problems = Vec::new();
    for (file, name) in &found {
        let handled = HANDLERS.iter().any(|h| h.declared_in == file && h.field == name);
        let exempt = NOT_A_REQUEST.iter().any(|(f, n, _)| f == file && n == name);
        if !handled && !exempt {
            problems.push(format!(
                "{file}: `{name}` looks like an in-flight flag with no handler on Reply::Reset; clear it in requests_cancelled (crates/app/src/app.rs) and list it in HANDLERS"
            ));
        }
    }
    let cancelled = block_from(&read("app.rs"), "fn requests_cancelled");
    for h in HANDLERS {
        if !found.iter().any(|(f, n)| f == h.declared_in && n == h.field) {
            problems
                .push(format!("{}: `{}` is listed but no longer declared", h.declared_in, h.field));
            continue;
        }
        let body = block_from(&read(h.handler_file), h.handler_start);
        if !body.contains(h.clears) {
            problems.push(format!(
                "{}: `{}` is not cleared by `{}` (expected `{}`)",
                h.declared_in, h.field, h.handler_start, h.clears
            ));
        }
        if !h.called_from_cancel.is_empty() && !cancelled.contains(h.called_from_cancel) {
            problems.push(format!(
                "{}: `{}` is cleared in `{}` but requests_cancelled never calls `{}`",
                h.declared_in, h.field, h.handler_start, h.called_from_cancel
            ));
        }
    }
    for (file, name, _) in NOT_A_REQUEST {
        if !found.iter().any(|(f, n)| f == file && n == name) {
            problems.push(format!("{file}: exempt `{name}` is no longer declared"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_reset_reply_reaches_the_handlers() {
    assert!(read("app.rs").contains("Reply::Reset => self.requests_cancelled(),"));
    assert!(block_from(&read("hub.rs"), "Reply::Reset => {").contains("l.watching = false;"));
}
