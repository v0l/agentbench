use serde_json::Value;
use std::borrow::Cow;

pub const PATH: [&str; 4] = ["path", "file_path", "filePath", "file"];
pub const OLD: [&str; 5] = ["old", "oldText", "old_text", "old_string", "old_str"];
pub const NEW: [&str; 5] = ["new", "newText", "new_text", "new_string", "new_str"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    Done,
    Doing,
    Todo,
}

fn text<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

pub fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

pub fn media_label(name: &str, mime: &str, bytes: u64, width: u32, height: u32) -> String {
    let shape = if width > 0 && !mime.starts_with("video/") { format!("  {width}x{height}") } else { String::new() };
    format!("{name}  {}{shape}", size(bytes))
}

pub fn shell_command(input: &Value) -> Option<&str> {
    text(input, &["command"]).filter(|c| !c.trim().is_empty())
}

pub fn checklist(name: &str, input: &Value) -> Option<Vec<(Check, String)>> {
    if !matches!(name, "todo_write" | "TodoWrite") {
        return None;
    }
    let items = input.get("items").or_else(|| input.get("todos"))?.as_array()?;
    let list: Vec<(Check, String)> = items
        .iter()
        .filter_map(|i| {
            let text = text(i, &["text", "content"])?.trim();
            let status = match i.get("status").and_then(Value::as_str) {
                Some("done" | "completed") => Check::Done,
                Some("in_progress" | "doing") => Check::Doing,
                _ => Check::Todo,
            };
            Some((status, text.to_string()))
        })
        .collect();
    (!list.is_empty()).then_some(list)
}

struct FileEdit<'a> {
    path: &'a str,
    hunks: Vec<(&'a str, &'a str)>,
}

fn file_edit(spec: &Value) -> FileEdit<'_> {
    let pair = |v| Some((text(v, &OLD)?, text(v, &NEW).unwrap_or_default()));
    let listed = spec.get("edits").and_then(Value::as_array).into_iter().flatten();
    FileEdit { path: text(spec, &PATH).unwrap_or_default(), hunks: listed.filter_map(pair).chain(pair(spec)).collect() }
}

fn file_edits<'a>(name: &str, input: &'a Value) -> Vec<FileEdit<'a>> {
    if !matches!(name, "edit_file" | "edit" | "Edit" | "MultiEdit") {
        return Vec::new();
    }
    let own = text(input, &PATH).is_some() || input.get("files").is_none();
    let listed = input.get("files").and_then(Value::as_array).into_iter().flatten();
    own.then_some(input).into_iter().chain(listed).map(file_edit).collect()
}

pub const TAIL_LINES: usize = 4;
pub const TAIL_COLUMNS: usize = 200;

pub fn runs_commands(name: &str) -> bool {
    matches!(name, "bash" | "Bash" | "bash_output" | "BashOutput")
}

pub fn plain(text: &str) -> Cow<'_, str> {
    if !text.contains(['\u{1b}', '\r', '\t']) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.split('\n').map(plain_line).collect::<Vec<_>>().join("\n"))
}

fn plain_line(line: &str) -> String {
    let shown = line.rsplit('\r').find(|part| !part.is_empty()).unwrap_or_default();
    strip_ansi_escapes::strip_str(shown.replace('\t', "    "))
}

pub fn tail(text: &str) -> String {
    let mut shown: Vec<String> = text
        .rsplit('\n')
        .filter_map(|line| {
            let line = plain_line(line);
            let line = line.trim_end();
            (!line.is_empty()).then(|| cut(line))
        })
        .take(TAIL_LINES)
        .collect();
    shown.reverse();
    shown.join("\n")
}

fn cut(line: &str) -> String {
    match line.char_indices().nth(TAIL_COLUMNS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_string(),
    }
}

fn exit_status(line: &str) -> Option<&str> {
    let inner = line.trim_end().strip_prefix('[')?.strip_suffix(']')?;
    let job = inner.starts_with("job-")
        && (inner.contains(" exited ") || inner.ends_with(" ended") || inner.contains(" still running "));
    (inner.starts_with("exit ") || inner.starts_with("killed after ") || inner.starts_with("killed: ") || job).then_some(inner)
}

pub fn ran_tail(output: &str) -> (String, Option<&str>) {
    let mut end = output.len();
    for line in output.split_inclusive('\n').rev() {
        end -= line.len();
        if let Some(status) = exit_status(line) {
            return (tail(&output[..end]), Some(status));
        }
    }
    (tail(output), None)
}

#[derive(Debug, PartialEq)]
pub struct Tail {
    pub lines: String,
    pub status: Option<String>,
}

pub fn command_tail(name: &str, input: &Value, output: Option<&str>, live: Option<&str>) -> Option<Tail> {
    let seen = |fallback: String| live.map_or(fallback, str::to_string);
    let (lines, status) = match output {
        None => (live?.to_string(), None),
        Some(out) => match chain(name, input, Some(out), false) {
            Some(c) => (seen(ran_tail(c.output?).0), None),
            None if runs_commands(name) => {
                let (lines, status) = ran_tail(out);
                if status.is_none() && live.is_none() {
                    return None;
                }
                (seen(lines), status.map(str::to_string))
            }
            None => return None,
        },
    };
    (!lines.is_empty() || status.is_some()).then_some(Tail { lines, status })
}

fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn diff(files: &[FileEdit]) -> Option<String> {
    let hunks: usize = files.iter().map(|f| f.hunks.len()).sum();
    if hunks == 0 {
        return None;
    }
    let many = files.len() > 1 || hunks > 1;
    let mut out = String::new();
    for file in files {
        if many {
            out.push_str(&format!("{} ({})\n", file.path, count(file.hunks.len(), "edit")));
        }
        for (i, (old, new)) in file.hunks.iter().enumerate() {
            if file.hunks.len() > 1 {
                out.push_str(&format!("@@ edit {} of {}\n", i + 1, file.hunks.len()));
            }
            for l in old.lines() {
                out.push_str(&format!("- {l}\n"));
            }
            for l in new.lines() {
                out.push_str(&format!("+ {l}\n"));
            }
        }
    }
    Some(out)
}

pub fn summary(name: &str, input: &Value) -> String {
    if let Some(items) = checklist(name, input) {
        let done = items.iter().filter(|(c, _)| *c == Check::Done).count();
        return format!("{done} of {} done", items.len());
    }
    let files = file_edits(name, input);
    let hunks: usize = files.iter().map(|f| f.hunks.len()).sum();
    if files.len() > 1 || hunks > 1 {
        let paths: Vec<&str> = files.iter().map(|f| f.path).collect();
        return format!("{} in {}: {}", count(hunks, "edit"), count(files.len(), "file"), paths.join(", "));
    }
    let keys = ["command", "path", "file_path", "pattern", "query", "url", "handle", "message", "topic"];
    let text = keys
        .iter()
        .find_map(|k| text(input, &[k]))
        .or_else(|| files.first().map(|f| f.path).filter(|p| !p.is_empty()))
        .map(str::to_string)
        .unwrap_or_else(|| if input.is_null() { String::new() } else { input.to_string() });
    text.lines().next().unwrap_or_default().chars().take(160).collect()
}

pub fn body(name: &str, input: &Value) -> Option<String> {
    if shell_command(input).is_some() {
        return None;
    }
    if let Some(items) = checklist(name, input) {
        let mark = |c| match c {
            Check::Done => "[x]",
            Check::Doing => "[~]",
            Check::Todo => "[ ]",
        };
        return Some(items.into_iter().map(|(c, t)| format!("{} {t}", mark(c))).collect::<Vec<_>>().join("\n"));
    }
    if let Some(diff) = diff(&file_edits(name, input)) {
        return Some(diff);
    }
    if matches!(name, "write_file" | "write" | "Write")
        && let Some(content) = text(input, &["content"])
    {
        return Some(content.to_string());
    }
    let fields = input.as_object()?;
    if fields.len() == 1 {
        match fields.values().next()? {
            Value::String(s) if summary(name, input).contains(s.as_str()) => return None,
            Value::String(s) => return Some(s.clone()),
            Value::Array(_) | Value::Object(_) => {}
            _ => return None,
        }
    } else if fields.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(input).ok()
}

pub fn then_command<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    if !matches!(name, "edit_file" | "edit" | "Edit") {
        return None;
    }
    text(input, &["then"]).filter(|t| !t.trim().is_empty())
}

pub fn chained_output(report: &str, then: &str, ran: &str) -> String {
    format!("{report}\n\n$ {then}\n{ran}")
}

pub fn split_chained<'a>(output: &'a str, then: &str) -> Option<(&'a str, &'a str)> {
    let (report, ran) = output.split_once(&format!("\n$ {then}\n"))?;
    Some((report.trim_end(), ran.trim_end()))
}

pub struct Chain<'a> {
    pub command: &'a str,
    pub report: Option<&'a str>,
    pub output: Option<&'a str>,
    pub status: String,
}

impl Chain<'_> {
    pub fn status_line(&self) -> String {
        match self.output.map(|o| o.lines().count()) {
            Some(n) => format!("{}, {}", self.status, count(n, "line")),
            None => self.status.clone(),
        }
    }
}

