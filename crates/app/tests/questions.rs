use agentbench::App;
use agentbench_core::{Entry, Reply, ReplyStatus};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable};
use std::sync::atomic::Ordering;

mod common;
use common::*;

struct Seeded {
    rig: Rig,
    boss: agentbench_core::SessionId,
    open: Vec<agentbench_core::Id>,
    answered: agentbench_core::Id,
    reply: agentbench_core::Id,
}

fn seeded() -> Seeded {
    let rig = rig();
    let sup = agentbench_server::projects::ensure_supervisor(&rig.store, &rig._dir.path().join("supervisor")).unwrap();
    let tree = rig.store.main_worktree(sup.id).unwrap();
    let boss = rig.store.add_session(tree.id, "echo", "Supervisor", None, None).unwrap();
    let answered = rig.store.add_message(boss.id, &Entry::user("how is the login fix going")).unwrap();
    let reply = rig
        .store
        .add_reply(
            boss.id,
            &Entry::Assistant { text: "It is in review. I judged it this morning.".into() },
            &Reply { to: answered.id * agentbench_core::SHOWN_PER_ROW, status: ReplyStatus::Answered, issue: None, due: None },
        )
        .unwrap();
    let reply = reply.id * agentbench_core::SHOWN_PER_ROW;
    let mut open = Vec::new();
    for n in 0..2 {
        let m = rig.store.add_message(boss.id, &Entry::user(format!("is the app build number {n} shipped?"))).unwrap();
        open.push(m.id * agentbench_core::SHOWN_PER_ROW);
    }
    for n in 0..30 {
        rig.store.add_message(boss.id, &Entry::Notice { text: format!("filler notice {n}") }).unwrap();
    }
    Seeded { rig, boss: boss.id, open, answered: answered.id * agentbench_core::SHOWN_PER_ROW, reply }
}

fn open_chat(url: String, size: [f32; 2]) -> Harness<'static, App> {
    let mut h = harness_at(url, size);
    until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.supervisor.is_some()));
    let sid = h.state().supervisor_chat().unwrap();
    h.state_mut().open_supervisor_chat(sid);
    h.run_steps(5);
    if h.state().drawer_open() {
        click(&mut h, size[0] - 10.0, 600.0);
        h.run_steps(5);
    }
    until(&mut h, "the status row", |h| h.query_by_label_contains("open messages, 2 open").is_some() || h.query_by_label("status").is_some());
    if h.query_by_label_contains("open messages, 2 open").is_none() {
        h.get_by_label("status").click();
        h.run_steps(5);
    }
    until(&mut h, "the open count", |h| h.query_by_label_contains("open messages, 2 open").is_some());
    h
}

fn open_panel(rig: &Rig, size: [f32; 2]) -> Harness<'static, App> {
    open_panel_at(rig.url.clone(), size)
}

fn open_panel_at(url: String, size: [f32; 2]) -> Harness<'static, App> {
    let mut h = open_chat(url, size);
    if !h.state().questions_panel_open() {
        h.get_by_label_contains("open messages, 2 open").click();
    }
    h.run_steps(5);
    h
}

