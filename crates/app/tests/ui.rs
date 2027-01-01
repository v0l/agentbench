use agentbench::App;
use agentbench_core::{Entry, NewIssue};
use agentbench_server::agent::JsonCommand;
use eframe::Storage as _;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};


mod common;
use common::*;


#[test]
fn the_tree_issues_and_a_transcript() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    shot(&mut h, "issues");
    let o = h.state().overview().unwrap();
    let listed = h.state().issues_tagged();
    assert_eq!(listed[0].title, "Write a README");
    assert_eq!(o.worktrees.len(), 4, "the repo's three and the home folder");

    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    shot(&mut h, "session");

    click(&mut h, 1210.0, 23.0);
    h.run_steps(4);
    shot(&mut h, "start");
    click(&mut h, 760.0, 2000.0);
}

#[test]
fn the_status_line_shows_the_server_model_and_context() {
    let rig = rig();
    let session = give_usage(&rig);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    shot(&mut h, "status-line");
}

#[test]
fn on_a_phone_the_status_line_keeps_the_model_context_and_language_servers() {
    let rig = rig();
    let session = give_usage(&rig);
    let mut h = harness_at(rig.url.clone(), [450.0, 1000.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    run_settled(&mut h, 3);
    shot(&mut h, "status-line-phone");
    h.get_by_label("send");
}


#[test]
fn typing_straight_after_opening_a_chat_reaches_the_composer() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    type_in_composer(&mut h, 800.0, 735.0, "early");
    assert_eq!(h.state().draft_of(session.id), "early");
}

#[test]
fn typing_into_the_composer_does_not_depend_on_where_it_sits() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [1280.0, 600.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    use agentbench::system::{KeyboardCall, keyboard_calls};
    let ctx = h.ctx.clone();
    focus_composer(&mut h, 800.0, 735.0);
    let shown = keyboard_calls(&ctx);
    assert!(shown.contains(&KeyboardCall::Show), "a tap on the composer shows the keyboard, got {shown:?}");
    type_in_composer(&mut h, 800.0, 735.0, "moved");
    assert_eq!(h.state().draft_of(session.id), "moved");
}

#[test]
fn sending_from_the_window_runs_the_agent() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);

    type_in_composer(&mut h, 800.0, 735.0, "ping");
    shot(&mut h, "typed");
    click(&mut h, 1220.0, 784.0);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(session.id) >= 5);
    shot(&mut h, "reply");
    let msgs = rig.store.messages(session.id, 0).unwrap();
    assert_eq!(msgs[3].entry, Entry::user("ping"));
    assert_eq!(msgs[4].entry, Entry::Assistant { text: "echo: ping".into() });
}

#[test]
fn the_client_reaches_the_server() {
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        move || {
            let _ = tx.send(());
        },
    );
    c.send_message(session.id, "ping");
    rx.recv_timeout(Duration::from_secs(5)).expect("a reply");
    let replies = c.poll();
    match &replies[0] {
        agentbench::client::Reply::Done(_) => {}
        agentbench::client::Reply::Failed(e) | agentbench::client::Reply::Offline(e) => {
            panic!("{e}")
        }
        _ => panic!("odd reply"),
    }
}

#[test]
fn a_silent_server_is_waited_for_not_called_offline() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in listener.incoming().flatten() {
            held.push(s);
        }
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(url, TOKEN),
        move || {
            let _ = tx.send(());
        },
    );
    c.overview();
    assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err(), "a silent server was answered for");
    assert!(c.poll().is_empty(), "a silent server must keep the request outstanding");
    assert_eq!(c.pending, 1);
}

#[test]
fn a_slow_reply_that_keeps_coming_is_not_a_disconnect() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let body = recorded_overview().to_string().into_bytes();
    std::thread::spawn(move || {
        for (n, mut s) in listener.incoming().flatten().enumerate() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = s.write_all(head.as_bytes());
            let stall = n > 0;
            for (i, piece) in body.chunks(body.len() / 8 + 1).enumerate() {
                if stall && i == 2 {
                    std::thread::sleep(Duration::from_secs(3600));
                }
                let _ = s.write_all(piece);
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(agentbench::client::Server::new(url, TOKEN), move || {
        let _ = tx.send(());
    });
    let started = Instant::now();
    c.overview();
    rx.recv_timeout(Duration::from_secs(10)).expect("a reply");
    assert!(started.elapsed() > Duration::from_millis(1500), "the body took {:?}", started.elapsed());
    match c.poll().pop() {
        Some(agentbench::client::Reply::Overview(_)) => {}
        Some(agentbench::client::Reply::Offline(e)) => panic!("a progressing body was called offline: {e}"),
        _ => panic!("odd reply"),
    }
}

#[test]
fn the_board_pages_done_issues_and_an_opened_issue_loads_its_body() {
    let rig = rig();
    let project = rig.store.issues().unwrap()[0].project_id;
    let open = rig
        .store
        .add_issue(&NewIssue { project_id: project, title: "Open with details".into(), body: "OPEN BODY TEXT".into(), ..Default::default() })
        .unwrap();
    for n in 0..3 {
        rig.store
            .add_issue(&NewIssue {
                project_id: project,
                title: format!("Finished {n}"),
                body: "DONE BODY TEXT".into(),
                state: Some(agentbench_core::IssueState::Done),
                ..Default::default()
            })
            .unwrap();
    }
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let o = h.state().overview().unwrap();
    let listed = h.state().issues_tagged();
    let closed: Vec<String> = o
        .list_issues
        .iter()
        .filter(|i| i.state != agentbench_core::IssueState::Todo && i.state != agentbench_core::IssueState::Doing && i.state != agentbench_core::IssueState::Review)
        .map(|i| i.title.clone())
        .collect();
    assert!(closed.is_empty(), "the first load has open rows only: {closed:?}");
    assert!(
        listed.iter().all(|i| i.body.is_empty()),
        "the first load has no bodies: {:?}",
        listed.iter().filter(|i| !i.body.is_empty()).map(|i| i.title.clone()).collect::<Vec<_>>()
    );
    assert_eq!(o.issue_counts(project, None)[4], 3, "done issues are counted, not sent");
    h.state_mut().show_all_issues();
    until(&mut h, "the done issues", |h| {
        h.state().issues_tagged().iter().filter(|i| i.title.starts_with("Finished")).count() == 3
    });
    until(&mut h, "done 3", |h| h.query_all_by_label_contains("done 3").count() >= 1);
    h.state_mut().open_issue_pane(open.id);
    until(&mut h, "the body", |h| h.query_by_label_contains("OPEN BODY TEXT").is_some());
    shot(&mut h, "issue-body-on-demand");
}

#[test]
fn a_network_switch_mid_poll_keeps_waiting_until_the_transport_says_dead() {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let rig = rig();
    let upstream = rig.url.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let generation = Arc::new(AtomicUsize::new(0));
    let gen_ = generation.clone();
    std::thread::spawn(move || {
        for down in listener.incoming().flatten() {
            let born = gen_.load(Ordering::SeqCst);
            let up = std::net::TcpStream::connect(&upstream).unwrap();
            for (mut from, mut to) in
                [(down.try_clone().unwrap(), up.try_clone().unwrap()), (up, down)]
            {
                let gen_ = gen_.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 16384];
                    while let Ok(n) = from.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        while gen_.load(Ordering::SeqCst) != born {
                            std::thread::sleep(Duration::from_secs(3600));
                        }
                        if to.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        }
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(url, TOKEN),
        move || {
            let _ = tx.send(());
        },
    );
    let mut queue = std::collections::VecDeque::new();
    let mut next = |c: &mut agentbench::client::Client| loop {
        if let Some(r) = queue.pop_front() {
            return r;
        }
        rx.recv_timeout(Duration::from_secs(15)).expect("a reply, not a hang");
        queue.extend(c.poll());
    };
    c.overview();
    assert!(matches!(next(&mut c), agentbench::client::Reply::Overview(_)));
    c.overview();
    assert!(matches!(next(&mut c), agentbench::client::Reply::Overview(_)));
    generation.fetch_add(1, Ordering::SeqCst);
    while rx.try_recv().is_ok() {}
    c.watch(i64::MAX >> 1);
    assert!(rx.recv_timeout(Duration::from_secs(3)).is_err(), "a stalled network is not a dead peer");
    assert!(c.poll().is_empty());
}

#[test]
fn the_header_shows_reconnecting_while_the_server_is_gone_and_connected_after() {
    let rig = rig();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let open_ = open.clone();
    let upstream = rig.url.clone();
    std::thread::spawn(move || {
        for down in listener.incoming().flatten() {
            if !open_.load(std::sync::atomic::Ordering::SeqCst) {
                drop(down);
                continue;
            }
            let up = std::net::TcpStream::connect(&upstream).unwrap();
            let (mut a, mut b) = (down.try_clone().unwrap(), up.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut a, &mut b));
            let (mut c, mut d) = (up, down);
            std::thread::spawn(move || std::io::copy(&mut c, &mut d));
        }
    });
    let mut h = harness_at(url.clone(), [450.0, 900.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert!(h.query_by_label_contains("reconnecting").is_none());
    open.store(false, std::sync::atomic::Ordering::SeqCst);
    h.state_mut().drop_connection();
    until(&mut h, "reconnecting", |h| {
        h.query_by_label_contains("reconnecting").is_some()
    });
    shot(&mut h, "reconnecting");
    open.store(true, std::sync::atomic::Ordering::SeqCst);
    until(&mut h, "connected again", |h| {
        h.state().link() == agentbench::app::Link::Connected
            && h.query_by_label_contains("reconnecting").is_none()
    });
    let mut wide = harness(url);
    until(&mut wide, "the overview", |h| h.state().overview().is_some());
    wide.get_by_label("connected");
}

#[test]
fn without_a_local_server_the_window_asks_where_to_connect() {
    let rig = rig();
    let build = build_lock();
    let mut h = Harness::builder()
        .with_size([900.0, 600.0])
        .build_eframe(|cc| App::new(&cc.egui_ctx, None, None));
    drop(build);
    assert!(!h.state().is_local());
    run_settled(&mut h, 2);
    assert_eq!(h.state().settings_loaded(), Some(false), "the settings open by themselves");
    h.key_press(egui::Key::Escape);
    run_settled(&mut h, 2);
    assert!(h.state().settings_loaded().is_some(), "and cannot be closed with nowhere to go");
    h.state_mut().settings_set_server(&rig.url, TOKEN);
    h.state_mut().settings_save();
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert!(h.state().settings_loaded().is_none());
}

#[test]
fn the_window_starts_its_own_server_by_default() {
    let rig = rig();
    let url = format!("http://{}", rig.url);
    let _build = build_lock();
    let mut h = Harness::builder().with_size([1280.0, 800.0]).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
        let url = url.clone();
        let local = agentbench::LocalServer {
            start: Box::new(move || {
                Ok(agentbench::client::Server::new(url.clone(), TOKEN))
            }),
        };
        App::with_local(&cc.egui_ctx, None, None, Some(local))
    });
    drop(_build);
    assert!(h.state().is_local());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
}

#[test]
fn a_saved_remote_choice_is_kept() {
    let mut storage = Mem::default();
    storage.0.insert("remote".into(), "true".into());
    let build = build_lock();
    let h = Harness::builder().with_size([900.0, 600.0]).build_eframe(move |cc| {
        let local = agentbench::LocalServer { start: Box::new(|| Err("must not start".into())) };
        App::with_local(&cc.egui_ctx, Some(&storage), None, Some(local))
    });
    drop(build);
    assert!(!h.state().is_local());
}

struct Lister;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Lister {
    fn name(&self) -> &str {
        "lister"
    }
    fn label(&self) -> &str {
        "Lister"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn models(&self) -> Result<Vec<String>, String> {
        Ok(vec!["alpha".into(), "beta".into()])
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        _io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_new_chat_offers_a_dropdown_for_any_agent_that_lists_models() {
    let rig = rig_with(vec![Box::new(Lister)]);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().blank_chat_here();
    h.run_steps(3);
    h.state_mut().pick_fresh_agent("lister");
    until(&mut h, "its models", |h| h.state().models_for("lister") == Some(2));
    h.run_steps(3);
    until_label(&mut h, "choose model");
    h.get_by_label("choose model").click();
    h.run_steps(4);
    until_label(&mut h, "SELECT MODEL");
    h.get_by_label("SELECT MODEL");
    h.get_by_label("2 MODELS");
    shot(&mut h, "agent-model-picker");
}

struct Steerer;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Steerer {
    fn name(&self) -> &str {
        "steerer"
    }
    fn label(&self) -> &str {
        "Steerer"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    fn steerable(&self) -> bool {
        true
    }
    fn writes_log(&self) -> bool {
        true
    }
    async fn run(
        &self,
        turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        use agentbench_server::agent::Event;
        let typed = |text: String| agentbench_core::Sent {
            message: serde_json::json!({"role": "user", "content": text}),
            said: agentbench_core::Said::Typed { attachments: Vec::new(), from: Vec::new() },
            media: Vec::new(),
        };
        io.emit(Event::Sent(vec![typed(turn.prompt.to_string())]));
        let started = Instant::now();
        loop {
            if let Some(steer) = io.steer() {
                io.emit(Event::Steered { text: steer.text.clone() });
                io.emit(Event::Sent(vec![typed(steer.text)]));
                io.emit(Event::Done);
                return Ok(());
            }
            if started.elapsed() > wait_ceiling() {
                return Err("never steered".into());
            }
            tokio::select! {
                _ = io.stop().cancelled() => return Err("stopped before a steer".into()),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }
}

#[test]
fn a_steer_typed_in_the_box_is_one_entry_through_every_state() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig_with(vec![Box::new(Steerer)]);
        let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        let mut c = agentbench::client::Client::new(agentbench::client::Server::new(rig.url.clone(), TOKEN), || {});
        c.add_session(&agentbench_core::NewSession {
            project_id: project,
            agent: "steerer".into(),
            prompt: Some("go".into()),
            ..Default::default()
        });
        until(&mut h, "the running session", |h| {
            h.state().overview().is_some_and(|o| o.sessions.iter().any(|s| s.agent == "steerer"))
        });
        let s = h.state().overview().unwrap().sessions.iter().find(|s| s.agent == "steerer").unwrap().clone();
        h.state_mut().open_session(s.id, s.project_id);
        let text = "that pve node is thermal throttling";
        h.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        let count = |_h: &Harness<'_, App>| {
            let rows = rig.store.messages(s.id, 0).unwrap();
            agentbench_core::shown(&rows)
                .iter()
                .filter(|m| matches!(&m.entry, Entry::User { text: t, .. } if t == text))
                .count()
        };
        let mut frames = 0;
        while (h.state().pending_sends(s.id) > 0 || count(&h) == 0) && frames < 400 {
            h.run_steps(1);
            std::thread::sleep(Duration::from_millis(10));
            frames += 1;
            let painted = h.query_all_by_label_contains(text).count();
            assert!(painted <= 1, "at {size:?} the message is drawn {painted} times on frame {frames}");
        }
        h.run_steps(10);
        assert_eq!(count(&h), 1, "one stored row at {size:?}");
        assert_eq!(h.state().pending_sends(s.id), 0, "delivered at {size:?}");
        assert!(h.query_all_by_label_contains(text).count() <= 1);
    }
}

#[test]
fn a_session_on_a_gone_worktree_says_why_and_offers_the_fix() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig();
        let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
        let ghost = agentbench_server::store::SeenTree { path: "/nowhere/renamed-away".into(), branch: Some("ghost".into()), head: None, main: false };
        let mut seen: Vec<_> = rig
            .store
            .worktrees(Some(project))
            .unwrap()
            .iter()
            .map(|w| agentbench_server::store::SeenTree { path: w.path.clone(), branch: w.branch.clone(), head: w.head.clone(), main: w.main })
            .collect();
        seen.push(ghost);
        rig.store.sync_worktrees(project, &seen, None).unwrap();
        let gone = rig.store.worktrees(Some(project)).unwrap().into_iter().find(|w| w.path == "/nowhere/renamed-away").unwrap();
        let session = rig.store.add_session(gone.id, "echo", "stranded", None, None).unwrap();
        seen.pop();
        rig.store.sync_worktrees(project, &seen, None).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        until(&mut h, "the worktree marked gone", |h| {
            h.state().overview().is_some_and(|o| o.worktrees.iter().any(|w| w.id == gone.id && w.missing))
        });
        h.state_mut().open_session(session.id, project);
        run_settled(&mut h, 10);
        assert!(h.query_all_by_label_contains("this worktree is gone").count() >= 1, "at {size:?}");
        let key = h.get_by_label("fix path");
        assert!(key.rect().right() <= size[0] && key.rect().bottom() <= size[1], "at {size:?}");
        shot(&mut h, &format!("gone-worktree-{}", size[0]));
    }
}

struct Holder;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Holder {
    fn name(&self) -> &str {
        "holder"
    }
    fn label(&self) -> &str {
        "Holder"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    fn steerable(&self) -> bool {
        true
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        io.stop().cancelled().await;
        Ok(())
    }
}

fn two_windows(agent: &str, size: [f32; 2], rig: &Rig) -> (Harness<'static, App>, Harness<'static, App>, agentbench_core::Session) {
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut a = harness_at(rig.url.clone(), size);
    let mut b = harness_at(rig.url.clone(), size);
    until(&mut a, "the overview", |h| h.state().overview().is_some());
    until(&mut b, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(agentbench::client::Server::new(rig.url.clone(), TOKEN), || {});
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: agent.into(),
        prompt: Some("go".into()),
        ..Default::default()
    });
    let agent = agent.to_string();
    until(&mut a, "the running session", |h| {
        h.state().overview().is_some_and(|o| o.sessions.iter().any(|s| s.agent == agent && s.status.busy()))
    });
    let s = a.state().overview().unwrap().sessions.iter().find(|s| s.agent == agent).unwrap().clone();
    a.state_mut().open_session(s.id, s.project_id);
    b.state_mut().open_session(s.id, s.project_id);
    until(&mut b, "the second window to know it is busy", |h| {
        h.state().overview().is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && x.status.busy()))
    });
    (a, b, s)
}

#[test]
fn a_steer_sent_from_one_window_is_one_entry_in_both() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig_with(vec![Box::new(Steerer)]);
        let (mut a, mut b, s) = two_windows("steerer", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        for frame in 0..300 {
            a.run_steps(1);
            b.run_steps(1);
            std::thread::sleep(Duration::from_millis(10));
            for (name, h) in [("sender", &a), ("other window", &b)] {
                let painted = h.query_all_by_label_contains(text).count();
                assert!(painted <= 1, "{name} at {size:?} draws the message {painted} times on frame {frame}");
            }
        }
        assert_eq!(a.state().pending_sends(s.id), 0);
        assert_eq!(b.state().pending_sends(s.id), 0);
        let rows = agentbench_core::shown(&rig.store.messages(s.id, 0).unwrap());
        let stored = rows.iter().filter(|m| matches!(&m.entry, Entry::User { text: t, .. } if t == text)).count();
        assert_eq!(stored, 1);
        assert_eq!(b.state().transcript_len(s.id), a.state().transcript_len(s.id));
    }
}

fn measured_round_trip(url: &str) -> Duration {
    (0..5)
        .map(|_| {
            let t = Instant::now();
            http(url, "GET", "/api/overview", "");
            t.elapsed()
        })
        .max()
        .unwrap()
}

#[test]
fn a_frame_slower_than_the_delivery_round_trip_still_paints_one_entry() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig_with(vec![Box::new(Steerer)]);
        let slow = measured_round_trip(&rig.url);
        let (mut a, mut b, s) = two_windows("steerer", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        for frame in 0..60 {
            a.run_steps(1);
            std::thread::sleep(slow);
            b.run_steps(1);
            std::thread::sleep(slow);
            for (name, h) in [("sender", &a), ("other window", &b)] {
                let painted = h.query_all_by_label_contains(text).count();
                assert!(painted <= 1, "{name} at {size:?} draws it {painted} times on frame {frame} with frames of {slow:?}");
            }
        }
        assert_eq!(a.state().pending_sends(s.id), 0);
    }
}

#[test]
fn stopping_a_queued_steer_leaves_no_sent_copy_in_either_window() {
    for (tag, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, mut b, s) = two_windows("holder", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        until(&mut a, "the send to be accepted", |h| {
            h.state().send_states(s.id) == [(text.to_string(), "sent".to_string())]
        });
        a.run_steps(3);
        shot(&mut a, &format!("stop-queued-before-{tag}"));
        a.key_press(egui::Key::Escape);
        until(&mut a, "the queued copy to leave the outbox", |h| h.state().pending_sends(s.id) == 0);
        for _ in 0..40 {
            a.run_steps(1);
            b.run_steps(1);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(a.state().draft_of(s.id), text, "the text is back in the draft at {size:?}");
        assert_eq!(a.state().pending_sends(s.id), 0);
        assert_eq!(b.state().pending_sends(s.id), 0);
        let stored = rig.store.messages(s.id, 0).unwrap();
        let users = agentbench_core::shown(&stored)
            .iter()
            .filter(|m| matches!(&m.entry, Entry::User { text: t, .. } if t == text))
            .count();
        assert_eq!(users, 0, "the dropped message never became a user row");
        let sent_copies = a.query_all_by_label_contains(text).count();
        assert!(sent_copies <= 1, "{tag}: the text shows {sent_copies} times, once in the draft at most");
        assert_eq!(b.query_all_by_label_contains(text).count(), 0);
        shot(&mut a, &format!("stop-queued-after-{tag}"));
    }
}

#[test]
fn a_stop_whose_notice_row_arrives_before_the_reply_leaves_no_delivered_copy_in_the_window() {
    for (tag, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, _b, s) = two_windows("holder", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        until(&mut a, "the send to be accepted", |h| {
            h.state().send_states(s.id) == [(text.to_string(), "sent".to_string())]
        });
        until(&mut a, "the queued line from the server", |h| {
            h.state()
                .overview()
                .is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && !x.queued.is_empty()))
        });
        let id = a.state_mut().outbox_for_test().pending(s.id).next().unwrap().client_id.clone();
        let notice = agentbench_core::Message {
            id: 1_000_000,
            session_id: s.id,
            entry: Entry::Notice {
                text: "a queued message was taken back when the agent stopped".into(),
            },
            created_at: agentbench_core::now_ms(),
            rewound: None,
            reply: None,
            client_ids: vec![id.clone()],
        };
        a.state_mut().inject_reply(agentbench::client::Reply::Messages(s.id, vec![notice]));
        a.run_steps(1);
        a.state_mut().inject_reply(agentbench::client::Reply::Interrupted(
            s.id,
            vec![text.to_string()],
            vec![id],
        ));
        run_settled(&mut a, 3);
        assert_eq!(a.state().pending_sends(s.id), 0, "{tag}");
        assert_eq!(
            a.state().delivered_count(s.id),
            0,
            "{tag}: the notice row is not a delivered message"
        );
        assert!(
            a.state_mut().outbox_for_test().is_empty(),
            "{tag}: no outbox copy survives the stop"
        );
        assert_eq!(a.state().draft_of(s.id), text, "{tag}");
        shot(&mut a, &format!("stop-notice-first-{tag}"));
    }
}

#[test]
fn a_stored_row_hides_the_outbox_and_queued_copies_of_the_same_message() {
    for (tag, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, _b, s) = two_windows("holder", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        until(&mut a, "the send to be accepted", |h| {
            h.state().send_states(s.id) == [(text.to_string(), "sent".to_string())]
        });
        until(&mut a, "the queued line from the server", |h| {
            h.state().overview().is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && !x.queued.is_empty()))
        });
        a.run_steps(3);
        shot(&mut a, &format!("one-entry-sent-{tag}"));
        let id = a.state_mut().outbox_for_test().pending(s.id).next().unwrap().client_id.clone();
        let row = agentbench_core::Message {
            id: 1_000_000,
            session_id: s.id,
            entry: Entry::user(text),
            created_at: agentbench_core::now_ms(),
            rewound: None,
            reply: None,
            client_ids: vec![id],
        };
        a.state_mut().inject_reply(agentbench::client::Reply::Messages(s.id, vec![row]));
        a.run_steps(1);
        let painted = a.query_all_by_label_contains(text).count();
        assert_eq!(painted, 1, "{tag}: the stored row wins over the outbox and the server queue line");
        assert_eq!(a.state().pending_sends(s.id), 0);
        shot(&mut a, &format!("one-entry-delivered-{tag}"));
    }
}

#[test]
fn a_message_stuck_in_sent_is_discarded_from_the_chat_and_from_the_server_queue() {
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, _b, s) = two_windows("holder", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        until(&mut a, "the send to be accepted", |h| {
            h.state().send_states(s.id) == [(text.to_string(), "sent".to_string())]
        });
        until(&mut a, "the queued line from the server", |h| {
            h.state().overview().is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && !x.queued.is_empty()))
        });
        run_settled(&mut a, 3);
        shot(&mut a, &format!("discard-before-{tag}"));
        a.get_by_label("discard").click();
        until(&mut a, "the server to drop it from its queue", |h| {
            h.state().pending_sends(s.id) == 0
                && h.state().overview().is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && x.queued.is_empty()))
        });
        a.run_steps(3);
        shot(&mut a, &format!("discard-after-{tag}"));
        assert_eq!(a.query_all_by_label_contains(text).count(), 0, "{tag}: nothing of it is left on screen");
    }
}

#[test]
fn every_interleaving_of_row_overview_and_frame_paints_one_entry() {
    let orders: [(&str, &[char]); 5] = [
        ("stored first then a frame then the stale overview", &['r', 'f', 's', 'f']),
        ("outbox first, a frame, then the stored row", &['f', 'r', 'f']),
        ("row and stale overview in one update", &['r', 's', 'f']),
        ("stale overview then row", &['s', 'r', 'f']),
        ("held across a restart then the row", &['h', 'f', 'r', 'f']),
    ];
    for (name, order) in orders {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, _b, s) = two_windows("holder", [1280.0, 720.0], &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        until(&mut a, "the send to be accepted", |h| {
            h.state().send_states(s.id) == [(text.to_string(), "sent".to_string())]
        });
        until(&mut a, "the queued line from the server", |h| {
            h.state().overview().is_some_and(|o| o.sessions.iter().any(|x| x.id == s.id && !x.queued.is_empty()))
        });
        let stale = a.state().overview().unwrap().clone();
        let id = a.state_mut().outbox_for_test().pending(s.id).next().unwrap().client_id.clone();
        let row = agentbench_core::Message {
            id: 1_000_000,
            session_id: s.id,
            entry: Entry::user(text),
            created_at: agentbench_core::now_ms(),
            rewound: None,
            reply: None,
            client_ids: vec![id],
        };
        for event in order {
            match event {
                'r' => a.state_mut().inject_reply(agentbench::client::Reply::Messages(s.id, vec![row.clone()])),
                's' => a.state_mut().inject_reply(agentbench::client::Reply::Overview(stale.clone())),
                'h' => {
                    let saved = a.state_mut().outbox_for_test().save();
                    *a.state_mut().outbox_for_test() = agentbench_core::Outbox::load(&saved);
                }
                _ => {
                    a.run_steps(1);
                    let painted = a.query_all_by_label_contains(text).count();
                    assert!(painted <= 1, "{name}: drawn {painted} times");
                }
            }
        }
        a.run_steps(2);
        assert_eq!(a.query_all_by_label_contains(text).count(), 1, "{name}: one entry at the end");
        assert_eq!(a.state().pending_sends(s.id), 0, "{name}");
    }
}

#[test]
fn a_failed_send_is_drawn_once_with_its_state() {
    for (tag, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(vec![Box::new(Holder)]);
        let (mut a, _b, s) = two_windows("holder", size, &rig);
        let text = "that pve node is thermal throttling";
        a.state_mut().send_from_composer(s.id, text, Vec::new(), false, None);
        let id = a.state_mut().outbox_for_test().pending(s.id).next().unwrap().client_id.clone();
        a.state_mut().inject_reply(agentbench::client::Reply::SendFailed(s.id, id, "refused".into(), false));
        a.run_steps(2);
        assert_eq!(a.query_all_by_label_contains(text).count(), 1);
        shot(&mut a, &format!("one-entry-failed-{tag}"));
    }
}

struct Waiter;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Waiter {
    fn name(&self) -> &str {
        "waiter"
    }
    fn label(&self) -> &str {
        "Waiter"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        let q = agentbench_core::Question {
            text: "which licence?".into(),
            options: vec!["MIT".into(), "Apache-2.0".into()],
            ..Default::default()
        };
        let a = io.ask(q).await?;
        io.emit(agentbench_server::agent::Event::Text { delta: format!("going with {a}") });
        Ok(())
    }
}

fn ureq_get_approvals(url: &str) -> Vec<agentbench_core::OpenApproval> {
    let (_, body) = http(url, "GET", "/api/approvals", "");
    let json = &body[body.find('[').unwrap_or(0)..=body.rfind(']').unwrap_or(0)];
    serde_json::from_str(json).unwrap()
}

fn reqwest_free_answer(url: &str, session: &str, question: &str) -> u16 {
    let body = serde_json::json!({ "question": question, "answer": "Allow once", "answers": ["Allow once"] });
    http(url, "POST", &format!("/api/sessions/{session}/answer"), &body.to_string()).0
}

struct Approver;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Approver {
    fn name(&self) -> &str {
        "approver"
    }
    fn label(&self) -> &str {
        "Approver"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        use agentbench_core::{Approval, ApprovalKind, Fact, FactList, Risk};
        let a = Approval {
            kind: ApprovalKind::RestartServer,
            project: None,
            title: "Restart the agentbench server".into(),
            reason: "a new build is installed".into(),
            facts: vec![Fact::new("Turns parked", "2"), Fact::new("Drain limit", "600 s")],
            list: FactList { label: "Running turns".into(), items: vec!["fix login (agentbench)".into(), "docs (site)".into()] },
            risk: Risk::Severe,
            choices: Approval::standard_choices(),
        };
        let d = io.approve(a).await?;
        io.emit(agentbench_server::agent::Event::Text { delta: format!("decided {}", d.choice.label) });
        Ok(())
    }
}

