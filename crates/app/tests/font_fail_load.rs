mod common;
use common::*;

#[test]
fn a_dead_font_load_ends_the_hold_and_the_header_paints_with_the_built_in_fonts() {
    agentbench::app::fail_font_load_for_test();
    let mut h = harness_unsettled(vec![], Cfg::default());
    let start = std::time::Instant::now();
    while !h.state().fonts_settled() {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the hold never ended");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run_steps(3);
    let [first, last] = h.state().header_bottoms();
    assert!(first > 0.0, "the header was never painted");
    assert_eq!(first, last);
}
