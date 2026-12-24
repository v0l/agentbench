mod common;
use common::*;
use egui_kittest::kittest::Queryable;

#[test]
fn a_wait_on_app_state_ends_with_the_window_drawn() {
    agentbench::app::hold_font_scan_for_test();
    let rig = rig();
    let mut h = harness_unsettled(vec![("url".into(), rig.url.clone())], Cfg::default());
    let release = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        agentbench::app::release_font_scan_for_test();
    });
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert!(h.query_all_by_label_contains("connected").count() >= 1, "the window is still blank");
    release.join().unwrap();
}
