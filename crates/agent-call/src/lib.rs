use serde_json::Value;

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