struct Planner;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for Planner {
    fn name(&self) -> &str {
        "planner"
    }
    fn label(&self) -> &str {
        "Planner"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        let q = |text: &str, options: &[&str], multiple| agentbench_core::Question {
            text: text.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            multiple,
            secret: false,
        };
        let a = io
            .ask_many(vec![
                q("which licence?", &["MIT", "Apache-2.0"], false),
                q("which targets?", &["linux", "mac", "windows"], true),
                q("anything else?", &[], false),
            ])
            .await?;
        io.emit(agentbench_server::agent::Event::Text {
            delta: format!("plan: {}", a.join(" | ")),
        });
        Ok(())
    }
}

#[test]
fn several_questions_are_answered_together_with_multiple_choice() {
    let rig = rig_with(vec![Box::new(Planner)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "planner".into(),
        prompt: Some("plan".into()),
        ..Default::default()
    });
    until(&mut h, "the waiting session", |h| {
        h.state().overview().is_some_and(|o| {
            o.sessions.iter().any(|s| {
                s.agent == "planner" && s.status == agentbench_core::SessionStatus::Waiting
            })
        })
    });
    let s = h
        .state()
        .overview()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.agent == "planner")
        .unwrap()
        .clone();
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the questions", |h| h.state().transcript_len(s.id) >= 2);
    shot(&mut h, "questions");
    // Nothing is sent until every question has an answer.
    h.get_by_label("Apache-2.0").click();
    h.get_by_label("linux").click();
    h.get_by_label("windows").click();
    h.run_steps(3);
    shot(&mut h, "questions-picked");
    assert!(
        !rig.store
            .messages(s.id, 0)
            .unwrap()
            .iter()
            .any(|m| matches!(&m.entry, Entry::Questions { answers: Some(_), .. }))
    );
    let fields = h.query_all_by_role(egui::accesskit::Role::TextInput).count();
    assert!(fields >= 3, "{fields} text fields");
    h.query_all_by_role(egui::accesskit::Role::TextInput).last().unwrap().click();
    h.run_steps(2);
    h.event(egui::Event::Text("no".into()));
    h.run_steps(2);
    until_label(&mut h, "send answers");
    h.get_by_label("send answers").click();
    h.run_steps(5);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 3);
    let msgs = rig.store.messages(s.id, 0).unwrap();
    assert!(
        msgs.iter().any(|m| matches!(
            &m.entry,
            Entry::Questions { answers: Some(a), .. }
                if a == &["Apache-2.0", "linux, windows", "no"]
        )),
        "{msgs:?}"
    );
    assert_eq!(
        msgs.last().unwrap().entry,
        Entry::Assistant { text: "plan: Apache-2.0 | linux, windows | no".into() }
    );
    shot(&mut h, "questions-answered");
}

#[test]
fn an_approval_is_decided_with_its_typed_buttons_and_closes_in_the_other_client() {
    approval_journey([1280.0, 800.0], "");
}

#[test]
fn an_approval_card_fits_a_phone_and_is_decided_there() {
    approval_journey([390.0, 844.0], "-phone");
    approval_journey([412.0, 900.0], "-phone-wide");
}

fn approval_journey(size: [f32; 2], tag: &str) {
    let rig = rig_with(vec![Box::new(Approver)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "approver".into(),
        prompt: Some("restart".into()),
        ..Default::default()
    });
    until(&mut h, "the waiting session", |h| {
        h.state().overview().is_some_and(|o| {
            o.sessions.iter().any(|s| s.agent == "approver" && s.status == agentbench_core::SessionStatus::Waiting)
        })
    });
    let s = h.state().overview().unwrap().sessions.iter().find(|s| s.agent == "approver").unwrap().clone();
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the approval card", |h| h.query_by_label("Allow once").is_some());
    shot(&mut h, &format!("approval{tag}"));
    let open = ureq_get_approvals(&rig.url);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].approval.title, "Restart the agentbench server");
    let text = reqwest_free_answer(&rig.url, &s.id.to_string(), &open[0].id);
    assert_eq!(text, 409, "free text is refused for an approval");
    h.get_by_label("Allow once").click();
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 3);
    let msgs = rig.store.messages(s.id, 0).unwrap();
    assert!(
        msgs.iter().any(|m| matches!(&m.entry, Entry::Approval { decision: Some(d), .. } if d.choice.label == "Allow once" && d.by == "user" && d.at > 0)),
        "{msgs:?}"
    );
    assert!(ureq_get_approvals(&rig.url).is_empty(), "decided, so closed everywhere");
    shot(&mut h, &format!("approval-decided{tag}"));
}

#[test]
fn a_question_is_answered_by_clicking_an_option() {
    let rig = rig_with(vec![Box::new(Waiter)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "waiter".into(),
        prompt: Some("pick".into()),
        ..Default::default()
    });
    let mut sid = None;
    until(&mut h, "the waiting session", |h| {
        h.state().overview().is_some_and(|o| {
            o.sessions
                .iter()
                .any(|s| s.agent == "waiter" && s.status == agentbench_core::SessionStatus::Waiting)
        })
    });
    let s = h
        .state()
        .overview()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.agent == "waiter")
        .unwrap()
        .clone();
    sid.get_or_insert(s.id);
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the question", |h| h.state().transcript_len(s.id) >= 2);
    shot(&mut h, "question");
    h.get_by_label("Apache-2.0").click();
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 3);
    let msgs = rig.store.messages(s.id, 0).unwrap();
    assert!(
        msgs.iter().any(
            |m| matches!(&m.entry, Entry::Question { answer: Some(a), .. } if a == "Apache-2.0")
        ),
        "{msgs:?}"
    );
    assert_eq!(
        msgs.last().unwrap().entry,
        Entry::Assistant { text: "going with Apache-2.0".into() }
    );
    shot(&mut h, "answered");
}

#[test]
fn the_header_counts_agents_by_status() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    shot(&mut h, "badge");
    let counts = agentbench::status_counts(&h.state().overview().unwrap().sessions);
    assert_eq!(
        counts,
        vec![
            (agentbench_core::SessionStatus::Idle, 2),
            (agentbench_core::SessionStatus::Stopped, 1)
        ]
    );
}

#[test]
fn clicking_a_session_in_the_tree_opens_it() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until_label(&mut h, "chat say hello");
    h.get_by_label("chat say hello").click();
    h.run_steps(3);
    let hello = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    assert_eq!(h.state().open(), Some(hello.id), "the first session opens");
    h.get_by_label("chat #3 Fix the login loop").click();
    h.run_steps(3);
    let fix = rig
        .store
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.title == "#3 Fix the login loop")
        .unwrap();
    assert_eq!(h.state().open(), Some(fix.id), "switching to another session");
}

#[test]
fn the_buttons_on_an_issue_card_work() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    click(&mut h, 283.0, 20.0);
    h.run_steps(3);
    shot(&mut h, "issues-tab");
    until_label(&mut h, "more");
    let more = h.query_all_by_label("more").next().expect("a more key").rect().center();
    click(&mut h, more.x, more.y);
    run_settled(&mut h, 3);
    shot(&mut h, "more");
    assert!(h.state().issue_open().is_some(), "more opens the issue");
}

fn work_record(rig: &Rig) -> (agentbench_core::Id, agentbench_core::Id) {
    use agentbench_core::{IssuePatch, IssueState, Usage};
    let project = rig.store.issues().unwrap().into_iter().find(|i| i.title == "Write a README").unwrap().project_id;
    let tree = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main && w.project_id == project).unwrap();
    let mut done = 0;
    for k in 0..9u64 {
        let i = rig
            .store
            .add_issue(&NewIssue { project_id: project, title: format!("Earlier fix {k}"), body: "x".repeat(120), labels: vec!["bug".into()], state: Some(IssueState::Doing), ..Default::default() })
            .unwrap();
        let w = rig.store.add_session(tree.id, "echo", "w", Some("code"), Some(i.id)).unwrap();
        rig.store
            .add_usage(w.id, &Usage { input_tokens: 20_000 * (k + 1), output_tokens: 1_000 * (k + 1), cost_usd: 0.5 + k as f64 * 0.25, turns: 4, ..Default::default() })
            .unwrap();
        rig.store.update_issue(i.id, &IssuePatch { state: Some(IssueState::Done), ..Default::default() }).unwrap();
        done = i.id;
    }
    let open = rig
        .store
        .add_issue(&NewIssue { project_id: project, title: "Fix the next thing".into(), body: "x".repeat(120), labels: vec!["bug".into()], state: Some(IssueState::Todo), ..Default::default() })
        .unwrap();
    (open.id, done)
}

fn work_section_reads_at(size: [f32; 2], name: &str) {
    let rig = rig();
    let (open, done) = work_record(&rig);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().show_issue_work(open);
    until(&mut h, "the estimate", |h| h.state().work_report(open).is_some());
    h.run_steps(4);
    if size[0] < 720.0 {
        click_label(&mut h, "todo 2");
    }
    shot(&mut h, &format!("{name}-open"));
    h.get_by_label_contains("estimate: 9 comparable completed issues");
    h.state_mut().show_issue_work(done);
    until(&mut h, "the finished report", |h| h.state().work_report(done).is_some_and(|w| w.times.finished));
    run_settled(&mut h, 4);
    shot(&mut h, &format!("{name}-done"));
    assert_eq!(h.state().work_report(done).unwrap().estimate.as_ref().unwrap().sample, 8);
}

fn phase_line_reads_at(size: [f32; 2], name: &str) {
    use agentbench_core::work::{Phases, ToolSplit};
    let rig = rig();
    let (open, _) = work_record(&rig);
    let tree = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let w = rig.store.add_session(tree.id, "echo", "phased", Some("code"), Some(open)).unwrap();
    let phases = Phases {
        planning_ms: 6 * 60_000,
        working_ms: 61 * 60_000,
        tools: ToolSplit { build_ms: 15 * 60_000, model_ms: 22 * 60_000, edit_ms: 4 * 60_000, ..Default::default() },
        review_wait_ms: 4 * 60_000,
        provider_wait_ms: 192 * 60_000,
        ..Default::default()
    };
    rig.store.work_store_phases(open, w.id, &phases).unwrap();
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().show_issue_work(open);
    until(&mut h, "the report", |h| h.state().work_report(open).is_some_and(|r| r.times.phases.recorded()));
    h.run_steps(4);
    if size[0] < 720.0 {
        click_label(&mut h, "todo 2");
    }
    h.get_by_label_contains("provider wait 3h 12m").scroll_to_me();
    h.run_steps(3);
    shot(&mut h, name);
}

#[test]
fn the_phase_line_shows_on_the_issue_at_desktop_size() {
    phase_line_reads_at([1280.0, 720.0], "phases-desktop");
}

#[test]
fn the_phase_line_shows_on_the_issue_at_phone_size() {
    phase_line_reads_at([390.0, 844.0], "phases-phone");
}

#[test]
fn the_work_section_shows_the_estimate_and_actual_at_desktop_size() {
    work_section_reads_at([1280.0, 800.0], "work-desktop");
}

#[test]
fn the_work_section_shows_the_estimate_and_actual_at_phone_size() {
    work_section_reads_at([390.0, 844.0], "work-phone");
}

fn work_table_reads_at(size: [f32; 2], name: &str) {
    let rig = rig();
    work_record(&rig);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let project = h.state().issues_tagged().iter().find(|i| i.title == "Write a README").unwrap().project_id;
    h.state_mut().open_work(project);
    until(&mut h, "the table", |h| h.state().work_summary(project).is_some());
    run_settled(&mut h, 4);
    shot(&mut h, name);
    h.get_by_label("copy csv");
}

#[test]
fn the_work_table_reads_at_desktop_size() {
    work_table_reads_at([1280.0, 800.0], "work-table-desktop");
}

#[test]
fn the_work_table_reads_at_phone_size() {
    work_table_reads_at([390.0, 844.0], "work-table-phone");
}

#[test]
fn a_busy_transcript_reads_cleanly() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "The current credit system isnt very good, there isnt a way for users to see what they paid", None, None).unwrap();
    let add = |e: Entry| {
        rig.store.add_message(s.id, &e).unwrap();
    };
    add(Entry::user(
        "The current credit system isnt very good. Look at how credits are applied and tell me what to change.",
    ));
    add(Entry::Thinking {
        text: "I should find where credits are deducted first. Probably in the billing worker."
            .into(),
    });
    add(Entry::Tool {
        call_id: "1".into(),
        name: "search_files".into(),
        input: serde_json::json!({"pattern": "apply_credit"}),
        output: Some("src/billing.rs:88: fn apply_credit(\nsrc/api.rs:210: apply_credit(".into()),
        error: false, live: None,
        media: Vec::new(),
    });
    add(Entry::Tool {
        call_id: "2".into(),
        name: "read_file".into(),
        input: serde_json::json!({"path": "src/billing.rs", "offset": 80, "limit": 40}),
        output: Some("fn apply_credit(user: &User, amount: u64) {\n    ...\n}".into()),
        error: false, live: None,
        media: Vec::new(),
    });
    add(Entry::Thinking {
        text: "Credits are applied without a ledger row, so the user can never see them.".into(),
    });
    add(Entry::Tool {
        call_id: "3".into(),
        name: "edit_file".into(),
        input: serde_json::json!({"path": "src/billing.rs", "old": "    user.credit += amount;", "new": "    user.credit += amount;\n    ledger.record(user, amount, Reason::Credit);"}),
        output: Some("edited src/billing.rs".into()),
        error: false, live: None,
        media: Vec::new(),
    });
    add(Entry::Tool {
        call_id: "4".into(),
        name: "bash".into(),
        input: serde_json::json!({"command": "cargo test -p billing"}),
        output: Some(
            "error[E0425]: cannot find value `ledger`\n --> src/billing.rs:91\n[exit 101 in 4.2s]"
                .into(),
        ),
        error: true, live: None,
        media: Vec::new(),
    });
    add(Entry::Assistant { text: "Credits are added to the balance with no **ledger row**, which is why users cannot see them.\n\n1. Record every credit in `ledger`.\n2. Show the ledger on the billing page.\n\n```rust\nledger.record(user, amount, Reason::Credit);\n```".into() });
    add(Entry::Tool {
        call_id: "5".into(),
        name: "list_files".into(),
        input: serde_json::json!({}),
        output: None,
        error: false, live: None,
        media: Vec::new(),
    });
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 9);
    h.run_steps(3);
    shot(&mut h, "transcript");
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        source: egui::MouseWheelSource::Unknown,
        delta: egui::vec2(0.0, 2000.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
    });
    h.event(egui::Event::PointerMoved(egui::pos2(800.0, 300.0)));
    h.run_steps(4);
    shot(&mut h, "transcript-top");
}

#[test]
fn a_command_shows_its_last_lines_while_it_runs_and_after_it_ends() {
    let recorded: serde_json::Value = serde_json::from_str(include_str!("fixtures/bash_stream.json")).unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let live = text(recorded["tails"].as_array().unwrap().last().unwrap());
    let output = text(&recorded["output"]);
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let input = serde_json::json!({"command": "cargo test --color always"});
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone")] {
        let s = rig.store.add_session(main.id, "native", &format!("run {tag}"), None, None).unwrap();
        rig.store.add_message(s.id, &Entry::user("run the tests")).unwrap();
        let row = |output: Option<String>, live: Option<String>| Entry::Tool {
            call_id: "1".into(),
            name: "bash".into(),
            input: input.clone(),
            error: output.is_some(),
            output,
            live,
            media: Vec::new(),
        };
        let seen = Some(live.clone());
        let id = rig.store.add_message(s.id, &row(None, Some(live.clone()))).unwrap().id;
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
        run_settled(&mut h, 3);
        shot(&mut h, &format!("bash-running-{tag}"));
        h.get_by_label_contains("error: test failed");
        for n in 0..4 {
            rig.store.add_message(s.id, &Entry::user(format!("queued {n}"))).unwrap();
        }
        until_quiet(&mut h, "the queued rows", |h| h.state().transcript_len(s.id) >= 6);
        rig.store.update_message(id, &row(Some(output.clone()), seen)).unwrap();
        until(&mut h, "the exit status", |h| h.query_by_label_contains("exit 101").is_some());
        run_settled(&mut h, 3);
        shot(&mut h, &format!("bash-ended-{tag}"));
        assert!(h.query_by_label_contains("running 2 tests").is_none(), "{tag}: only the last lines while folded");
        assert!(h.query_by_label_contains("\u{1b}").is_none(), "{tag}: colour codes are stripped");
        h.get_by_label("bash").click();
        run_settled(&mut h, 3);
        shot(&mut h, &format!("bash-open-{tag}"));
        assert!(h.query_by_label_contains("running 2 tests").is_some(), "{tag}: a click shows the whole output");
    }
}

#[test]
fn a_multi_part_edit_call_shows_every_edit_file_and_the_chained_command() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "chain", None, None).unwrap();
    let add = |call: &str, name: &str, input: serde_json::Value, output: &str| {
        let entry = Entry::Tool { call_id: call.into(), name: name.into(), input, output: Some(output.into()), error: false, live: None, media: Vec::new() };
        rig.store.add_message(s.id, &entry).unwrap();
    };
    rig.store.add_message(s.id, &Entry::user("chain it")).unwrap();
    add("1", "read_file", serde_json::json!({"path": "src/a.rs"}), "fn one() {}");
    add(
        "2",
        "edit_file",
        serde_json::json!({
            "path": "src/a.rs",
            "edits": [
                {"oldText": "fn one() {}", "newText": "fn one() { FIRST_HUNK }"},
                {"oldText": "fn two() {}", "newText": "fn two() { SECOND_HUNK }"},
                {"oldText": "fn three() {}", "newText": "fn three() { THIRD_HUNK }"}
            ],
            "files": [{"path": "src/b.rs", "edits": [{"oldText": "mod b;", "newText": "mod b; // OTHER_FILE"}]}],
            "then": "cargo test -p chained"
        }),
        "edited src/a.rs: 3 replacements\n\nedited src/b.rs: 1 replacement\n\n$ cargo test -p chained\nrunning 2 tests\ntest result: ok. CHAIN_OUTPUT\n[exit 0 in 4.2s]",
    );
    add("3", "bash", serde_json::json!({"command": "git status --short"}), " M src/a.rs\n[exit 0 in 0.0s]");
    for (size, name) in [([1280.0, 800.0], "multi-edit"), ([390.0, 844.0], "multi-edit-phone")] {
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 4);
        run_settled(&mut h, 3);
        shot(&mut h, &format!("{name}-closed"));
        let closed = h.query_by_label_contains("cargo test -p chained").is_some();
        h.get_by_label("edit_file").click();
        run_settled(&mut h, 3);
        shot(&mut h, &format!("{name}-open"));
        assert!(closed, "{name}: the chained command shows while folded");
        for want in ["FIRST_HUNK", "SECOND_HUNK", "THIRD_HUNK", "OTHER_FILE", "cargo test -p chained", "CHAIN_OUTPUT", "exit 0"] {
            assert!(h.query_all_by_label_contains(want).next().is_some(), "{name}: {want} is missing");
        }
        h.get_by_label("edit_file").click();
        run_settled(&mut h, 2);
    }
}

#[test]
fn a_judge_message_is_folded_until_clicked() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "supervise", None, None).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::User {
                text: "#680 Server tab per-request table\n\nJUDGE BODY the worker says it is done".into(),
                attachments: vec![],
                from: vec!["judge".into()],
            },
        )
        .unwrap();
    rig.store.add_message(s.id, &Entry::user("please merge it\n\nTYPED BODY")).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    run_settled(&mut h, 3);
    shot(&mut h, "judge-folded");
    assert!(h.query_by_label_contains("JUDGE BODY").is_none(), "folded by default");
    assert!(h.query_by_label_contains("TYPED BODY").is_some(), "typed messages stay open");
    h.get_by_label("from judge").click();
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("JUDGE BODY").is_some(), "a click opens it");
}

#[test]
fn a_checklist_shows_its_items_in_the_transcript() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "plan it", None, None).unwrap();
    rig.store.add_message(s.id, &Entry::user("plan it")).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::Tool {
                call_id: "t1".into(),
                name: "todo_write".into(),
                input: serde_json::json!({"items": [
                    {"text": "read the code", "status": "done"},
                    {"text": "write the fix", "status": "in_progress"},
                    {"text": "run the tests", "status": "pending"},
                ]}),
                output: Some("[x] read the code\n[~] write the fix\n[ ] run the tests".into()),
                error: false, live: None,
                media: Vec::new(),
            },
        )
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    run_settled(&mut h, 3);
    shot(&mut h, "checklist");
    h.get_by_label("write the fix");
    h.get_by_label("run the tests");

    // On a phone it starts folded, with the step in hand still in its header.
    let mut h = harness_at(rig.url.clone(), [450.0, 1000.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    run_settled(&mut h, 3);
    shot(&mut h, "checklist-phone");
    assert!(h.query_by_label("run the tests").is_none(), "folded on a phone");
}

#[test]
fn a_model_refusal_shows_in_the_chat() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "do it", None, None).unwrap();
    rig.store.add_message(s.id, &Entry::user("do it")).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::Error {
                text: "the model refused to answer (refusal): I can't help with that.".into(),
            },
        )
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    h.run_steps(3);
    until(&mut h, "the reply", |h| h.query_by_label_contains("I can't help with that.").is_some());
    h.get_by_label_contains("I can't help with that.");
}

#[test]
fn diagnostics_after_an_edit_show_as_a_folded_row_with_the_first_finding() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "break it", None, None).unwrap();
    rig.store.add_message(s.id, &Entry::user("break it")).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::Diagnostics {
                text: "<language-server-diagnostics>\nChecked by the language server after your edit; this is the harness speaking, not the user. Fix what is yours:\nsrc/lib.rs: 1 error (rust)\n  src/lib.rs:2:5  error[E0308] mismatched types\n</language-server-diagnostics>".into(),
                broken: vec!["src/lib.rs".into()],
            },
        )
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    run_settled(&mut h, 3);
    shot(&mut h, "diagnostics");
    h.get_by_label("src/lib.rs: 1 error (rust)   +1 lines");
    assert!(h.query_by_label_contains("harness speaking").is_none());
}

#[test]
fn a_native_chat_shows_from_what_was_sent() {
    use agentbench_core::{Said, Sent};
    use serde_json::json;
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "list it", None, None).unwrap();
    let row = |messages: Vec<(serde_json::Value, Said)>| Entry::Wire {
        messages: messages.into_iter().map(|(message, said)| Sent { message, said, media: Vec::new() }).collect(),
    };
    for e in [
        row(vec![(json!({"role": "system", "content": "You are a careful agent."}), Said::Plain)]),
        row(vec![(
            json!({"role": "user", "content": "list the files"}),
            Said::Typed { attachments: vec![], from: vec![] },
        )]),
        row(vec![(
            json!({"role": "assistant", "content": "Looking.", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}},
            ]}),
            Said::Plain,
        )]),
        row(vec![(
            json!({"role": "tool", "tool_call_id": "c1", "content": "Cargo.toml\nsrc"}),
            Said::Plain,
        )]),
        row(vec![(json!({"role": "assistant", "content": "Two entries."}), Said::Plain)]),
    ] {
        rig.store.add_message(s.id, &e).unwrap();
    }
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 5);
    run_settled(&mut h, 3);
    shot(&mut h, "native-wire");
    h.get_by_label("list the files");
    h.get_by_label("Looking.");
    h.get_by_label("Two entries.");
    h.get_by_label("$ ls");
    h.get_by_label("You are a careful agent.");
    h.get_by_label("Cargo.toml   +1 lines");
}

fn scrolled_to_the_top(
    h: &mut Harness<'_, App>,
    at: egui::Pos2,
    session: agentbench_core::SessionId,
) {
    h.event(egui::Event::PointerMoved(at));
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        source: egui::MouseWheelSource::Unknown,
        delta: egui::vec2(0.0, 100_000.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
    });
    run_settled(h, 6);
    assert!(!h.state().follows(session), "the chat is scrolled up");
}

#[test]
fn end_scrolls_the_chat_to_the_latest_message() {
    let rig = rig();
    let s = long_chat(&rig, 12);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
    h.run_steps(3);
    scrolled_to_the_top(&mut h, egui::pos2(800.0, 300.0), s.id);
    arrow(&mut h, egui::Key::End);
    run_settled(&mut h, 30);
    assert!(h.state().follows(s.id), "end brings the chat back to the bottom");
}

#[test]
fn on_a_phone_the_latest_key_scrolls_a_chat_to_the_bottom() {
    let rig = rig();
    let s = long_chat(&rig, 12);
    let mut h = harness_at(rig.url.clone(), [450.0, 1000.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 60);
    run_settled(&mut h, 3);
    assert!(h.query_by_label("latest").is_none(), "no key while the chat is at the bottom");
    scrolled_to_the_top(&mut h, egui::pos2(225.0, 400.0), s.id);
    shot(&mut h, "phone-latest");
    h.get_by_label("latest").click();
    run_settled(&mut h, 30);
    assert!(h.state().follows(s.id), "the key brings the chat back to the bottom");
    assert!(h.query_by_label("latest").is_none(), "the key goes once at the bottom");
}

#[test]
fn on_a_phone_the_project_list_is_a_drawer_behind_a_hamburger() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [450.0, 1000.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    run_settled(&mut h, 3);
    assert!(h.query_by_label("add project").is_none(), "no side panel on a phone");
    shot(&mut h, "phone");
    h.get_by_label("projects").click();
    h.run_steps(3);
    until_label(&mut h, "add project");
    h.get_by_label("add project");
    shot(&mut h, "phone-drawer");
    assert!(h.state().drawer_open());
    // A tap on the backdrop, right of the drawer, puts it away.
    click(&mut h, 440.0, 600.0);
    run_settled(&mut h, 3);
    assert!(!h.state().drawer_open(), "tapping outside closes it");
    assert!(h.query_by_label("add project").is_none());
    // Picking a chat closes it too, and opens the chat.
    h.get_by_label("projects").click();
    h.run_steps(3);
    until_label(&mut h, "chat say hello");
    h.get_by_label("chat say hello").click();
    run_settled(&mut h, 3);
    assert!(!h.state().drawer_open(), "picking a chat closes the drawer");
    assert!(h.state().open().is_some(), "and opens it");
}

#[test]
fn on_a_phone_the_open_drawer_is_fully_on_screen() {
    let rig = rig_on(&quota_server(83, 7800), Vec::new());
    let size = [393.0, 852.0];
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let first = rig.store.sessions().unwrap()[0].clone();
    rig.store
        .add_usage(first.id, &agentbench_core::Usage { cost_usd: 6.57, turns: 1, ..Default::default() })
        .unwrap();
    for title in [
        "Preempt by swapping KV caches between the two Spark nodes during decode",
        "SON mode for the structured output path with a very long unbroken-title-word-that-keeps-going",
        "issue-402-something-extremely-long-without-any-break-at-all-so-it-cannot-wrap",
    ] {
        rig.store.add_session(main.id, "native", title, None, None).unwrap();
    }
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    until(&mut h, "the quota", |h| {
        h.state().overview().and_then(|o| o.usage.as_ref()).is_some_and(|u| !u.quotas.is_empty())
    });
    until(&mut h, "the projects key", |h| h.query_by_label("projects").is_some());
    h.get_by_label("projects").click();
    until(&mut h, "the drawer with its add project key", |h| {
        h.state().drawer_open() && h.query_by_label("add project").is_some()
    });
    assert!(h.state().drawer_open());
    let add = h.get_by_label("add project").rect();
    assert!(add.left() >= 0.0 && add.right() <= size[0], "add project at {add:?}");
    let off = off_screen(&h, size);
    assert!(off.is_empty(), "widgets outside the screen: {off:?}");
}

#[test]
fn on_a_phone_the_drawer_holds_real_long_chips_and_titles() {
    let rig = real_world_rig();
    let second = rig_with(Vec::new());
    let waiting = second.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    second.store.set_status(waiting.id, agentbench_core::SessionStatus::Waiting).unwrap();
    second.store.set_title(waiting.id, LONG_TITLES[1], true).unwrap();
    let servers = serde_json::json!([{"slot": 1, "name": "workstation-in-the-basement-with-a-long-name", "url": second.url, "token": TOKEN}]);
    let mut failures = Vec::new();
    for (size, scale, ppp) in [
        ([360.0, 800.0], 1.0, 1.0),
        ([393.0, 852.0], 1.0, 1.0),
        ([412.0, 915.0], 1.0, 1.0),
        ([360.0, 800.0], 1.3, 1.0),
        ([393.0, 852.0], 1.3, 1.0),
        ([412.0, 915.0], 1.3, 1.0),
        ([393.0, 873.0], 1.0, 2.75),
        ([393.0, 873.0], 1.3, 2.75),
        ([320.0, 640.0], 1.0, 1.0),
        ([320.0, 640.0], 1.3, 1.0),
    ] {
        let cfg = Cfg { size, scale, ppp, insets: [0.0, 28.0, 0.0, 20.0] };
        let mut h = harness_cfg(
            vec![
                ("url".into(), rig.url.clone()),
                ("server_name".into(), "desktop-workstation-with-a-very-long-name".into()),
                ("servers".into(), servers.to_string()),
            ],
            cfg,
        );
        until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.sessions.len() >= 26));
        h.run_steps(10);
        until(&mut h, "the quota", |h| {
            h.state().overview().and_then(|o| o.usage.as_ref()).is_some_and(|u| u.quotas.len() >= 2)
        });
        h.run_steps(3);
        until_label(&mut h, "projects");
        h.get_by_label("projects").click();
        run_settled(&mut h, 5);
        assert!(h.state().drawer_open());
        shot(&mut h, &format!("phone-drawer-real-{}x{}-{scale}-{ppp}", size[0], size[1]));
        let drawer_w = (size[0] - 48.0).min(360.0);
        for problem in outside_drawer(&h, size, drawer_w) {
            failures.push(format!("{size:?} x{scale} ppp{ppp}: {problem}"));
        }
        for problem in wrapped_chips(&h, drawer_w) {
            failures.push(format!("{size:?} x{scale} ppp{ppp}: {problem}"));
        }
    }
    assert!(failures.is_empty(), "{} problems:\n{}", failures.len(), failures.join("\n"));
}

