use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

#[test]
fn a_checklist_is_drawn_as_a_list_with_its_progress() {
    let input = json!({"items": [
        {"text": "read", "status": "done"},
        {"text": "write", "status": "in_progress"},
        {"text": "test"},
    ]});
    assert_eq!(tool_body("todo_write", &input).unwrap(), "[x] read\n[~] write\n[ ] test");
    assert_eq!(tool_summary("todo_write", &input), "1 of 3 done");
}

#[test]
fn claudes_checklist_is_drawn_too() {
    let input = json!({"todos": [
        {"content": "read", "status": "completed"},
        {"content": "write", "status": "pending"},
    ]});
    assert_eq!(tool_body("TodoWrite", &input).unwrap(), "[x] read\n[ ] write");
    assert_eq!(tool_summary("TodoWrite", &input), "1 of 2 done");
}

#[test]
fn tool_summaries_pick_the_telling_field() {
    assert_eq!(tool_summary("bash", &json!({"command": "ls -la\necho"})), "ls -la");
    assert_eq!(tool_summary("read", &json!({"path": "/a/b.rs"})), "/a/b.rs");
    assert_eq!(tool_summary("x", &Value::Null), "");
}

#[test]
fn an_edit_is_shown_as_a_diff_and_a_command_has_no_body() {
    let edit = json!({"path": "a.rs", "old": "a\nb", "new": "c"});
    assert_eq!(tool_body("edit_file", &edit).unwrap(), "- a\n- b\n+ c\n");
    assert!(tool_body("bash", &json!({"command": "ls", "timeout": 3})).is_none());
    assert!(tool_body("read_file", &json!({"path": "a", "offset": 2})).unwrap().contains('\n'));
}

#[test]
fn an_excerpt_stops_at_forty_lines_and_counts_the_rest() {
    let text = (0..100).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
    let (shown, more) = excerpt(&text);
    assert_eq!((shown.lines().count(), more), (40, 60));
    assert_eq!(excerpt("a\nb"), ("a\nb".to_string(), 0));
}

#[test]
fn a_json_answer_is_laid_out_and_text_is_left_alone() {
    assert!(pretty("{\"a\":1}").contains('\n'));
    assert_eq!(pretty("$ gcad check\nok"), "$ gcad check\nok");
    let partial = "fn thing  good/f.fk:1\n[bad at bad/: timed out after 120 s]";
    assert_eq!(pretty(partial), partial);
    let only_failure = "[bad at bad/: boom]";
    assert_eq!(pretty(only_failure), only_failure);
}

#[test]
fn the_first_line_skips_blank_ones() {
    assert_eq!(first_line("\n  \n  #680 Server tab\nmore"), "#680 Server tab");
    assert_eq!(first_line(""), "");
}

struct Rig {
    md: markdown::Cache,
    items: Vec<Owned>,
    actions: Vec<(usize, Action)>,
    thinking: bool,
    rewind: Option<Option<String>>,
    last_you: bool,
    used: f32,
    mark: Option<Mark>,
}

enum Owned {
    You { text: String, from: Vec<String>, files: Vec<(i64, String, String, u64)> },
    Spoken(String),
    Said(String),
    Thinking(String),
    Tool { name: String, input: Value, output: Option<String>, error: bool },
    Questions { id: String, questions: Vec<(String, Vec<String>, bool)>, answers: Option<Vec<String>> },
    Error(String),
    Notice(String),
    Warning(String),
    File { caption: String, file: (i64, String, String, u64) },
    Summary(String, String),
    Outgoing(String, u8, String),
    Delivered(String),
}

