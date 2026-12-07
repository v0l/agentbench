use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

struct Rig {
    owned: Owned,
    picks: Vec<Pick>,
    rect: egui::Rect,
}

#[derive(Clone)]
struct Owned {
    facts: Vec<(String, String)>,
    list: Vec<String>,
    reason: String,
    weight: Weight,
    decided: bool,
}

fn restart(turns: usize, long: bool) -> Owned {
    let mut facts = vec![
        ("Turns parked".to_string(), turns.to_string()),
        ("Drain limit".to_string(), "600 s".to_string()),
        ("Version now".to_string(), "0.1.0 (api 32)".to_string()),
    ];
    if long {
        facts.push((
            "Command".to_string(),
            "cargo install --path crates/server --locked && systemctl --user restart agentbench-with-a-very-long-unbroken-word-that-must-wrap-somewhere".to_string(),
        ));
    }
    Owned {
        facts,
        list: (0..turns)
            .map(|n| format!("worker number {n} on the project called agentbench"))
            .collect(),
        reason: "a new build is installed".into(),
        weight: Weight::Severe,
        decided: false,
    }
}

fn view(o: &Owned) -> ApprovalView<'_> {
    ApprovalView {
        kind: "restart server",
        weight: o.weight,
        title: "Restart the agentbench server",
        reason: &o.reason,
        facts: o.facts.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect(),
        list_label: "Running turns",
        list: o.list.iter().map(String::as_str).collect(),
        choices: vec![
            ChoiceView { label: "Allow once", role: Role::Allow },
            ChoiceView { label: "Deny", role: Role::Deny },
            ChoiceView { label: "Deny and tell the agent why", role: Role::DenyWithReason },
        ],
        decided: o.decided.then_some(Decided {
            label: "Allow once",
            reason: "",
            allowed: true,
            by: "user",
            at: Some("10:12"),
        }),
    }
}

fn harness(width: f32, o: Owned) -> Harness<'static, Rig> {
    let rig = Rig { owned: o, picks: Vec::new(), rect: egui::Rect::NOTHING };
    let mut h = Harness::builder().with_size([width, 900.0]).build_ui_state(
        |ui, rig: &mut Rig| {
            egui_bench::theme::install(ui.ctx());
            ui.set_width(ui.available_width());
            let v = view(&rig.owned);
            let before = ui.cursor().min;
            if let Some(p) = approval(ui, "a", &v) {
                rig.picks.push(p);
            }
            rig.rect = egui::Rect::from_min_max(before, ui.min_rect().max);
        },
        rig,
    );
    h.run_steps(3);
    h
}

#[test]
fn the_card_stays_inside_every_width() {
    for width in [260.0, 320.0, 360.0, 390.0, 412.0, 520.0, 800.0, 1280.0] {
        for turns in [0, 3, 40] {
            let mut h = harness(width, restart(turns, true));
            if turns > 0 {
                h.get_by_label_contains("Running turns").click();
                h.run_steps(3);
            }
            let r = h.state().rect;
            assert!(
                r.width() <= width + 0.5,
                "{width} wide with {turns} turns: card is {} wide",
                r.width()
            );
            assert!(r.min.x >= -0.5, "{width}: card starts left of the window");
            assert!(r.height() < 900.0, "{width} with {turns} turns: card is {} tall", r.height());
            for label in ["Allow once", "Deny", "Deny and tell the agent why"] {
                let b = h.get_by_label(label).rect();
                assert!(
                    b.max.x <= width + 0.5 && b.min.x >= -0.5,
                    "{width}: {label} is cut off at {b:?}"
                );
                assert!(b.height() >= 20.0, "{width}: {label} is too short to tap");
            }
        }
    }
}

#[test]
fn the_buttons_do_not_overlap() {
    for width in [260.0, 390.0, 1280.0] {
        let h = harness(width, restart(2, false));
        let a = h.get_by_label("Allow once").rect();
        let b = h.get_by_label("Deny").rect();
        let c = h.get_by_label("Deny and tell the agent why").rect();
        for (x, y) in [(a, b), (a, c), (b, c)] {
            assert!(!x.shrink(0.5).intersects(y.shrink(0.5)), "{width}: {x:?} overlaps {y:?}");
        }
    }
}

#[test]
fn the_running_turns_are_collapsed_with_a_count_and_expand_on_click() {
    let mut h = harness(500.0, restart(40, false));
    assert!(h.query_by_label_contains("worker number 3 ").is_none());
    h.get_by_label_contains("Running turns, 40").click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("worker number 3 ").is_some() || h.state().rect.height() > 200.0
    );
}

#[test]
fn allow_once_returns_its_choice() {
    let mut h = harness(500.0, restart(0, false));
    h.get_by_label("Allow once").click();
    h.run_steps(2);
    assert_eq!(h.state().picks, vec![Pick { choice: 0, reason: String::new() }]);
}

#[test]
fn deny_with_a_reason_asks_for_words_and_has_no_other_text_box() {
    let mut h = harness(500.0, restart(0, false));
    assert!(
        h.query_by_role(egui::accesskit::Role::TextInput).is_none(),
        "no text box until a reason is asked for"
    );
    h.get_by_label("Deny and tell the agent why").click();
    h.run_steps(3);
    assert!(h.query_by_role(egui::accesskit::Role::TextInput).is_some());
    h.get_by_label("send denial").click();
    h.run_steps(2);
    assert!(h.state().picks.is_empty(), "an empty reason is not sent");
}

#[test]
fn asking_why_drops_the_facts_so_the_field_and_buttons_stay_short() {
    let mut h = harness(390.0, restart(40, true));
    let tall = h.state().rect.height();
    h.get_by_label("Deny and tell the agent why").click();
    h.run_steps(3);
    assert!(h.state().rect.height() < tall / 2.0, "{} against {tall}", h.state().rect.height());
    assert!(h.query_by_label("send denial").is_some() && h.query_by_label("back").is_some());
}

#[test]
fn escape_denies() {
    let mut h = harness(500.0, restart(0, false));
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert_eq!(h.state().picks, vec![Pick { choice: 1, reason: String::new() }]);
}

#[test]
fn a_decided_card_shows_who_and_has_no_buttons() {
    let mut o = restart(0, false);
    o.decided = true;
    let h = harness(500.0, o);
    assert!(h.query_by_label("Allow once").is_none());
    assert!(h.query_by_label("Deny").is_none());
}
