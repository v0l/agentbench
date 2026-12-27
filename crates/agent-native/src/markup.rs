const ANYWHERE: [&str; 5] =
    ["<｜DSML｜ invoke name=", "</｜DSML｜ invoke>", "</｜DSML｜ calls>", "<<DSM", "<｜tool▁"];
const OPENING_A_LINE: [&str; 4] = ["<｜DSML", "</｜DSML", "｜DSML｜", "</think>｜"];

fn markers() -> impl Iterator<Item = (&'static str, bool)> {
    ANYWHERE.iter().map(|m| (*m, false)).chain(OPENING_A_LINE.iter().map(|m| (*m, true)))
}

fn in_code(before: &str) -> bool {
    let mut fenced = false;
    let mut spanned = false;
    for line in before.split('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            spanned = false;
        } else {
            spanned = line.matches('`').count() % 2 == 1;
        }
    }
    fenced || spanned
}

fn opens_a_line(before: &str) -> bool {
    before.rsplit('\n').next().is_none_or(|line| line.trim().is_empty())
}

fn counts(text: &str, at: usize, line_only: bool) -> bool {
    let before = &text[..at];
    (!line_only || opens_a_line(before)) && !in_code(before)
}

pub fn start(text: &str) -> Option<usize> {
    markers()
        .filter_map(|(m, line_only)| {
            text.match_indices(m).map(|(at, _)| at).find(|at| counts(text, *at, line_only))
        })
        .min()
}

const TOOL_TAGS: [&str; 5] = ["response", "bash", "analysis", "tool_call", "invoke"];
const DSML: &str = "<｜DSML｜";

enum Shape {
    Tool,
    Undecided,
    Prose,
}

fn shape(text: &str) -> Shape {
    let mut rest = text.trim();
    if rest == "<" || rest.starts_with(DSML) {
        return Shape::Tool;
    }
    let mut blocks = 0;
    while !rest.is_empty() {
        let Some(tag) = TOOL_TAGS.iter().find(|tag| opens(rest, tag)) else {
            let arriving = TOOL_TAGS.iter().any(|tag| format!("<{tag}").starts_with(rest))
                || DSML.starts_with(rest);
            return if arriving { Shape::Undecided } else { Shape::Prose };
        };
        let close = format!("</{tag}>");
        let Some(end) = rest.find(&close) else {
            let inside = rest.find('>').map_or("", |at| rest[at + 1..].trim_start_matches([' ', '\t']));
            return if inside.is_empty() || inside.starts_with(['\n', '\r', '<']) {
                Shape::Tool
            } else {
                Shape::Undecided
            };
        };
        rest = rest[end + close.len()..].trim_start();
        blocks += 1;
    }
    if blocks > 0 { Shape::Tool } else { Shape::Undecided }
}

fn opens(text: &str, tag: &str) -> bool {
    text.strip_prefix('<')
        .and_then(|t| t.strip_prefix(tag))
        .is_some_and(|t| t.starts_with(|c: char| c == '>' || c.is_whitespace()))
}

pub fn is_tool_text(text: &str) -> bool {
    matches!(shape(text), Shape::Tool)
}

pub fn showable(text: &str) -> usize {
    if !matches!(shape(text), Shape::Prose) {
        return 0;
    }
    if let Some(at) = start(text) {
        return at;
    }
    text.char_indices()
        .map(|(at, _)| at)
        .find(|&at| {
            let tail = &text[at..];
            markers().any(|(m, line_only)| m.starts_with(tail) && counts(text, at, line_only))
        })
        .unwrap_or(text.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TOOL_TEXT: [&str; 9] = [
        "<response><bash>cargo test</bash></response>",
        "<response>\n<bash>\nls\n</bash>\n</response>\n",
        "<bash>ls</bash>\n<bash>pwd</bash>",
        "<｜DSML｜ invoke name=\"bash\">",
        "<analysis>\n1. read the file\n2. edit it\n</analysis>",
        "<tool_call>\n{\"name\": \"bash\"}\n</tool_call>",
        "<invoke name=\"bash\">\n<parameter name=\"command\">ls</parameter>\n</invoke>",
        "\n\n<bash>\nls",
        "<",
    ];

    #[test]
    fn every_marker_is_found_and_held_back_while_it_arrives() {
        for (marker, _) in markers() {
            let text = format!("Looking.\n{marker} rest");
            assert_eq!(start(&text), Some(9), "{marker}");
            for (end, _) in marker.char_indices().skip(1) {
                assert_eq!(showable(&format!("Looking.\n{}", &marker[..end])), 9, "{marker} {end}");
            }
        }
    }

    #[test]
    fn a_reply_of_only_tool_call_text_is_recognised() {
        for text in TOOL_TEXT {
            assert!(is_tool_text(text), "{text}");
            for (end, _) in text.char_indices().skip(1) {
                assert_eq!(showable(&text[..end]), 0, "{text} {end}");
            }
        }
    }

    #[test]
    fn a_reply_that_only_mentions_tool_tags_is_accepted() {
        for text in [
            "I ran it through <bash> and it passed.",
            "```\n<bash>ls</bash>\n```",
            "`<response>` is what the model wrote",
            "<bash> is the tag the model left behind.",
            "<bash>ls</bash> is what it wrote, and nothing ran.",
            "<analysis>\nplan\n</analysis>\n<summary>done</summary>",
            "<basho> is a poet",
            "<b>bold</b>",
            "< 5 ms",
        ] {
            assert!(!is_tool_text(text), "{text}");
        }
    }

    #[test]
    fn markup_that_is_talked_about_is_not_taken_for_a_call() {
        for text in [
            "its reply was raw `<｜DSML｜ invoke name=` markup",
            "```\n<｜DSML｜ invoke name=\"bash\">\n```\nfixed",
            "the model leaves <｜DSML｜ tags behind",
            "a < b, and </think> alone",
        ] {
            assert_eq!(start(text), None, "{text}");
            assert_eq!(showable(text), text.len(), "{text}");
        }
    }
}