fn draw(ui: &mut Ui, rig: &mut Rig) {
    let Rig { md, items, actions, thinking, rewind, last_you, used, mark } = rig;
    let top = ui.cursor().min.y;
    let mut show = Show {
        markdown: md,
        files: &mut NoFiles,
        now: 120_000,
        thinking: *thinking,
        reading: None,
        read_aloud: true,
        save: true,
        rewind: rewind.as_ref().map(|r| r.as_deref()),
        last_you: *last_you,
        delivered: false,
        mark: mark.clone(),
    };
    for (n, o) in items.iter().enumerate() {
        let id = n as i64 + 1;
        let file_of = |f: &(i64, String, String, u64)| -> (i64, String, String, u64) { f.clone() };
        let done = match o {
            Owned::You { text, from, files } => {
                let files: Vec<File> = files
                    .iter()
                    .map(|(id, name, mime, size)| File { id: *id, name, mime, size: *size })
                    .collect();
                entry(ui, &mut show, id, &Item::You { text, files: &files, from, at: Some(0), queued: false, spoken: false })
            }
            Owned::Spoken(text) => entry(ui, &mut show, id, &Item::You { text, files: &[], from: &[], at: Some(0), queued: false, spoken: true }),
            Owned::Said(text) => entry(ui, &mut show, id, &Item::Said { text }),
            Owned::Thinking(text) => entry(ui, &mut show, id, &Item::Thinking { text }),
            Owned::Tool { name, input, output, error } => entry(
                ui,
                &mut show,
                id,
                &Item::Tool { name, input, output: output.as_deref(), error: *error, summary: None, live: None, media: &[] },
            ),
            Owned::Questions { id: qid, questions, answers } => {
                let qs: Vec<Question> = questions
                    .iter()
                    .map(|(text, options, multiple)| Question {
                        text,
                        options,
                        multiple: *multiple,
                        secret: false,
                    })
                    .collect();
                entry(ui, &mut show, id, &Item::Questions { id: qid, questions: &qs, answers: answers.as_deref() })
            }
            Owned::Error(text) => entry(ui, &mut show, id, &Item::Error { text }),
            Owned::Notice(text) => entry(ui, &mut show, id, &Item::Notice { text }),
            Owned::Warning(text) => entry(ui, &mut show, id, &Item::Warning { text }),
            Owned::File { caption, file } => {
                let (fid, name, mime, size) = file_of(file);
                entry(
                    ui,
                    &mut show,
                    id,
                    &Item::File { caption, file: File { id: fid, name: &name, mime: &mime, size } },
                )
            }
            Owned::Summary(title, text) => entry(ui, &mut show, id, &Item::Summary { title, text }),
            Owned::Outgoing(text, state, why) => {
                let state = match state {
                    0 => Delivery::Sending,
                    1 => Delivery::Waiting,
                    2 => Delivery::Sent,
                    _ => Delivery::Failed(why),
                };
                entry(ui, &mut show, id, &Item::Outgoing { text, state })
            }
            Owned::Delivered(text) => {
                show.delivered = true;
                let out = entry(ui, &mut show, id, &Item::You { text, files: &[], from: &[], at: Some(0), queued: false, spoken: false });
                show.delivered = false;
                out
            }
        };
        if let Some(a) = done {
            actions.push((n, a));
        }
    }
    *used = ui.cursor().min.y - top;
}

fn harness(items: Vec<Owned>) -> Harness<'static, Rig> {
    harness_at(700.0, items)
}

fn harness_at(width: f32, items: Vec<Owned>) -> Harness<'static, Rig> {
    let rig = Rig {
        md: markdown::Cache::default(),
        items,
        actions: Vec::new(),
        thinking: true,
        rewind: None,
        last_you: false,
        used: 0.0,
        mark: None,
    };
    let mut h = Harness::builder().with_size([width, 900.0]).build_ui_state(
        |ui, rig: &mut Rig| {
            egui_bench::theme::install(ui.ctx());
            egui::ScrollArea::vertical().show(ui, |ui| draw(ui, rig));
        },
        rig,
    );
    h.run_steps(3);
    h
}

fn painted(h: &Harness<'_, Rig>) -> String {
    painted_text(&h.output().shapes)
}

