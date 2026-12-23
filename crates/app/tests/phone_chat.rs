use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

mod common;
use common::*;

fn open_from_drawer(h: &mut Harness<'_, App>) -> agentbench_core::SessionId {
    until(h, "the overview", |h| h.state().overview().is_some_and(|o| o.projects.len() >= 24));
    h.state_mut().open_supervisor();
    let sid = until_supervisor(h);
    h.state_mut().open_supervisor_chat(sid);
    h.run_steps(6);
    sid
}

fn until_supervisor(h: &mut Harness<'_, App>) -> agentbench_core::SessionId {
    until(h, "the supervisor", |h| h.state().supervisor_chat().is_some());
    h.state().supervisor_chat().unwrap()
}

#[test]
fn the_phone_status_line_expands_to_the_panels() {
    let rig = rig();
    crowd_the_supervisor(&rig);
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    open_from_drawer(&mut h);
    assert!(h.query_by_label("autopilot toggle").is_none());
    h.get_by_label("status").click();
    run_settled(&mut h, 5);
    assert!(h.query_by_label("autopilot toggle").is_some(), "the autopilot keys are one tap away");
}

#[test]
fn the_status_line_shows_what_was_kept_out_of_context_and_fits_at_desktop_and_phone_width() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig();
        let session =
            rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
        rig.store
            .add_usage(
                session.id,
                &agentbench_core::Usage {
                    input_tokens: 2_000,
                    context: 84_000,
                    window: 128_000,
                    model: "qwen3-coder".into(),
                    turns: 1,
                    ctx_kept_bytes: 400_000,
                    ctx_saved_bytes: 300_000,
                    ctx_searched_bytes: 20_000,
                    ctx_resumed_bytes: 3_000,
                    ..Default::default()
                },
            )
            .unwrap();
        let stored = rig.store.session(session.id).unwrap().usage;
        assert_eq!(stored.ctx_saved_bytes, 300_000);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
        h.run_steps(4);
        println!("APP USAGE {:?}", h.state().overview().unwrap().sessions.iter().find(|s| s.id == session.id).map(|s| (s.usage.ctx_saved_bytes, s.usage.context)));
        shot(&mut h, &format!("status-kept-out-{}", size[0] as u32));
        let send = h.get_by_label("send").rect();
        assert!(send.min.x >= 0.0 && send.max.x <= size[0] && send.max.y <= size[1], "{send:?}");
        if size[0] < 600.0 {
            h.get_by_label("full status").click();
            run_settled(&mut h, 4);
            shot(&mut h, "status-kept-out-popup-390");
            h.get_by_label_contains("kept out of context: 400000 bytes stored, 300000 saved");
        }
    }
}

#[test]
fn the_phone_composer_row_fits_and_keeps_every_key() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let session = give_usage(&rig);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
        run_settled(&mut h, 4);
        shot(&mut h, &format!("phone-composer-{}", size[0] as u32));
        h.get_by_label("full status").click();
        run_settled(&mut h, 4);
        shot(&mut h, &format!("phone-composer-popup-{}", size[0] as u32));
        h.get_by_label_contains("model");
        let send = h.get_by_label("send").rect();
        assert!(send.min.x >= 0.0 && send.max.x <= size[0], "send is on screen: {send:?}");
        assert!(
            send.max.y <= size[1] && send.width() >= 44.0 && send.height() >= 30.0,
            "send is tappable: {send:?}"
        );
        for key in ["speak", "attach"] {
            if let Some(n) = h.query_by_label(key) {
                let r = n.rect();
                assert!(
                    r.min.x >= 0.0 && r.max.x <= size[0] && r.max.y <= size[1],
                    "{key} on screen: {r:?}"
                );
                assert!(r.max.x <= send.min.x + 0.5, "{key} sits beside send: {r:?}");
            }
        }
    }
}

#[test]
fn the_phone_layout_survives_412x900_pixels_at_any_scale_and_huge_top_insets() {
    for ppp in [1.0, 0.5] {
        for top in [0.0, 28.0, 120.0, 127.0, 128.0, 300.0] {
            let rig = rig();
            let cfg = Cfg { size: [412.0, 900.0], ppp, insets: [0.0, top, 0.0, 20.0], ..Cfg::default() };
            let mut h = harness_cfg(vec![("url".into(), rig.url.clone())], cfg);
            until(&mut h, "the overview", |h| h.state().overview().is_some());
            h.run_steps(4);
        }
    }
}

#[test]
fn the_desktop_supervisor_chat_keeps_its_look() {
    let rig = rig();
    crowd_the_supervisor(&rig);
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    let sid = open_from_drawer(&mut h);
    shot(&mut h, "desktop-chat-1280");
    let view = h.state().transcript_view_height(sid);
    assert!(view >= 400.0, "transcript is {view}px of 800px");
}

#[test]
fn the_phone_transcript_gets_most_of_the_screen() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        crowd_the_supervisor(&rig);
        let mut h = harness_at(rig.url.clone(), size);
        let sid = open_from_drawer(&mut h);
        shot(&mut h, &format!("phone-chat-{}", size[0] as u32));
        let view = h.state().transcript_view_height(sid);
        println!("PHONE {size:?} transcript {view:.0} of {:.0}", size[1]);
        assert!(view >= size[1] * 0.5, "transcript is {view}px of {}px", size[1]);
    }
}