fn sideways(h: &Harness<'_, App>, size: [f32; 2]) -> Vec<String> {
    h.root()
        .children_recursive()
        .filter(|n| n.accesskit_node().bounding_box().is_some())
        .filter(|n| n.rect().left() < -0.5 || n.rect().right() > size[0] + 0.5)
        .map(|n| format!("{:?} {:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label(), n.rect()))
        .collect()
}

#[test]
fn the_panel_lists_exactly_the_unreplied_messages_with_a_count() {
    let s = seeded();
    let mut h = open_panel(&s.rig, [1280.0, 800.0]);
    until(&mut h, "the list", |h| h.state().open_message_ids().len() == 2);
    assert_eq!(h.state().open_message_ids(), s.open);
    assert!(h.query_by_label_contains("open messages panel, 2 open").is_some());
    for id in &s.open {
        assert!(h.query_by_label_contains(&format!("open message {id}:")).is_some());
    }
    assert!(!h.state().open_message_ids().contains(&s.answered));
    shot(&mut h, "open-messages-1280");
    let bad = sideways(&h, [1280.0, 800.0]);
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn replying_from_the_panel_quotes_the_message_and_sends_reply_to() {
    let s = seeded();
    let mut h = open_panel(&s.rig, [1280.0, 800.0]);
    let target = s.open[0];
    until(&mut h, "the list", |h| h.state().open_message_ids().len() == 2);
    h.get_by_label(&format!("reply to open message {target}")).click();
    run_settled(&mut h, 5);
    assert_eq!(h.state().reply_target(s.boss), Some(target));
    assert!(h.query_by_label_contains("replying to is the app build number 0").is_some());
    shot(&mut h, "reply-chip-1280");
    h.get_by_label("cancel reply").click();
    run_settled(&mut h, 3);
    assert!(h.state().reply_target(s.boss).is_none());
    assert!(h.query_by_label_contains("replying to").is_none());
    h.get_by_label(&format!("reply to open message {target}")).click();
    h.run_steps(5);
    let edit = h.get_by_role(egui::accesskit::Role::MultilineTextInput);
    edit.click();
    h.run_steps(2);
    h.event(egui::Event::Text("yes, it shipped".into()));
    h.run_steps(3);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Enter);
    until(&mut h, "the reply on the server", |_| {
        s.rig.store.messages(s.boss, 0).unwrap().iter().any(|m| m.reply.as_ref().is_some_and(|r| r.to == target))
    });
    assert!(h.state().reply_target(s.boss).is_none(), "the chip clears once sent");
    until(&mut h, "the open count drops", |h| h.state().open_message_ids().is_empty());
}

#[test]
fn done_closes_a_message_by_hand() {
    let s = seeded();
    let link = flaky(&s.rig.url);
    let mut h = open_panel_at(link.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the list", |h| h.state().open_message_ids().len() == 2);
    let id = s.open[1];
    let closed = || s.rig.store.messages(s.boss, 0).unwrap().iter().any(|m| m.reply.is_some() && m.entry.text().contains("build number 1"));
    link.mode.store(HOLD_POSTS, Ordering::SeqCst);
    h.get_by_label(&format!("mark open message {id} done")).click();
    until(&mut h, "the row gone before the server has the close", |h| h.state().open_message_ids() == vec![s.open[0]]);
    link.mode.store(OPEN, Ordering::SeqCst);
    until(&mut h, "the close stored", |_| closed());
    until(&mut h, "it closed", |h| h.state().open_message_ids() == vec![s.open[0]]);
}

#[test]
fn a_reply_shows_as_a_quote_that_jumps_and_the_original_shows_its_status() {
    let s = seeded();
    let mut h = open_chat(s.rig.url.clone(), [1280.0, 800.0]);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.boss) > 30);
    h.run_steps(5);
    let quoted = h.query_by_label_contains("jump to quoted message");
    if quoted.is_none() {
        h.state_mut().seek_message_for_test(s.boss, s.reply);
        h.run_steps(10);
    }
    run_settled(&mut h, 10);
    assert_eq!(h.state().replies_seen(s.boss), vec![(s.reply, s.answered)]);
    shot(&mut h, "reply-quote-1280");
    until(&mut h, "the quote", |h| h.query_by_label_contains("jump to quoted message").is_some());
    let quote = h.get_by_label_contains("jump to quoted message");
    quote.click();
    until(&mut h, "the jump", |h| h.state().last_seek_target(s.boss).is_some());
    run_settled(&mut h, 5);
    assert!(h.query_by_label_contains("It is in review").is_some());
}

#[test]
fn a_long_press_on_a_message_under_touch_starts_a_reply() {
    let s = seeded();
    let size = [390.0, 844.0];
    let mut h = open_chat(s.rig.url.clone(), size);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.boss) > 30);
    h.state_mut().seek_message_for_test(s.boss, s.open[0]);
    h.run_steps(10);
    until(&mut h, "the node", |h| h.query_by_label_contains("is the app build number 0").is_some());
    let at = h.get_by_label_contains("is the app build number 0").rect().center();
    h.event(egui::Event::PointerMoved(at));
    h.event(egui::Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase: egui::TouchPhase::Start, pos: at, force: None });
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    run_settled(&mut h, 3);
    assert!(h.state().reply_target(s.boss).is_none(), "a short press is not a reply");
    for _ in 0..40 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.event(egui::Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase: egui::TouchPhase::End, pos: at, force: None });
    run_settled(&mut h, 5);
    assert_eq!(h.state().reply_target(s.boss), Some(s.open[0]));
    shot(&mut h, "long-press-reply-390");
}

#[test]
fn the_open_list_is_a_sheet_on_a_phone_and_nothing_scrolls_sideways() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let s = seeded();
        let mut h = open_panel(&s.rig, size);
        until(&mut h, "the sheet", |h| h.query_all_by_label_contains("open message ").count() >= 2);
        shot(&mut h, &format!("open-messages-{}", size[0] as u32));
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "open list at {size:?}: {bad:?}");
        let id = s.open[0];
        h.get_by_label(&format!("reply to open message {id}")).click();
        run_settled(&mut h, 5);
        assert_eq!(h.state().reply_target(s.boss), Some(id));
        assert!(h.query_by_label_contains("replying to").is_some());
        shot(&mut h, &format!("reply-chip-{}", size[0] as u32));
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "reply chip at {size:?}: {bad:?}");
    }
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
        use agentbench_core::{Approval, ApprovalKind, Fact, FactList, Risk, Risky};
        let a = Approval {
            kind: ApprovalKind::RiskyAction { action: Risky::Deploy },
            title: "Allow deploy to production in demo".into(),
            reason: "the fix is merged".into(),
            facts: vec![
                Fact::new("Command", "cargo install --path crates/server --locked && systemctl --user restart agentbench-with-a-very-long-unbroken-token"),
                Fact::new("Project level", "ship"),
            ],
            list: FactList::default(),
            risk: Risk::High,
            choices: Approval::standard_choices(),
            ..Default::default()
        };
        let d = io.approve(a).await?;
        io.emit(agentbench_server::agent::Event::Text { delta: format!("decided {}", d.choice.label) });
        Ok(())
    }
}