fn painted_text(shapes: &[egui::epaint::ClippedShape]) -> String {
    fn walk(s: &egui::Shape, out: &mut String) {
        match s {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    for c in shapes {
        walk(&c.shape, &mut out);
    }
    out
}

fn has(h: &Harness<'_, Rig>, text: &str) -> bool {
    h.query_by_label_contains(text).is_some()
        || painted(h).to_lowercase().contains(&text.to_lowercase())
}

#[test]
fn a_message_keeps_its_height_from_sending_to_delivered() {
    for width in [1280.0, 390.0] {
        let text = "that pve node is thermal throttling";
        let sending = harness_at(width, vec![Owned::Outgoing(text.into(), 0, String::new())]).state().used;
        let sent = harness_at(width, vec![Owned::Outgoing(text.into(), 2, String::new())]).state().used;
        let delivered = harness_at(width, vec![Owned::Delivered(text.into())]).state().used;
        let stored = harness_at(width, vec![Owned::You { text: text.into(), from: vec![], files: vec![] }]).state().used;
        eprintln!("{width}: sending {sending} sent {sent} delivered {delivered} stored {stored}");
        assert!((sending - sent).abs() < 0.5, "sending to sent moved the end at {width}");
        assert!((sent - delivered).abs() < 0.5, "sent to delivered moved the end at {width}: {sent} then {delivered}");
        assert!((delivered - stored).abs() < 0.5, "delivered to stored moved the end at {width}: {delivered} then {stored}");
    }
}

#[test]
fn a_spoken_message_shows_a_chip_and_not_the_raw_tag_at_both_widths() {
    for width in [1280.0, 390.0] {
        let h = harness_at(width, vec![Owned::Spoken("fix the login".into())]);
        assert!(has(&h, "spoken"), "chip at {width}");
        assert!(has(&h, "fix the login"));
        assert!(!painted(&h).contains("SST"), "raw tag hidden at {width}");
        assert!(h.state().used > 0.0);
    }
}

#[test]
fn a_harness_message_is_folded_until_clicked_and_a_typed_one_never_is() {
    let judge = "#680 Server tab per-request table\n\nThe worker says it is done.\n\nSECOND PARAGRAPH";
    let mut h = harness(vec![
        Owned::You { text: judge.into(), from: vec!["judge".into()], files: vec![] },
        Owned::You { text: "please fix the login\n\nTYPED BODY".into(), from: vec![], files: vec![] },
    ]);
    assert!(has(&h, "#680 Server tab per-request table"), "the first line shows folded");
    assert!(!has(&h, "SECOND PARAGRAPH"), "the rest is hidden folded");
    assert!(has(&h, "TYPED BODY"), "a typed message is shown whole");
    h.get_by_label("from judge").click();
    h.run_steps(3);
    assert!(has(&h, "SECOND PARAGRAPH"), "a click opens it");
    assert!(has(&h, "TYPED BODY"));
    h.get_by_label("from judge").click();
    h.run_steps(3);
    assert!(!has(&h, "SECOND PARAGRAPH"), "a second click folds it again");
}

#[test]
fn each_entry_kind_draws_its_words() {
    let h = harness(vec![
        Owned::You {
            text: "look at this".into(),
            from: vec![],
            files: vec![(1, "notes.pdf".into(), "application/pdf".into(), 2048)],
        },
        Owned::Thinking("REASONING about credits".into()),
        Owned::Said("the **answer** is here".into()),
        Owned::Tool {
            name: "bash".into(),
            input: json!({"command": "cargo test -p billing"}),
            output: Some("error[E0425]\nmore".into()),
            error: true,
        },
        Owned::Tool {
            name: "read_file".into(),
            input: json!({"path": "src/billing.rs"}),
            output: None,
            error: false,
        },
        Owned::Error("the model went away".into()),
        Owned::Notice("compacting soon".into()),
        Owned::Warning("context is nearly full".into()),
        Owned::File {
            caption: "the report".into(),
            file: (2, "report.csv".into(), "application/octet-stream".into(), 10),
        },
        Owned::Summary("compacted: the agent carries on".into(), "SUMMARY TEXT".into()),
    ]);
    for words in [
        "look at this",
        "notes.pdf 2 KB",
        "REASONING about credits",
        "answer",
        "read aloud",
        "$ cargo test -p billing",
        "failed",
        "src/billing.rs",
        "running",
        "the model went away",
        "compacting soon",
        "context is nearly full",
        "report.csv",
        "the report",
        "SUMMARY TEXT",
    ] {
        assert!(has(&h, words), "{words} is drawn");
    }
}

#[test]
fn thinking_hides_when_turned_off() {
    let mut h = harness(vec![Owned::Thinking("REASONING".into())]);
    assert!(has(&h, "REASONING"));
    h.state_mut().thinking = false;
    h.run_steps(2);
    assert!(!has(&h, "REASONING"));
}

#[test]
fn a_tool_row_opens_to_its_body_and_output() {
    let mut h = harness(vec![Owned::Tool {
        name: "edit_file".into(),
        input: json!({"path": "a.rs", "old": "OLD LINE", "new": "NEW LINE"}),
        output: Some("edited a.rs".into()),
        error: false,
    }]);
    assert!(!has(&h, "- OLD LINE"));
    h.get_by_label("edit_file").click();
    h.run_steps(3);
    assert!(has(&h, "- OLD LINE"));
    assert!(has(&h, "+ NEW LINE"));
}

#[test]
fn a_single_choice_question_is_answered_by_its_option() {
    let mut h = harness(vec![Owned::Questions {
        id: "q1".into(),
        questions: vec![("Which way?".into(), vec!["left".into(), "right".into()], false)],
        answers: None,
    }]);
    assert!(has(&h, "Which way?"));
    h.get_by_label("right").click();
    h.run_steps(2);
    assert_eq!(h.state().actions, vec![(0, Action::Answer(vec!["right".into()]))]);
}

#[test]
fn several_questions_go_together_once_each_has_an_answer() {
    let mut h = harness(vec![Owned::Questions {
        id: "q2".into(),
        questions: vec![
            ("Which colours?".into(), vec!["red".into(), "blue".into(), "green".into()], true),
            ("Which size?".into(), vec!["small".into(), "large".into()], false),
        ],
        answers: None,
    }]);
    h.get_by_label("red").click();
    h.run_steps(1);
    h.get_by_label("green").click();
    h.run_steps(1);
    h.get_by_label("send answers").click();
    h.run_steps(1);
    assert!(h.state().actions.is_empty(), "not every question has an answer yet");
    h.get_by_label("large").click();
    h.run_steps(1);
    h.get_by_label("send answers").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![(0, Action::Answer(vec!["red, green".into(), "large".into()]))]
    );
}

#[test]
fn an_answered_question_shows_what_was_said() {
    let h = harness(vec![Owned::Questions {
        id: "q3".into(),
        questions: vec![("Ready?".into(), vec!["yes".into()], false)],
        answers: Some(vec!["yes please".into()]),
    }]);
    assert!(has(&h, "yes please"));
    assert!(h.query_by_label("answer").is_none());
}

#[test]
fn a_reply_can_be_read_aloud_and_a_file_saved() {
    let mut h = harness(vec![
        Owned::Said("some reply".into()),
        Owned::File { caption: String::new(), file: (3, "a.zip".into(), "application/zip".into(), 1) },
    ]);
    h.get_by_label_contains("read aloud").click();
    h.run_steps(1);
    h.get_by_label("save").click();
    h.run_steps(1);
    assert_eq!(h.state().actions, vec![(0, Action::Read), (1, Action::Save)]);
}

#[test]
fn the_plan_folds_to_the_step_in_hand() {
    let plan = vec![
        (Check::Done, "read the code".to_string()),
        (Check::Doing, "WRITE THE FIX".to_string()),
        (Check::Todo, "run the tests".to_string()),
    ];
    let mut h = Harness::builder().with_size([600.0, 300.0]).build_ui_state(
        |ui, plan: &mut Vec<(Check, String)>| {
            egui_bench::theme::install(ui.ctx());
            plan_panel(ui, "s", plan, false)
        },
        plan,
    );
    h.run_steps(2);
    let shown = |h: &Harness<'_, Vec<(Check, String)>>, t: &str| {
        painted_text(&h.output().shapes).to_lowercase().contains(&t.to_lowercase())
    };
    assert!(shown(&h, "1 of 3 done"));
    assert!(shown(&h, "WRITE THE FIX"));
    assert!(!shown(&h, "run the tests"));
    h.get_by_label("plan").click();
    h.run_steps(2);
    assert!(shown(&h, "run the tests"));
}

