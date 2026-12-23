use egui_kittest::kittest::Queryable;

mod common;
use common::*;

#[test]
fn the_autoscroll_paused_chip_follows_the_view_at_phone_and_desktop_width() {
    for size in [[390.0, 844.0], [1280.0, 720.0]] {
        let rig = rig();
        let s = long_chat(&rig, 12);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
        run_settled(&mut h, 6);
        assert!(h.query_by_label("Autoscroll paused").is_none(), "{size:?}: hidden while following");
        assert!(h.query_by_label("latest").is_none());
        h.event(egui::Event::PointerMoved(egui::pos2(size[0] * 0.5, size[1] * 0.4)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, 40.0),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        run_settled(&mut h, 6);
        assert!(!h.state().follows(s.id), "{size:?}: scrolled up");
        h.get_by_label("Autoscroll paused");
        h.get_by_label("latest");
        shot(&mut h, &format!("autoscroll-paused-{}", size[0] as u32));
        h.get_by_label("latest").click();
        run_settled(&mut h, 30);
        assert!(h.state().follows(s.id), "{size:?}: the tap brings the chat back");
        assert!(h.query_by_label("Autoscroll paused").is_none(), "{size:?}: gone after the tap");
    }
}
