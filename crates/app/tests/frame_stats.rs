use egui_kittest::kittest::Queryable;

mod common;
use common::*;

#[test]
fn frame_stats_are_off_by_default_and_draw_a_line_when_turned_on() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    run_settled(&mut h, 3);
    assert!(!h.state().frame_stats());
    assert!(h.query_by_label_contains("fps").is_none());
    assert!(h.query_by_label("measuring frames").is_none());

    h.state_mut().set_frame_stats(true);
    run_settled(&mut h, 3);
    assert!(h.state().frame_stats());
    assert!(
        h.query_by_label_contains("measuring frames").is_some()
            || h.query_by_label_contains("fps").is_some()
    );
    shot(&mut h, "frame-stats-phone");

    h.state_mut().set_frame_stats(false);
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("measuring frames").is_none());
    assert!(h.query_by_label_contains("fps").is_none());
}

#[test]
fn the_frame_stats_switch_is_in_settings() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_settings_page("general");
    h.run_steps(3);
    until_label(&mut h, "show frame stats");
    h.get_by_label("show frame stats");
}