#[test]
fn copy_plan_picks_text_pictures_and_nothing() {
    let plan = |n: &str, m: &str, s: u64| copy_plan(n, m, s);
    assert_eq!(plan("a.txt", "text/plain", 10), CopyPlan::Text);
    assert_eq!(plan("a.md", "text/markdown", 10), CopyPlan::Text);
    assert_eq!(plan("main.rs", "text/plain", 10), CopyPlan::Text);
    assert_eq!(plan("main.rs", "application/octet-stream", 10), CopyPlan::Text);
    assert_eq!(plan("a.json", "application/json", 10), CopyPlan::Text);
    assert_eq!(plan("a.svg", "image/svg+xml", 10), CopyPlan::Text);
    assert_eq!(plan("a.png", "image/png", 10), CopyPlan::Image);
    assert_eq!(plan("a.JPG", "image/jpeg", 10), CopyPlan::Image);
    assert_eq!(plan("a.zip", "application/zip", 10), CopyPlan::Nothing);
    assert_eq!(plan("a.bin", "application/octet-stream", 10), CopyPlan::Nothing);
    assert_eq!(plan("a.mp4", "video/mp4", 10), CopyPlan::Nothing);
    assert_eq!(plan("a.txt", "text/plain", CLIPBOARD_TEXT_MAX), CopyPlan::Text);
    assert_eq!(plan("a.txt", "text/plain", CLIPBOARD_TEXT_MAX + 1), CopyPlan::TooLarge);
    assert_eq!(plan("a.png", "image/png", CLIPBOARD_IMAGE_MAX + 1), CopyPlan::TooLarge);
    assert_eq!(plan("a.zip", "application/zip", u64::MAX), CopyPlan::Nothing);
}

