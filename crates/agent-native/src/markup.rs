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

pub fn showable(text: &str) -> usize {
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
mod tests {
    use super::*;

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
