mod common;
use common::*;

fn quota(model: &str, now: i64) -> agentbench_core::Quota {
    agentbench_core::Quota {
        model: model.into(),
        window: "7d".into(),
        used_pct: 18.0,
        resets_at: now + (5 * 1440 + 20 * 60) * 60_000,
        updated_at: now,
        ..Default::default()
    }
}

fn step_until(h: &mut egui_kittest::Harness<'static, agentbench::App>, what: &str, ok: impl Fn(&egui_kittest::Harness<'static, agentbench::App>) -> bool) {
    let start = std::time::Instant::now();
    while !ok(h) {
        assert!(start.elapsed() < wait_ceiling(), "timed out waiting for {what}");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn the_header_does_not_move_when_the_slow_font_scan_finishes() {
    agentbench::app::hold_font_scan_for_test();
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mut h = harness_unsettled(vec![("url".into(), rig.url.clone())], Cfg::default());
    step_until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    let now = agentbench_core::now_ms();
    let mut o = h.state().overview().unwrap().clone();
    o.usage = Some(agentbench_core::UsageReport {
        spend: agentbench_core::Spend { today_usd: 256.46, total_usd: 300.0, projects: vec![] },
        quotas: vec![quota("code-high", now), quota("code-x-high", now)],
    });
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(o));
    assert!(!h.state().fonts_settled(), "the font scan was not slow enough to test");
    h.run_steps(3);
    let before = h.state().transcript_view_top(session.id);
    agentbench::app::release_font_scan_for_test();
    step_until(&mut h, "the fonts", |h| h.state().fonts_settled());
    h.run_steps(3);
    let after = h.state().transcript_view_top(session.id);
    println!("HEADER {before} {after}");
    assert!(after > 0.0, "no header was laid out");
    assert!(before == 0.0 || before == after, "the header moved from {before} to {after} when the fonts swapped in");
}