#[test]
fn copy_and_save_both_fit_a_phone_and_copy_reports_its_action() {
    let mut h = harness_at(
        390.0,
        vec![Owned::File {
            caption: String::new(),
            file: (3, "a.txt".into(), "text/plain".into(), 5),
        }],
    );
    let (copy, save) = (h.get_by_label("copy").rect(), h.get_by_label("save").rect());
    assert!(copy.right() <= 390.0 && save.right() <= 390.0, "{copy:?} {save:?}");
    assert!(copy.left() >= 0.0 && save.left() >= 0.0);
    h.get_by_label("copy").click();
    h.run_steps(1);
    assert_eq!(h.state().actions, vec![(0, Action::Copy)]);
}

#[test]
fn a_zip_has_no_copy_and_a_big_file_says_so() {
    let h = harness_at(
        390.0,
        vec![Owned::File {
            caption: String::new(),
            file: (3, "a.zip".into(), "application/zip".into(), 5),
        }],
    );
    assert!(h.query_by_label("copy").is_none());
    assert!(h.query_by_label("save").is_some());
    let h = harness_at(
        390.0,
        vec![Owned::File {
            caption: String::new(),
            file: (3, "a.log".into(), "text/plain".into(), CLIPBOARD_TEXT_MAX + 1),
        }],
    );
    assert!(h.query_by_label("copy").is_none());
    assert!(painted(&h).to_lowercase().contains(&TOO_LARGE_TO_COPY.to_lowercase()));
}

fn one_you() -> Vec<Owned> {
    vec![Owned::You { text: "say hello".into(), from: vec![], files: vec![] }]
}

fn with_tools(width: f32, why: Option<&str>) -> Harness<'static, Rig> {
    let mut h = harness_at(width, one_you());
    h.state_mut().rewind = Some(why.map(str::to_string));
    h.state_mut().last_you = true;
    h.run_steps(3);
    h
}