#[test]
fn an_open_approval_shows_as_a_card_in_the_panel_and_closes_once_decided() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig_with(vec![Box::new(Approver)]);
        let sup = agentbench_server::projects::ensure_supervisor(&rig.store, &rig._dir.path().join("supervisor")).unwrap();
        let tree = rig.store.main_worktree(sup.id).unwrap();
        let boss = rig.store.add_session(tree.id, "approver", "Supervisor", None, None).unwrap();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.supervisor.is_some()));
        let mut c = agentbench::client::Client::new(agentbench::client::Server::new(rig.url.clone(), TOKEN), || {});
        c.send_message(boss.id, "deploy");
        let sid = h.state().supervisor_chat().unwrap();
        h.state_mut().open_supervisor_chat(sid);
        h.run_steps(5);
        if h.state().drawer_open() {
            click(&mut h, size[0] - 10.0, 600.0);
            h.run_steps(5);
        }
        until(&mut h, "the card", |h| h.query_all_by_label("Allow once").count() >= 1);
        let phone = size[0] < 720.0;
        if !phone && h.query_by_label_contains("open messages panel").is_none() {
            h.get_by_label_contains("open messages").click();
            h.run_steps(5);
        }
        let want = if phone { 1 } else { 2 };
        until(&mut h, "the cards", |h| h.query_all_by_label("Allow once").count() >= want);
        shot(&mut h, &format!("approval-in-panel-{}", size[0] as u32));
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "approval in the panel at {size:?}: {bad:?}");
        if phone {
            let open = http(&rig.url, "GET", "/api/approvals", "").1;
            let id = open.split("\"id\":\"").nth(1).unwrap().split('"').next().unwrap().to_string();
            assert_eq!(http(&rig.url, "POST", &format!("/api/approvals/{id}"), "{\"choice\":0}").0, 202);
        } else {
            h.query_all_by_label("Allow once").next().unwrap().click();
        }
        until(&mut h, "decided", |h| h.query_all_by_label("Allow once").count() == 0);
        until(&mut h, "the decision stored", |_| {
            rig.store.messages(boss.id, 0).unwrap().iter().any(|m| matches!(&m.entry, Entry::Approval { decision: Some(d), .. } if d.choice.label == "Allow once"))
        });
    }
}

fn every_kind() -> Vec<agentbench_core::ApprovalKind> {
    use agentbench_core::{ApprovalKind, Risky};
    let kinds = vec![
        ApprovalKind::RestartServer,
        ApprovalKind::RiskyAction { action: Risky::ExternalMessages },
        ApprovalKind::MergeBranch,
        ApprovalKind::StartInOtherProject,
        ApprovalKind::SetAutomation,
        ApprovalKind::Other,
        ApprovalKind::Unknown,
    ];
    for k in &kinds {
        match k {
            ApprovalKind::RestartServer
            | ApprovalKind::RiskyAction { .. }
            | ApprovalKind::MergeBranch
            | ApprovalKind::StartInOtherProject
            | ApprovalKind::SetAutomation
            | ApprovalKind::Other
            | ApprovalKind::Unknown => {}
        }
    }
    kinds
}

