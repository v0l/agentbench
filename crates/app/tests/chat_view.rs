use agentbench::App;
use std::time::Duration;
use agentbench_core::ChatFilter;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

mod common;
use common::*;

fn wheel_at(h: &mut Harness<'_, App>, at: egui::Pos2, dy: f32) {
    h.event(egui::Event::PointerMoved(at));
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        source: egui::MouseWheelSource::Unknown,
        delta: egui::vec2(0.0, dy),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
    });
    h.run_steps(3);
}

fn opened(size: [f32; 2], turns: usize) -> (Rig, agentbench_core::Session, Harness<'static, App>) {
    let rig = rig();
    let s = long_chat(&rig, turns);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= turns * 5);
    h.run_steps(4);
    (rig, s, h)
}

#[test]
fn a_failed_first_transcript_load_is_retried_after_the_backoff() {
    for offline in [false, true] {
        let rig = rig();
        let s = long_chat(&rig, 2);
        let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        assert_eq!(h.state().transcript_len(s.id), 0, "never opened");
        h.state_mut().inject_reply(agentbench::client::Reply::LoadFailed(s.id, false, "x".into(), offline));
        let (failures, left) = h.state().load_retry(s.id).expect("a retry is scheduled");
        assert_eq!(failures, 1);
        assert!(left <= App::backoff_for(1), "offline {offline}: {left:?}");
        let failed_at = std::time::Instant::now();
        until(&mut h, "the retried transcript", |h| h.state().transcript_len(s.id) >= 10);
        assert!(failed_at.elapsed() >= App::backoff_for(1) - Duration::from_millis(100), "retried before the backoff");
        assert_eq!(h.state().load_failures(s.id), 0, "offline {offline}");
        assert!(h.state().load_retry(s.id).is_none());
    }
}

#[test]
fn a_failed_older_page_load_is_retried_after_the_backoff() {
    let (_rig, s, mut h) = opened([1280.0, 800.0], 3);
    let before = h.state().transcript_len(s.id);
    h.state_mut().inject_reply(agentbench::client::Reply::LoadFailed(s.id, true, "x".into(), false));
    assert_eq!(h.state().load_retry(s.id).map(|(f, _)| f), Some(1));
    let failed_at = std::time::Instant::now();
    until(&mut h, "the retry to clear the failure", |h| h.state().load_failures(s.id) == 0);
    assert!(failed_at.elapsed() >= App::backoff_for(1) - Duration::from_millis(100));
    assert!(h.state().transcript_len(s.id) >= before);
    assert!(h.state().load_retry(s.id).is_none());
}

#[test]
fn switching_the_chat_filter_keeps_the_reader_on_the_same_message() {
    let (rig, s, mut h) = opened([1280.0, 800.0], 30);
    for _ in 0..12 {
        wheel_at(&mut h, egui::pos2(760.0, 320.0), 1500.0);
    }
    run_settled(&mut h, 4);
    assert!(!h.state().follows(s.id), "scrolled up");
    let shown = agentbench_core::shown(&rig.store.messages(s.id, 0).unwrap());
    for filter in [ChatFilter::TextAndTools, ChatFilter::TextOnly, ChatFilter::Everything] {
        let (before, _) = h.state().transcript_top(s.id).expect("a message at the top");
        h.state_mut().set_chat_filter(s.id, filter);
        h.run_steps(40);
        until(&mut h, "the state", |h| h.state().transcript_top(s.id).is_some());
        let (now, _) = h.state().transcript_top(s.id).unwrap();
        let want = agentbench_core::view::drawn_as(&shown, filter, &Default::default(), before);
        assert_eq!(now, want, "{filter:?} moved the reader off message {before}");
        assert!(!h.state().follows(s.id), "{filter:?} jumped to the bottom");
    }
}

#[test]
fn the_text_only_view_shows_a_hidden_run_line_that_expands() {
    let (_rig, s, mut h) = opened([1280.0, 800.0], 3);
    h.state_mut().set_chat_filter(s.id, ChatFilter::TextOnly);
    run_settled(&mut h, 8);
    assert!(h.query_all_by_label_contains("tool calls hidden").next().is_some());
    assert!(h.query_by_label_contains("cargo test").is_none());
    h.query_all_by_label_contains("tool calls hidden").last().unwrap().click();
    run_settled(&mut h, 8);
    assert!(h.query_all_by_label_contains("hide 2 tool calls").next().is_some());
}

#[test]
fn chat_search_steps_through_matches_and_reveals_a_hidden_one() {
    let (_rig, s, mut h) = opened([1280.0, 800.0], 6);
    h.state_mut().set_chat_filter(s.id, ChatFilter::TextOnly);
    h.state_mut().open_chat_search(s.id);
    h.run_steps(4);
    h.state_mut().search_for(s.id, "turn 3");
    run_settled(&mut h, 8);
    assert_eq!(h.state().search_state(s.id), Some((0, 2)));
    h.state_mut().step_search(s.id, true);
    run_settled(&mut h, 4);
    assert_eq!(h.state().search_state(s.id).unwrap().0, 1);
    h.state_mut().step_search(s.id, true);
    run_settled(&mut h, 4);
    assert_eq!(h.state().search_state(s.id).unwrap().0, 0, "stepping wraps");
    h.state_mut().search_for(s.id, "search_files");
    run_settled(&mut h, 10);
    assert_eq!(h.state().search_state(s.id).unwrap().1, 6);
    assert!(
        h.query_all_by_label_contains("hide 2 tool calls").next().is_some(),
        "the run holding the match is opened"
    );
}

#[test]
fn the_find_and_view_keys_sit_beside_the_title_at_phone_and_desktop_width() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 800.0]] {
        let (_rig, s, mut h) = opened(size, 2);
        h.state_mut().open_chat_search(s.id);
        h.run_steps(8);
        until(&mut h, "the node", |h| h.query_by_label_contains("chat view").is_some());
        let view = h.get_by_label_contains("chat view").rect();
        let find = h.get_by_label("search chat").rect();
        let input = h.get_by_label("chat search").rect();
        for (name, r) in [("view", view), ("find", find), ("input", input)] {
            assert!(r.min.x >= 0.0 && r.max.x <= size[0], "{name} on screen at {size:?}: {r:?}");
        }
        assert!(!view.intersects(find), "view and find overlap at {size:?}: {view:?} {find:?}");
        assert!(!input.intersects(view) && !input.intersects(find), "search box overlaps at {size:?}");
        shot(&mut h, &format!("chat-find-{}", size[0] as u32));
    }
}

#[test]
fn searching_all_chats_lists_the_session_and_opens_it() {
    let rig = rig();
    let a = long_chat(&rig, 2);
    let b = long_chat(&rig, 1);
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(b.id, b.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(b.id) >= 5);
    h.state_mut().open_chat_search(b.id);
    h.state_mut().search_all(b.id, "turn 1");
    until(&mut h, "the results", |h| h.state().search_hits().is_some_and(|f| f.query == "turn 1"));
    let hits = h.state().search_hits().unwrap().clone();
    assert!(hits.hits.iter().any(|x| x.session_id == a.id), "found in the other chat: {hits:?}");
    assert!(hits.hits.iter().all(|x| x.snippet.to_lowercase().contains("turn 1")));
}