fn legend_centre(h: &Harness<'_, Rig>) -> f32 {
    fn walk(s: &egui::Shape, out: &mut Vec<(String, f32)>) {
        match s {
            egui::Shape::Text(t) => {
                out.push((t.galley.text().to_string(), t.visual_bounding_rect().center().y))
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for c in &h.output().shapes {
        walk(&c.shape, &mut found);
    }
    found.into_iter().find(|(t, _)| t.to_lowercase().starts_with("you")).unwrap().1
}

#[test]
fn the_row_tools_do_not_make_the_you_row_taller() {
    for width in [1280.0, 390.0] {
        let bare = harness_at(width, one_you());
        let tooled = with_tools(width, None);
        assert_eq!(bare.state().used, tooled.state().used, "row height at {width}");
    }
}

#[test]
fn the_row_tools_sit_on_the_legend_baseline() {
    for width in [1280.0, 390.0] {
        let h = with_tools(width, None);
        let legend = legend_centre(&h);
        for label in ["rewind to here", "edit and resend"] {
            let r = h.get_by_label(label).rect();
            assert!((r.center().y - legend).abs() <= 1.5, "{label} at {width}: {} vs {legend}", r.center().y);
        }
    }
}

#[test]
fn a_phone_row_tool_keeps_a_44_px_target_without_a_taller_row() {
    let h = with_tools(390.0, None);
    for label in ["rewind to here", "edit and resend"] {
        let r = h.get_by_label(label).rect();
        assert!(r.width() >= 44.0 && r.height() >= 44.0, "{label}: {r:?}");
    }
    let desktop = with_tools(1280.0, None);
    let r = desktop.get_by_label("rewind to here").rect();
    assert!(r.height() <= 18.0, "{r:?}");
}

#[test]
fn a_disabled_row_tool_carries_its_reason() {
    let mut h = with_tools(1280.0, Some("stop the agent first"));
    assert!(h.query_by_label_contains("rewind to here").is_none(), "a disabled last row stays quiet");
    h.hover_at(egui::pos2(100.0, 30.0));
    h.run_steps(4);
    h.get_by_label("rewind to here, not possible: stop the agent first");
    h.get_by_label("edit and resend, not possible: stop the agent first");
}

#[test]
fn the_row_tools_act_as_before() {
    let mut h = with_tools(1280.0, None);
    h.get_by_label("rewind to here").click();
    h.run_steps(2);
    h.get_by_label("edit and resend").click();
    h.run_steps(2);
    assert_eq!(h.state().actions, vec![(0, Action::Rewind), (0, Action::Edit)]);
}

fn origins(h: &Harness<'_, Rig>, words: &[&str]) -> Vec<(String, f32)> {
    fn walk(s: &egui::Shape, out: &mut Vec<(String, f32)>) {
        match s {
            egui::Shape::Text(t) => out.push((t.galley.text().to_lowercase(), t.pos.y)),
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for c in &h.output().shapes {
        walk(&c.shape, &mut found);
    }
    words
        .iter()
        .map(|w| found.iter().find(|(t, _)| t == w).cloned().unwrap_or_else(|| panic!("{w} not painted")))
        .collect()
}

#[test]
fn open_reply_and_done_share_one_baseline_at_both_widths() {
    for width in [1280.0, 390.0] {
        let mut h = harness_at(width, one_you());
        h.state_mut().mark = Some(Mark { open: true, can_reply: true, ..Default::default() });
        h.run_steps(3);
        let at = origins(&h, &["open", "reply", "done"]);
        for (word, y) in &at {
            assert!((y - at[0].1).abs() <= 1.0, "{word} at {width}: {at:?}");
        }
        if width < 500.0 {
            let r = h.get_by_label("reply to message 1").rect();
            assert!(r.width() >= 44.0 && r.height() >= 44.0, "{r:?}");
        }
    }
}

#[test]
fn open_reply_and_done_still_act() {
    let mut h = harness_at(1280.0, one_you());
    h.state_mut().mark = Some(Mark { open: true, can_reply: true, ..Default::default() });
    h.run_steps(3);
    h.get_by_label("reply to message 1").click();
    h.run_steps(2);
    h.get_by_label("mark message 1 done").click();
    h.run_steps(2);
    assert_eq!(h.state().actions, vec![(0, Action::Reply), (0, Action::Close)]);
}

#[test]
fn the_row_tools_show_on_older_messages_only_while_hovered() {
    let mut h = harness_at(
        1280.0,
        vec![
            Owned::You { text: "first".into(), from: vec![], files: vec![] },
            Owned::Said("ok".into()),
        ],
    );
    h.state_mut().rewind = Some(None);
    h.run_steps(3);
    assert!(h.query_by_label("rewind to here").is_none(), "hidden at rest");
    h.hover_at(egui::pos2(100.0, 30.0));
    h.run_steps(4);
    assert!(h.query_by_label("rewind to here").is_some(), "shown on hover");
}

fn outgoing_at(width: f32, state: u8, why: &str) -> Harness<'static, Rig> {
    let mut h = harness_at(width, vec![Owned::Outgoing("squash lumina".into(), state, why.into())]);
    h.run_steps(3);
    h
}

#[test]
fn a_sending_bubble_says_sending_and_has_no_retry() {
    let h = outgoing_at(390.0, 0, "");
    assert!(has(&h, "sending") && has(&h, "squash lumina"));
    assert!(h.query_by_label("retry").is_none());
}

#[test]
fn a_waiting_bubble_says_waiting_for_network_and_offers_retry() {
    let h = outgoing_at(390.0, 1, "");
    assert!(has(&h, "waiting for network"));
    assert!(h.query_by_label("retry").is_some());
}

#[test]
fn a_sent_bubble_shows_one_tick() {
    let h = outgoing_at(390.0, 2, "");
    assert!(has(&h, "sent"));
    assert!(!has(&h, "delivered"));
}

fn painted_shapes(h: &Harness<'_, Rig>) -> (usize, usize) {
    fn walk(s: &egui::Shape, lines: &mut usize, dots: &mut usize) {
        match s {
            egui::Shape::LineSegment { .. } => *lines += 1,
            egui::Shape::Circle(_) => *dots += 1,
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, lines, dots)),
            _ => {}
        }
    }
    let (mut lines, mut dots) = (0, 0);
    for c in &h.output().shapes {
        walk(&c.shape, &mut lines, &mut dots);
    }
    (lines, dots)
}

fn only_plain_text(h: &Harness<'_, Rig>) -> bool {
    painted(h).chars().all(|c| c.is_ascii() || c == '\u{2022}')
}

#[test]
fn the_delivery_marks_are_painted_shapes_and_never_font_glyphs() {
    let base = {
        let h = outgoing_at(390.0, 0, "");
        painted_shapes(&h)
    };
    let sent = outgoing_at(390.0, 2, "");
    assert!(only_plain_text(&sent), "no glyph a phone font could lack: {:?}", painted(&sent));
    assert_eq!(painted_shapes(&sent).0, base.0 + 2, "one painted tick is two segments");
    let mut delivered = harness_at(390.0, vec![Owned::Delivered("squash lumina".into())]);
    delivered.run_steps(3);
    assert!(only_plain_text(&delivered));
    assert!(painted_shapes(&delivered).0 >= 4, "two painted ticks are four segments");
    let failed = outgoing_at(390.0, 3, "no");
    assert!(only_plain_text(&failed));
    assert_eq!(painted_shapes(&failed).0, base.0 + 2, "a painted cross is two segments");
    let waiting = outgoing_at(390.0, 1, "");
    assert!(only_plain_text(&waiting));
    assert_eq!(painted_shapes(&waiting).1, base.1 + 3, "three painted dots");
}

#[test]
fn a_delivered_message_shows_two_ticks() {
    let mut h = harness_at(390.0, vec![Owned::Delivered("squash lumina".into())]);
    h.run_steps(3);
    assert!(has(&h, "delivered"));
}

#[test]
fn every_unsettled_bubble_but_sending_offers_a_discard_that_acts_on_screen_at_phone_width() {
    for width in [1280.0, 390.0] {
        for (state, offered) in [(0, false), (1, true), (2, true), (3, true)] {
            let mut h = outgoing_at(width, state, "the server said no");
            assert_eq!(h.query_by_label("discard").is_some(), offered, "state {state} at {width}");
            if offered {
                let r = h.get_by_label("discard").rect();
                assert!(r.min.x >= 0.0 && r.max.x <= width, "discard on screen at {width}: {r:?}");
                h.get_by_label("discard").click();
                h.run_steps(3);
                assert_eq!(h.state().actions, vec![(0, Action::Discard)]);
            }
        }
    }
}

#[test]
fn a_failed_bubble_is_red_with_the_error_and_a_retry_that_acts() {
    for width in [1280.0, 390.0] {
        let mut h = outgoing_at(width, 3, "the server said no");
        assert!(has(&h, "failed: the server said no"), "{width}");
        assert!(!has(&h, "sent"), "a failure never reads as sent");
        let r = h.get_by_label("retry").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= width, "retry on screen at {width}: {r:?}");
        h.get_by_label("retry").click();
        h.run_steps(3);
        assert_eq!(h.state().actions, vec![(0, Action::Retry)]);
    }
}