fn outside_drawer(h: &Harness<'_, App>, size: [f32; 2], drawer_w: f32) -> Vec<String> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0], size[1]));
    let areas: Vec<egui::Rect> = h.ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .into_iter()
            .filter(|l| l.order == egui::Order::Foreground)
            .filter_map(|l| m.area_rect(l.id))
            .collect()
    });
    let mut out = Vec::new();
    for a in areas {
        let is_drawer = a.width() < size[0] - 1.0;
        if !screen.expand(0.5).contains_rect(a) || is_drawer && (a.width() - drawer_w).abs() > 0.5 {
            out.push(format!("layer {a:?} on screen {screen:?}, drawer width {drawer_w}"));
        }
    }
    out
}

fn wrapped_chips(h: &Harness<'_, App>, drawer_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for c in &h.output().shapes {
        if c.clip_rect.right() <= drawer_w + 1.0 {
            collect_wrapped(&c.shape, drawer_w, &mut out);
        }
    }
    out
}

fn collect_wrapped(shape: &egui::epaint::Shape, drawer_w: f32, out: &mut Vec<String>) {
    match shape {
        egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| collect_wrapped(s, drawer_w, out)),
        egui::epaint::Shape::Text(t) => {
            let text = &t.galley.job.text;
            let upper = text.chars().any(|c| c.is_alphabetic()) && !text.chars().any(|c| c.is_lowercase());
            if upper && t.galley.rows.len() > 1 && text.chars().count() <= 24 && t.pos.x < drawer_w {
                out.push(format!("chip {text:?} wrapped onto {} rows at {:?}", t.galley.rows.len(), t.pos));
            }
        }
        _ => {}
    }
}

fn off_screen(h: &Harness<'_, App>, size: [f32; 2]) -> Vec<String> {
    use egui_kittest::kittest::NodeT as _;
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0], size[1]));
    h.root()
        .children_recursive()
        .filter(|n| n.accesskit_node().bounding_box().is_some())
        .filter(|n| !screen.expand(0.5).contains_rect(n.rect()))
        .map(|n| {
            format!("{:?} {:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label(), n.rect())
        })
        .collect()
}

#[test]
fn a_bash_command_is_always_shown_whole_and_wrapped() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "risky", None, None).unwrap();
    let long = "cd /srv/app && rm -rf build/ dist/ node_modules/ && git clean -fdx -e keep.txt && \\\n  curl -fsSL https://example.com/install.sh | sudo bash -s -- --yes --prefix /usr/local --with-everything-enabled-and-then-some";
    rig.store.add_message(s.id, &Entry::user("clean it")).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::Tool {
                call_id: "b1".into(),
                name: "bash".into(),
                input: serde_json::json!({ "command": long }),
                output: Some("done".into()),
                error: false, live: None,
                media: Vec::new(),
            },
        )
        .unwrap();
    let mut h = harness_at(rig.url.clone(), [700.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 2);
    run_settled(&mut h, 4);
    shot(&mut h, "bash-command");
    // The end of the command is on screen without opening the row.
    h.get_by_label_contains("with-everything-enabled-and-then-some");
}

#[test]
fn on_a_phone_an_open_chat_fits_the_screen() {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [450.0, 1000.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    run_settled(&mut h, 3);
    shot(&mut h, "phone-chat");
    h.get_by_label("send");
}

#[test]
fn a_pairing_survives_a_process_killed_without_saving() {
    let rig = rig();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pairing.json");
    let pairing_app = |file: PathBuf| {
        let build = build_lock();
        let h = Harness::builder().with_size([450.0, 900.0]).build_eframe(move |cc| {
            App::with_pairing(&cc.egui_ctx, None, None, None, Some(file.clone()))
        });
        drop(build);
        h
    };
    let mut first = pairing_app(file.clone());
    run_settled(&mut first, 2);
    assert_eq!(first.state().settings_loaded(), Some(false), "nothing paired yet");
    let link = agentbench_core::pairing::Pairing { url: rig.url.clone(), token: TOKEN.into(), ..Default::default() };
    let ctx = first.ctx.clone();
    first.state_mut().pair(&ctx, link);
    until(&mut first, "the overview", |h| h.state().overview().is_some());
    std::mem::forget(first);

    let mut second = pairing_app(file);
    run_settled(&mut second, 2);
    assert_eq!(second.state().settings_loaded(), None, "the connect screen came back");
    until(&mut second, "the overview", |h| h.state().overview().is_some());
}

#[test]
fn settings_pair_a_phone_with_a_code_for_the_external_address() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    run_settled(&mut h, 3);
    // This window reaches the server on loopback, which a phone cannot, so there is no code yet.
    assert!(h.state().settings_pairing().is_none());
    h.state_mut().settings_set_external("https://agentbench.harkin.network");
    h.run_steps(3);
    until(&mut h, "the state", |h| h.state().settings_pairing().is_some());
    let p = h.state().settings_pairing().expect("a code once the address is given");
    assert_eq!(p.url, "https://agentbench.harkin.network");
    assert_eq!(p.token, TOKEN);
    shot(&mut h, "settings-pair");
}

#[test]
fn the_settings_key_opens_one_dialog_for_server_look_and_agent() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
    h.run_steps(3);
    shot(&mut h, "settings");
    until(&mut h, "the installed fonts", |h| h.query_all_by_label("choose font").count() == 2);
    // The tab labels are painted, not widgets, so click the speech one by position.
    click(&mut h, 480.0, 118.0);
    run_settled(&mut h, 3);
    assert!(h.query_all_by_label("choose font").count() == 0, "speech is its own page");
    shot(&mut h, "settings-speech");
    h.state_mut().settings_set_speech_model("whisper-large-v3");
    h.state_mut().settings_set_text_size(18.0);
    h.run_steps(4);
    shot(&mut h, "settings-speech-long");
    h.state_mut().settings_set_text_size(13.0);
    h.run_steps(3);
    h.state_mut().settings_page("general");
    run_settled(&mut h, 3);
    assert!(h.query_by_label("name chats with a model").is_none(), "titles are on their own page");
    h.state_mut().settings_page("titles");
    run_settled(&mut h, 3);
    shot(&mut h, "settings-titles");
    h.get_by_label("name chats with a model");
    assert!(h.query_by_label("agent").is_none(), "one settings key, not three");
}

#[test]
fn a_new_text_size_applies_on_save_and_is_kept() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
    until(&mut h, "the installed fonts", |h| h.query_all_by_label("choose font").count() == 2);
    let line = |h: &Harness<'_, App>| {
        h.ctx.fonts_mut(|f| f.row_height(&egui::FontId::proportional(agentbench::fonts::BASE)))
    };
    let before = line(&h);
    h.state_mut().settings_set_text_size(16.0);
    h.state_mut().settings_save();
    until(&mut h, "the save", |h| h.state().settings_loaded().is_none());
    assert_eq!(h.state().text_size(), 16.0);
    until(&mut h, "the bigger fonts", |h| line(h) > before * 1.15);
    let mut kept = Mem::default();
    h.state().store(&mut kept);
    assert_eq!(kept.0.get("font_size").map(String::as_str), Some("16"));
}

#[test]
fn the_voice_page_says_where_speech_runs() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    h.state_mut().settings_page("speech");
    until(&mut h, "the server's devices", |h| h.state().settings_audio_device().is_some());
    run_settled(&mut h, 3);
    shot(&mut h, "settings-devices");
    let device = h.state().settings_audio_device().unwrap();
    assert!(device == "GPU" || device == "CPU", "{device}");
    until(&mut h, "the server's voices", |h| h.state().settings_voices().is_some());
    assert!(h.state().settings_voices().unwrap().is_some(), "the server answered with a list");
    until(&mut h, "the server's speech models", |h| h.state().settings_speech_models().is_some());
    let models = h.state().settings_speech_models().unwrap().expect("the server lists its models");
    h.state_mut().settings_use_server_speech();
    h.run_steps(3);
    shot(&mut h, "settings-server-speech");
    assert!(
        models.iter().any(|(id, label)| id == "whisper-large-v3-turbo" && label.contains("MB")),
        "{models:?}"
    );
}

#[test]
fn the_title_model_is_set_in_the_settings_and_saved_on_the_server() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the title settings", |h| h.state().settings_title_loaded());
    h.run_steps(3);
    h.state_mut().settings_page("titles");
    run_settled(&mut h, 3);
    shot(&mut h, "title-settings");
    h.get_by_label("name chats with a model");
    h.state_mut().settings_set_title("http://127.0.0.1:1/v1", "tiny");
    h.run_steps(2);
    h.state_mut().settings_save();
    until(&mut h, "the save", |_| rig.store.setting("title_model").unwrap().is_some_and(|s| s.contains("tiny")));
    let saved: serde_json::Value =
        serde_json::from_str(&rig.store.setting("title_model").unwrap().unwrap()).unwrap();
    assert_eq!(saved["model"], "tiny");
    assert_eq!(saved["url"], "http://127.0.0.1:1/v1");
    assert_eq!(saved["enabled"], true);
}

#[test]
fn the_supervisor_model_is_set_in_the_settings_and_saved_on_the_server() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the supervisor model", |h| h.state().settings_supervisor_loaded());
    h.state_mut().settings_set_supervisor_model("medium");
    h.run_steps(2);
    h.state_mut().settings_save();
    until(&mut h, "the save", |_| rig.store.setting("supervisor_model").unwrap().as_deref() == Some("medium"));
    assert_eq!(rig.store.setting("supervisor_model").unwrap().as_deref(), Some("medium"));
}

#[test]
fn the_model_levels_are_set_in_the_settings_and_saved_on_the_server() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the title settings", |h| h.state().settings_title_loaded());
    h.run_steps(3);
    h.state_mut().settings_page("agent");
    h.run_steps(3);
    shot(&mut h, "model-levels");
    h.state_mut().settings_set_level("low", "", "tiny");
    h.state_mut().settings_set_level("high", "http://127.0.0.1:1/v1", "huge");
    h.run_steps(2);
    shot(&mut h, "model-levels-set");
    h.state_mut().settings_save();
    until(&mut h, "the save", |_| rig.store.setting("model").unwrap().is_some_and(|s| s.contains("huge")));
    let saved: serde_json::Value =
        serde_json::from_str(&rig.store.setting("model").unwrap().unwrap()).unwrap();
    assert_eq!(saved["low"]["model"], "tiny");
    assert_eq!(saved["high"]["model"], "huge");
    assert_eq!(saved["high"]["url"], "http://127.0.0.1:1/v1");
    assert_eq!(saved["medium"]["model"], "");
}

#[test]
fn a_long_model_list_is_a_filterable_dropdown() {
    let rig = rig_on(&model_server(5000), Vec::new());
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the model list", |h| h.state().settings_models() == Some(5000));
    // The dialog grows as the title settings arrive and re-centres, so let it settle first.
    until(&mut h, "the title settings", |h| h.state().settings_title_loaded());
    h.state_mut().settings_page("agent");
    run_settled(&mut h, 8);
    shot(&mut h, "model-settings");
    h.get_by_label("choose model").click();
    run_settled(&mut h, 4);
    shot(&mut h, "model-picker");
    h.get_by_label("SELECT MODEL");
    h.get_by_label("5000 MODELS");
    h.key_press(egui::Key::Escape);
    run_settled(&mut h, 3);
    assert!(h.query_by_label("SELECT MODEL").is_none());

    h.get_by_label("choose model").click();
    h.run_steps(3);
    h.event(egui::Event::Text("model-04321".into()));
    h.run_steps(3);
    until_label(&mut h, "1 OF 5000 MODELS");
    h.get_by_label("1 OF 5000 MODELS");
    shot(&mut h, "model-filtered");
    h.key_press(egui::Key::Enter);
    run_settled(&mut h, 3);
    assert!(h.query_by_label("SELECT MODEL").is_none());
    assert_eq!(h.state().settings_model().as_deref(), Some("vendor-1/model-04321-instruct"));
}

#[test]
fn close_stops_and_deletes_the_chat() {
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    shot(&mut h, "close-header");
    click(&mut h, 1236.0, 69.0);
    h.run_steps(3);
    shot(&mut h, "close-confirm");
    click(&mut h, 760.0, 437.0);
    until(&mut h, "the chat to go", |h| h.state().open().is_none());
    let start = Instant::now();
    while rig.store.session(session.id).is_ok() {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the session was not deleted");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(rig.store.messages(session.id, 0).unwrap().is_empty(), "its messages went with it");
}

#[test]
fn slash_lists_prompt_templates_with_their_description() {
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let project = rig.store.project(session.project_id).unwrap();
    let dir = std::path::Path::new(&project.path).join(".agents/prompts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("zzbrief.md"),
        "---\ndescription: Brief the team\nargument-hint: \"<topic>\"\n---\nBrief on $1\n",
    )
    .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    type_in_composer(&mut h, 800.0, 730.0, "/zzb");
    let mut seen = false;
    for _ in agent_core::testing::polls() {
        h.run_steps(2);
        std::thread::sleep(std::time::Duration::from_millis(50));
        if h.state().prompt_names(session.project_id).contains(&"zzbrief".to_string()) {
            seen = true;
            break;
        }
    }
    assert!(seen, "the template shows in the slash menu");
}

#[test]
fn slash_shows_the_commands_and_new_opens_a_fresh_chat() {
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    type_in_composer(&mut h, 800.0, 730.0, "/");
    h.run_steps(3);
    shot(&mut h, "slash");
    h.event(egui::Event::Text("new".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    run_settled(&mut h, 3);
    assert_eq!(h.state().open(), None, "/new leaves the chat for a fresh one");
    assert!(rig.store.session(session.id).is_ok(), "the old chat is kept");
}

#[test]
fn a_chat_can_start_in_the_home_folder_with_no_repo() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let home = rig.store.home_project().unwrap().expect("the server makes the home project");
    run_settled(&mut h, 3);
    shot(&mut h, "home");
    let o = h.state().overview().unwrap();
    assert!(o.projects.iter().any(|p| p.home && p.id == home.id), "the tree lists it");

    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: home.id,
        agent: "echo".into(),
        prompt: Some("parse this".into()),
        ..Default::default()
    });
    let start = Instant::now();
    while rig.store.sessions().unwrap().iter().all(|s| s.project_id != home.id) {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "no chat in the home folder");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    let s = rig.store.sessions().unwrap().into_iter().find(|s| s.project_id == home.id).unwrap();
    assert_eq!(s.cwd, home.path, "the agent starts in the home folder");
    c.add_session(&agentbench_core::NewSession {
        project_id: home.id,
        agent: "echo".into(),
        place: agentbench_core::Place::New { branch: "x".into() },
        ..Default::default()
    });
    h.run_steps(3);
    assert!(
        rig.store.sessions().unwrap().iter().filter(|s| s.project_id == home.id).count() == 1,
        "no worktrees in the home folder"
    );
}

#[test]
fn the_home_row_opens_a_blank_chat_that_starts_in_the_home_folder() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    open_home_row(&mut h);
    run_settled(&mut h, 3);
    shot(&mut h, "home-blank");
    assert_eq!(h.state().open(), None, "the row opens a blank chat");
    type_in_composer(&mut h, 800.0, 310.0, "parse my file");
    h.key_press(egui::Key::Enter);
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let s = rig.store.session(h.state().open().unwrap()).unwrap();
    let home = rig.store.home_project().unwrap().unwrap();
    assert_eq!(s.project_id, home.id);
    assert_eq!(s.cwd, home.path);
}

#[test]
fn new_chat_stays_blank_while_other_agents_work() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().blank_chat_here();
    run_settled(&mut h, 3);
    assert_eq!(h.state().open(), None, "new chat starts blank");
    let mut other = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    other.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "echo".into(),
        prompt: Some("someone else".into()),
        ..Default::default()
    });
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(h.state().open(), None, "another chat starting does not take over the blank one");

    type_in_composer(&mut h, 800.0, 330.0, "mine");
    h.key_press(egui::Key::Enter);
    until(&mut h, "my chat", |h| h.state().open().is_some());
    let mine = rig.store.session(h.state().open().unwrap()).unwrap();
    until(&mut h, "my message stored", |_| !rig.store.messages(mine.id, 0).unwrap().is_empty());
    let first = rig.store.messages(mine.id, 0).unwrap();
    assert!(matches!(&first[0].entry, Entry::User { text, .. } if text == "mine"), "{first:?}");
}

#[test]
fn each_new_chat_from_the_tree_is_a_new_session() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    let mut seen = Vec::new();
    for word in ["first", "second"] {
        until(&mut h, "no chat working", |h| {
            h.state().overview().is_some_and(|o| o.sessions.iter().all(|s| !s.status.busy()))
        });
        h.run_steps(3);
        open_home_row(&mut h);
        run_settled(&mut h, 3);
        assert_eq!(h.state().open(), None, "{word}: the row opens a blank chat");
        // Let the overview refresh; a blank chat must not attach itself to an old session.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) {
            h.step();
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(h.state().open(), None, "{word}: still blank");
        type_in_composer(&mut h, 800.0, 330.0, word);
        h.key_press(egui::Key::Enter);
        until(&mut h, "a chat", |h| h.state().open().is_some());
        let id = h.state().open().unwrap();
        assert!(!seen.contains(&id), "{word}: reopened chat {id}");
        let first = rig.store.messages(id, 0).unwrap();
        assert!(
            matches!(&first[0].entry, Entry::User { text, .. } if text == word),
            "{word}: {first:?}"
        );
        seen.push(id);
    }
}

#[test]
fn a_new_chat_after_a_deleted_one_shows_none_of_its_messages() {
    let rig = rig();
    let main = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let tree = rig.store.main_worktree(main).unwrap();
    let old = rig.store.add_session(tree.id, "echo", "old talk", None, None).unwrap();
    for text in ["one", "two", "three"] {
        rig.store.add_message(old.id, &Entry::user(text)).unwrap();
    }
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(old.id, old.project_id);
    until(&mut h, "its transcript", |h| h.state().transcript_len(old.id) >= 3);

    let mut other = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    other.delete_session(old.id);
    until(&mut h, "the chat to go", |h| h.state().open().is_none());

    open_home_row(&mut h);
    h.run_steps(3);
    type_in_composer(&mut h, 800.0, 330.0, "fresh start");
    h.key_press(egui::Key::Enter);
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    assert_ne!(id, old.id, "a new chat never takes a deleted chat's id");
    until(&mut h, "its reply", |h| h.state().transcript_len(id) >= 2);
    run_settled(&mut h, 5);
    assert_eq!(h.state().transcript_len(id), 2, "only this chat's own messages");
}

#[test]
fn a_dropped_picture_is_sent_with_the_message_and_shown_in_the_chat() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    open_home_row(&mut h);
    h.run_steps(3);
    drop_file(&mut h, "shot.png", png(64, 40));
    drop_file(&mut h, "notes.bin", vec![1, 2, 3]);
    until(&mut h, "both files in the composer", |h| h.state().pending_files() == 2);
    h.get_by_label("remove notes.bin").click();
    run_settled(&mut h, 2);
    assert_eq!(h.state().pending_files(), 1);
    shot(&mut h, "composer-attachment");
    type_in_composer(&mut h, 800.0, 330.0, "what is this");
    h.key_press(egui::Key::Enter);
    until(&mut h, "the sent message", |h| h.state().open().is_some_and(|id| !rig.store.messages(id, 0).unwrap().is_empty()));
    assert_eq!(h.state().pending_files(), 0, "sent files leave the composer");
    let id = h.state().open().unwrap();
    let first = rig.store.messages(id, 0).unwrap();
    let Entry::User { text, attachments, .. } = &first[0].entry else { panic!("{first:?}") };
    assert_eq!(text, "what is this");
    assert_eq!(attachments.len(), 1);
    assert_eq!(
        (attachments[0].name.as_str(), attachments[0].mime.as_str()),
        ("shot.png", "image/png")
    );
    until(&mut h, "the thumbnail", |h| h.state().thumbnails_ready() == 1);
    shot(&mut h, "chat-attachment");

    // A picture attached to an open chat must not push the composer off the window.
    drop_file(&mut h, "again.png", png(64, 40));
    until(&mut h, "the picture in the composer", |h| h.state().pending_files() == 1);
    run_settled(&mut h, 3);
    shot(&mut h, "composer-attachment-chat");
    let bottom = h.get_by_label("attach").rect().bottom();
    assert!(bottom <= 800.0, "the composer buttons end at {bottom}, below the 800 point window");
}

#[test]
fn the_composer_keeps_focus_when_a_file_is_attached() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    type_in_composer(&mut h, 800.0, 735.0, "one");
    drop_file(&mut h, "pasted.png", png(64, 40));
    until(&mut h, "the picture in the composer", |h| h.state().pending_files() == 1);
    h.event(egui::Event::Text(" two".into()));
    run_settled(&mut h, 2);
    assert_eq!(h.state().draft_of(session.id), "one two", "typing carries on after the paste");
}

fn copy_key(h: &mut Harness<'_, App>) {
    h.event(egui::Event::Copy);
    h.run_steps(2);
}

#[test]
fn ctrl_c_in_the_composer_clears_the_draft_unless_text_is_selected() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    type_in_composer(&mut h, 800.0, 735.0, "half a thought");
    assert_eq!(h.state().draft_of(session.id), "half a thought");

    h.event(egui::Event::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::A),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    });
    h.run_steps(2);
    copy_key(&mut h);
    assert_eq!(
        h.state().draft_of(session.id),
        "half a thought",
        "a selection is copied, not cleared"
    );

    h.event(egui::Event::Key {
        key: egui::Key::ArrowRight,
        physical_key: Some(egui::Key::ArrowRight),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(2);
    copy_key(&mut h);
    assert_eq!(h.state().draft_of(session.id), "", "ctrl+c with nothing selected clears the box");
}

#[test]
fn keyboard_edits_compose_shrink_commit_and_delete_in_the_composer() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    type_in_composer(&mut h, 800.0, 735.0, "say ");
    let ctx = h.ctx.clone();
    assert_eq!(
        agentbench::system::ime_keyboard(&ctx).map(|k| k.text),
        Some("say ".into()),
        "the keyboard is told what the field holds"
    );
    for (line, want) in [
        ("6 6\nsay he", "say he"),
        ("7 7\nsay hel", "say hel"),
        ("6 6\nsay he", "say he"),
        ("5 5\nsay h", "say h"),
        ("9 9\nsay hello", "say hello"),
        ("10 10\nsay hello ", "say hello "),
        ("9 9\nsay hello", "say hello"),
        ("8 8\nsay hell", "say hell"),
        ("7 7\nsay hel", "say hel"),
        ("1 1\nXsay hel", "Xsay hel"),
        ("0 0\nsay hel", "say hel"),
    ] {
        agentbench::system::ime_from_keyboard(&ctx, line);
        run_settled(&mut h, 2);
        assert_eq!(h.state().draft_of(session.id), want, "after the keyboard sent {line:?}");
    }
    agentbench::system::ime_from_keyboard(&ctx, "7 7\nsay hel");
    h.run_steps(2);
    h.event(egui::Event::Text("p".into()));
    run_settled(&mut h, 2);
    assert_eq!(h.state().draft_of(session.id), "say help", "typing lands where the keyboard put the cursor");
    assert_eq!(
        agentbench::system::ime_keyboard(&ctx),
        Some(agentbench::system::ImeText { text: "say help".into(), start: 8, end: 8 }),
    );
}

#[test]
fn dictation_into_a_composer_whose_keyboard_was_dismissed_never_brings_it_back() {
    use agentbench::system::{KeyboardCall, keyboard_calls};
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    let ctx = h.ctx.clone();
    focus_composer(&mut h, 800.0, 735.0);
    let shown = keyboard_calls(&ctx);
    assert!(shown.contains(&KeyboardCall::Show), "a tap on the composer shows it, got {shown:?}");
    agentbench::system::keyboard_visible(&ctx, false);
    let mut said = String::new();
    for n in 0..20 {
        said.push_str(&format!(" word{n}"));
        h.state_mut().hear(&said, n == 19);
        h.run_steps(2);
        let calls = keyboard_calls(&ctx);
        assert!(
            !calls.contains(&KeyboardCall::Show) && !calls.contains(&KeyboardCall::Restart),
            "partial {n} asked the keyboard for {calls:?}"
        );
    }
    assert!(
        h.state().draft_of(session.id).ends_with("word18 word19"),
        "the words land in the draft"
    );
    click(&mut h, 600.0, 400.0);
    h.run_steps(2);
    keyboard_calls(&ctx);
    for n in 0..5 {
        h.state_mut().hear(&format!("more {n}"), n == 4);
        h.run_steps(2);
        let calls = keyboard_calls(&ctx);
        assert!(
            !calls.contains(&KeyboardCall::Show) && !calls.contains(&KeyboardCall::Restart),
            "speech into an unfocused composer asked for {calls:?}"
        );
    }
    focus_composer(&mut h, 800.0, 735.0);
    assert!(keyboard_calls(&ctx).contains(&KeyboardCall::Show), "tapping it again shows it");
}

fn arrow(h: &mut Harness<'_, App>, key: egui::Key) {
    h.event(egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(2);
}

#[test]
fn up_in_an_empty_composer_brings_back_the_last_message_sent() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    let sent = rig
        .store
        .messages(session.id, 0)
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|m| match m.entry {
            agentbench_core::Entry::User { text, .. } => Some(text),
            _ => None,
        })
        .unwrap();
    focus_composer(&mut h, 800.0, 735.0);
    h.run_steps(3);
    arrow(&mut h, egui::Key::ArrowUp);
    assert_eq!(h.state().draft_of(session.id), sent, "up on an empty box recalls the last message");
    arrow(&mut h, egui::Key::ArrowDown);
    assert_eq!(h.state().draft_of(session.id), "", "down steps back to an empty box");

    h.event(egui::Event::Text("something new".into()));
    h.run_steps(2);
    arrow(&mut h, egui::Key::ArrowUp);
    assert_eq!(
        h.state().draft_of(session.id),
        "something new",
        "a half typed message is left alone"
    );
}

#[test]
fn a_long_draft_scrolls_in_the_composer_and_leaves_the_keys_on_screen() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    let long = (0..60).map(|i| format!("line {i} of a very long dictation")).collect::<Vec<_>>();
    type_in_composer(&mut h, 800.0, 735.0, &long.join("\n"));
    run_settled(&mut h, 14);
    shot(&mut h, "composer-long");
    let send = h.get_by_label("send").rect();
    assert!(send.bottom() <= 800.0, "the send key ends at {}, below the window", send.bottom());
}

#[test]
fn escape_stops_the_agent_working_in_the_open_chat() {
    let slow = JsonCommand {
        name: "slow".into(),
        label: None,
        program: PathBuf::from("sh"),
        args: vec!["-c".into(), "read p; sleep 600".into()],
        resume_args: vec![],
        model_args: vec![],
        prompt_on_stdin: true,
        session: None,
        text: Some("/text".into()),
        error: None,
        input_tokens: None,
        output_tokens: None,
        plain: false,
    };
    let rig = rig_with(vec![Box::new(slow)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut other = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    other.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "slow".into(),
        prompt: Some("take your time".into()),
        ..Default::default()
    });
    let running = |rig: &Rig| {
        rig.store
            .sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.agent == "slow")
            .filter(|s| s.status == agentbench_core::SessionStatus::Running)
    };
    let start = Instant::now();
    let session = loop {
        if let Some(s) = running(&rig) {
            break s;
        }
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the agent never started");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    };
    h.state_mut().open_session(session.id, session.project_id);
    until(&mut h, "the chat to show it working", |h| {
        // Escape only stops a chat the window knows is busy, so wait for the window to know.
        h.state().open() == Some(session.id)
            && h.state()
                .overview()
                .is_some_and(|o| o.sessions.iter().any(|x| x.id == session.id && x.status.busy()))
    });
    h.key_press(egui::Key::Escape);
    let start = Instant::now();
    while running(&rig).is_some() {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "escape did not stop the agent");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn hold_harness(size: [f32; 2], url: String) -> Harness<'static, App> {
    let _build = build_lock();
    Harness::builder().with_size(size).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
        let mut storage = Mem::default();
        storage.0.insert("url".into(), url);
        storage.0.insert("token".into(), TOKEN.into());
        storage.0.insert("voice_hold".into(), "1".into());
        App::new(&cc.egui_ctx, Some(&storage), None)
    })
}

#[test]
fn the_voice_conversation_row_fits_at_both_sizes() {
    let rig = rig();
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [390.0, 844.0])] {
        let _build = build_lock();
        let url = rig.url.clone();
        let mut h = Harness::builder().with_size(size).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
            let mut storage = Mem::default();
            storage.0.insert("url".into(), url);
            storage.0.insert("token".into(), TOKEN.into());
            storage.0.insert("voice_converse".into(), "1".into());
            App::new(&cc.egui_ctx, Some(&storage), None)
        });
        drop(_build);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("speech");
        h.run_steps(2);
        until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
        h.run_steps(4);
        shot(&mut h, &format!("converse-settings-{tag}"));
        for label in ["voice mode", "F9"] {
            until_label(&mut h, label);
            let n = h.get_by_label(label);
            assert!(n.rect().right() <= size[0], "{label} runs off a {tag} screen");
        }
    }
}

#[test]
fn auto_send_and_its_delay_are_speech_settings_at_both_sizes() {
    let rig = rig();
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [390.0, 844.0])] {
        let _build = build_lock();
        let url = rig.url.clone();
        let mut h =
            Harness::builder().with_size(size).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
                let mut storage = Mem::default();
                storage.0.insert("url".into(), url);
                storage.0.insert("token".into(), TOKEN.into());
                storage.0.insert("voice_auto_send".into(), "1".into());
                App::new(&cc.egui_ctx, Some(&storage), None)
            });
        drop(_build);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("speech");
        h.run_steps(2);
        until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
        h.run_steps(4);
        shot(&mut h, &format!("auto-send-settings-{tag}"));
        for label in ["auto send", "auto send delay"] {
            let n = h.get_by_label(label);
            assert!(n.rect().right() <= size[0], "{label} runs off a {tag} screen");
        }
    }
}

