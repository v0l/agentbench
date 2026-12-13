use egui_kittest::kittest::{NodeT, Queryable};

mod common;
use common::*;

fn chat_top(h: &egui_kittest::Harness<'static, agentbench::App>, sid: agentbench_core::SessionId) -> f32 {
    h.state().transcript_view_height(sid)
}

#[test]
fn one_failed_request_does_not_move_the_chat_at_any_width() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 720.0]] {
        let rig = rig();
        let s = long_chat(&rig, 4);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until(&mut h, "the transcript", |h| h.state().transcript_len(s.id) == 20);
        h.run_steps(6);
        let before = chat_top(&h, s.id);
        shot(&mut h, &format!("link-normal-{}", size[0] as u32));
        h.state_mut().inject_reply(agentbench::client::Reply::Offline("timed out".into()));
        h.run_steps(4);
        assert_ne!(h.state().link(), agentbench::app::Link::Connected);
        assert_eq!(chat_top(&h, s.id), before, "{size:?}: one failure moved the chat");
        shot(&mut h, &format!("link-blip-{}", size[0] as u32));
        h.state_mut().drop_connection();
        until(&mut h, "connected again", |h| h.state().link() == agentbench::app::Link::Connected);
        h.run_steps(4);
        assert_eq!(chat_top(&h, s.id), before, "{size:?}: the chat did not return");
    }
}

#[test]
fn a_run_of_failures_shows_the_banner_row() {
    let rig = rig();
    let s = long_chat(&rig, 4);
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the transcript", |h| h.state().transcript_len(s.id) == 20);
    for _ in 0..6 {
        h.state_mut().inject_reply(agentbench::client::Reply::Offline("down".into()));
    }
    h.run_steps(4);
    assert!(h.state().link_needs_row());
    h.get_by_label_contains("offline");
    shot(&mut h, "link-offline-390");
}

#[test]
fn the_latest_chip_never_covers_the_transcript() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 720.0]] {
        let rig = rig();
        let s = long_chat(&rig, 12);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until(&mut h, "the transcript", |h| h.state().transcript_len(s.id) == 60);
        h.run_steps(6);
        h.event(egui::Event::PointerMoved(egui::pos2(size[0] * 0.5, size[1] * 0.4)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, 40.0),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        h.run_steps(8);
        let chip = h.get_by_label("Autoscroll paused").rect().union(h.get_by_label("latest").rect());
        shot(&mut h, &format!("autoscroll-chip-{}", size[0] as u32));
        let covered: Vec<String> = h
            .get_all_by_role(egui::accesskit::Role::Label)
            .filter(|n| n.rect().intersects(chip) && n.accesskit_node().label().is_some_and(|l| l != "Autoscroll paused"))
            .map(|n| format!("{:?}", n.accesskit_node().label()))
            .collect();
        assert!(covered.is_empty(), "{size:?}: the chip covers {covered:?}");
    }
}
