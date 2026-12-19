use agentbench::App;
use egui_kittest::Harness;

mod common;
use common::*;

fn row(h: &Harness<'_, App>, sid: agentbench_core::SessionId, label: &str) -> String {
    let (view, content, offset, composer) = h.state().scroll_frame(sid);
    format!(
        "{label:>8} view {view:7.1} content {content:8.1} offset {offset:8.1} gap {:6.2} follow {} composer {composer:6.1}",
        content - offset - view,
        h.state().follows(sid)
    )
}

fn press_enter(h: &mut Harness<'_, App>) {
    for pressed in [true, false] {
        h.event(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

fn sending_a_three_line_draft(size: [f32; 2], inertia: f32) -> Vec<String> {
    let rig = rig();
    let s = long_chat(&rig, 12);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
    run_settled(&mut h, 6);
    assert!(h.state().follows(s.id), "following before the draft");
    click(&mut h, size[0] * 0.6, size[1] - 65.0);
    h.run_steps(2);
    for (i, line) in ["first line", "second line", "third line"].iter().enumerate() {
        if i > 0 {
            h.event(egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: Some(egui::Key::Enter),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            });
            h.step();
        }
        h.event(egui::Event::Text((*line).into()));
        h.step();
    }
    run_settled(&mut h, 6);
    assert!(h.state().follows(s.id), "following with the draft typed");
    let mut table = vec![row(&h, s.id, "typed")];
    press_enter(&mut h);
    table.push(row(&h, s.id, "enter"));
    if inertia != 0.0 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, inertia),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
    }
    for i in 0..40 {
        h.step();
        table.push(row(&h, s.id, &format!("f{i}")));
    }
    until(&mut h, "the message in the chat", |h| h.state().transcript_len(s.id) > 60);
    for i in 0..30 {
        h.step();
        table.push(row(&h, s.id, &format!("g{i}")));
    }
    println!("{}", table.join("\n"));
    table
}

fn lost(table: &[String]) -> Vec<&String> {
    table.iter().filter(|r| r.contains("follow false")).collect()
}

#[test]
fn sending_a_multi_line_draft_keeps_following_on_a_desktop() {
    let table = sending_a_three_line_draft([1280.0, 800.0], 0.0);
    assert!(lost(&table).is_empty(), "following was lost:\n{}", table.join("\n"));
}

#[test]
fn sending_a_multi_line_draft_keeps_following_on_a_phone() {
    let table = sending_a_three_line_draft([390.0, 844.0], 0.0);
    assert!(lost(&table).is_empty(), "following was lost:\n{}", table.join("\n"));
}

#[test]
fn a_trackpad_inertia_tail_after_a_send_is_traced() {
    let table = sending_a_three_line_draft([1280.0, 800.0], 2.0);
    println!("inertia 2px:\n{}", table.join("\n"));
    assert!(lost(&table).is_empty(), "a 2 px tail turned following off:\n{}", table.join("\n"));
}