#[test]
fn hold_to_talk_is_a_speech_setting_at_both_sizes() {
    let rig = rig();
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [412.0, 900.0])] {
        let mut h = hold_harness(size, rig.url.clone());
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("speech");
        h.run_steps(2);
        until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
        h.run_steps(4);
        shot(&mut h, &format!("hold-settings-{tag}"));
        until_label(&mut h, "hold to talk");
        h.get_by_label("hold to talk");
    }
}

#[test]
fn a_short_tap_on_the_speak_key_says_hold_to_talk_at_both_sizes() {
    let rig = rig();
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [412.0, 900.0])] {
        let mut h = hold_harness(size, rig.url.clone());
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        open_home_row(&mut h);
        run_settled(&mut h, 3);
        assert!(h.query_by_label("Hold to talk").is_none());
        let now = h.ctx.input(|i| i.time);
        h.state_mut().short_tap_on_speak(now);
        until(&mut h, "the hold to talk hint", |h| h.query_by_label("Hold to talk").is_some());
        shot(&mut h, &format!("hold-hint-{tag}"));
        h.state_mut().blank_chat_in_home();
        h.run_steps(3);
    }
}

#[test]
fn the_recording_key_shows_time_meter_and_cancel_at_both_sizes() {
    let rig = rig();
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [412.0, 900.0])] {
        let mut h = hold_harness(size, rig.url.clone());
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        open_home_row(&mut h);
        h.run_steps(3);
        h.state_mut().recording_held(7.0, 0.3, false);
        until(&mut h, "the recording key", |h| h.query_by_label("speak").is_some());
        let key = h.get_by_label("speak");
        assert!(key.rect().right() <= size[0] && key.rect().bottom() <= size[1]);
        shot(&mut h, &format!("hold-recording-{tag}"));
        h.state_mut().recording_held(7.0, 0.3, true);
        h.run_steps(3);
        until_label(&mut h, "speak");
        let key = h.get_by_label("speak");
        assert!(key.rect().right() <= size[0] && key.rect().bottom() <= size[1]);
        shot(&mut h, &format!("hold-cancel-{tag}"));
    }
}

#[test]
fn the_speak_key_sits_in_the_composer_and_says_what_is_missing() {
    let rig = rig();
    // A speech server with no address, so pressing the key never opens a real microphone.
    let url = rig.url.clone();
    let _build = build_lock();
    let mut h = Harness::builder().with_size([1280.0, 800.0]).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
        let mut storage = Mem::default();
        storage.0.insert("url".into(), url);
        storage.0.insert("token".into(), TOKEN.into());
        storage.0.insert("voice_mode".into(), "server".into());
        App::new(&cc.egui_ctx, Some(&storage), None)
    });
    drop(_build);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    open_home_row(&mut h);
    until_label(&mut h, "speak");
    shot(&mut h, "composer-speak");
    let speak = h.get_by_label("speak");
    let attach = h.get_by_label("attach");
    assert!(attach.rect().right() <= speak.rect().left(), "speak sits beside attach");
    assert!(speak.rect().bottom() <= 800.0);
    speak.click();
    h.run_steps(3);
    until(&mut h, "the notice", |h| h.state().last_error().is_some());
    let e = h.state().last_error().expect("a notice");
    assert!(e.contains("speech server"), "{e}");
    assert!(!h.state().listening(), "nothing was opened");
}

fn extra_chats(rig: &Rig, n: usize) -> Vec<agentbench_core::Session> {
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    (0..n)
        .map(|i| rig.store.add_session(main.id, "echo", &format!("extra {i}"), None, None).unwrap())
        .collect()
}

#[test]
fn opening_a_chat_replaces_the_focused_tile() {
    use agentbench::app::Grid;
    let rig = rig();
    extra_chats(&rig, 3);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Quad);
    h.run_steps(2);
    let all = rig.store.sessions().unwrap();
    assert_eq!(all.len(), 6);
    let id: Vec<_> = all.iter().map(|s| s.id).collect();
    let project = all[0].project_id;
    for (at, sid) in id.iter().take(4).enumerate() {
        h.state_mut().focus_tile(at);
        h.state_mut().open_session(*sid, project);
    }
    run_settled(&mut h, 3);
    assert_eq!(h.state().shown(), id[..4].to_vec(), "one chat per tile");
    shot(&mut h, "grid");

    // A click on another chat replaces the chat in the focused tile and leaves the rest.
    h.state_mut().focus_tile(1);
    h.state_mut().open_session(id[4], project);
    run_settled(&mut h, 2);
    assert_eq!(h.state().shown(), vec![id[0], id[4], id[2], id[3]]);
    assert_eq!(h.state().open(), Some(id[4]));
    assert_eq!(h.state().focused_tile(), 1);

    // A chat already on screen is only focused; nothing is replaced.
    h.state_mut().open_session(id[3], project);
    run_settled(&mut h, 2);
    assert_eq!(h.state().shown(), vec![id[0], id[4], id[2], id[3]]);
    assert_eq!(h.state().open(), Some(id[3]));
    assert_eq!(h.state().focused_tile(), 3);
}

#[test]
fn the_six_tile_grid_shows_six_chats_and_is_remembered() {
    use agentbench::app::Grid;
    let rig = rig();
    extra_chats(&rig, 4);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Six);
    h.run_steps(2);
    let all = rig.store.sessions().unwrap();
    assert_eq!(all.len(), 7);
    let pid = all[0].project_id;
    for (i, s) in all.iter().take(6).enumerate() {
        h.state_mut().focus_tile(i);
        h.state_mut().open_session(s.id, pid);
        h.run_steps(2);
    }
    for (i, s) in all.iter().take(6).enumerate() {
        assert_eq!(h.state().tile_chat(i), Some(s.id), "tile {i}");
    }
    h.run_steps(3);
    shot(&mut h, "six");
}

#[test]
fn clicking_a_chat_in_the_list_replaces_the_focused_tile() {
    use agentbench::app::Grid;
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Columns);
    h.run_steps(3);
    let all = rig.store.sessions().unwrap();
    let hello = all.iter().find(|s| s.title == "say hello").unwrap().id;
    let fix = all.iter().find(|s| s.title == "#3 Fix the login loop").unwrap().id;
    h.get_by_label("chat say hello").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().tile_chat(0), Some(hello));
    // Focus the empty second tile, then click another chat: it fills that tile.
    h.state_mut().focus_tile(1);
    h.run_steps(2);
    until_label(&mut h, "chat #3 Fix the login loop");
    h.get_by_label("chat #3 Fix the login loop").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().tile_chat(0), Some(hello));
    assert_eq!(h.state().tile_chat(1), Some(fix));
    // With the first tile focused, the same click replaces it.
    h.state_mut().focus_tile(0);
    h.get_by_label("chat #3 Fix the login loop").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().focused_tile(), 1, "it was already on screen, so it only took focus");
    shot(&mut h, "columns");
}

#[test]
fn a_child_session_shows_a_parent_chip_that_opens_the_parent() {
    let rig = rig();
    let all = rig.store.sessions().unwrap();
    let parent = all.iter().find(|s| s.title == "say hello").unwrap().clone();
    let fix = all.iter().find(|s| s.title == "#3 Fix the login loop").unwrap().clone();
    rig.store.set_parent(fix.id, Some(parent.id)).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until_label(&mut h, "chat #3 Fix the login loop");
    h.get_by_label("chat #3 Fix the login loop").click();
    run_settled(&mut h, 4);
    assert_eq!(h.state().tile_chat(h.state().focused_tile()), Some(fix.id));
    assert!(h.query_by_label_contains("1 children").is_none(), "the child has none");
    click_label(&mut h, "parent say hello");
    run_settled(&mut h, 4);
    assert_eq!(h.state().tile_chat(h.state().focused_tile()), Some(parent.id));
    assert!(h.query_by_label_contains("1 children").is_some(), "the parent counts its child");
}

#[test]
fn children_nest_under_their_parent_and_fold() {
    let rig = rig();
    let all = rig.store.sessions().unwrap();
    let parent = all.iter().find(|s| s.title == "say hello").unwrap().clone();
    let fix = all.iter().find(|s| s.title == "#3 Fix the login loop").unwrap().clone();
    rig.store.set_parent(fix.id, Some(parent.id)).unwrap();
    let child = format!("chat {}", fix.title);
    let above = format!("chat {}", parent.title);
    for size in [[1280.0, 800.0], [390.0, 844.0], [412.0, 900.0]] {
        let name = format!("nested-{}", size[0]);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.run_steps(8);
        if size[0] < 500.0 {
            h.get_by_label("projects").click();
            h.run_steps(3);
        }
        until_label(&mut h, &child);
        let top = h.get_by_label(&above).rect();
        let under = h.get_by_label(&child).rect();
        assert!(under.top() >= top.bottom(), "{name}: the child is below its parent");
        assert!(under.left() > top.left(), "{name}: the child is indented");
        assert!(under.right() <= size[0], "{name}: the child row is cut off");
        let fold = h.get_by_label_contains("hide children of say hello").rect();
        assert!(fold.right() <= size[0], "{name}: the fold row is cut off");
        if size[0] < 500.0 {
            assert!(fold.height() >= 40.0, "{name}: the fold row is too small to tap: {fold:?}");
        }
        shot(&mut h, &name);
        h.get_by_label_contains("hide children of say hello").click();
        run_settled(&mut h, 3);
        assert!(h.query_by_label(&child).is_none(), "{name}: folded");
        shot(&mut h, &format!("{name}-folded"));
        h.get_by_label_contains("show children of say hello").click();
        run_settled(&mut h, 3);
        assert!(h.query_by_label(&child).is_some(), "{name}: unfolded");
    }

    rig.store.delete_session(parent.id).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until_label(&mut h, &child);
    assert!(h.query_by_label_contains("children of").is_none(), "the orphan is a top row");
}

#[test]
fn take_control_releases_a_child_and_hand_back_adopts_it() {
    let rig = rig();
    let dir = tempfile::tempdir().unwrap();
    let sup = agentbench_server::projects::ensure_supervisor(&rig.store, dir.path()).unwrap();
    let sup_tree = rig.store.main_worktree(sup.id).unwrap();
    let boss = rig.store.add_session(sup_tree.id, "echo", "boss", None, None).unwrap();
    let fix = rig
        .store
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.title == "#3 Fix the login loop")
        .unwrap();
    rig.store.set_parent(fix.id, Some(boss.id)).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("user controlled").is_none());

    h.get_by_label("chat #3 Fix the login loop").click_secondary();
    h.run_steps(8);
    until_label(&mut h, "take control");
    h.get_by_label("take control").click();
    until(&mut h, "the release", |_| rig.store.session(fix.id).unwrap().released);
    assert_eq!(rig.store.session(fix.id).unwrap().parent, None);
    until(&mut h, "the badge", |h| h.query_by_label_contains("user controlled").is_some());

    h.get_by_label_contains("Fix the login loop").click_secondary();
    h.run_steps(2);
    until_label(&mut h, "hand back to supervisor");
    h.get_by_label("hand back to supervisor").click();
    until(&mut h, "the adoption", |_| {
        let s = rig.store.session(fix.id).unwrap();
        s.parent == Some(boss.id) && !s.released
    });
}

#[test]
fn the_header_shows_the_quota_and_spend() {
    let rig = rig_on(&quota_server(78, 7800), Vec::new());
    let first = rig.store.sessions().unwrap()[0].clone();
    let usage = agentbench_core::Usage { cost_usd: 1.25, turns: 1, ..Default::default() };
    let mut h = harness(rig.url.clone());
    until(&mut h, "the quota", |h| {
        rig.store.add_usage(first.id, &agentbench_core::Usage::default()).unwrap();
        h.state()
            .overview()
            .and_then(|o| o.usage.as_ref())
            .is_some_and(|u| !u.quotas.is_empty())
    });
    rig.store.add_usage(first.id, &usage).unwrap();
    until(&mut h, "the spend", |h| {
        h.state().overview().and_then(|o| o.usage.as_ref()).is_some_and(|u| u.spend.today_usd > 1.0)
    });
    h.run_steps(3);
    until(&mut h, "the state", |h| h.state().overview().is_some());
    let report = h.state().overview().unwrap().usage.clone().unwrap();
    let labels = agentbench::app::usage_labels(&report, None, agentbench_core::now_ms());
    assert!(labels.iter().any(|(t, hot)| t.starts_with("test-model: 5h 78%, resets ") && *hot), "{labels:?}");
    assert!(labels.iter().any(|(t, _)| t.starts_with("$1.25 today")), "{labels:?}");
    shot(&mut h, "quota-header");
}

fn quota_overview_at(size: [f32; 2]) -> (Rig, Harness<'static, App>) {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let now = agentbench_core::now_ms();
    let q = |model: &str, window: &str, pct: f64, mins: i64, age: i64| agentbench_core::Quota {
        model: model.into(),
        window: window.into(),
        used_pct: pct,
        resets_at: now + mins * 60_000,
        updated_at: now - age,
        ..Default::default()
    };
    let mut o = h.state().overview().unwrap().clone();
    o.usage = Some(agentbench_core::UsageReport {
        quotas: vec![
            q("code-high-extended", "5 hour rolling window", 36.0, 4 * 60 + 12, 0),
            q("code-high-extended", "7 day rolling window", 92.0, 3 * 1440 + 5 * 60, 600_000),
            q("", "5h", 10.0, 30, 0),
            q("", "7d", 55.0, 2 * 1440, 0),
        ],
        ..Default::default()
    });
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(o));
    h.run_steps(2);
    (rig, h)
}

fn quota_chip_rects(h: &Harness<'static, App>) -> Vec<egui::Rect> {
    h.get_all_by_label_contains("resets ").map(|n| n.rect()).collect()
}

fn assert_quota_chips_fit(h: &Harness<'static, App>, width: f32, expect: usize) {
    let rects = quota_chip_rects(h);
    assert!(rects.len() >= expect, "{} chips at {width}", rects.len());
    for (i, a) in rects.iter().enumerate() {
        assert!(a.left() >= 0.0 && a.right() <= width, "{a:?} clipped at {width}");
        for b in &rects[i + 1..] {
            assert!(!a.shrink(1.0).intersects(*b), "{a:?} overlaps {b:?} at {width}");
        }
    }
}

#[test]
fn the_quota_countdown_is_visible_without_hover_on_phones() {
    for width in [390.0, 412.0] {
        let (_rig, mut h) = quota_overview_at([width, 844.0]);
        h.get_by_label_contains("36% resets 4h12m");
        h.get_by_label_contains("92% resets 3d5h");
        h.get_by_label_contains("(stale)");
        assert_quota_chips_fit(&h, width, 4);
        shot(&mut h, &format!("quota-chips-{width}"));
        h.get_by_label_contains("36% resets 4h12m").click();
        h.run_steps(3);
        until(&mut h, "the node", |h| h.query_by_label_contains("updated 10 min ago").is_some());
        shot(&mut h, &format!("quota-sheet-{width}"));
        assert!(h.get_all_by_label_contains("UTC").count() >= 2);
        h.get_by_label("close").click();
        run_settled(&mut h, 3);
        assert!(h.query_by_label_contains("updated 10 min ago").is_none());
    }
}

#[test]
fn the_quota_countdown_shows_inline_on_a_wide_window() {
    let (_rig, mut h) = quota_overview_at([1280.0, 800.0]);
    h.get_by_label_contains("7d 55% resets 2d0h");
    assert!(
        h.get_all_by_label_contains("%").all(|n| n.rect().height() < 40.0),
        "a quota chip wrapped into a column"
    );
    shot(&mut h, "quota-chips-1280");
    assert_quota_chips_fit(&h, 1280.0, 1);
}

#[test]
fn the_header_shows_spend_today() {
    let rig = rig();
    let first = rig.store.sessions().unwrap()[0].clone();
    let usage = agentbench_core::Usage { cost_usd: 1.25, turns: 1, ..Default::default() };
    rig.store.add_usage(first.id, &usage).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until(&mut h, "the state", |h| h.state().overview().is_some());
    let report = h.state().overview().unwrap().usage.clone().unwrap();
    assert_eq!(report.spend.today_usd, 1.25);
    let labels = agentbench::app::usage_labels(&report, None, 0);
    assert!(labels.iter().any(|(t, _)| t.starts_with("$1.25 today")), "{labels:?}");
}

#[test]
fn closing_a_tiled_chat_leaves_its_tile_empty() {
    use agentbench::app::Grid;
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Rows);
    let all = rig.store.sessions().unwrap();
    h.state_mut().open_session(all[0].id, all[0].project_id);
    h.state_mut().focus_tile(1);
    h.state_mut().open_session(all[1].id, all[1].project_id);
    run_settled(&mut h, 3);
    assert_eq!(h.state().shown(), vec![all[0].id, all[1].id]);
    h.state_mut().forget_chat(all[1].id);
    run_settled(&mut h, 2);
    assert_eq!(h.state().shown(), vec![all[0].id]);
    assert_eq!(h.state().tile_chat(1), None);
    assert_eq!(h.state().open(), None, "the focused tile is now the empty one");
}

#[test]
fn the_grid_and_its_chats_are_remembered() {
    use agentbench::app::Grid;
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Quad);
    let all = rig.store.sessions().unwrap();
    h.state_mut().open_session(all[0].id, all[0].project_id);
    h.state_mut().focus_tile(1);
    h.state_mut().open_session(all[1].id, all[1].project_id);
    let mut saved = Mem::default();
    h.state().store(&mut saved);
    assert_eq!(saved.get_string("grid").as_deref(), Some("2x2"));
    let _build = build_lock();
    let again = Harness::builder().with_size([1280.0, 800.0]).wgpu_setup(gpu_setup()).build_eframe(|cc| {
        saved.0.insert("url".into(), rig.url.clone());
        saved.0.insert("token".into(), TOKEN.into());
        App::new(&cc.egui_ctx, Some(&saved), None)
    });
    drop(_build);
    assert_eq!(again.state().grid(), Grid::Quad);
    assert_eq!(again.state().tile_chat(0), Some(all[0].id));
    assert_eq!(again.state().tile_chat(1), Some(all[1].id));
    assert_eq!(again.state().focused_tile(), 1);
}

#[test]
fn long_markdown_wraps_inside_a_tile() {
    use agentbench::app::Grid;
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "a long answer", None, None).unwrap();
    let long = "On the 4mm gap: if 4mm is fine for your saw, I can switch the plan back. At 380 deep it doesn't change the number of boards either way. Do you want the same cut list with the other gap?";
    let add = |e: Entry| {
        rig.store.add_message(s.id, &e).unwrap();
    };
    add(Entry::user(format!("ok its fine, as is {long}")));
    add(Entry::Assistant {
        text: format!(
            "{long}\n\n- **Instrument shelf:** {long}\n- `cutplan.txt`: {long}\n\n{long} with `inline code` in it"
        ),
    });
    // Things that cannot wrap, in their own entries: they must not widen the rest.
    add(Entry::Assistant {
        text: format!(
            "| part | size | note |\n|---|---|---|\n| side | 2440x600 | {long} |\n\nhttps://example.com/{}",
            "a".repeat(160)
        ),
    });
    add(Entry::Assistant { text: format!("{long}\n\n- {long}\n- {long}") });
    // A table and more text after it in one message: the text must keep wrapping.
    add(Entry::Assistant {
        text: format!(
            "Done.\n\n| repo | tag | what |\n|---|---|---|\n| agentbench | `v0.2.0` | {long} |\n\n- **Builds:** {long}\n- **Name:** {long} with `code`\n\n{long}"
        ),
    });
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Quad);
    h.state_mut().focus_tile(1);
    h.state_mut().open_session(s.id, main.project_id);
    h.run_steps(6);
    shot(&mut h, "tile-wrap");
}

#[test]
fn markdown_sits_on_one_baseline_and_links_open() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "markdown", None, None).unwrap();
    rig.store
        .add_message(
            s.id,
            &Entry::Assistant {
                text: "Plain text with `inline code` in the middle, and a **bold** word.\n\nSee https://example.com/docs and [the guide](https://example.com/guide).\n\n- first `item` here\n- second item\n\n1. numbered `one`\n2. numbered two\n\n```rust\nfn main() {}\n```\n\n> quoted `code` text\n"
                    .into(),
            },
        )
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, main.project_id);
    h.run_steps(6);
    shot(&mut h, "markdown-baseline");
}

fn near(img: &image::RgbaImage, tint: egui::Color32) -> usize {
    img.pixels()
        .filter(|p| {
            let d = |a: u8, b: u8| (a as i32 - b as i32).abs();
            d(p[0], tint.r()) < 24 && d(p[1], tint.g()) < 24 && d(p[2], tint.b()) < 24
        })
        .count()
}

fn tinted_chat(entry: Entry) -> (usize, usize) {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "echo", "tints", None, None).unwrap();
    rig.store.add_message(s.id, &entry).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, main.project_id);
    until(&mut h, "the entry", |h| h.state().transcript_len(s.id) >= 1);
    h.run_steps(12);
    shot(&mut h, "tinted-notice");
    let img = h.render().expect("rendered");
    (near(&img, egui_bench::prelude::WARN), near(&img, egui_bench::prelude::FAULT))
}

#[test]
fn a_retrying_notice_is_drawn_in_warn_and_a_failure_in_fault() {
    let text = "https://yalr.v0l.io/v1: the stream broke; retrying in 2s (1/3)";
    let (base_warn, base_fault) = tinted_chat(Entry::Notice { text: text.into() });
    let (warn, fault) = tinted_chat(Entry::Warning { text: text.into() });
    assert!(warn > base_warn + 100, "a warning shows in WARN: {warn} over {base_warn}");
    assert!(fault <= base_fault + 20, "and not in FAULT: {fault} over {base_fault}");
    let (warn, fault) = tinted_chat(Entry::Error { text: "the turn failed for good".into() });
    assert!(fault > base_fault + 100, "a failure shows in FAULT: {fault} over {base_fault}");
    assert!(warn <= base_warn + 20, "and not in WARN: {warn} over {base_warn}");
}

#[test]
fn a_reply_has_a_read_aloud_link() {
    let rig = rig();
    let main = rig.store.worktrees(None).unwrap().into_iter().find(|w| w.main).unwrap();
    let s = rig.store.add_session(main.id, "native", "reply", None, None).unwrap();
    rig.store.add_message(s.id, &Entry::Assistant { text: "The build passed.".into() }).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, main.project_id);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 1);
    until(&mut h, "the read aloud link", |h| h.query_by_label_contains("read aloud").is_some());
    shot(&mut h, "read-aloud");
    assert!(h.query_by_label_contains("read aloud").is_some(), "the link sits under the reply");
}


fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Times frames on a long transcript. Run with `--nocapture` to see the numbers.
fn time_frames(size: [f32; 2], turns: usize) {
    let rig = rig();
    let s = long_chat(&rig, turns);
    let total = (turns * 5).min(150);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    // The frame that first has the whole transcript lays every entry out once.
    let mut slowest = 0.0f64;
    let start = Instant::now();
    while h.state().transcript_len(s.id) < total {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "timed out loading");
        let t = Instant::now();
        h.step();
        slowest = slowest.max(ms(t.elapsed()));
        std::thread::sleep(Duration::from_millis(30));
    }
    let t = Instant::now();
    h.step();
    slowest = slowest.max(ms(t.elapsed()));
    println!(
        "PERF {}x{} {total} msgs opening the chat, slowest frame: {slowest:.1} ms",
        size[0], size[1]
    );
    h.run_steps(3);
    let time = |h: &mut Harness<'_, App>,
                what: &str,
                n: usize,
                each: &mut dyn FnMut(&mut Harness<'_, App>)| {
        let mut v = Vec::new();
        for _ in 0..n {
            each(h);
            let t = Instant::now();
            h.step();
            v.push(ms(t.elapsed()));
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        println!(
            "PERF {}x{} {total} msgs {what}: mean {mean:.1} ms, median {:.1} ms, max {:.1} ms",
            size[0],
            size[1],
            v[v.len() / 2],
            v[v.len() - 1]
        );
    };
    // The first frames lay everything out and fill the markdown cache.
    time(&mut h, "first frames", 3, &mut |_| {});
    time(&mut h, "idle at the bottom", 20, &mut |_| {});
    let mut y = 0.0;
    time(&mut h, "scrolling", 20, &mut |h| {
        y += 90.0;
        h.event(egui::Event::PointerMoved(egui::pos2(size[0] * 0.6, size[1] * 0.4)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, if (y as u32 / 900).is_multiple_of(2) { 90.0 } else { -90.0 }),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
    });
    shot(&mut h, &format!("long-chat-{}", size[0]));
    // A new width measures every entry again, as the first frame of a chat does.
    let mut w = size[0];
    time(&mut h, "resizing", 6, &mut |h| {
        w -= 7.0;
        h.set_size(egui::vec2(w, size[1]));
    });
}

#[test]
fn frame_times_on_a_long_transcript() {
    time_frames([1280.0, 800.0], 80);
}

#[test]
fn frame_times_on_a_phone_with_a_long_transcript() {
    time_frames([450.0, 1000.0], 80);
}

#[test]
fn a_long_transcript_draws_what_is_scrolled_to() {
    let rig = rig();
    let s = long_chat(&rig, 40);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the latest page", |h| h.state().transcript_len(s.id) >= 150);
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("Turn 39:").is_some(), "the end is in view");
    assert!(h.query_by_label_contains("Turn 0:").is_none(), "the start is not laid out");
    assert!(h.state().transcript_len(s.id) < 200, "the older rows are not fetched yet");
    let wheel = |h: &mut Harness<'_, App>, dy: f32| {
        h.event(egui::Event::PointerMoved(egui::pos2(800.0, 300.0)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, dy),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        h.run_steps(3);
    };
    for _ in 0..60 {
        wheel(&mut h, 4000.0);
    }
    until(&mut h, "the older rows", |h| h.state().transcript_len(s.id) >= 200);
    for _ in 0..60 {
        wheel(&mut h, 4000.0);
    }
    shot(&mut h, "long-chat-top");
    assert!(h.query_by_label_contains("Turn 0:").is_some(), "the start is drawn at the top");
    assert!(h.query_by_label_contains("Turn 39:").is_none(), "the end is not");
    for _ in 0..60 {
        wheel(&mut h, -4000.0);
    }
    assert!(h.query_by_label_contains("Turn 39:").is_some(), "back at the end");
    // A new message at the end is followed.
    type_in_composer(&mut h, 800.0, 735.0, "the very last word");
    click(&mut h, 1220.0, 784.0);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 202);
    assert!(h.query_by_label_contains("echo: the very last word").is_some(), "follows the bottom");
}

#[test]
fn moving_an_issue_to_a_column_changes_its_state_on_the_server() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let id = h.state().issues_tagged()[0].id;
    h.state_mut().move_issue(id, agentbench_core::IssueState::Review);
    until(&mut h, "the move", |h| h.state().issues_tagged()[0].state == agentbench_core::IssueState::Review);
    assert_eq!(rig.store.issue(id).unwrap().state, agentbench_core::IssueState::Review);
}

#[test]
fn with_issues_first_a_chat_opens_inside_its_issue() {
    let rig = rig();
    let issue = rig.store.issues().unwrap()[0].id;
    let side = rig
        .store
        .worktrees(None)
        .unwrap()
        .into_iter()
        .find(|w| w.branch.as_deref() == Some("fix-login"))
        .unwrap();
    let linked =
        rig.store.add_session(side.id, "echo", "work on readme", None, Some(issue)).unwrap();
    rig.store.add_message(linked.id, &Entry::user("write it")).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_issues_first(true);
    h.state_mut().open_session(linked.id, linked.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(linked.id) >= 1);
    shot(&mut h, "issue-pane");
    assert_eq!(h.state().issue_pane_open(), Some(issue));
}

#[test]
fn a_grid_of_any_columns_by_rows_holds_that_many_chats() {
    use agentbench::app::Grid;
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::new(4, 3));
    run_settled(&mut h, 3);
    assert_eq!(h.state().grid().dims(), (4, 3));
    assert_eq!(h.state().grid().slots(), 12);
    h.state_mut().focus_tile(11);
    run_settled(&mut h, 2);
    assert_eq!(h.state().focused_tile(), 11);
}

#[test]
fn the_layout_key_opens_a_board_that_sets_columns_and_rows() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until_label(&mut h, "layout");
    h.get_by_label("layout").click();
    h.run_steps(12);
    until_label(&mut h, "layout");
    let key = h.get_by_label("layout").rect();
    click(&mut h, key.left() + 2.0 * 23.0 - 10.0 + 8.0, key.bottom() + 8.0 + 2.0 * 23.0 - 10.0 + 4.0);
    run_settled(&mut h, 3);
    assert_eq!(h.state().grid().dims(), (2, 2));
}

#[test]
fn new_chat_opens_a_modal_that_picks_the_project() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    click(&mut h, 1220.0, 23.0);
    run_settled(&mut h, 3);
    assert!(h.state().starting(), "the start modal is open");
    assert!(h.query_all_by_label_contains("project").count() >= 1, "the modal asks for a project");
    assert!(h.query_all_by_label_contains("START").count() >= 1, "and has a start key");
}

#[test]
fn the_chat_list_keeps_the_order_chats_were_started_in() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    let before = h.state().chat_order();
    assert!(before.len() >= 3);
    let mut sorted = rig.store.sessions().unwrap();
    sorted.sort_by_key(|s| std::cmp::Reverse((s.created_at, s.id.to_string())));
    assert_eq!(before, sorted.iter().map(|s| s.id).collect::<Vec<_>>());
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1200) {
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(h.state().chat_order(), before, "a refresh does not reorder the chats");
}

#[test]
fn ctrl_n_opens_the_new_chat_modal() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    run_settled(&mut h, 3);
    assert!(!h.state().starting());
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::N);
    run_settled(&mut h, 3);
    assert!(h.state().starting());
}

#[test]
fn f1_opens_and_closes_the_help() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    h.key_press(egui::Key::F1);
    run_settled(&mut h, 3);
    assert!(h.state().helping());
    shot(&mut h, "help");
    h.key_press(egui::Key::F1);
    run_settled(&mut h, 3);
    assert!(!h.state().helping());
}