#[test]
fn a_stored_proposal_the_server_no_longer_lists_never_shows_buttons() {
    use agentbench_core::{Approval, Risk};
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        for kind in every_kind() {
            let rig = rig();
            let sup = agentbench_server::projects::ensure_supervisor(&rig.store, &rig._dir.path().join("supervisor")).unwrap();
            let tree = rig.store.main_worktree(sup.id).unwrap();
            let boss = rig.store.add_session(tree.id, "echo", "Supervisor", None, None).unwrap();
            let approval = Approval {
                kind: kind.clone(),
                title: "Send the mail to the customer".into(),
                risk: Risk::High,
                choices: Approval::standard_choices(),
                ..Default::default()
            };
            rig.store
                .add_message(boss.id, &Entry::Approval { id: "gone".into(), approval: Box::new(approval), decision: None, at: agentbench_core::now_ms() })
                .unwrap();
            let mut h = harness_at(rig.url.clone(), size);
            until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.supervisor.is_some()));
            let sid = h.state().supervisor_chat().unwrap();
            h.state_mut().open_supervisor_chat(sid);
            h.run_steps(5);
            if h.state().drawer_open() {
                click(&mut h, size[0] - 10.0, 600.0);
                h.run_steps(5);
            }
            until(&mut h, "the closed line", |h| h.query_by_label_contains("no longer waiting").is_some());
            run_settled(&mut h, 5);
            assert_eq!(h.query_all_by_label("Allow once").count(), 0, "{kind:?} at {size:?}");
            assert_eq!(h.query_all_by_label("Deny").count(), 0, "{kind:?} at {size:?}");
            if matches!(kind, agentbench_core::ApprovalKind::RestartServer) {
                shot(&mut h, &format!("approval-closed-{}", size[0] as u32));
            }
        }
    }
}

#[test]
fn a_turn_that_ends_with_its_proposal_open_closes_it_on_the_server() {
    let rig = rig_with(vec![Box::new(Approver)]);
    let sup = agentbench_server::projects::ensure_supervisor(&rig.store, &rig._dir.path().join("supervisor")).unwrap();
    let tree = rig.store.main_worktree(sup.id).unwrap();
    let boss = rig.store.add_session(tree.id, "approver", "Supervisor", None, None).unwrap();
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.supervisor.is_some()));
    let mut c = agentbench::client::Client::new(agentbench::client::Server::new(rig.url.clone(), TOKEN), || {});
    c.send_message(boss.id, "deploy");
    until(&mut h, "an open approval", |_| http(&rig.url, "GET", "/api/approvals", "").1.contains("\"id\""));
    c.interrupt(boss.id);
    until(&mut h, "the approval closed", |_| http(&rig.url, "GET", "/api/approvals", "").1.trim() == "[]");
    let msgs = rig.store.messages(boss.id, 0).unwrap();
    assert!(
        msgs.iter().any(|m| matches!(&m.entry, Entry::Approval { decision: Some(d), .. } if d.by == "system" && d.reason == "the turn ended")),
        "{msgs:?}"
    );
}

#[test]
fn allow_on_a_card_whose_approval_is_gone_removes_it_and_says_so_once() {
    let rig = rig_with(vec![Box::new(Approver)]);
    let sup = agentbench_server::projects::ensure_supervisor(&rig.store, &rig._dir.path().join("supervisor")).unwrap();
    let tree = rig.store.main_worktree(sup.id).unwrap();
    let boss = rig.store.add_session(tree.id, "approver", "Supervisor", None, None).unwrap();
    let mut h = harness_at(rig.url.clone(), [1280.0, 800.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some_and(|o| o.supervisor.is_some()));
    let mut c = agentbench::client::Client::new(agentbench::client::Server::new(rig.url.clone(), TOKEN), || {});
    c.send_message(boss.id, "deploy");
    until(&mut h, "an open approval", |_| http(&rig.url, "GET", "/api/approvals", "").1.contains("\"id\""));
    let open = http(&rig.url, "GET", "/api/approvals", "").1;
    let stale: Vec<agentbench_core::OpenApproval> = serde_json::from_str(&open).unwrap();
    let id = stale[0].id.clone();
    c.interrupt(boss.id);
    until(&mut h, "the approval closed", |_| http(&rig.url, "GET", "/api/approvals", "").1.trim() == "[]");
    assert_eq!(http(&rig.url, "POST", &format!("/api/approvals/{id}"), "{\"choice\":0}").0, 404);
    let sid = h.state().supervisor_chat().unwrap();
    h.state_mut().open_supervisor_chat(sid);
    h.run_steps(5);
    if h.state().drawer_open() {
        click(&mut h, 1270.0, 600.0);
        h.run_steps(5);
    }
    if h.query_by_label_contains("open messages panel").is_none() {
        h.get_by_label_contains("open messages").click();
        h.run_steps(5);
    }
    let notice = "that approval was already decided or closed";
    let mut shown = false;
    for _ in agent_core::testing::polls() {
        h.state_mut().inject_reply(agentbench::client::Reply::Approvals(stale.clone()));
        h.step();
        if let Some(card) = h.query_all_by_label("Allow once").next() {
            card.click();
        }
        let clicked = std::time::Instant::now();
        while clicked.elapsed() < std::time::Duration::from_millis(600) {
            h.step();
            if h.state().notice().is_some_and(|(_, n)| n == notice) {
                shown = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if shown {
            break;
        }
    }
    assert!(shown, "no notice after the click");
    assert_eq!(h.query_all_by_label("Allow once").count(), 0);
    assert_eq!(h.state().notice(), Some((false, notice.to_string())));
}