pub fn chain<'a>(name: &str, input: &'a Value, output: Option<&'a str>, error: bool) -> Option<Chain<'a>> {
    let command = then_command(name, input)?;
    let split = output.and_then(|o| split_chained(o, command));
    let ran = split.map(|(_, ran)| ran);
    let exit = ran
        .and_then(|r| r.lines().last())
        .and_then(|l| l.strip_prefix("[exit ")?.strip_suffix(']'))
        .map(|l| format!("exit {l}"));
    let status = match (output, ran, exit) {
        (None, ..) => "running".into(),
        (_, None, _) => "not run".into(),
        (.., Some(exit)) => exit,
        _ if error => "failed".into(),
        _ => "done".into(),
    };
    Some(Chain { command, report: split.map(|(report, _)| report).or(output), output: ran, status })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_tail_is_four_plain_lines_of_bounded_width() {
        let text = "one\ntwo\n\u{1b}[32mthree\u{1b}[0m\n10%\r50%\r\nfour\tx\nfive\n\n";
        assert_eq!(tail(text), "three\n50%\nfour    x\nfive");
        let long = tail(&"é".repeat(TAIL_COLUMNS + 50));
        assert_eq!(long.chars().count(), TAIL_COLUMNS + 1);
        assert!(long.ends_with('…'));
        assert_eq!(tail(""), "");
    }

    #[test]
    fn a_call_shows_its_live_lines_then_the_last_lines_it_ended_with() {
        let bash = json!({"command": "make"});
        let edit = json!({"path": "a", "then": "make"});
        let tail = |lines: &str, status: Option<&str>| Some(Tail { lines: lines.into(), status: status.map(str::to_string) });
        assert_eq!(command_tail("bash", &bash, None, Some("x\ny")), tail("x\ny", None));
        assert_eq!(command_tail("bash", &bash, None, None), None);
        assert_eq!(command_tail("bash", &bash, Some("refused: not allowed"), None), None);
        assert_eq!(command_tail("bash", &bash, Some("out\nerr\n[exit 0 in 2.0s]"), Some("err\nout")), tail("err\nout", Some("exit 0 in 2.0s")));
        assert_eq!(command_tail("bash", &bash, Some("stopped"), Some("half")), tail("half", None));
        assert_eq!(command_tail("bash", &bash, Some("1\n2\n3\n4\n5\n[exit 1 in 2.0s]"), None), tail("2\n3\n4\n5", Some("exit 1 in 2.0s")));
        let chained = chained_output("edited a", "make", "1\n2\n3\n4\n5\n\n[exit 0 in 1.0s]");
        assert_eq!(command_tail("edit_file", &edit, Some(&chained), None), tail("2\n3\n4\n5", None));
        assert_eq!(command_tail("edit_file", &edit, None, Some("building")), tail("building", None));
        assert_eq!(command_tail("read_file", &json!({"path": "a"}), Some("text"), None), None);
    }

    #[test]
    fn a_finished_command_keeps_its_last_lines_and_exit_status() {
        let out = "a\nb\nc\nd\ne\n[exit 0 in 1.2s]\nnote: a hint after it";
        assert_eq!(ran_tail(out), ("b\nc\nd\ne".into(), Some("exit 0 in 1.2s")));
        for status in ["job-1 exited 2", "job-2 ended", "job-3 still running after 4s"] {
            assert_eq!(ran_tail(&format!("x\n[{status}]")), ("x".into(), Some(status)));
        }
        assert_eq!(ran_tail("[1/3] building"), ("[1/3] building".into(), None));
    }

    #[test]
    fn every_edit_of_every_file_is_in_the_body_and_counted() {
        let input = json!({
            "path": "a.rs",
            "edits": [{"oldText": "one", "newText": "ONE"}, {"old_string": "two", "new_string": "TWO"}],
            "files": [{"path": "b.rs", "edits": [{"oldText": "three", "newText": "THREE"}]}],
        });
        assert_eq!(summary("edit_file", &input), "3 edits in 2 files: a.rs, b.rs");
        assert_eq!(
            body("edit_file", &input).unwrap(),
            "a.rs (2 edits)\n@@ edit 1 of 2\n- one\n+ ONE\n@@ edit 2 of 2\n- two\n+ TWO\nb.rs (1 edit)\n- three\n+ THREE\n"
        );
        let only_files = json!({"files": [{"path": "b.rs", "edits": [{"oldText": "x", "newText": "y"}]}]});
        assert_eq!(summary("edit_file", &only_files), "b.rs");
        assert_eq!(body("edit_file", &only_files).unwrap(), "- x\n+ y\n");
    }

    #[test]
    fn the_chained_command_has_its_own_output_and_status() {
        let input = json!({"path": "a", "then": "make"});
        let report = "edited a: 1 replacement";
        let chain_of = |output: Option<&str>, error| {
            let c = chain("edit_file", &input, output, error).unwrap();
            (c.report.map(str::to_string), c.output.map(str::to_string), c.status)
        };
        let ran = chained_output(report, "make", "built\n[exit 2 in 1.0s]");
        assert_eq!(chain_of(Some(&ran), true), (Some(report.into()), Some("built\n[exit 2 in 1.0s]".into()), "exit 2 in 1.0s".into()));
        assert_eq!(chain_of(Some("no match"), true), (Some("no match".into()), None, "not run".into()));
        assert_eq!(chain_of(None, false), (None, None, "running".into()));
        assert_eq!(chain_of(Some(&chained_output(report, "make", "stopped")), true).2, "failed");
    }

    #[test]
    fn long_and_single_field_calls_are_not_cut() {
        let long = (0..90).map(|i| format!("row{i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(body("write_file", &json!({"path": "a", "content": long})).unwrap(), long);
        assert!(body("start_children", &json!({"children": [{"prompt": "LAST"}]})).unwrap().contains("LAST"));
        assert_eq!(body("remember", &json!({"note": "first\nsecond"})).unwrap(), "first\nsecond");
        assert_eq!(body("read_file", &json!({"path": "a.rs"})), None);
    }
}