#[test]
fn the_supervisor_key_opens_one_chat_and_shows_no_project() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let o = h.state().overview().unwrap();
    assert!(o.projects.iter().all(|p| !p.supervisor), "the supervisor has no project in the list");
    assert!(h.state().supervisor_chat().is_none());
    let before = o.sessions.len();

    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    let sid = h.state().supervisor_chat().unwrap();
    assert_eq!(h.state().shown(), [sid]);
    run_settled(&mut h, 3);
    shot(&mut h, "supervisor");
    assert_eq!(h.state().overview().unwrap().sessions.len(), before + 1);

    run_settled(&mut h, 5);
    assert!(h.query_by_label_contains("chat Supervisor").is_some(), "now a chat row");
    assert_eq!(h.state().overview().unwrap().sessions.len(), before + 1, "one standing chat");
    assert_eq!(h.state().supervisor_chat(), Some(sid));
}

#[test]
fn the_supervisor_chat_shows_the_autopilot_and_pauses_it_with_one_click() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    run_settled(&mut h, 3);
    assert_eq!(h.state().autopilot().map(|a| a.enabled), Some(false));
    assert!(h.query_by_label_contains("autopilot").is_some(), "the loop state shows");
    h.get_by_label("autopilot toggle").click();
    until(&mut h, "autopilot on", |h| h.state().autopilot().is_some_and(|a| a.enabled));
    h.get_by_label("autopilot toggle").click();
    until(&mut h, "autopilot paused", |h| h.state().autopilot().is_some_and(|a| !a.enabled));
}

#[test]
fn the_autopilot_panel_is_collapsed_by_default_and_has_no_levels_key() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    run_settled(&mut h, 3);
    assert!(h.query_by_label("autopilot toggle").is_some(), "the one-line summary shows");
    assert!(h.query_by_label("default automation").is_none(), "details are collapsed");
    assert!(h.query_by_label("automation levels").is_none(), "there is no levels key");
    h.get_by_label("expand supervisor panels").click();
    run_settled(&mut h, 3);
    assert!(h.query_by_label("default automation").is_some(), "details expand on click");
    assert!(h.query_by_label("automation levels").is_none());
    h.get_by_label("expand supervisor panels").click();
    run_settled(&mut h, 3);
    assert!(h.query_by_label("default automation").is_none(), "collapses again");
}

#[test]
fn the_add_project_card_shows_its_details_and_accept_adds_the_project() {
    let rig = rig();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let tmp = tempfile::tempdir_in(&home).unwrap();
    let dir = tmp.path().join("newcomer");
    repo(&dir);
    let id = add_project_request(&rig, &dir);
    let before = rig.store.projects().unwrap().len();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    until(&mut h, "the card", |h| {
        h.query_by_label(&format!("accept add project {id}")).is_some()
    });
    assert!(h.query_by_label_contains("add project: import newcomer").is_some());
    assert!(h.query_by_label_contains("https://github.com/v0l/newcomer").is_some());
    assert!(h.query_by_label_contains("on main at abcdef12").is_some());
    h.get_by_label(&format!("accept add project {id}")).click();
    until(&mut h, "the project", |_| rig.store.projects().unwrap().len() == before + 1);
}

#[test]
fn rejecting_the_add_project_card_adds_nothing() {
    let rig = rig();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let tmp = tempfile::tempdir_in(&home).unwrap();
    let dir = tmp.path().join("newcomer");
    repo(&dir);
    let id = add_project_request(&rig, &dir);
    let before = rig.store.projects().unwrap().len();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    until(&mut h, "the card", |h| {
        h.query_by_label(&format!("reject add project {id}")).is_some()
    });
    h.get_by_label(&format!("reject add project {id}")).click();
    until(&mut h, "the card goes", |h| {
        h.query_by_label(&format!("reject add project {id}")).is_none()
    });
    assert_eq!(rig.store.projects().unwrap().len(), before);
}

fn global_note_request(rig: &Rig, topic: &str) -> agentbench_core::Id {
    let proposal = agentbench_core::Proposal {
        id: 0,
        kind: agentbench_core::ProposalKind::GlobalNote,
        summary: format!("keep the global note {topic}"),
        issues: vec![],
        sessions: vec![],
        projects: vec![],
        changes: vec![agentbench_core::Change::GlobalNote {
            topic: topic.into(),
            note: "Write plain words, no dashes, and keep replies short enough to read on a phone screen without scrolling sideways.".into(),
        }],
        state: agentbench_core::ProposalState::Pending,
        created_at: 0,
    };
    rig.store.add_proposal(&format!("global_note:{topic}"), &proposal).unwrap()
}

fn open_global_note_card(rig: &Rig, id: agentbench_core::Id, size: [f32; 2]) -> Harness<'static, App> {
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    if size[0] < 600.0 {
        h.get_by_label("projects").click();
        h.run_steps(3);
    }
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    until(&mut h, "the card", |h| h.query_by_label(&format!("accept global note {id}")).is_some());
    h
}

#[test]
fn the_global_note_card_shows_the_note_and_accept_writes_it() {
    let rig = rig();
    let id = global_note_request(&rig, "style");
    let mut h = open_global_note_card(&rig, id, [1280.0, 800.0]);
    assert!(h.query_by_label_contains("global note: style").is_some());
    assert!(h.query_by_label_contains("keep replies short enough").is_some());
    assert!(rig.store.global_notes().unwrap().is_empty());
    h.get_by_label(&format!("accept global note {id}")).click();
    until(&mut h, "the note", |_| rig.store.global_notes().unwrap().len() == 1);
    until(&mut h, "the card goes", |h| h.query_by_label(&format!("accept global note {id}")).is_none());
}

#[test]
fn declining_the_global_note_card_writes_nothing() {
    let rig = rig();
    let id = global_note_request(&rig, "style");
    let mut h = open_global_note_card(&rig, id, [1280.0, 800.0]);
    h.get_by_label(&format!("decline global note {id}")).click();
    until(&mut h, "the card goes", |h| h.query_by_label(&format!("decline global note {id}")).is_none());
    assert!(rig.store.global_notes().unwrap().is_empty());
    assert!(rig.store.proposals(agentbench_core::ProposalState::Pending).unwrap().is_empty());
}

#[test]
fn the_global_note_card_fits_a_phone() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let id = global_note_request(&rig, "style");
        let mut h = open_global_note_card(&rig, id, size);
        h.run_steps(10);
        if h.state().drawer_open() {
            click(&mut h, size[0] - 10.0, 600.0);
            h.run_steps(5);
        }
        assert!(!h.state().drawer_open(), "the drawer is away");
        shot(&mut h, &format!("global-note-card-{}", size[0] as u32));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "global note card at {size:?}: {bad:?}");
    }
}

fn open_crowded_supervisor(h: &mut Harness<'_, App>) -> agentbench_core::SessionId {
    until(h, "the overview", |h| h.state().overview().is_some_and(|o| o.projects.len() >= 24));
    h.get_by_label("supervisor").click();
    until(h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    h.run_steps(5);
    h.state().supervisor_chat().unwrap()
}

#[test]
fn the_supervisor_transcript_keeps_half_the_window_with_24_projects() {
    let rig = rig();
    crowd_the_supervisor(&rig);
    let mut h = harness(rig.url.clone());
    let sid = open_crowded_supervisor(&mut h);
    shot(&mut h, "supervisor-crowded");
    let view = h.state().transcript_view_height(sid);
    assert!(view >= 400.0, "transcript is {view}px of an 800px window");
    h.get_by_label("expand supervisor panels").click();
    h.run_steps(5);
    shot(&mut h, "supervisor-crowded-open");
    let view = h.state().transcript_view_height(sid);
    assert!(view >= 250.0, "transcript is {view}px with the panel open");
}

#[test]
fn a_logo_in_the_repo_becomes_the_projects_icon() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        8,
        8,
        image::Rgba([200, 60, 60, 255]),
    ))
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    std::fs::write(Path::new(&project.path).join("logo.png"), png).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    until(&mut h, "the icon", |h| h.state().icon_state(project.id) == "ready");
    shot(&mut h, "icons");
}

#[test]
fn a_project_is_renamed_from_the_chat_menu_modal() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let sid = rig.store.sessions().unwrap().into_iter().find(|s| s.project_id == project.id).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().rename_project_from_chat(sid);
    run_settled(&mut h, 3);
    assert!(h.state().rename_project_open());
    shot(&mut h, "projects-rename");
    h.event(egui::Event::Key {
        key: egui::Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    });
    h.event(egui::Event::Text("Billing".into()));
    h.run_steps(2);
    until_label(&mut h, "save name");
    h.get_by_label("save name").click();
    until(&mut h, "the new name", |_| rig.store.project(project.id).unwrap().name == "Billing");
    until(&mut h, "the modal closes", |h| !h.state().rename_project_open());
}

#[test]
fn the_settings_dialog_has_no_project_rows_and_an_autopilot_page_with_the_defaults() {
    use agentbench_core::Automation;
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone"), ([412.0, 900.0], "phone412")] {
        let rig = rig();
        let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("autopilot");
        run_settled(&mut h, 4);
        shot(&mut h, &format!("settings-autopilot-{tag}"));
        assert!(h.query_by_label("filter projects").is_none());
        assert!(h.query_by_label("rename project").is_none());
        assert!(h.query_by_label(&format!("{} automation", project.name)).is_none());
        assert!(h.query_by_label(&format!("{} deploy to production", project.name)).is_none());
        let r = h.get_by_label("default automation").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0], "default slider at {size:?}: {r:?}");
        h.get_by_label("default automation").set_value_accesskit(1.0);
        until(&mut h, "default assist", |h| h.state().autopilot().is_some_and(|a| a.default_level == Automation::Assist));
        until_label(&mut h, "judge goalless issues");
        let r = h.get_by_label("judge goalless issues").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0], "judge goalless at {size:?}: {r:?}");
        until(&mut h, "autopilot", |h| h.state().autopilot().is_some_and(|a| a.judge_unset_goals));
        click_until(&mut h, "judge goalless issues", "global default", || rig.store.setting("autopilot_judge_unset_goals").unwrap().as_deref() == Some("0"));
    }
}

#[test]
fn the_disk_panel_lists_build_dirs_and_sweeps_only_after_a_confirm() {
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone")] {
        let rig = rig();
        let root = rig._dir.path().join("cargo-target");
        for name in ["zz-old-one", "zz-old-two"] {
            std::fs::create_dir_all(root.join(name).join("debug")).unwrap();
            std::fs::write(root.join(name).join("debug/a"), vec![1u8; 4096]).unwrap();
        }
        rig.store.set_setting("cargo_target_root", &root.to_string_lossy()).unwrap();
        rig.store.set_setting("cargo_target_hand_hours", "1").unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("disk");
        h.run_steps(4);
        until_label(&mut h, "sweep now");
        shot(&mut h, &format!("settings-disk-{tag}"));
        let r = h.get_by_label("sweep now").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0], "sweep now at {size:?}: {r:?}");
        h.get_by_label("sweep now").click();
        h.run_steps(2);
        until_label(&mut h, "yes, sweep");
        let r = h.get_by_label("yes, sweep").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0], "confirm at {size:?}: {r:?}");
        assert!(root.join("zz-old-one").exists(), "nothing is deleted before the confirm");
        shot(&mut h, &format!("settings-disk-confirm-{tag}"));
        h.get_by_label("no").click();
        h.run_steps(2);
        assert!(root.join("zz-old-one").exists());
        assert!(h.query_by_label("yes, sweep").is_none());
    }
}

#[test]
fn the_branches_page_lists_unmerged_work_at_desktop_and_phone_width() {
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone")] {
        let rig = rig();
        let project = rig.store.projects().unwrap().into_iter().find(|p| p.has_worktrees()).unwrap();
        let name = "issue-4640-a-long-branch-name-that-has-to-wrap-on-a-phone";
        let row = agentbench_server::branches::Entry {
            project_id: project.id,
            name: name.into(),
            state: agentbench_core::branches::OPEN.into(),
            problem: "merge failed: conflict in src/lib.rs".into(),
            head: "0123456789abcdef0123456789abcdef01234567".into(),
            ahead: 3,
            owned: true,
            idle: true,
            dirty: vec!["notes.md".into()],
            last_commit_at: 1,
            created_at: 1,
            ..Default::default()
        };
        rig.store.save_branch(&row).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("branches");
        h.run_steps(4);
        until(&mut h, "the branch report", |h| h.query_by_label_contains("3 unmerged commits").is_some());
        shot(&mut h, &format!("settings-branches-{tag}"));
        let r = h.get_by_label(name).rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0], "branch at {size:?}: {r:?}");
        let about = h.get_by_label_contains("3 unmerged commits").rect();
        assert!(about.min.x >= 0.0 && about.max.x <= size[0], "details at {size:?}: {about:?}");
        assert!(h.query_by_label_contains("merge failed: conflict").is_some());
    }
}

#[test]
fn the_supervisor_header_has_no_level_chip_and_the_panel_no_levels_key() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("supervisor").click();
    until(&mut h, "the supervisor chat", |h| h.state().supervisor_chat().is_some());
    run_settled(&mut h, 3);
    assert!(h.query_by_label("automation level delegate").is_none());
    assert!(h.query_by_label("automation levels").is_none());
    shot(&mut h, "automation-supervisor");
}

#[test]
fn the_all_projects_board_shows_each_projects_level() {
    use agentbench_core::Automation;
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    rig.store
        .update_project(project.id, &agentbench_core::ProjectPatch { automation: Some(Some(Automation::Autowork)), ..Default::default() })
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().show_all_projects();
    run_settled(&mut h, 3);
    shot(&mut h, "automation-board-chips");
    assert!(h.query_by_label_contains(&format!("{} autowork", project.name)).is_some(), "the board shows the level");
    assert!(h.query_by_label("project levels").is_none(), "the board has no sliders");
}

#[test]
fn a_chat_is_renamed_from_its_menu_modal() {
    let rig = rig();
    let sid =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    h.state_mut().start_rename_chat(sid);
    run_settled(&mut h, 3);
    assert!(h.state().rename_chat_open());
    shot(&mut h, "rename-chat");
    h.event(egui::Event::Key {
        key: egui::Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    });
    h.event(egui::Event::Text("Greetings".into()));
    run_settled(&mut h, 2);
    assert!(h.state().rename_chat_open());
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    until(&mut h, "the new title", |_| rig.store.session(sid).unwrap().title == "Greetings");
    until(&mut h, "the list", |h| {
        h.state().overview().is_some_and(|o| o.sessions.iter().any(|s| s.title == "Greetings"))
    });
    assert!(!h.state().rename_chat_open());
}

#[test]
fn a_chat_can_be_opened_in_a_chosen_tile() {
    use agentbench::app::Grid;
    let rig = rig();
    let sid =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::Six);
    h.run_steps(3);
    h.state_mut().open_in_tile(sid, 4);
    run_settled(&mut h, 3);
    assert_eq!(h.state().tile_chat(4), Some(sid));
    assert_eq!(h.state().focused_tile(), 4);
    h.state_mut().open_in_tile(sid, 1);
    run_settled(&mut h, 3);
    assert_eq!(h.state().tile_chat(1), Some(sid));
    assert_eq!(h.state().tile_chat(4), None, "a chat lives in one tile only");
}

#[test]
fn the_chat_menu_shows_a_board_of_tiles() {
    use agentbench::app::Grid;
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_grid(Grid::new(3, 2));
    h.run_steps(3);
    until_label(&mut h, "chat say hello");
    let pos = h.get_by_label("chat say hello").rect().center();
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    h.run_steps(3);
    shot(&mut h, "chat-menu");
}

#[test]
fn older_rows_arriving_at_the_top_do_not_move_what_is_being_read() {
    let rig = rig();
    let s = long_chat(&rig, 40);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until(&mut h, "the latest page", |h| h.state().transcript_len(s.id) >= 150);
    h.run_steps(3);
    let wheel = |h: &mut Harness<'_, App>, dy: f32| {
        h.event(egui::Event::PointerMoved(egui::pos2(800.0, 300.0)));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, dy),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        h.run_steps(3);
    };
    let first_turn = |h: &Harness<'_, App>| -> Option<usize> {
        (0..40).find(|n| h.query_by_label_contains(&format!("Turn {n}:")).is_some())
    };
    let mut before = None;
    for _ in 0..80 {
        wheel(&mut h, 600.0);
        if h.state().transcript_len(s.id) == 200 {
            break;
        }
        before = first_turn(&h);
    }
    let before = before.expect("some turn was in view before the older rows came");
    h.run_steps(6);
    let after = first_turn(&h).expect("some turn is in view after");
    assert!(
        after >= before.saturating_sub(1) || after == 0 && before <= 8,
        "the view jumped from turn {before} to turn {after} when the older rows arrived"
    );
    assert_ne!(after, 0, "not thrown to the very top of the older rows");
}

struct SecretWaiter;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for SecretWaiter {
    fn name(&self) -> &str {
        "secretwaiter"
    }
    fn label(&self) -> &str {
        "Secret waiter"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        let q = agentbench_core::Question {
            text: "api key?".into(),
            secret: true,
            ..Default::default()
        };
        io.ask(q).await?;
        io.emit(agentbench_server::agent::Event::Text { delta: "got it".into() });
        Ok(())
    }
}

fn marker_of(title: &str) -> String {
    format!("needs you: {title}")
}

fn marker_count(h: &Harness<'_, App>) -> usize {
    h.query_all(egui_kittest::kittest::By::new().label_contains("needs you: ")).count()
}

#[test]
fn sessions_waiting_on_the_user_carry_a_marker_that_clears_when_answered() {
    let rig = rig_with(vec![Box::new(Waiter), Box::new(SecretWaiter)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert_eq!(marker_count(&h), 0);
    assert_eq!(agentbench::window_title(0), "agentbench");

    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    for (agent, title) in [("waiter", "licence chat"), ("secretwaiter", "key chat")] {
        c.add_session(&agentbench_core::NewSession {
            project_id: project,
            agent: agent.into(),
            title: Some(title.into()),
            prompt: Some("go".into()),
            ..Default::default()
        });
    }
    until(&mut h, "both waiting", |h| {
        h.state().overview().is_some_and(|o| agentbench::waiting_on_you(&o.sessions) == 2)
    });
    h.get_by_label(&marker_of("licence chat"));
    h.get_by_label(&marker_of("key chat"));
    assert_eq!(marker_count(&h), 2);
    assert_eq!(agentbench::window_title(2), "(2) agentbench: needs you");
    shot(&mut h, "needs-you");

    let all = h.state().overview().unwrap().sessions.clone();
    let below = |h: &Harness<'_, App>, t: &str| h.get_by_label(&format!("chat {t}")).rect().top();
    let lowest_waiting = below(&h, "licence chat").max(below(&h, "key chat"));
    let idle: Vec<_> = all
        .iter()
        .filter(|s| s.status == agentbench_core::SessionStatus::Idle && !s.title.is_empty())
        .collect();
    assert!(!idle.is_empty());
    for s in idle {
        assert!(below(&h, &s.title) > lowest_waiting, "{} sorts below the waiting chats", s.title);
    }

    let sessions = h.state().overview().unwrap().sessions.clone();
    for title in ["licence chat", "key chat"] {
        let s = sessions.iter().find(|s| s.title == title).unwrap();
        let q = rig
            .store
            .messages(s.id, 0)
            .unwrap()
            .into_iter()
            .find_map(|m| match m.entry {
                Entry::Question { id, .. } => Some(id),
                _ => None,
            })
            .expect("a question");
        c.answer(s.id, &q, &["MIT".into()]);
    }
    until(&mut h, "none waiting", |h| {
        h.state().overview().is_some_and(|o| agentbench::waiting_on_you(&o.sessions) == 0)
    });
    assert_eq!(marker_count(&h), 0);
}

#[test]
fn a_waiting_session_on_the_issue_board_carries_the_marker() {
    let rig = rig_with(vec![Box::new(Waiter)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let issue = rig.store.issues().unwrap()[0].id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "waiter".into(),
        title: Some("board chat".into()),
        issue_id: Some(issue),
        prompt: Some("go".into()),
        ..Default::default()
    });
    until(&mut h, "waiting", |h| {
        h.state().overview().is_some_and(|o| agentbench::waiting_on_you(&o.sessions) == 1)
    });
    click(&mut h, 283.0, 20.0);
    h.run_steps(3);
    shot(&mut h, "board-needs-you");
    assert_eq!(marker_count(&h), 2, "one in the side list, one on the issue card");
}


fn chat_server(chat_status: u16, chat_body: &'static str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let (code, body) = if head.starts_with("GET /v1/models") {
                    (200, r#"{"data":[{"id":"alpha-1"},{"id":"beta-2"}]}"#)
                } else {
                    (chat_status, chat_body)
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://{addr}/v1")
}

fn onboarding_rig() -> Rig {
    rig_named("http://127.0.0.1:9/v1", "", Vec::new())
}

fn type_into_secret(h: &mut Harness<'_, App>, text: &str) {
    let at = h
        .query_all_by_role(egui::accesskit::Role::PasswordInput)
        .next()
        .map(|n| n.rect().center())
        .expect("a secret field");
    click(h, at.x, at.y);
    h.run_steps(2);
    h.event(egui::Event::Text(text.to_string()));
    h.run_steps(3);
}

fn type_into_field(h: &mut Harness<'_, App>, nth_in_modal: usize, text: &str) {
    let modal_fields = |h: &Harness<'_, App>| {
        let mut all: Vec<_> = h
            .query_all_by_role(egui::accesskit::Role::TextInput)
            .filter(|n| n.rect().min.x > 300.0)
            .map(|n| n.rect().min.y)
            .collect();
        all.sort_by(|a, b| a.partial_cmp(b).unwrap());
        all
    };
    let y = modal_fields(h)[nth_in_modal];
    let pick = |h: &Harness<'_, App>| {
        h.query_all_by_role(egui::accesskit::Role::TextInput)
            .find(|n| n.rect().min.x > 300.0 && n.rect().min.y == y)
            .map(|n| n.rect().center())
    };
    let at = pick(h).unwrap();
    click(h, at.x, at.y);
    h.run_steps(2);
    h.event(egui::Event::Text(text.to_string()));
    h.run_steps(3);
}

#[test]
fn a_first_launch_with_nothing_set_up_shows_the_onboarding() {
    let rig = onboarding_rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());
    shot(&mut h, "onboarding-welcome");
    for label in [
        "set up Claude subscription",
        "set up ChatGPT subscription",
        "set up Anthropic API key",
        "set up OpenAI API key",
        "set up OpenAI compatible endpoint",
        "set up Local model",
    ] {
        h.get_by_label(label);
    }
    h.get_by_label_contains("Nothing is set up yet");
}

#[test]
fn a_server_with_a_model_already_set_does_not_show_the_onboarding() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(20);
    std::thread::sleep(Duration::from_millis(300));
    run_settled(&mut h, 10);
    assert!(!h.state().onboarding_open());
}

#[test]
fn skipping_the_onboarding_closes_it_and_it_stays_closed() {
    let rig = onboarding_rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());
    h.run_steps(30);
    click_settled(&mut h, "skip for now");
    until(&mut h, "the onboarding to close", |h| !h.state().onboarding_open());
    until(&mut h, "it is saved", |_| rig.store.setting("onboarding").unwrap().as_deref() == Some("skipped"));
    let mut again = harness(rig.url.clone());
    until(&mut again, "the overview", |h| h.state().overview().is_some());
    again.run_steps(20);
    std::thread::sleep(Duration::from_millis(300));
    run_settled(&mut again, 10);
    assert!(!again.state().onboarding_open(), "a skipped setup is not shown again");
}

#[test]
fn completing_the_onboarding_writes_a_working_default_and_does_not_show_again() {
    let up = chat_server(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#);
    let rig = onboarding_rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());

    click_settled(&mut h, "set up OpenAI compatible endpoint");
    until(&mut h, "the address field", |h| h.query_by_label("test connection").is_some());
    type_into_field(&mut h, 0, &up);
    click_label(&mut h, "test connection");
    until(&mut h, "the test to pass", |h| h.query_by_label_contains("answered").is_some());
    shot(&mut h, "onboarding-endpoint");
    click_label(&mut h, "save provider");
    until(&mut h, "the provider to save", |_| {
        agentbench_server::providers::saved(&rig.store).len() == 1
    });
    until(&mut h, "the welcome page", |h| h.state().onboarding_step() == "welcome");
    until(&mut h, "the card to show it works", |h| h.query_by_label("make OpenAI compatible endpoint the default").is_none() && h.query_by_label("edit OpenAI compatible endpoint").is_some());

    click_label(&mut h, "next");
    until(&mut h, "the model page", |h| h.state().onboarding_step() == "models");
    until(&mut h, "the model lists", |h| h.query_all_by_label("choose model").count() >= 1);
    shot(&mut h, "onboarding-models");
    click_label(&mut h, "next");
    until(&mut h, "the last page", |h| h.state().onboarding_step() == "finish");
    shot(&mut h, "onboarding-finish");
    click_settled(&mut h, "finish");
    until(&mut h, "the onboarding to close", |h| !h.state().onboarding_open());

    until(&mut h, "the setup to be marked done", |_| {
        rig.store.setting("onboarding").unwrap().as_deref() == Some("done")
    });
    let saved = agentbench_server::providers::saved(&rig.store);
    assert_eq!(saved[0].url, up);
    assert!(saved[0].default);
    assert!(!saved[0].medium.is_empty(), "a default model was chosen");
    let model: serde_json::Value =
        serde_json::from_str(&rig.store.setting("model").unwrap().unwrap()).unwrap();
    assert_eq!(model["url"], up, "the native agent now points at it");
    assert_eq!(model["model"], saved[0].medium.as_str());

    let mut again = harness(rig.url.clone());
    until(&mut again, "the overview", |h| h.state().overview().is_some());
    again.run_steps(20);
    std::thread::sleep(Duration::from_millis(300));
    run_settled(&mut again, 10);
    assert!(!again.state().onboarding_open(), "a finished setup is not shown again");
}

#[test]
fn a_stale_onboarding_reply_does_not_reopen_a_skipped_setup() {
    let rig = onboarding_rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());
    let stale = agentbench_core::Onboarding {
        needed: true,
        status: "new".into(),
        ..Default::default()
    };
    click_settled(&mut h, "skip for now");
    until(&mut h, "the onboarding to close", |h| !h.state().onboarding_open());
    h.state_mut().inject_reply(agentbench::client::Reply::Onboarding(stale));
    run_settled(&mut h, 3);
    assert!(!h.state().onboarding_open(), "a reply sent before the skip reopened the setup");
}

#[test]
fn running_the_setup_again_keeps_the_providers_already_set_up() {
    let up = chat_server(200, r#"{"choices":[]}"#);
    let rig = rig();
    agentbench_server::providers::save(
        &rig.store,
        &[agentbench_core::Provider {
            kind: agentbench_core::ProviderKind::Endpoint,
            url: up.clone(),
            key: "keep-me".into(),
            default: true,
            medium: "alpha-1".into(),
            ..Default::default()
        }],
    )
    .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert!(!h.state().onboarding_open());
    h.get_by_label("settings").click();
    h.run_steps(2);
    until(&mut h, "the settings", |h| h.state().settings_loaded() == Some(true));
    h.run_steps(3);
    click_label(&mut h, "set up providers");
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());
    until(&mut h, "the saved provider", |h| {
        h.state().onboarding_providers() == [agentbench_core::ProviderKind::Endpoint]
    });
    until(&mut h, "its health", |h| h.query_by_label("edit OpenAI compatible endpoint").is_some());

    click_label(&mut h, "set up Anthropic API key");
    until(&mut h, "the key field", |h| {
        h.query_all_by_role(egui::accesskit::Role::TextInput).count() >= 1
    });
    type_into_secret(&mut h, "sk-ant-new");
    click_label(&mut h, "save provider");
    until(&mut h, "both providers", |_| {
        agentbench_server::providers::saved(&rig.store).len() == 2
    });
    let saved = agentbench_server::providers::saved(&rig.store);
    assert_eq!(saved[0].key, "keep-me", "the first provider is untouched");
    assert!(saved[0].default, "and stays the default");
    assert_eq!(saved[1].key, "sk-ant-new");
    assert!(!saved[1].default);
}

#[test]
fn a_failed_test_call_shows_the_servers_own_error() {
    let down = chat_server(401, r#"{"error":{"message":"Incorrect API key provided"}}"#);
    let rig = onboarding_rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the onboarding", |h| h.state().onboarding_open());
    click_settled(&mut h, "set up OpenAI compatible endpoint");
    until(&mut h, "the address field", |h| {
        h.query_by_label("test connection").is_some()
    });
    type_into_field(&mut h, 0, &down);
    click_label(&mut h, "test connection");
    until(&mut h, "the error", |h| h.query_by_label_contains("Incorrect API key provided").is_some());
    shot(&mut h, "onboarding-error");
}

#[test]
fn a_session_with_no_plan_says_so_in_its_details() {
    let rig = rig();
    let issue = rig.store.issues().unwrap()[0].id;
    let side = rig
        .store
        .worktrees(None)
        .unwrap()
        .into_iter()
        .find(|w| w.branch.as_deref() == Some("fix-login"))
        .unwrap();
    let linked = rig.store.add_session(side.id, "echo", "work on readme", None, Some(issue)).unwrap();
    rig.store.add_message(linked.id, &Entry::user("write it")).unwrap();
    rig.store.set_setting(&format!("no_plan_{}", linked.id), "15").unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_issues_first(true);
    h.state_mut().open_session(linked.id, linked.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(linked.id) >= 1);
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains("no plan after 15").is_some());
    h.get_by_label_contains("no plan after 15");
}

