use egui_kittest::kittest::Queryable;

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
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 20);
        h.run_steps(6);
        let before = chat_top(&h, s.id);
        shot(&mut h, &format!("link-normal-{}", size[0] as u32));
        h.state_mut().inject_reply(agentbench::client::Reply::Offline("timed out".into()));
        run_settled(&mut h, 4);
        assert_ne!(h.state().link(), agentbench::app::Link::Connected);
        assert!(!h.state().link_needs_row(), "{size:?}: one failure took a row");
        assert_eq!(chat_top(&h, s.id), before, "{size:?}: one failure moved the chat");
        shot(&mut h, &format!("link-blip-{}", size[0] as u32));
        h.state_mut().drop_connection();
        until(&mut h, "connected again", |h| h.state().link() == agentbench::app::Link::Connected);
        h.run_steps(4);
        assert_eq!(chat_top(&h, s.id), before, "{size:?}: the chat did not return");
    }
}

#[test]
fn the_row_appears_when_the_first_retry_has_failed_too() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().inject_reply(agentbench::client::Reply::Offline("a".into()));
    assert!(!h.state().link_needs_row());
    h.state_mut().inject_reply(agentbench::client::Reply::Offline("b".into()));
    assert!(h.state().link_needs_row());
}

struct Capture(std::sync::Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        self.0.lock().unwrap().push(r.args().to_string());
    }
    fn flush(&self) {}
}

#[test]
fn a_failed_request_is_logged_with_its_method_path_and_kind() {
    static CAPTURE: Capture = Capture(std::sync::Mutex::new(Vec::new()));
    log::set_logger(&CAPTURE).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(format!("127.0.0.1:{port}"), TOKEN),
        move || {
            let _ = tx.send(());
        },
    );
    let sid = agentbench_core::SessionId::default();
    c.messages(sid, 0, 10);
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a reply");
    let lines = CAPTURE.0.lock().unwrap().clone();
    let line = lines.iter().find(|l| l.contains("request failed")).expect("a failure line");
    assert!(line.contains(&format!("GET /api/sessions/{sid}/messages")), "{line}");
    assert!(line.contains("[connect]"), "{line}");
    assert!(!line.contains(TOKEN), "{line}");
}

#[test]
fn the_content_stays_put_when_the_chip_row_opens() {
    for size in [[390.0, 844.0], [1280.0, 720.0]] {
        let rig = rig();
        let s = long_chat(&rig, 12);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
        h.run_steps(8);
        until_label(&mut h, "Turn 11");
        let before = h.get_by_label("Turn 11").rect().top();
        h.event(egui::Event::PointerMoved(egui::pos2(size[0] * 0.5, size[1] * 0.4)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, 40.0),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        h.run_steps(8);
        until_label(&mut h, "Turn 11");
        let after = h.get_by_label("Turn 11").rect().top();
        println!("{size:?} Turn 11 top {before} -> {after}");
        assert_eq!(after - before, 40.0, "{size:?}: the row jumped, not just scrolled");
    }
}

#[test]
fn a_run_of_failures_shows_the_banner_row() {
    let rig = rig();
    let s = long_chat(&rig, 4);
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 20);
    for _ in 0..2 {
        h.state_mut().inject_reply(agentbench::client::Reply::Offline("down".into()));
    }
    run_settled(&mut h, 4);
    assert!(h.state().link_needs_row());
    h.get_by_label_contains("reconnecting");
    shot(&mut h, "link-reconnecting-390");
    for _ in 0..4 {
        h.state_mut().inject_reply(agentbench::client::Reply::Offline("down".into()));
    }
    run_settled(&mut h, 4);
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
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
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
        until_label(&mut h, "Autoscroll paused");
        let chip = h.get_by_label("Autoscroll paused").rect().union(h.get_by_label("latest").rect()).expand2(egui::vec2(8.0, 6.0));
        shot(&mut h, &format!("autoscroll-chip-{}", size[0] as u32));
        let bottom = h.state().transcript_view_bottom(s.id);
        assert!(chip.top() >= bottom, "{size:?}: the chip {chip:?} reaches into the transcript that ends at {bottom}");
    }
}

#[test]
fn a_silent_server_shows_waiting_not_reconnecting_at_every_width() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 720.0]] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in listener.incoming().flatten() {
                held.push(s);
            }
        });
        let mut h = harness_at(url, size);
        h.state_mut().set_watch_wait(1);
        let started = std::time::Instant::now();
        while h.state().link() != agentbench::app::Link::Waiting {
            assert!(started.elapsed() < agent_core::testing::LOADED_CEILING, "{size:?}: never waiting, {:?}", h.state().link());
            h.run_steps(2);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        h.run_steps(4);
        until(&mut h, "the node", |h| h.query_by_label_contains("waiting for the server").is_some());
        h.get_by_label_contains("waiting for the server");
        assert!(h.state().link_needs_row() || size[0] > 600.0, "{size:?}: no row for the state");
        assert_eq!(h.state().failure_count(), 0, "{size:?}: waiting counted as a failure");
        shot(&mut h, &format!("link-waiting-{}", size[0] as u32));
    }
}