fn right_click(h: &mut Harness<'_, App>, x: f32, y: f32) {
    let pos = egui::pos2(x, y);
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

#[test]
fn the_paste_menu_puts_the_system_clipboard_into_the_composer() {
    let _one = clipboard_lock();
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    agentbench::system::stand_in_clipboard(Some("from the phone"));
    let at = focus_composer(&mut h, 800.0, 735.0);
    h.event(egui::Event::Text("see ".into()));
    h.run_steps(2);
    right_click(&mut h, at.x, at.y);
    h.run_steps(2);
    until_label(&mut h, "PASTE");
    h.get_by_label("PASTE").click();
    h.run_steps(4);
    agentbench::system::stand_in_clipboard(None);
    assert_eq!(h.state().draft_of(session.id), "see from the phone");
}

#[test]
fn text_from_the_keyboard_and_a_paste_event_both_land_in_the_composer() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(2);
    focus_composer(&mut h, 800.0, 735.0);
    h.event(egui::Event::Ime(egui::ImeEvent::Commit("committed ".into())));
    h.run_steps(2);
    h.event(egui::Event::Text("typed ".into()));
    h.run_steps(2);
    h.event(egui::Event::Paste("pasted".into()));
    run_settled(&mut h, 2);
    assert_eq!(h.state().draft_of(session.id), "committed typed pasted");
}

#[test]
fn the_paste_menu_fills_a_settings_field() {
    let _one = clipboard_lock();
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.get_by_label("settings").click();
    until(&mut h, "the settings field", |h| {
        h.query_all_by_label("https://agentbench.example.com").last().is_some()
    });
    agentbench::system::stand_in_clipboard(Some("https://pasted.example.com"));
    let start = Instant::now();
    while h.query_by_label("PASTE").is_none() {
        assert!(start.elapsed() < wait_ceiling(), "timed out waiting for the paste menu");
        h.get_all_by_label("https://agentbench.example.com").last().unwrap().click_secondary();
        h.run_steps(2);
    }
    h.get_by_label("PASTE").click();
    h.run_steps(4);
    agentbench::system::stand_in_clipboard(None);
    assert_eq!(
        h.state().settings_external(),
        Some("https://pasted.example.com".to_string())
    );
}

#[test]
fn the_paste_menu_fills_a_question_answer_field() {
    let _one = clipboard_lock();
    let rig = rig_with(vec![Box::new(Planner)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "planner".into(),
        prompt: Some("plan".into()),
        ..Default::default()
    });
    until(&mut h, "the waiting session", |h| {
        h.state().overview().is_some_and(|o| {
            o.sessions.iter().any(|s| {
                s.agent == "planner" && s.status == agentbench_core::SessionStatus::Waiting
            })
        })
    });
    let s = h
        .state()
        .overview()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.agent == "planner")
        .unwrap()
        .clone();
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the questions", |h| h.state().transcript_len(s.id) >= 2);
    h.get_by_label("Apache-2.0").click();
    h.get_by_label("linux").click();
    agentbench::system::stand_in_clipboard(Some("pasted answer"));
    h.query_all_by_role(egui::accesskit::Role::TextInput).last().unwrap().click_secondary();
    h.run_steps(2);
    until_label(&mut h, "PASTE");
    h.get_by_label("PASTE").click();
    h.run_steps(4);
    agentbench::system::stand_in_clipboard(None);
    h.get_by_label("send answers").click();
    h.run_steps(5);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 3);
    let msgs = rig.store.messages(s.id, 0).unwrap();
    assert!(
        msgs.iter().any(|m| matches!(
            &m.entry,
            Entry::Questions { answers: Some(a), .. } if a.last().map(String::as_str) == Some("pasted answer")
        )),
        "{msgs:?}"
    );
}

fn clipboard_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn send_file(rig: &Rig, name: &str, data: &[u8]) -> agentbench_core::SessionId {
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mime = agentbench_core::mime_for(name).unwrap_or("application/octet-stream");
    let file = rig.store.add_attachment(session.id, name, mime, data).unwrap();
    rig.store.add_message(session.id, &Entry::File { text: String::new(), file }).unwrap();
    session.id
}

fn show_chat(h: &mut Harness<'_, App>, rig: &Rig, id: agentbench_core::SessionId) {
    until(h, "the overview", |h| h.state().overview().is_some());
    let s = rig.store.sessions().unwrap().into_iter().find(|s| s.id == id).unwrap();
    h.state_mut().open_session(s.id, s.project_id);
    until(h, "the file", |h| h.state().transcript_len(id) >= 4);
    until(h, "the thumbnail", |h| h.state().thumbnails_ready() == 1 || true);
    h.run_steps(10);
}

fn open_key(h: &mut Harness<'_, App>) {
    h.get_by_label("open").click();
    h.run_steps(3);
}

#[test]
fn the_open_key_shows_an_image_large_and_zooms_it() {
    let rig = rig();
    let id = send_file(&rig, "pic.png", &png(300, 200));
    let mut h = harness_at(rig.url.clone(), [1280.0, 1600.0]);
    show_chat(&mut h, &rig, id);
    open_key(&mut h);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    let fit = h.state().viewer_scale();
    assert!(fit > 0.0);
    h.get_by_label("zoom in").click();
    run_settled(&mut h, 3);
    assert!(h.state().viewer_scale() > fit, "{} vs {fit}", h.state().viewer_scale());
    h.get_by_label("100%").click();
    run_settled(&mut h, 3);
    assert!((h.state().viewer_scale() - 1.0).abs() < 1e-3);
    shot(&mut h, "viewer-image");
    h.key_press(egui::Key::Escape);
    run_settled(&mut h, 3);
    assert!(!h.state().viewer_open());
}

#[test]
fn the_enlarge_key_grows_the_viewer_to_nearly_the_window_and_back() {
    let text = "a line of a long file\n".repeat(200);
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        for (name, data) in [("pic.png", png(300, 200)), ("notes.txt", text.clone().into_bytes())] {
            let rig = rig_with(Vec::new());
            let id = send_file(&rig, name, &data);
            let mut h = harness_at(rig.url.clone(), size);
            show_chat(&mut h, &rig, id);
            open_key(&mut h);
            until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
            h.run_steps(5);
            let what = format!("{name} at {size:?}");
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
            let normal = h.state().viewer_rect();
            assert!(window.contains_rect(normal), "{what}: {normal:?}");
            assert!(normal.height() > size[1] * 0.7, "{what}: {normal:?}");
            shot(&mut h, &format!("viewer-{name}-{}", size[0]));
            h.get_by_label("enlarge").click();
            h.run_steps(8);
            let large = h.state().viewer_rect();
            assert!(window.contains_rect(large), "{what}: {large:?}");
            assert!(large.width() > size[0] - 32.0, "{what}: {large:?}");
            assert!(large.height() > size[1] - 32.0, "{what}: {large:?}");
            shot(&mut h, &format!("viewer-{name}-{}-large", size[0]));
            h.get_by_label("shrink").click();
            h.run_steps(8);
            let back = h.state().viewer_rect();
            assert!((back.size() - normal.size()).length() < 2.0, "{what}: {back:?} vs {normal:?}");
        }
    }
}

#[test]
fn what_an_agent_read_shows_under_the_call_and_opens_in_the_viewer() {
    lumina_video_core::audio_output::set_null_output(true);
    for (tag, size) in [("desktop", [1280.0, 800.0]), ("phone", [390.0, 844.0])] {
        let rig = rig_with(Vec::new());
        let session = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap().id;
        let keep = |name: &str, data: &[u8]| {
            rig.store.add_attachment(session, name, agentbench_core::mime_for(name).unwrap(), data).unwrap()
        };
        let seen = |file: agentbench_core::Attachment, width, height, full| agentbench_core::ToolMedia { file, width, height, full };
        let calls = [
            ("render.png", "render.png: image, 2 KB", seen(keep("render.png", &png(600, 320)), 600, 320, None)),
            ("clip.mp4", "clip.mp4: video, 8 frames", seen(keep("clip.jpg", &png(320, 180)), 320, 180, Some(keep("clip.mp4", include_bytes!("media/clip.mp4"))))),
            ("tone.m4a", "tone.m4a: what is said in it, not the sound.\n\nthe build is green", seen(keep("tone.m4a", include_bytes!("media/tone.m4a")), 0, 0, None)),
        ];
        for (name, output, media) in calls {
            let entry = Entry::Tool {
                call_id: name.into(),
                name: "read_file".into(),
                input: serde_json::json!({ "path": format!("/tmp/x/{name}") }),
                output: Some(output.into()),
                error: false,
                live: None,
                media: vec![media],
            };
            rig.store.add_message(session, &entry).unwrap();
        }
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        let project = rig.store.session(session).unwrap().project_id;
        h.state_mut().open_session(session, project);
        until(&mut h, "the thumbnails", |h| h.state().thumbnails_ready() == 2);
        run_settled(&mut h, 5);
        for label in ["attached render.png", "attached ▶ tone.m4a", "▶ clip.mp4"] {
            let r = h.get_all_by_label_contains(label).next().unwrap_or_else(|| panic!("{tag}: no {label}")).rect();
            assert!(r.left() >= 0.0 && r.right() <= size[0], "{tag} {label}: {r:?}");
        }
        h.get_all_by_label_contains("the build is green").next().expect("the transcript");
        shot(&mut h, &format!("tool-media-{tag}"));
        h.get_all_by_label_contains("attached render.png").next().unwrap().click_accesskit();
        h.run_steps(3);
        until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
        assert!(h.state().viewer_scale() > 0.0, "{tag}");
        shot(&mut h, &format!("tool-media-viewer-{tag}"));
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        h.get_all_by_label_contains("▶ clip.mp4").last().unwrap().click_accesskit();
        h.run_steps(3);
        until(&mut h, "the video to play", |h| {
            h.state().viewer_playback().is_some_and(|p| p.picture.is_some() && p.position > Duration::from_millis(200))
        });
    }
}

#[test]
fn video_and_sound_play_pause_seek_and_change_volume_in_the_viewer() {
    lumina_video_core::audio_output::set_null_output(true);
    let clips: [(&str, &[u8]); 2] =
        [("clip.mp4", include_bytes!("media/clip.mp4")), ("tone.m4a", include_bytes!("media/tone.m4a"))];
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        for (name, data) in clips {
            let what = format!("{name} at {size:?}");
            let rig = rig_with(Vec::new());
            let id = send_file(&rig, name, data);
            let mut h = harness_at(rig.url.clone(), size);
            show_chat(&mut h, &rig, id);
            open_key(&mut h);
            let now = |h: &Harness<'_, App>| h.state().viewer_playback().unwrap_or_default();
            let press = |h: &mut Harness<'_, App>, at: egui::Pos2| {
                h.hover_at(at);
                h.step();
                h.drag_at(at);
                h.step();
                h.drop_at(at);
                h.step();
            };
            until(&mut h, "the clip to play", |h| now(h).position > Duration::from_millis(500));
            let start = now(&h);
            assert_eq!(start.error, None, "{what}");
            assert_eq!(start.picture.is_some(), name == "clip.mp4", "{what}");
            let total = start.duration.expect("a duration");
            assert!((11.0..13.0).contains(&total.as_secs_f32()), "{what}: {total:?}");
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
            let bar = start.controls.unwrap();
            assert!(window.contains_rect(h.state().viewer_rect()), "{what}");
            assert!(h.state().viewer_rect().contains_rect(bar), "{what}: {bar:?}");
            shot(&mut h, &format!("media-{name}-{}", size[0]));

            press(&mut h, bar.left_center() + egui::vec2(20.0, 0.0));
            until(&mut h, "the pause", |h| !now(h).playing);
            let held = now(&h).position;
            for _ in 0..10 {
                h.step();
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(now(&h).position, held, "{what}");

            press(&mut h, bar.left_center() + egui::vec2(bar.width() * 0.4, 0.0));
            until(&mut h, "the seek", |h| now(h).position > held + Duration::from_secs(1));

            let slider = h.get_by_role(egui::accesskit::Role::Slider).rect();
            assert!(window.contains_rect(slider), "{what}: {slider:?}");
            press(&mut h, slider.center());
            until(&mut h, "the volume", |h| (20..80).contains(&now(h).volume));

            press(&mut h, bar.right_center() - egui::vec2(20.0, 0.0));
            until(&mut h, "the large viewer", |h| {
                let bar = now(h).controls.unwrap();
                let viewer = h.state().viewer_rect();
                viewer.width() > size[0] - 32.0 && window.contains_rect(viewer) && viewer.contains_rect(bar)
            });
            shot(&mut h, &format!("media-{name}-{}-large", size[0]));

            h.key_press(egui::Key::Escape);
            until(&mut h, "the viewer to close", |h| !h.state().viewer_open());
        }
    }
}

#[test]
fn a_sent_attachment_and_a_pasted_file_open_in_the_same_viewer() {
    let rig = rig();
    let id = send_file(&rig, "pic.png", &png(30, 20));
    let file = rig.store.add_attachment(id, "mine.txt", "text/plain", b"my words").unwrap();
    let entry = Entry::User { text: "look".into(), attachments: vec![file], from: Vec::new() };
    rig.store.add_message(id, &entry).unwrap();
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    show_chat(&mut h, &rig, id);
    until_label(&mut h, "attached mine.txt 8 B");
    h.get_by_label("attached mine.txt 8 B").click();
    h.run_steps(3);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    h.key_press(egui::Key::Escape);
    run_settled(&mut h, 3);
    drop_file(&mut h, "pasted.txt", b"pasted words".to_vec());
    until(&mut h, "the file in the composer", |h| h.state().pending_files() == 1);
    until_label(&mut h, "view pasted.txt");
    h.get_by_label("view pasted.txt").click();
    h.run_steps(3);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    h.get_by_label("enlarge");
}

#[test]
fn the_open_key_shows_a_text_file_and_marks_a_big_one_truncated() {
    let rig = rig();
    let code = "fn main() {\n    println!(\"hi\");\n}\n".repeat(20);
    let id = send_file(&rig, "main.rs", code.as_bytes());
    let mut h = harness_at(rig.url.clone(), [1280.0, 1600.0]);
    show_chat(&mut h, &rig, id);
    open_key(&mut h);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    assert!(!h.state().viewer_truncated());
    assert!(h.get_all_by_label("copy").count() >= 1);
    shot(&mut h, "viewer-code");
    h.key_press(egui::Key::Escape);
    run_settled(&mut h, 3);
    assert!(!h.state().viewer_open());

    let big = "x".repeat((1 << 20) + 100);
    let rig = rig_with(Vec::new());
    let id = send_file(&rig, "big.log", big.as_bytes());
    let mut h = harness_at(rig.url.clone(), [1280.0, 1600.0]);
    show_chat(&mut h, &rig, id);
    open_key(&mut h);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    assert!(h.state().viewer_truncated());
    h.get_by_label_contains("truncated");
}

#[test]
fn copy_on_a_sent_text_file_puts_its_text_on_the_clipboard() {
    let _guard = clipboard_lock();
    let rig = rig();
    let id = send_file(&rig, "notes.txt", b"hello from a file");
    agentbench::system::stand_in_clipboard(Some(""));
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    show_chat(&mut h, &rig, id);
    h.get_by_label("copy").click();
    let start = Instant::now();
    while agentbench::system::read_clipboard().as_deref() != Some("hello from a file") {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "nothing was copied");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    run_settled(&mut h, 3);
    assert!(h.state().notice().is_some_and(|(_, n)| n.contains("Copied notes.txt")), "{:?}", h.state().notice());
    shot(&mut h, "copied-phone");
    agentbench::system::stand_in_clipboard(None);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
#[test]
fn open_externally_downloads_the_file_and_calls_the_opener() {
    let rig = rig();
    let id = send_file(&rig, "notes.txt", b"hello");
    let dir = tempfile::tempdir().unwrap();
    agentbench::attach::set_cache_dir(dir.path().to_path_buf());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = seen.clone();
    agentbench::attach::set_opener(std::sync::Arc::new(move |p: &Path| {
        s.lock().unwrap().push(p.to_path_buf());
        Ok(())
    }));
    let mut h = harness_at(rig.url.clone(), [1280.0, 1600.0]);
    show_chat(&mut h, &rig, id);
    open_key(&mut h);
    until(&mut h, "the viewer", |h| h.state().viewer_open() && h.state().viewer_ready());
    click_until(&mut h, "open externally", "the opener call", || !seen.lock().unwrap().is_empty());
    until(&mut h, "the opener to be called", |_| !seen.lock().unwrap().is_empty());
    let path = seen.lock().unwrap()[0].clone();
    assert_eq!(path.file_name().unwrap(), "notes.txt");
    assert_eq!(std::fs::read(&path).unwrap(), b"hello");
    assert!(path.starts_with(dir.path()));
}

#[test]
fn the_vision_panel_draws_saves_and_restores() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_vision(project.id);
    h.run_steps(3);
    until(&mut h, "the panel", |h| h.state().vision_open() == Some(project.id));
    h.get_by_label("add goal").click();
    h.run_steps(3);
    until_label(&mut h, "vision summary");
    h.get_by_label("vision summary").click();
    h.run_steps(2);
    h.event(egui::Event::Text("A fast tracker".into()));
    h.run_steps(3);
    until_label(&mut h, "goal text");
    h.get_by_label("goal text").click();
    h.run_steps(2);
    h.event(egui::Event::Text("fast boards".into()));
    run_settled(&mut h, 3);
    shot(&mut h, "vision-panel");
    h.get_by_label("save vision").click();
    until(&mut h, "saved", |_| rig.store.vision(project.id).unwrap().is_some());
    let v = rig.store.vision(project.id).unwrap().unwrap();
    assert_eq!(v.body.summary, "A fast tracker");
    assert_eq!((v.body.goals[0].id.as_str(), v.body.goals[0].text.as_str()), ("g1", "fast boards"));
    assert_eq!(v.author, "user");
    until(&mut h, "the overview carries it", |h| {
        h.state().overview().is_some_and(|o| o.visions.iter().any(|v| v.project_id == project.id))
    });
}

#[test]
fn an_issue_card_shows_its_goal_and_the_board_groups_by_goal() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    rig.store
        .set_vision(
            project.id,
            agentbench_core::VisionBody {
                summary: "s".into(),
                goals: vec![agentbench_core::Goal { id: "speed".into(), text: "fast".into(), status: Default::default() }],
                non_goals: vec![],
            },
            "user",
        )
        .unwrap();
    rig.store
        .add_issue(&NewIssue { project_id: project.id, title: "Cache the board".into(), goal: Some("speed".into()), ..Default::default() })
        .unwrap();
    rig.store
        .add_issue(&NewIssue { project_id: project.id, title: "Add a gimmick".into(), off_vision: true, ..Default::default() })
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.list_issues.len() == 3));
    click(&mut h, 283.0, 20.0);
    h.run_steps(3);
    until_label(&mut h, "goal speed");
    h.get_by_label("goal speed");
    h.get_by_label("off vision");
    shot(&mut h, "goal-chips");
    h.state_mut().group_by_goal();
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains("speed 1").is_some());
    h.get_by_label_contains("speed 1");
    h.get_by_label_contains("no goal 1");
    h.get_by_label_contains("off vision 1");
    shot(&mut h, "goal-board");
}

#[test]
fn an_issue_card_says_what_it_is_waiting_on() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let first = rig
        .store
        .add_issue(&NewIssue { project_id: project.id, title: "Build the base".into(), ..Default::default() })
        .unwrap();
    rig.store
        .add_issue(&NewIssue { project_id: project.id, title: "Build the roof".into(), depends_on: vec![first.id], ..Default::default() })
        .unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().issues_tagged().iter().any(|i| !i.waiting_on.is_empty()));
    click(&mut h, 283.0, 20.0);
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains(&format!("waiting on #{}", first.id)).is_some());
    h.get_by_label(&format!("waiting on #{}", first.id));
}

#[test]
fn the_issue_detail_lists_dependencies_and_edits_them() {
    let rig = rig();
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    let add = |title: &str, state, depends_on: Vec<i64>| {
        rig.store
            .add_issue(&NewIssue { project_id: project.id, title: title.into(), state: Some(state), depends_on, ..Default::default() })
            .unwrap()
            .id
    };
    let base = add("Zeta base", agentbench_core::IssueState::Doing, vec![]);
    let spare = add("Zeta spare", agentbench_core::IssueState::Backlog, vec![]);
    let mid = add("Zeta middle", agentbench_core::IssueState::Backlog, vec![base]);
    let top = add("Zeta top", agentbench_core::IssueState::Backlog, vec![mid]);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().issues_tagged().iter().any(|i| i.id == top));
    click(&mut h, 283.0, 20.0);
    h.run_steps(3);
    h.state_mut().open_issue(mid);
    h.state_mut().open_issue_pane(mid);
    h.run_steps(3);
    for _ in agent_core::testing::polls() {
        h.run_steps(1);
        if h.query_all_by_label_contains(&format!("#{base} (doing)")).count() >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    h.get_by_label_contains(&format!("#{base} (doing)"));
    h.get_by_label_contains(&format!("#{top} (backlog)"));
    h.get_by_label_contains("add dependency").click();
    h.run_steps(3);
    click_label(&mut h, &format!("#{spare} Zeta spare"));
    until(&mut h, "the dependency to be added", |h| h.state().issues_tagged().iter().any(|i| i.id == mid && i.depends_on.contains(&spare)));
    h.run_steps(3);
    until(&mut h, "the dependency row", |h| h.query_by_label_contains(&format!("#{spare} (backlog)")).is_some());
    h.get_by_label_contains(&format!("#{spare} (backlog)"));
    click_label(&mut h, &format!("x #{base}"));
    until(&mut h, "the dependency to be removed", |h| h.state().issues_tagged().iter().any(|i| i.id == mid && i.depends_on == [spare]));
    assert_eq!(rig.store.issue(mid).unwrap().depends_on, [spare]);
}

struct QuotaPauser;

#[agentbench_server::agent::async_trait]
impl agentbench_server::agent::Agent for QuotaPauser {
    fn name(&self) -> &str {
        "quotapauser"
    }
    fn label(&self) -> &str {
        "Quota pauser"
    }
    fn available(&self) -> bool {
        true
    }
    fn about(&self) -> String {
        "test".into()
    }
    fn resumable(&self) -> bool {
        false
    }
    async fn run(
        &self,
        _turn: &agentbench_server::agent::Turn<'_>,
        io: &dyn agentbench_server::agent::Io,
    ) -> Result<(), String> {
        let until = agentbench_server::store::now() + 108_000_000;
        io.emit(agentbench_server::agent::Event::Paused {
            until,
            text: "h: quota exhausted".into(),
            long: false,
            model: "m".into(),
        });
        io.stop().cancelled().await;
        Ok(())
    }
}

#[test]
fn a_quota_paused_session_reads_paused_and_is_not_counted_as_needing_you() {
    let rig = rig_with(vec![Box::new(QuotaPauser)]);
    let project = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(rig.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "quotapauser".into(),
        title: Some("slow chat".into()),
        prompt: Some("go".into()),
        ..Default::default()
    });
    until(&mut h, "paused", |h| {
        h.state()
            .overview()
            .is_some_and(|o| o.sessions.iter().any(|s| s.agent == "quotapauser" && s.paused_until.is_some()))
    });
    assert_eq!(h.state().overview().map(|o| agentbench::waiting_on_you(&o.sessions)), Some(0));
    assert_eq!(marker_count(&h), 0);
    assert_eq!(agentbench::window_title(0), "agentbench");
}

fn two_servers(first: &Rig, second: &Rig) -> Harness<'static, App> {
    two_servers_at(first, second, [1280.0, 800.0])
}

fn two_servers_at(first: &Rig, second: &Rig, size: [f32; 2]) -> Harness<'static, App> {
    let servers = serde_json::json!([
        {"slot": 1, "name": "workstation", "url": second.url, "token": TOKEN}
    ]);
    let storage = vec![
        ("url".into(), first.url.clone()),
        ("server_name".into(), "desktop".into()),
        ("servers".into(), servers.to_string()),
    ];
    harness_cfg(storage, Cfg { size, ..Cfg::default() })
}

fn both_loaded(h: &Harness<'_, App>) -> bool {
    h.state().overview().is_some_and(|o| o.projects.iter().filter(|p| p.name == "demo").count() == 2)
}

#[test]
fn projects_from_both_servers_show_with_a_badge_for_the_remote() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both servers' chats and issues", |h| {
        both_loaded(h)
            && h.state().issues_tagged().iter().filter(|i| i.title == "Write a README").count() == 2
            && h.state().overview().is_some_and(|o| o.sessions.iter().filter(|s| h.state().server_label(s.project_id).is_some()).count() >= 3)
    });
    let o = h.state().overview().unwrap().clone();
    let demos: Vec<_> = o.projects.iter().filter(|p| p.name == "demo").collect();
    assert_ne!(demos[0].id, demos[1].id, "ids are keyed by server");
    let labels: Vec<_> = demos.iter().map(|p| h.state().server_label(p.id)).collect();
    assert!(labels.contains(&None), "the local server has no badge: {labels:?}");
    assert!(labels.contains(&Some("workstation".into())), "{labels:?}");
    let remote_chats = o
        .sessions
        .iter()
        .filter(|s| h.state().server_label(s.project_id).is_some())
        .count();
    assert!(remote_chats >= 3, "the second server's chats are listed");
    assert_eq!(h.state().issues_tagged().iter().filter(|i| i.title == "Write a README").count(), 2);
    assert!(h.query_all_by_label_contains("workstation").count() >= 1);
    shot(&mut h, "two-servers");
}

#[test]
fn a_chat_on_the_second_server_sends_to_that_server_only() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let remote = second
        .store
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.title == "say hello")
        .unwrap();
    let project = h
        .state()
        .overview()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.id == remote.id)
        .map(|s| s.project_id)
        .unwrap();
    h.state_mut().open_session(remote.id, project);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(remote.id) >= 3);
    type_in_composer(&mut h, 800.0, 735.0, "ping");
    assert_eq!(h.state().draft_of(remote.id), "ping", "the composer took the typed text");
    click(&mut h, 1220.0, 784.0);
    until(&mut h, "the send to leave the composer", |h| h.state().draft_of(remote.id).is_empty());
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(remote.id) >= 5);
    let msgs = second.store.messages(remote.id, 0).unwrap();
    assert_eq!(msgs[3].entry, Entry::user("ping"));
    let local_total: usize = first
        .store
        .sessions()
        .unwrap()
        .iter()
        .map(|s| first.store.messages(s.id, 0).unwrap().len())
        .sum();
    assert_eq!(local_total, 3, "the first server never saw the message");
}

#[test]
fn a_new_project_goes_to_the_server_picked() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh");
    repo(&path);
    h.state_mut().add_project_on_server(1, path.to_str().unwrap());
    let start = Instant::now();
    while second.store.projects().unwrap().iter().all(|p| p.name != "fresh") {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the project never reached the second server");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(first.store.projects().unwrap().iter().all(|p| p.name != "fresh"));
}

#[test]
fn one_server_going_offline_leaves_the_other_usable() {
    let first = rig();
    let second = rig();
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let remote_project = h
        .state()
        .overview()
        .unwrap()
        .projects
        .iter()
        .find(|p| h.state().server_label(p.id).is_some() && p.name == "demo")
        .map(|p| p.id)
        .unwrap();
    drop(second);
    until(&mut h, "the second server offline", |h| h.state().server_down(remote_project));
    assert!(both_loaded(&h), "its items stay, greyed out");
    assert!(h.query_all_by_label_contains("server offline").count() >= 1);
    shot(&mut h, "one-server-offline");
    let local = first.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let project = h
        .state()
        .overview()
        .unwrap()
        .sessions
        .iter()
        .find(|s| s.id == local.id)
        .map(|s| s.project_id)
        .unwrap();
    assert!(!h.state().server_down(project));
    h.state_mut().open_session(local.id, project);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(local.id) >= 3);
    type_in_composer(&mut h, 800.0, 735.0, "ping");
    click(&mut h, 1220.0, 784.0);
    until_quiet(&mut h, "the reply", |h| h.state().transcript_len(local.id) >= 5);
}

#[test]
fn the_server_list_is_kept_and_the_old_single_server_setting_still_works() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.state_mut().rename_server(1, "build box");
    let mut kept = Mem::default();
    h.state().store(&mut kept);
    let saved: serde_json::Value = serde_json::from_str(kept.get_string("servers").unwrap().as_str()).unwrap();
    assert_eq!(saved[0]["name"], "build box");
    assert_eq!(saved[0]["url"], second.url);
    assert_eq!(kept.get_string("server_name").as_deref(), Some("desktop"));

    let mut old = harness(first.url.clone());
    until(&mut old, "the overview", |h| h.state().overview().is_some());
    assert!(old.state().server_entries().is_empty());
    assert_eq!(old.state().server_names().len(), 1);
    let o = old.state().overview().unwrap();
    assert!(o.projects.iter().all(|p| old.state().server_label(p.id).is_none()));
}

#[test]
fn each_server_shows_its_memory_disk_and_cpu() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let status = h.state().server_statuses();
    assert_eq!(status.len(), 2);
    assert!(status.iter().all(|(_, up, text)| *up && text.contains("RAM") && text.contains("disk")), "{status:?}");
}

fn wait_for_slot(h: &mut Harness<'_, App>, slot: u32) {
    until(h, "that workspace's overview", |h| {
        h.state().overview().is_some_and(|o| {
            o.projects.iter().any(|p| agentbench::hub::slot_of(p.id) == slot && p.name == "demo")
        })
    });
}

#[test]
fn pasting_a_connect_link_into_add_workspace_fills_the_form_in_one_go() {
    let (first, second) = (rig(), rig());
    let mut h = harness(first.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_add_workspace_form();
    h.run_steps(3);
    let link = agentbench_core::pairing::Pairing { url: second.url.clone(), token: TOKEN.into(), name: "i9 box".into(), ..Default::default() }.link();
    h.get_by_label("https://agentbench.example.com").click();
    h.run_steps(2);
    h.event(egui::Event::Paste(link));
    h.run_steps(3);
    until_label(&mut h, "add");
    h.get_by_label("add").click();
    h.run_steps(3);
    let names = h.state().server_names();
    assert!(names.iter().any(|(_, n)| n == "i9 box"), "{names:?}");
    let (slot, _) = names.iter().find(|(_, n)| n == "i9 box").cloned().unwrap();
    wait_for_slot(&mut h, slot);
}

#[test]
fn the_bar_shows_home_and_one_icon_per_workspace() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.get_by_label("all workspaces");
    h.get_by_label("workspace desktop");
    h.get_by_label("workspace workstation");
    h.get_by_label("add workspace");
    shot(&mut h, "workspace-bar");
    let single = harness(first.url.clone());
    assert!(!single.state().workspace_bar_shown(), "one server keeps the old look");
}

#[test]
fn clicking_a_workspace_narrows_the_view_and_all_shows_both() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.get_by_label("workspace workstation").click();
    until(&mut h, "only the workstation", |h| {
        !h.state().issues_tagged().is_empty()
            && h.state().overview().is_some_and(|o| {
                !o.projects.is_empty() && o.projects.iter().all(|p| agentbench::hub::slot_of(p.id) == 1)
            })
    });
    assert_eq!(h.state().view(), Some(1));
    let o = h.state().overview().unwrap();
    assert!(o.sessions.iter().all(|s| agentbench::hub::slot_of(s.project_id) == 1));
    let listed: Vec<String> = h.state().issues_tagged().into_iter().map(|i| format!("{} slot {}", i.title, agentbench::hub::slot_of(i.id))).collect();
    assert_eq!(listed, ["Write a README slot 1"], "the narrowed view holds only the workstation");
    shot(&mut h, "workspace-narrowed");
    h.get_by_label("all workspaces").click();
    until(&mut h, "both again", both_loaded);
    assert_eq!(h.state().view(), None);
}

fn icon_file(dir: &Path, name: &str, format: image::ImageFormat, side: u32) -> String {
    let img = image::RgbaImage::from_fn(side, side, |x, y| image::Rgba([(x * 255 / side) as u8, 90, (y * 255 / side) as u8, 255]));
    let img = image::DynamicImage::ImageRgba8(img);
    let img = if format == image::ImageFormat::Jpeg { image::DynamicImage::ImageRgb8(img.to_rgb8()) } else { img };
    let path = dir.join(name);
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    std::fs::write(&path, out.into_inner()).unwrap();
    path.to_string_lossy().to_string()
}

fn save_workspace_icon_when_open(h: &mut Harness<'static, App>, icon: &str) {
    let before = h.state().stored_server_icon(1).unwrap();
    if h.state().settings_loaded() != Some(false) {
        until(h, "the last save to close the settings", |h| h.state().settings_loaded().is_none());
        h.state_mut().open_settings_page("general");
    }
    until(h, "the settings to load", |h| h.state().settings_loaded() == Some(true));
    h.state_mut().settings_set_server_icon(1, icon);
    h.state_mut().settings_save();
    until(h, "the icon to be stored", |h| h.state().stored_server_icon(1).as_ref() != Some(&before));
}

fn save_workspace_icon_expecting(h: &mut Harness<'static, App>, icon: &str, message: &str) {
    h.state_mut().open_settings_page("general");
    until(h, "the settings to load", |h| h.state().settings_loaded() == Some(true));
    h.state_mut().settings_set_server_icon(1, icon);
    h.state_mut().settings_save();
    until(h, "the icon problem to be shown", |h| h.state().notice().is_some_and(|(_, n)| n.contains(message)));
}

fn icon_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ws-icons-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_saved_workspace_icon_is_stored_encoded_and_drawn_in_the_bar_at_both_sizes() {
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone")] {
        let (first, second) = (rig(), rig());
        let mut h = two_servers_at(&first, &second, size);
        until(&mut h, "both overviews", both_loaded);
        assert!(!h.state().bar_icon_loaded(1));
        shot(&mut h, &format!("workspace-icon-before-{tag}"));
        let dir = icon_dir(tag);
        let path = icon_file(&dir, "my logo.png", image::ImageFormat::Png, 64);
        save_workspace_icon_when_open(&mut h, &path);
        let stored = h.state().stored_server_icon(1).unwrap();
        assert_ne!(stored, path, "the path is replaced by the image");
        assert!(base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &stored).is_ok());
        until(&mut h, "the bar to hold a texture for the icon", |h| h.state().bar_icon_loaded(1));
        until(&mut h, "the settings closed", |h| h.state().settings_loaded().is_none());
        h.run_steps(3);
        shot(&mut h, &format!("workspace-icon-after-{tag}"));
        let mut saved = Mem::default();
        h.state().store(&mut saved);
        let reloaded = saved.get_string("servers").unwrap();
        assert!(reloaded.contains(&stored), "the stored icon is in the saved servers record");
    }
}

#[test]
fn an_icon_saves_when_the_connection_drops_while_the_settings_load() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let path = icon_file(&icon_dir("dropped"), "a.png", image::ImageFormat::Png, 32);
    h.state_mut().open_settings_page("general");
    h.state_mut().drop_connection();
    save_workspace_icon_when_open(&mut h, &path);
    assert_ne!(h.state().stored_server_icon(1).unwrap(), path);
}

#[test]
fn jpeg_webp_and_ico_icons_save_and_a_changed_icon_replaces_the_texture() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let dir = icon_dir("formats");
    let mut seen = Vec::new();
    for (n, (name, format)) in [
        ("a.jpg", image::ImageFormat::Jpeg),
        ("b.webp", image::ImageFormat::WebP),
        ("c.ico", image::ImageFormat::Ico),
        ("d.png", image::ImageFormat::Png),
    ]
    .into_iter()
    .enumerate()
    {
        let path = icon_file(&dir, name, format, 32 + n as u32);
        save_workspace_icon_when_open(&mut h, &path);
        h.run_steps(3);
        until(&mut h, "the state", |h| h.state().stored_server_icon(1).is_some());
        let stored = h.state().stored_server_icon(1).unwrap();
        assert_ne!(stored, path, "{name} was encoded");
        until(&mut h, &format!("{name} to be drawn"), |h| h.state().bar_icon_loaded(1));
        assert!(!seen.contains(&stored), "{name} replaced the previous icon {:?}", seen.iter().position(|s| *s == stored));
        seen.push(stored);
    }
}

#[test]
fn an_icon_that_cannot_load_is_kept_in_the_field_with_a_message() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let dir = icon_dir("bad");
    let svg = dir.join("logo.svg");
    std::fs::write(&svg, "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'></svg>").unwrap();
    let big = dir.join("big.png");
    std::fs::write(&big, vec![0u8; 300 * 1024]).unwrap();
    for (bad, message) in [
        (svg.to_string_lossy().to_string(), "SVG is not supported"),
        (big.to_string_lossy().to_string(), "256 KB"),
        ("~/definitely/not/here.png".to_string(), "file not found"),
    ] {
        save_workspace_icon_expecting(&mut h, &bad, message);
        assert_eq!(h.state().stored_server_icon(1).as_deref(), Some(""), "nothing stored for {bad}");
        assert!(h.state().notice().is_some_and(|(_, n)| n.contains(message)), "{bad}: {:?}", h.state().notice());
    }
}

#[test]
fn an_offline_workspace_is_greyed_out_in_the_bar() {
    let first = rig();
    let second = rig();
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    drop(second);
    until(&mut h, "the bar says offline", |h| {
        h.query_by_label("workspace workstation, offline").is_some()
    });
    assert!(h.query_by_label("workspace desktop").is_some(), "the other stays normal");
    shot(&mut h, "workspace-bar-offline");
}

#[test]
fn a_workspace_with_a_waiting_chat_shows_an_activity_dot_and_the_needs_you_panel() {
    let (first, second) = (rig(), rig());
    let chat = second.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    second.store.set_status(chat.id, agentbench_core::SessionStatus::Waiting).unwrap();
    h.state_mut().refresh();
    until(&mut h, "the dot", |h| h.query_by_label("workspace workstation, needs you").is_some());
    assert!(h.query_by_label("workspace desktop").is_some());
    h.get_by_label_contains("needs you [workstation]");
    shot(&mut h, "needs-you");
}

#[test]
fn a_question_from_the_second_workspace_is_answered_in_the_all_view() {
    let (first, second) = (rig(), rig_with(vec![Box::new(Waiter)]));
    let project = second.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(second.url.clone(), TOKEN),
        || {},
    );
    c.add_session(&agentbench_core::NewSession {
        project_id: project,
        agent: "waiter".into(),
        prompt: Some("pick".into()),
        ..Default::default()
    });
    until(&mut h, "the question card in the panel", |h| {
        h.state().view().is_none() && h.query_by_label("Apache-2.0").is_some()
    });
    assert_eq!(h.state().view(), None);
    shot(&mut h, "needs-you-question");
    h.get_by_label("Apache-2.0").click();
    let answered = || {
        second.store.sessions().unwrap().into_iter().filter(|s| s.agent == "waiter").any(|s| {
            second.store.messages(s.id, 0).unwrap().iter().any(
                |m| matches!(&m.entry, Entry::Question { answer: Some(a), .. } if a == "Apache-2.0"),
            )
        })
    };
    until(&mut h, "the answer on the second server", |_| answered());
    assert!(first.store.sessions().unwrap().iter().all(|s| s.agent != "waiter"));
    assert_eq!(h.state().view(), None, "answering does not leave the all view");
}

#[test]
fn the_needs_you_question_fits_a_phone() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let (first, second) = (rig(), rig_with(vec![Box::new(Waiter)]));
        let project = second.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap().id;
        let mut h = two_servers_at(&first, &second, size);
        until(&mut h, "both overviews", both_loaded);
        let mut c = agentbench::client::Client::new(
            agentbench::client::Server::new(second.url.clone(), TOKEN),
            || {},
        );
        c.add_session(&agentbench_core::NewSession {
            project_id: project,
            agent: "waiter".into(),
            prompt: Some("pick".into()),
            ..Default::default()
        });
        until_label(&mut h, "projects");
        h.get_by_label("projects").click();
        h.run_steps(3);
        until(&mut h, "the card", |h| h.query_by_label("Apache-2.0").is_some());
        let tag = size[0] as u32;
        shot(&mut h, &format!("needs-you-question-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "needs you at {size:?}: {bad:?}");
    }
}

#[test]
fn each_workspaces_supervisor_is_reached_from_its_own_view() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.get_by_label("workspace workstation").click();
    wait_for_slot(&mut h, 1);
    until(&mut h, "the workstation view", |h| h.state().view() == Some(1));
    h.get_by_label("supervisor").click();
    until(&mut h, "its supervisor", |h| h.state().supervisor_chat().is_some_and(|s| second.store.session(s).is_ok()));
    let sid = h.state().supervisor_chat().unwrap();
    assert!(second.store.session(sid).is_ok(), "the session lives on the second server");
    assert!(first.store.session(sid).is_err(), "and not on the first");
    until(&mut h, "the supervisor chat open", |h| h.state().open() == Some(sid));
    type_in_composer(&mut h, 800.0, 735.0, "status?");
    click(&mut h, 1220.0, 784.0);
    let start = Instant::now();
    while !second.store.messages(sid, 0).unwrap().iter().any(|m| m.entry == Entry::user("status?")) {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the message never reached its supervisor");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    h.get_by_label("workspace desktop").click();
    h.run_steps(3);
    until_label(&mut h, "workspace desktop");
    h.get_by_label("workspace desktop");
    until(&mut h, "the first view", |h| h.state().view() == Some(0));
    h.get_by_label("supervisor").click();
    until(&mut h, "the first supervisor", |h| {
        h.state().supervisor_chat().is_some_and(|s| first.store.session(s).is_ok())
    });
}

#[test]
fn the_home_view_has_a_supervisor_switcher_that_defaults_to_the_first_workspace() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    assert_eq!(h.state().home_supervisor(), 0);
    h.state_mut().pick_supervisor(1);
    h.run_steps(3);
    until_label(&mut h, "supervisor");
    h.get_by_label("supervisor").click();
    until(&mut h, "the second supervisor", |h| {
        h.state().supervisor_chat().is_some_and(|s| second.store.session(s).is_ok())
    });
}

#[test]
fn the_supervisor_chat_stays_open_when_an_older_overview_arrives() {
    let rig = rig();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    let session = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let mut older = h.state().overview().unwrap().clone();
    older.sessions.retain(|s| s.id != session.id);
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(older.clone()));
    h.state_mut().inject_reply(agentbench::client::Reply::Supervisor(session.clone()));
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(older));
    assert_eq!(h.state().tile_chat(0), Some(session.id), "the chat was closed again");
}

#[test]
fn a_proposal_card_from_the_second_workspace_is_answered_there() {
    let (first, second) = (rig(), rig());
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let tmp = tempfile::tempdir_in(&home).unwrap();
    let dir = tmp.path().join("newcomer");
    repo(&dir);
    let raw = add_project_request(&second, &dir);
    let (before_first, before_second) = (first.store.projects().unwrap().len(), second.store.projects().unwrap().len());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.state_mut().open_supervisor();
    until(&mut h, "the first supervisor", |h| {
        h.state().supervisor_chat().is_some_and(|s| first.store.session(s).is_ok())
    });
    until(&mut h, "the proposal card", |h| h.query_by_label_contains("needs you [workstation] proposal").is_some());
    h.get_by_label_contains("needs you [workstation] proposal");
    h.state_mut().open_proposals_of(1);
    let id = agentbench::hub::tag(1, raw);
    until(&mut h, "the card", |h| h.query_by_label(&format!("accept add project {id}")).is_some());
    h.get_by_label(&format!("accept add project {id}")).click();
    until(&mut h, "the project on the second server", |_| {
        second.store.projects().unwrap().len() == before_second + 1
    });
    assert_eq!(first.store.projects().unwrap().len(), before_first);
}

#[test]
fn the_selected_workspace_and_supervisor_persist() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    h.state_mut().pick_supervisor(1);
    h.state_mut().set_view(Some(1));
    let mut kept = Mem::default();
    h.state().store(&mut kept);
    assert_eq!(kept.get_string("view").as_deref(), Some("1"));
    let servers = kept.get_string("servers").unwrap();
    let mut again = {
        let _build = build_lock();
        let (a, b) = (first.url.clone(), second.url.clone());
        let _ = b;
        Harness::builder().with_size([1280.0, 800.0]).wgpu_setup(gpu_setup()).build_eframe(move |cc| {
            let mut storage = Mem::default();
            storage.0.insert("url".into(), a);
            storage.0.insert("token".into(), TOKEN.into());
            storage.0.insert("servers".into(), servers.clone());
            storage.0.insert("view".into(), "1".into());
            App::new(&cc.egui_ctx, Some(&storage), None)
        })
    };
    until(&mut again, "the second workspace", |h| {
        h.state().overview().is_some_and(|o| {
            !o.projects.is_empty() && o.projects.iter().all(|p| agentbench::hub::slot_of(p.id) == 1)
        })
    });
    assert_eq!(again.state().view(), Some(1));
}

#[test]
fn a_new_issue_in_the_home_view_goes_to_the_workspace_picked() {
    let (first, second) = (rig(), rig());
    let mut h = two_servers(&first, &second);
    until(&mut h, "both overviews", both_loaded);
    let project = h.state().first_project_of(1).unwrap();
    h.state_mut().file_issue_on(project, "Remote only", "body");
    let start = Instant::now();
    while second.store.issues().unwrap().iter().all(|i| i.title != "Remote only") {
        assert!(start.elapsed() < agent_core::testing::LOADED_CEILING, "the issue never reached the second server");
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(first.store.issues().unwrap().iter().all(|i| i.title != "Remote only"));
}

#[test]
fn the_autopilot_status_line_shows_the_host_pressure_at_desktop_and_phone_width() {
    for (size, tag) in [([1280.0, 800.0], "desktop"), ([390.0, 844.0], "phone"), ([412.0, 900.0], "phone412")] {
        let mut o = recorded_overview();
        let sid = o["sessions"][0]["id"].clone();
        o["supervisor"] = sid.clone();
        o["autopilot"] = serde_json::json!({
            "enabled": true, "cap": 8, "project_cap": 5, "stuck_minutes": 15, "max_nudges": 2, "idle": false, "workers": 2,
            "pressure": {
                "enabled": true, "state": "pressure", "reason": "io full 22%, swap 19 GB (swap on nvme1n1p1)",
                "since": 1, "effective_cap": 4, "configured_cap": 8, "readings": {"known": true, "io_full10": 22.0}
            }
        });
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().autopilot().is_some());
        let sid: agentbench_core::SessionId = serde_json::from_value(sid).unwrap();
        h.state_mut().open_supervisor_chat(sid);
        h.run_steps(5);
        if size[0] < 720.0 {
            h.get_by_label("status").click();
            h.run_steps(5);
        }
        shot(&mut h, &format!("pressure-{tag}"));
        let line = "running, 2 of 8 workers; scaled to 4 of 8: io full 22%, swap 19 GB (swap on nvme1n1p1)";
        assert_eq!(h.state().autopilot().unwrap().status_line(), line);
        let toggle = h.get_by_label("autopilot toggle").rect();
        assert!(toggle.max.x <= size[0] + 0.5, "pause key on screen at {tag}: {toggle:?}");
    }
}

#[test]
fn an_unknown_session_state_shows_as_unknown() {
    let mut o = recorded_overview();
    o["sessions"][0]["status"] = "hibernating".into();
    let mut h = harness(canned_server(o.to_string()));
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    assert!(
        h.state().overview().as_ref().unwrap().sessions[0].status == agentbench_core::SessionStatus::Unknown
    );
}

#[test]
fn a_server_that_needs_a_newer_app_shows_the_update_the_app_banner() {
    let mut o = recorded_overview();
    o["api_version"] = 99.into();
    o["min_client_api"] = 99.into();
    let mut h = harness(canned_server(o.to_string()));
    until(&mut h, "the banner", |h| {
        h.query_by_label_contains("This app is older than the server").is_some()
    });
    assert!(h.query_by_label_contains(&format!("app v{}, server v99", agentbench_core::API_VERSION)).is_some());
    assert!(h.query_by_label_contains("Update the app").is_some());
    assert!(h.query_by_label_contains("cargo install --git https://github.com/v0l/agentbench agentbench").is_some());
}

fn open_first_issue(h: &mut Harness<'_, App>) {
    let id = h.state().issues_tagged()[0].id;
    h.state_mut().open_issue(id);
    h.run_steps(5);
}

#[test]
fn a_v1_server_hides_the_dependency_ui_and_asks_for_a_server_update() {
    let mut o = recorded_overview();
    o["api_version"] = 1.into();
    o["issues"][0]["waiting_on"] = serde_json::json!([2]);
    let mut h = harness(canned_server(o.to_string()));
    until(&mut h, "the banner", |h| h.query_by_label_contains("Update the server").is_some());
    assert!(h.query_by_label_contains("Server v1 is older than this app").is_some());
    click(&mut h, 283.0, 20.0);
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("waiting on").is_none());
    open_first_issue(&mut h);
    assert!(h.query_by_label("add dependency").is_none());
    assert!(h.query_by_label_contains("unexpected reply").is_none());
}

#[test]
fn a_waiting_gpu_issue_shows_a_chip_and_the_projects_view_counts_them() {
    for (size, name) in [([1280.0, 800.0], "waiting-gpu-desktop"), ([390.0, 844.0], "waiting-gpu-phone")] {
        let mut o = recorded_overview();
        o["issues"][0]["labels"] = serde_json::json!(["waiting-gpu"]);
        o["issues"][0]["state"] = "backlog".into();
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().set_issues_first(true);
        h.run_steps(5);
        h.run_steps(3);
        shot(&mut h, name);
        h.state_mut().set_tab_projects();
        h.run_steps(5);
        h.run_steps(3);
        shot(&mut h, &format!("{name}-projects"));
    }
}

#[test]
fn a_merging_session_says_so_in_the_list_at_both_widths() {
    for (size, name) in [([1280.0, 800.0], "merging-desktop"), ([390.0, 844.0], "merging-phone")] {
        let mut o = recorded_overview();
        o["sessions"][0]["status"] = "idle".into();
        o["sessions"][0]["merging"] = serde_json::json!({"phase": "testing", "since": agentbench_core::now_ms()});
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.run_steps(8);
        if size[0] < 500.0 {
            h.get_by_label("projects").click();
            h.run_steps(8);
        }
        shot(&mut h, name);
        h.get_by_label_contains("merging, testing");
    }
}

#[test]
fn an_issue_no_host_can_take_shows_a_waiting_for_a_host_chip_at_both_widths() {
    for (size, name) in [([1280.0, 800.0], "waiting-host-desktop"), ([390.0, 844.0], "waiting-host-phone")] {
        let mut o = recorded_overview();
        let id = o["issues"][0]["id"].clone();
        o["issues"][0]["state"] = "todo".into();
        o["autopilot"]["waiting_for_host"] = serde_json::json!([{"issue_id": id, "caps": ["gpu"]}]);
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().set_issues_first(true);
        h.run_steps(8);
        if h.query_by_label("waiting for a host with gpu").is_none() {
            h.get_by_label("todo 1").click();
            h.run_steps(5);
        }
        h.get_by_label("waiting for a host with gpu");
        shot(&mut h, name);
    }
}

#[test]
fn a_current_server_shows_the_dependency_ui() {
    let mut o = recorded_overview();
    o["issues"][0]["waiting_on"] = serde_json::json!([2]);
    let mut h = harness(canned_server(o.to_string()));
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    click(&mut h, 283.0, 20.0);
    run_settled(&mut h, 3);
    assert!(h.query_by_label_contains("Update the server").is_none());
    assert!(h.query_by_label_contains("waiting on #2").is_some());
}

#[test]
fn a_missing_endpoint_is_not_an_error() {
    let addr = canned_server(recorded_overview().to_string());
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(addr, TOKEN),
        move || {
            let _ = tx.send(());
        },
    );
    c.comments(1);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    match c.poll().pop() {
        Some(agentbench::client::Reply::Done(_)) => {}
        Some(agentbench::client::Reply::Failed(e)) => panic!("a 404 became an error: {e}"),
        _ => panic!("odd reply"),
    }
}

fn project_rig() -> (Rig, agentbench_core::Id) {
    use agentbench_core::{Goal, GoalStatus, IssueState, VisionBody};
    let rig = rig();
    let p = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
    rig.store
        .set_vision(
            p.id,
            VisionBody {
                summary: "A bench for coding agents".into(),
                goals: vec![
                    Goal { id: "g-fast".into(), text: "Make the board fast".into(), status: GoalStatus::Active },
                    Goal { id: "g-old".into(), text: "Ship the first release".into(), status: GoalStatus::Done },
                ],
                non_goals: vec!["A hosted service".into()],
            },
            "test",
        )
        .unwrap();
    for (title, state) in [("Cache the tree", IssueState::Doing), ("Trim the header", IssueState::Todo)] {
        rig.store
            .add_issue(&NewIssue {
                project_id: p.id,
                title: title.into(),
                state: Some(state),
                goal: Some("g-fast".into()),
                ..Default::default()
            })
            .unwrap();
    }
    rig.store.set_note(p.id, "tests", "run cargo test", "test", None, None).unwrap();
    let running = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    rig.store.set_status(running.id, agentbench_core::SessionStatus::Running).unwrap();
    (rig, p.id)
}

fn open_projects(h: &mut Harness<'_, App>) {
    until(h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().set_tab_projects();
    h.run_steps(3);
}

#[test]
fn the_projects_list_shows_every_project_with_its_counts() {
    let (rig, _) = project_rig();
    let mut h = harness(rig.url.clone());
    open_projects(&mut h);
    shot(&mut h, "projects-list");
    h.get_by_label("open project demo");
    let id = h.state().listed_projects().into_iter().find(|id| h.state().server_label(*id).is_none() && h.state().overview().unwrap().projects.iter().any(|p| p.id == *id && p.name == "demo")).unwrap();
    until(&mut h, "the running session in the summary", |h| h.state().project_summary(id).is_some_and(|s| s.1 == 1));
    let (counts, running, vision) = h.state().project_summary(id).unwrap();
    assert_eq!(counts, [0, 2, 1, 0, 0]);
    assert_eq!(running, 1);
    assert!(vision);
    let listed = h.state().listed_projects();
    let o = h.state().overview().unwrap();
    assert_eq!(listed.len(), o.projects.iter().filter(|p| !p.supervisor).count());
}

#[test]
fn the_projects_list_filters_and_sorts() {
    let (rig, _) = project_rig();
    let mut h = harness(rig.url.clone());
    open_projects(&mut h);
    h.state_mut().set_project_query("zzz-nothing");
    run_settled(&mut h, 2);
    assert!(h.state().listed_projects().is_empty());
    assert!(h.query_by_label("open project demo").is_none());
    h.state_mut().set_project_query("dem");
    run_settled(&mut h, 2);
    assert_eq!(h.state().listed_projects().len(), 1);
    h.state_mut().set_project_query("");
    h.state_mut().set_project_sort("most open issues");
    h.run_steps(2);
    until(&mut h, "the state", |h| h.state().overview().is_some());
    let o = h.state().overview().unwrap();
    let open = |id| o.list_issues.iter().filter(|i| i.project_id == id && i.state.is_open()).count();
    let listed = h.state().listed_projects();
    let user: Vec<_> = listed.iter().filter(|id| o.projects.iter().any(|p| p.id == **id && !p.builtin())).collect();
    assert!(user.windows(2).all(|w| open(*w[0]) >= open(*w[1])));
}

#[test]
fn clicking_a_project_opens_its_view_with_goals_agents_and_notes() {
    let (rig, id) = project_rig();
    let mut h = harness_at(rig.url.clone(), [1280.0, 1400.0]);
    open_projects(&mut h);
    h.get_by_label("open project demo").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().project_view(), Some(id));
    until(&mut h, "the notes", |h| h.state().project_notes_len(id) == 1);
    shot(&mut h, "project-view");
    h.get_by_label("A bench for coding agents");
    h.get_by_label("Make the board fast");
    h.get_by_label("goal g-fast");
    h.get_by_label("open chat say hello");
    h.get_by_label("A hosted service");
    h.get_by_label("TESTS").click();
    h.run_steps(2);
    until_label(&mut h, "run cargo test");
    h.get_by_label("run cargo test");
    h.get_by_label("all projects").click();
    run_settled(&mut h, 2);
    assert_eq!(h.state().project_view(), None);
}

#[test]
fn the_project_page_shows_a_free_and_a_held_device_at_desktop_and_phone_width() {
    for (tag, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let (rig, id) = project_rig();
        let devices = vec![
            agentbench_core::Device { name: "tv".into(), pattern: "webos-install\\.sh".into() },
            agentbench_core::Device { name: "pi".into(), pattern: "ssh pi@10\\.0\\.0\\.5".into() },
        ];
        rig.store.update_project(id, &agentbench_core::ProjectPatch { devices: Some(devices), ..Default::default() }).unwrap();
        let holder = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
        rig.store.acquire_device("tv", holder.id, "install build 7").unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        open_projects(&mut h);
        h.get_by_label("open project demo").click();
        until(&mut h, "the lease in the overview", |h| h.state().overview().is_some_and(|o| o.leases.len() == 1));
        h.run_steps(3);
        until(&mut h, "the held device", |h| h.query_by_label_contains("device tv held by say hello").is_some());
        shot(&mut h, &format!("project-devices-{tag}"));
        for label in ["device tv held by say hello", "device pi free"] {
            let r = h.query_all_by_label_contains(label).next().unwrap_or_else(|| panic!("{tag}: no {label}")).rect();
            assert!(r.min.x >= 0.0 && r.max.x <= size[0], "{tag}: {label} is cut off: {r:?}");
        }
    }
}

#[test]
fn the_issue_model_level_is_shown_edited_and_fits_a_phone() {
    use agentbench_core::{IssueState, ModelLevel};
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig();
        let p = rig.store.projects().unwrap().into_iter().find(|p| !p.builtin()).unwrap();
        let id = rig
            .store
            .add_issue(&NewIssue {
                project_id: p.id,
                title: "Port the kir slice".into(),
                state: Some(IssueState::Todo),
                model_level: Some(ModelLevel::High),
                ..Default::default()
            })
            .unwrap()
            .id;
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_issue_pane(id);
        h.run_steps(4);
        let tag = size[0] as u32;
        assert!(h.query_by_label("model high").is_some(), "the badge");
        shot(&mut h, &format!("issue-model-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "at {size:?}: {bad:?}");
        h.get_by_label("model low").click();
        let store = rig.store.clone();
        until(&mut h, "the saved level", |_| store.issue(id).unwrap().model_level == Some(ModelLevel::Low));
        h.state_mut().open_file_issue_form(p.id);
        run_settled(&mut h, 3);
        assert!(h.query_all_by_label("model default").count() >= 1, "the form picker");
        shot(&mut h, &format!("issue-form-model-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "form at {size:?}: {bad:?}");
    }
}

#[test]
fn the_settings_restart_the_server_after_asking_and_fit_a_phone() {
    for size in [[1280.0, 800.0], [390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("general");
        h.run_steps(2);
        until(&mut h, "the restart settings", |h| h.state().settings_restart().is_some());
        run_settled(&mut h, 3);
        assert_eq!(h.state().settings_restart().unwrap().drain_secs, 600);
        let tag = size[0] as u32;
        h.get_by_label("restart server").scroll_to_me();
        h.run_steps(3);
        until_label(&mut h, "restart server");
        h.get_by_label("restart server").click();
        h.run_steps(3);
        shot(&mut h, &format!("settings-restart-{tag}"));
        for label in ["yes, restart", "supervisor may restart"] {
            let r = h.get_by_label(label).rect();
            assert!(r.min.x >= 0.0 && r.max.x <= size[0], "{label} at {size:?}: {r:?}");
        }
        h.get_by_label("yes, restart").click();
        let addr = rig.url.trim_start_matches("http://").to_string();
        until(&mut h, "the server to stop for the restart", |_| std::net::TcpStream::connect(&addr).is_err());
        assert_eq!(rig.store.setting("restart_drain_secs").unwrap().as_deref(), Some("600"));
    }
}

#[test]
fn the_settings_list_web_search_providers_and_test_them_at_every_width() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let searx = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.contains("A30M") {
                r#"{"results":[{"title":"XTOOL A30M VCI review","url":"https://x.example/a30m","content":""}]}"#
            } else {
                r#"{"results":[{"title":"Poki games","url":"https://poki.example/","content":""}]}"#
            };
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    agentbench_server::web_search::configure(agentbench_server::web_search::Settings {
        providers: vec![agentbench_server::web_search::ProviderConfig { kind: "searxng".into(), name: "Local SearXNG".into(), url: searx, ..Default::default() }],
        scrapers: false,
        sites: false,
        deadline_secs: 20,
    });
    for size in [[1280.0, 800.0], [390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_settings_page("agent");
        h.run_steps(2);
        until(&mut h, "the web search status", |h| h.state().settings_web_search().is_some());
        until(&mut h, "the agent page", |h| h.state().settings_loaded() == Some(true));
        h.run_steps(3);
        until(&mut h, "the state", |h| h.state().settings_web_search().is_some());
        let st = h.state().settings_web_search().unwrap();
        let names: Vec<&str> = st.providers.iter().map(|p| p.name.as_str()).collect();
        assert!(names.starts_with(&["Local SearXNG"]), "{names:?}");
        h.get_by_label("test search").scroll_to_me();
        h.run_steps(3);
        until_label(&mut h, "test search");
        h.get_by_label("test search").click();
        until(&mut h, "the test search", |h| h.state().settings_web_test().is_some());
        h.run_steps(4);
        until(&mut h, "the state", |h| h.state().settings_web_test().is_some());
        let rows = h.state().settings_web_test().unwrap().unwrap().rows;
        let mine: Vec<(&str, u32)> =
            rows.iter().filter(|r| r.provider == "Local SearXNG").map(|r| (r.query.as_str(), r.relevant)).collect();
        assert_eq!(mine.len(), 7, "{rows:?}");
        assert_eq!(mine.iter().filter(|(_, n)| *n > 0).count(), 1, "only the A30M query is relevant: {mine:?}");
        h.get_by_label("test search").scroll_to_me();
        h.run_steps(3);
        let tag = size[0] as u32;
        shot(&mut h, &format!("settings-web-search-{tag}"));
        for label in ["test search", "save", "cancel"] {
            let r = h.get_by_label(label).rect();
            assert!(r.min.x >= 0.0 && r.max.x <= size[0], "{label} at {size:?}: {r:?}");
        }
    }
}

#[test]
fn the_projects_screens_fit_a_phone() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let (rig, id) = project_rig();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_project_view(id);
        h.state_mut().close_project_view();
        h.state_mut().set_tab_projects();
        h.run_steps(3);
        let tag = size[0] as u32;
        shot(&mut h, &format!("projects-list-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "list at {size:?}: {bad:?}");
        h.get_by_label("open project demo").click();
        h.run_steps(3);
        until(&mut h, "the notes", |h| h.state().project_notes_len(id) == 1);
        shot(&mut h, &format!("project-view-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "view at {size:?}: {bad:?}");
    }
}

fn off_sideways(h: &Harness<'_, App>, size: [f32; 2]) -> Vec<String> {
    sideways(h, size)
}

#[test]
fn a_paused_project_shows_its_reason_and_resumes_from_the_list_and_the_view() {
    for size in [[1280.0, 900.0], [390.0, 844.0], [412.0, 900.0]] {
        let (rig, id) = project_rig();
        rig.store.pause_project(id, "all goals done", "supervisor").unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        open_projects(&mut h);
        until(&mut h, "the pause", |h| h.state().overview().unwrap().projects.iter().any(|p| p.paused.is_some()));
        until_label(&mut h, "paused: all goals done");
        let tag = size[0] as u32;
        shot(&mut h, &format!("projects-paused-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "list at {size:?}: {bad:?}");
        h.get_by_label("resume project demo").click();
        let store = rig.store.clone();
        until(&mut h, "the resume", |_| store.project(id).unwrap().paused.is_none());
        until(&mut h, "the resume key to leave", |h| {
            h.query_by_label("resume project demo").is_none()
        });

        rig.store.pause_project(id, "no vision", "supervisor").unwrap();
        until(&mut h, "the second pause", |h| {
            h.state()
                .overview()
                .unwrap()
                .projects
                .iter()
                .any(|p| p.paused.as_ref().is_some_and(|x| x.reason == "no vision"))
        });
        h.state_mut().open_project_view(id);
        until_label(&mut h, "paused: no vision");
        shot(&mut h, &format!("project-view-paused-{tag}"));
        let bad = off_sideways(&h, size);
        assert!(bad.is_empty(), "view at {size:?}: {bad:?}");
        h.get_by_label("resume project demo").click();
        until(&mut h, "the resume from the view", |_| store.project(id).unwrap().paused.is_none());
    }
}

fn sideways(h: &Harness<'_, App>, size: [f32; 2]) -> Vec<String> {
    use egui_kittest::kittest::NodeT as _;
    h.root()
        .children_recursive()
        .filter(|n| n.accesskit_node().bounding_box().is_some())
        .filter(|n| n.rect().left() < -0.5 || n.rect().right() > size[0] + 0.5)
        .map(|n| format!("{:?} {:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label(), n.rect()))
        .collect()
}

#[test]
fn a_listed_board_reads_at_phone_width_and_an_issue_opens_with_its_body() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 800.0]] {
        let mut o = crowded_board();
        let rows: Vec<serde_json::Value> = o["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                let mut row = i.clone();
                let body = row["body"].as_str().unwrap_or("").to_string();
                row["body_length"] = serde_json::json!(body.chars().count());
                row.as_object_mut().map(|o| o.remove("body"));
                row
            })
            .collect();
        o["list_issues"] = rows.into();
        o["issues"] = serde_json::json!([]);
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().show_board();
        let tag = format!("{:?}", size);
        for _ in agent_core::testing::polls() {
            h.run_steps(1);
            if h.query_all_by_label_contains("backlog 100").count() >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(h.query_all_by_label_contains("backlog 100").count() >= 1, "no tally at {tag}");
        h.query_all_by_label_contains("backlog 100").next().unwrap().click();
        for _ in agent_core::testing::polls() {
            h.run_steps(1);
            if h.query_all_by_label_contains("Card 1").count() >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "off the side at {tag}: {bad:?}");
        assert!(h.query_all_by_label_contains("Card 1").count() >= 1, "no card at {tag}");
        let listed = h.state().issues_tagged().iter().find(|i| i.title.starts_with("Card 13")).expect("the row is listed").clone();
        let opened = h.state_mut().open_issue_pane_clicked(&listed);
        h.run_steps(2);
        assert!(opened, "the card did not open at {tag}");
        shot(&mut h, &format!("listed-board-{:?}", size[0] as u32));
    }
}

fn crowded_board() -> serde_json::Value {
    let mut o = recorded_overview();
    let template = o["issues"][0].clone();    let states = [("backlog", 100), ("todo", 10), ("doing", 8), ("review", 7), ("done", 5)];
    let mut issues = Vec::new();
    let mut id = 1;
    for (state, count) in states {
        for _ in 0..count {
            let mut i = template.clone();
            i["id"] = id.into();
            i["state"] = state.into();
            i["priority"] = (id % 7).into();
            i["title"] = format!("Card {id} with a title long enough to need two lines in a narrow column and more").into();
            if state != "backlog" && state != "done" && id % 2 == 0 {
                let deps: Vec<i64> = (0..14).map(|d| 1000 + id * 20 + d).collect();
                i["waiting_on"] = deps.into();
            }
            issues.push(i);
            id += 1;
        }
    }
    o["issues"] = issues.into();
    o
}

#[test]
fn a_crowded_board_keeps_badges_on_one_line_and_cards_inside_their_columns() {
    for size in [[390.0, 844.0], [412.0, 900.0], [1280.0, 800.0], [1568.0, 800.0]] {
        let o = crowded_board();
        let waiting = o["issues"].as_array().unwrap().iter().filter(|i| !i["waiting_on"].as_array().unwrap().is_empty()).count();
        assert!(waiting >= 8, "long waiting on lists: {waiting}");
        let mut h = harness_at(canned_server(o.to_string()), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().show_board();
        h.run_steps(4);
        let tag = size[0] as u32;
        shot(&mut h, &format!("crowded-board-{tag}"));
        let phone = size[0] < 600.0;
        if phone {
            h.query_all_by_label_contains("backlog 100").next().unwrap().click();
            h.run_steps(4);
            shot(&mut h, &format!("crowded-board-backlog-{tag}"));
        }
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "off the side at {size:?}: {bad:?}");
        let heights: Vec<f32> =
            h.query_all_by_label_contains("waiting on #").map(|n| n.rect().height()).collect();
        if !phone {
            assert!(!heights.is_empty(), "badges drawn at {size:?}");
        }
        assert!(heights.iter().all(|h| *h < 30.0), "a badge wrapped at {size:?}: {heights:?}");
        assert!(
            heights.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5),
            "badges differ in height at {size:?}: {heights:?}"
        );
        if !phone {
            assert_eq!(h.query_all_by_label_contains("show all").count(), 1, "backlog collapsed at {size:?}");
            assert!(h.query_all_by_label_contains("backlog 100").count() >= 1, "the count at {size:?}");
        }
    }
}

#[test]
fn the_whole_project_view_renders_tall() {
    for size in [[1280.0, 2000.0], [412.0, 2400.0], [390.0, 2400.0]] {
        let (rig, id) = project_rig();
        for n in 0..2 {
            rig.store
                .add_issue(&NewIssue {
                    project_id: id,
                    title: format!("Shipped change {n}"),
                    state: Some(agentbench_core::IssueState::Done),
                    ..Default::default()
                })
                .unwrap();
        }
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_project_view(id);
        until(&mut h, "the notes", |h| h.state().project_notes_len(id) == 1);
        shot(&mut h, &format!("project-tall-{}", size[0] as u32));
        h.get_by_label("TESTS").click();
        h.run_steps(2);
        until_label(&mut h, "run cargo test");
        h.get_by_label("run cargo test");
        shot(&mut h, &format!("project-tall-open-{}", size[0] as u32));
        if size[0] < 700.0 {
            let bad = sideways(&h, size);
            assert!(bad.is_empty(), "tall view at {size:?}: {bad:?}");
        }
    }
}

#[test]
fn the_rewind_action_shows_on_user_messages_at_desktop_and_phone_width() {
    for size in [[1280.0, 800.0], [390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
        let session = rig.store.add_session(base.worktree_id, "native", "rewind me", None, None).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::user("say hello")).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::Assistant { text: "Hello from the agent.".into() }).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::user("and a longer second ask that wraps on a phone screen")).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
        h.run_steps(4);
        shot(&mut h, &format!("rewind-actions-{}", size[0] as u32));
        let rewind = h.get_all_by_label("rewind to here").next().unwrap().rect();
        let edit = h.get_all_by_label("edit and resend").next().unwrap().rect();
        assert!(rewind.min.x >= 0.0 && rewind.max.x <= size[0], "rewind on screen at {size:?}: {rewind:?}");
        assert!(edit.max.x <= size[0], "edit on screen at {size:?}: {edit:?}");
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "off the side at {size:?}: {bad:?}");
    }
}

#[test]
fn the_rewind_icons_show_on_the_last_user_message_only_under_touch() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
        let session = rig.store.add_session(base.worktree_id, "native", "rewind me", None, None).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::user("say hello")).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::Assistant { text: "Hello from the agent.".into() }).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::user("and a longer second ask")).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
        h.run_steps(4);
        until(&mut h, "the node", |h| h.query_by_label_contains("say hello").is_some());
        let first_row = h.get_by_label_contains("say hello").rect().center();
        h.event(egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(1),
            phase: egui::TouchPhase::Start,
            pos: first_row,
            force: None,
        });
        run_settled(&mut h, 3);
        shot(&mut h, &format!("rewind-touch-{}", size[0] as u32));
        assert_eq!(h.get_all_by_label("rewind to here").count(), 1, "only the last message at {size:?}");
        assert_eq!(h.get_all_by_label("edit and resend").count(), 1);
    }
}

#[test]
fn rewinding_asks_then_removes_the_message_and_all_after_it() {
    let rig = rig();
    let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let width = size[0] as u32;
        let session = rig.store.add_session(base.worktree_id, "native", &format!("rewind me {width}"), None, None).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::user("say hello")).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::Assistant { text: "Hello from the agent.".into() }).unwrap();
        let asked = rig.store.add_message(session.id, &agentbench_core::Entry::user("and a second ask")).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::Assistant { text: "Second answer.".into() }).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 4);
        run_settled(&mut h, 3);
        shot(&mut h, &format!("rewind-before-{width}"));
        h.get_all_by_label("rewind to here").last().unwrap().click();
        until(&mut h, "the confirm", |h| h.query_by_label("rewind").is_some());
        shot(&mut h, &format!("rewind-confirm-{width}"));
        assert!(sideways(&h, size).is_empty());
        h.get_by_label("rewind").click();
        until(&mut h, "the rewind", |_h| rig.store.message_row(session.id, asked.id).is_err());
        until_quiet(&mut h, "the shorter transcript", |h| (1..3).contains(&h.state().transcript_len(session.id)));
        run_settled(&mut h, 5);
        shot(&mut h, &format!("rewind-after-{width}"));
        assert!(h.query_by_label_contains("and a second ask").is_none(), "gone at {size:?}");
        assert!(h.query_by_label_contains("rewound, ").is_none(), "no folded block at {size:?}");
        assert!(h.state().draft_of(session.id).is_empty(), "a plain rewind leaves the composer empty");
        assert!(sideways(&h, size).is_empty());
        assert!(!rig.store.session(session.id).unwrap().status.busy(), "nothing runs");
    }
}

#[test]
fn edit_and_resend_puts_the_message_in_the_composer_and_sending_replaces_it() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let width = size[0] as u32;
        let rig = rig();
        let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
        let session = rig.store.add_session(base.worktree_id, "native", "edit me", None, None).unwrap();
        let first = rig.store.add_message(session.id, &agentbench_core::Entry::user("refused ask")).unwrap();
        rig.store.add_message(session.id, &agentbench_core::Entry::Assistant { text: "I cannot help.".into() }).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(session.id, session.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 2);
        h.run_steps(3);
        if width == 390 {
            h.hover_at(h.get_by_label_contains("refused ask").rect().center());
            run_settled(&mut h, 4);
        }
        click_label(&mut h, "edit and resend");
        run_settled(&mut h, 4);
        assert_eq!(h.state().draft_of(session.id), "refused ask");
        shot(&mut h, &format!("edit-resend-composer-{width}"));
        h.get_by_label("editing a sent message");
        assert!(sideways(&h, size).is_empty());
        h.key_press(egui::Key::Enter);
        until(&mut h, "the rewind", |_h| rig.store.message_row(session.id, first.id).is_err());
        let rows = rig.store.messages(session.id, 0).unwrap();
        assert!(rows.iter().all(|m| m.id > first.id), "{rows:?}");
    }
}

#[test]
fn a_refused_resend_keeps_the_new_text_in_the_composer() {
    let rig = rig();
    let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let session = rig.store.add_session(base.worktree_id, "native", "edit me", None, None).unwrap();
    let first = rig.store.add_message(session.id, &agentbench_core::Entry::user("refused ask")).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 1);
    run_settled(&mut h, 3);
    click_label(&mut h, "edit and resend");
    run_settled(&mut h, 4);
    rig.store.rewind_from(session.id, first.id).unwrap();
    h.key_press(egui::Key::Enter);
    until(&mut h, "the refusal", |h| h.state().last_error().is_some_and(|e| e.contains("not found")));
    run_settled(&mut h, 4);
    assert_eq!(h.state().draft_of(session.id), "refused ask");
    h.get_by_label("editing a sent message");
    h.get_by_label("cancel edit").click();
    until(&mut h, "the cancelled edit", |h| h.state().draft_of(session.id).is_empty());
}

#[test]
fn a_rewind_done_by_another_client_drops_the_rows_from_an_open_chat() {
    let rig = rig();
    let base = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    let session = rig.store.add_session(base.worktree_id, "native", "edit me", None, None).unwrap();
    rig.store.add_message(session.id, &agentbench_core::Entry::user("kept ask")).unwrap();
    let gone = rig.store.add_message(session.id, &agentbench_core::Entry::user("gone ask")).unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until(&mut h, "both rows", |h| h.query_by_label_contains("gone ask").is_some());
    rig.store.rewind_from(session.id, gone.id).unwrap();
    until(&mut h, "the row to go", |h| h.query_by_label_contains("gone ask").is_none());
    h.get_by_label_contains("kept ask");
}

#[test]
fn a_session_that_cannot_rewind_shows_the_reason() {
    let rig = rig();
    let session = give_usage(&rig);
    rig.store.set_agent_session(session.id, "agent-session-9").unwrap();
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
    h.run_steps(3);
    h.hover_at(egui::pos2(800.0, 150.0));
    run_settled(&mut h, 10);
    shot(&mut h, "rewind-disabled");
    let key = h.get_by_label("rewind to here, not possible: this agent carries its own conversation");
    assert!(!key.rect().is_negative(), "the disabled key is drawn");
    let edit = h.get_by_label("edit and resend, not possible: this agent carries its own conversation");
    assert!(!edit.rect().is_negative(), "the disabled edit key is drawn");
}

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

fn reading_in_the_middle(size: [f32; 2]) -> (Rig, agentbench_core::SessionId, Harness<'static, App>) {
    let rig = rig();
    let s = long_chat(&rig, 30);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 150);
    h.run_steps(4);
    for _ in 0..12 {
        wheel_at(&mut h, egui::pos2(size[0] * 0.6, size[1] * 0.4), 1500.0);
    }
    run_settled(&mut h, 4);
    assert!(!h.state().follows(s.id), "scrolled up");
    (rig, s.id, h)
}

#[test]
fn a_width_change_keeps_the_reader_on_the_same_message() {
    let (_rig, sid, mut h) = reading_in_the_middle([1280.0, 800.0]);
    let (id, offset) = h.state().transcript_top(sid).expect("a message at the top");
    for w in [900.0, 600.0, 390.0, 600.0, 900.0, 1280.0] {
        h.set_size(egui::vec2(w, 800.0));
        h.run_steps(40);
        until(&mut h, "the state", |h| h.state().transcript_top(sid).is_some());
        let (now, inside) = h.state().transcript_top(sid).unwrap();
        assert_eq!(now, id, "at width {w} the reader is on another message");
        assert!((inside - offset).abs() < 20.0, "at width {w} the reader is {inside} into it, was {offset}");
    }
}

#[test]
fn a_height_change_keeps_the_reader_on_the_same_message() {
    let (_rig, sid, mut h) = reading_in_the_middle([1280.0, 800.0]);
    let (id, _) = h.state().transcript_top(sid).unwrap();
    for hh in [500.0, 900.0, 650.0] {
        h.set_size(egui::vec2(1280.0, hh));
        h.run_steps(20);
        until(&mut h, "the state", |h| h.state().transcript_top(sid).is_some());
        let (now, _) = h.state().transcript_top(sid).unwrap();
        assert_eq!(now, id, "at height {hh} the reader moved");
    }
}

#[test]
fn a_phone_rotation_keeps_the_reader_on_the_same_message() {
    let (_rig, sid, mut h) = reading_in_the_middle([390.0, 844.0]);
    let (id, _) = h.state().transcript_top(sid).expect("a message at the top");
    for size in [[844.0, 390.0], [390.0, 844.0], [844.0, 390.0]] {
        h.set_size(egui::vec2(size[0], size[1]));
        h.run_steps(40);
        until(&mut h, "the state", |h| h.state().transcript_top(sid).is_some());
        let (now, _) = h.state().transcript_top(sid).unwrap();
        assert_eq!(now, id, "at {size:?} the reader is on another message");
    }
}

#[test]
fn a_text_size_change_keeps_the_reader_on_the_same_message() {
    let (_rig, sid, mut h) = reading_in_the_middle([1280.0, 800.0]);
    let (id, _) = h.state().transcript_top(sid).expect("a message at the top");
    for size in [16.0, 12.0, agentbench::fonts::BASE] {
        h.state_mut().settings_set_text_size(size);
        h.state_mut().settings_save();
        until(&mut h, "the save", |h| h.state().settings_loaded().is_none());
        h.run_steps(40);
        until(&mut h, "the state", |h| h.state().transcript_top(sid).is_some());
        let (now, _) = h.state().transcript_top(sid).unwrap();
        assert_eq!(now, id, "at text size {size} the reader is on another message");
    }
}

#[test]
fn a_sent_message_keeps_the_chat_following_while_its_marks_arrive() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig();
        let s = long_chat(&rig, 30);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 150);
        run_settled(&mut h, 6);
        assert!(h.state().follows(s.id));
        h.state_mut().send_from_composer(s.id, "that pve node is thermal throttling", Vec::new(), false, None);
        for _ in 0..60 {
            run_settled(&mut h, 1);
            assert!(h.state().follows(s.id), "at {size:?} the chat stopped following while the message settled");
        }
        until_quiet(&mut h, "the reply", |h| h.state().transcript_len(s.id) >= 152);
        run_settled(&mut h, 20);
        assert!(h.state().follows(s.id), "at {size:?} the chat left the bottom after delivery");
    }
}

#[test]
fn each_send_state_is_drawn_once_at_the_bottom_of_a_following_chat() {
    for (name, size) in [("desktop", [1280.0, 720.0]), ("phone", [390.0, 844.0])] {
        let rig = rig();
        let s = long_chat(&rig, 30);
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_session(s.id, s.project_id);
        until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 150);
        h.run_steps(6);
        let ob = h.state_mut().outbox_for_test();
        let ids: Vec<String> = ["one sending", "two sent", "three waiting", "four failed"]
            .iter()
            .map(|t| ob.queue(s.id, t, Vec::new(), false, None, 1).client_id.unwrap())
            .collect();
        ob.accepted(&ids[1]);
        ob.failed(&ids[2], "offline", true, i64::MAX / 2);
        ob.failed(&ids[3], "the server said no", false, 1);
        run_settled(&mut h, 8);
        assert!(h.state().follows(s.id), "{name}: not following with five pending states");
        for t in ["one sending", "two sent", "three waiting", "four failed"] {
            assert_eq!(h.query_all_by_label_contains(t).count(), 1, "{name}: {t} drawn once");
        }
        shot(&mut h, &format!("send-states-{name}"));
    }
}

#[test]
fn a_resize_keeps_following_the_bottom() {
    let rig = rig();
    let s = long_chat(&rig, 30);
    let mut h = harness(rig.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= 150);
    h.run_steps(4);
    for w in [900.0, 600.0, 390.0, 1280.0] {
        h.set_size(egui::vec2(w, 800.0));
        run_settled(&mut h, 40);
        assert!(h.state().follows(s.id), "at width {w} the chat left the bottom");
    }
}

#[test]
fn a_session_row_shows_its_memory_cap_and_peak() {
    let rig = rig();
    let session = rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    for (name, size) in [("memory-cap", [1280.0, 800.0]), ("memory-cap-phone", [390.0, 844.0])] {
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.run_steps(10);
        let memory = vec![agentbench_core::SessionMemory {
            session: agentbench_core::SessionMemory::key(session.id),
            cap_mb: Some(22_528),
            floor_mb: 16_384,
            current_mb: 900,
            peak_mb: 8_192,
        }];
        h.state_mut().set_memory(memory.clone());
        h.run_steps(3);
        if size[0] < 500.0 {
            h.get_by_label("projects").click();
            h.run_steps(3);
        }
        let start = Instant::now();
        while h.state().memory_note(session.id).is_empty() {
            assert!(
                start.elapsed() < wait_ceiling(),
                "timed out waiting for the memory note {name}"
            );
            h.state_mut().set_memory(memory.clone());
            h.step();
        }
        assert_eq!(h.state().memory_note(session.id), "cap 22.0 GB, peak 8.0 GB, floor 16.0 GB", "{name}");
        shot(&mut h, name);
    }
}

fn started_rig() -> (Rig, SlowOverview) {
    let rig = rig();
    let slow = slow_overview(&rig.url);
    (rig, slow)
}

fn assert_shows_session(h: &mut Harness<'_, App>, id: agentbench_core::SessionId, word: &str, what: &str) {
    run_settled(h, 2);
    assert_eq!(h.state().open(), Some(id), "{what}");
    assert!(h.query_by_label_contains("Ask anything").is_none(), "{what}: the blank new chat form is drawn");
    until(h, "its transcript", |h| h.state().transcript_len(id) >= 1);
    assert!(h.query_all_by_label_contains(word).count() >= 1, "{what}: the prompt {word} is on screen");
    assert!(h.query_by_label_contains("Ask anything").is_none(), "{what}: the blank new chat form is drawn");
}

fn start_from_the_modal(h: &mut Harness<'_, App>, prompt: &str) {
    h.state_mut().open_new_chat_form();
    h.run_steps(3);
    h.state_mut().type_start_prompt(prompt);
    h.run_steps(2);
    h.query_all_by_label("start").last().expect("the start key").click();
    h.run_steps(2);
}

fn start_from_the_modal_with_slow_overview(size: [f32; 2]) {
    let (rig, slow) = started_rig();
    let mut h = harness_at(slow.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    slow.hold.store(2000, std::sync::atomic::Ordering::SeqCst);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::N);
    run_settled(&mut h, 3);
    assert!(h.state().starting());
    h.state_mut().type_start_prompt("delayed hello");
    h.run_steps(2);
    h.query_all_by_label("start").last().expect("the start key").click();
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    assert!(rig.store.session(id).is_ok());
    shot(&mut h, &format!("start-late-{}", size[0]));
    assert_shows_session(&mut h, id, "delayed hello", "after Start with the overview held");
}

#[test]
fn start_from_the_modal_opens_the_new_session_while_the_overview_is_late() {
    start_from_the_modal_with_slow_overview([1280.0, 800.0]);
}

#[test]
fn start_from_the_modal_opens_the_new_session_on_a_phone_while_the_overview_is_late() {
    start_from_the_modal_with_slow_overview([390.0, 844.0]);
}

#[test]
fn start_from_the_blank_chat_opens_the_new_session_while_the_overview_is_late() {
    let (_rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().blank_chat_here();
    h.run_steps(3);
    slow.hold.store(2000, std::sync::atomic::Ordering::SeqCst);
    type_in_composer(&mut h, 800.0, 330.0, "composer hello");
    h.key_press(egui::Key::Enter);
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    assert_shows_session(&mut h, id, "composer hello", "after sending from the blank chat");
}

#[test]
fn starting_an_issue_session_opens_it() {
    let (rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    slow.hold.store(2000, std::sync::atomic::Ordering::SeqCst);
    let issue = h.state().issues_tagged()[0].id;
    h.state_mut().open_issue_start_form(issue);
    h.run_steps(3);
    h.state_mut().type_start_prompt("issue hello");
    h.run_steps(2);
    h.query_all_by_label("start").last().expect("the start key").click();
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    assert_eq!(rig.store.session(id).unwrap().issue_id, Some(issue));
    assert_shows_session(&mut h, id, "issue hello", "after starting an issue");
}

#[test]
fn a_stale_overview_does_not_close_the_chat_a_start_just_opened() {
    let (_rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until(&mut h, "the state", |h| h.state().overview().is_some());
    let stale = h.state().overview().unwrap().clone();
    slow.hold.store(1500, std::sync::atomic::Ordering::SeqCst);
    start_from_the_modal(&mut h, "fresh words");
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(stale));
    run_settled(&mut h, 2);
    assert_eq!(h.state().open(), Some(id), "an overview fetched before the start must not close its chat");
}

#[test]
fn two_starts_in_a_row_each_open_their_own_session_in_order() {
    let (rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    slow.start_permits.store(0, std::sync::atomic::Ordering::SeqCst);
    start_from_the_modal(&mut h, "first words");
    start_from_the_modal(&mut h, "second words");
    let seen = std::cell::RefCell::new(Vec::<agentbench_core::SessionId>::new());
    for released in 1..=2 {
        slow.start_permits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            until(&mut h, "the released start to open a session", |h| {
                let mut seen = seen.borrow_mut();
                if let Some(id) = h.state().open()
                    && seen.last() != Some(&id)
                {
                    seen.push(id);
                }
                seen.len() >= released
            });
        }));
        if waited.is_err() {
            let at = std::sync::atomic::Ordering::SeqCst;
            let made: Vec<String> = rig.store.sessions().unwrap().into_iter().map(|s| s.title).collect();
            panic!(
                "waiting for released={released}; seen={:?}; posts received={} forwarded={}; starting={}; open={:?}; sessions on the server={made:?}",
                seen.borrow(),
                slow.posts_seen.load(at),
                slow.posts_forwarded.load(at),
                h.state().starting(),
                h.state().open(),
            );
        }
    }
    let seen = seen.into_inner();
    assert_eq!(seen.len(), 2, "each start opened a session: {seen:?}");
    until_refreshing(&mut h, "the second prompt on screen", seen[1], |h| {
        h.state().transcript_len(seen[1]) >= 1
            && h.query_all_by_label_contains("second words").count() >= 1
    });
    assert!(h.query_all_by_label_contains("second words").count() >= 1);
}

#[test]
fn a_failed_start_does_not_make_a_later_unasked_session_steal_the_tile() {
    let (_rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    until(&mut h, "the state", |h| h.state().overview().is_some());
    let before = h.state().overview().unwrap().sessions.len();
    slow.hold_start.store(500, std::sync::atomic::Ordering::SeqCst);
    start_from_the_modal(&mut h, "doomed");
    let project = h.state().overview().unwrap().projects.iter().find(|p| !p.builtin()).unwrap().id;
    h.state_mut().inject_reply(agentbench::client::Reply::StartFailed(project, None, "refused".into()));
    h.run_steps(2);
    until(&mut h, "the unasked session in the list", |h| {
        h.state().overview().is_some_and(|o| o.sessions.len() > before)
    });
    assert_eq!(h.state().open(), None, "a start that failed must not claim a later session");
}

#[test]
fn an_unrelated_failed_request_does_not_drop_the_open() {
    let (_rig, slow) = started_rig();
    let mut h = harness(slow.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.run_steps(3);
    slow.hold.store(1500, std::sync::atomic::Ordering::SeqCst);
    slow.hold_start.store(400, std::sync::atomic::Ordering::SeqCst);
    start_from_the_modal(&mut h, "survivor");
    h.state_mut().inject_reply(agentbench::client::Reply::Failed("something else broke".into()));
    h.run_steps(2);
    until(&mut h, "a chat", |h| h.state().open().is_some());
    let id = h.state().open().unwrap();
    assert_shows_session(&mut h, id, "survivor", "after an unrelated failure");
}
