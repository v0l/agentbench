mod common;

use common::*;
use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::time::Duration;

struct Secure {
    url: String,
    fp: String,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn secure() -> Secure {
    let dir = tempfile::tempdir().unwrap();
    let id = agentbench_server::tls::ensure(dir.path(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let store = agentbench_server::store::Store::open(&dir.path().join("t.db")).unwrap();
    store.set_setting("token", TOKEN).unwrap();
    agentbench_server::projects::ensure_supervisor(&store, &dir.path().join("supervisor")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let fp = id.fingerprint();
    let models = dir.path().join("models");
    rt.spawn(async move {
        let _ = agentbench_server::serve_agents_secure(store, vec![], &id, listener, models, std::future::pending()).await;
    });
    Secure { url, fp, _dir: dir, _rt: rt }
}

fn reply(c: &mut agentbench::client::Client, rx: &std::sync::mpsc::Receiver<()>) -> agentbench::client::Reply {
    rx.recv_timeout(Duration::from_secs(10)).expect("a reply");
    c.poll().remove(0)
}

#[test]
fn the_client_reaches_a_tls_server_with_the_right_pin() {
    let s = secure();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(s.url.clone(), TOKEN).pinned(s.fp.clone()),
        move || {
            let _ = tx.send(());
        },
    );
    c.overview();
    assert!(matches!(reply(&mut c, &rx), agentbench::client::Reply::Overview(_)));
}

#[test]
fn the_client_refuses_a_tls_server_with_the_wrong_pin_and_names_both() {
    let s = secure();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(
        agentbench::client::Server::new(s.url.clone(), TOKEN).pinned("AA:BB:CC"),
        move || {
            let _ = tx.send(());
        },
    );
    c.overview();
    match reply(&mut c, &rx) {
        agentbench::client::Reply::Offline(e) => {
            let (pinned, got) = agentbench_core::pin::mismatch(&e).unwrap_or_else(|| panic!("{e}"));
            assert_eq!(pinned, "AA:BB:CC");
            assert_eq!(got, s.fp);
        }
        _ => panic!("a wrong pin must not connect"),
    }
}

#[test]
fn a_self_signed_server_without_a_pin_is_refused() {
    let s = secure();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut c = agentbench::client::Client::new(agentbench::client::Server::new(s.url.clone(), TOKEN), move || {
        let _ = tx.send(());
    });
    c.overview();
    assert!(matches!(reply(&mut c, &rx), agentbench::client::Reply::Offline(_)));
}

fn add_over_tls(size: [f32; 2], name: &str) {
    let first = rig();
    let s = secure();
    let mut h = harness_at(first.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_add_workspace_form();
    h.run_steps(3);
    until_label(&mut h, "workstation");
    h.get_by_label("workstation").click();
    h.run_steps(2);
    h.event(egui::Event::Paste("tls box".into()));
    h.run_steps(2);
    until_label(&mut h, "https://agentbench.example.com");
    h.get_by_label("https://agentbench.example.com").click();
    h.run_steps(2);
    h.event(egui::Event::Paste(s.url.clone()));
    h.run_steps(3);
    shot(&mut h, &format!("{name}-address"));
    let token_field = h.get_all_by_role(egui::accesskit::Role::PasswordInput).next().expect("token field");
    token_field.click();
    h.run_steps(2);
    h.event(egui::Event::Paste(TOKEN.into()));
    h.run_steps(3);
    until_label(&mut h, "add");
    h.get_by_label("add").click();
    until_label(&mut h, "trust certificate");
    h.get_by_label_contains(&s.fp);
    shot(&mut h, &format!("{name}-trust"));
    h.get_by_label("trust certificate").click();
    h.run_steps(3);
    let names = h.state().server_names();
    let (slot, _) = names.iter().find(|(_, n)| n == "tls box").cloned().unwrap_or_else(|| panic!("{names:?}"));
    until(&mut h, "the tls workspace is up", |h| h.state().server_statuses().iter().any(|(s, up, _)| *s == slot && *up));
}

#[test]
fn adding_a_self_signed_workspace_shows_the_certificate_and_pins_it_on_desktop() {
    add_over_tls([1280.0, 800.0], "tls-desktop");
}

#[test]
fn adding_a_self_signed_workspace_shows_the_certificate_and_pins_it_on_a_phone() {
    add_over_tls([390.0, 844.0], "tls-phone");
}

#[test]
fn a_pairing_link_with_a_fingerprint_connects_without_asking() {
    let first = rig();
    let s = secure();
    let mut h = harness(first.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_add_workspace_form();
    h.run_steps(3);
    let link = agentbench_core::pairing::Pairing { url: s.url.clone(), token: TOKEN.into(), name: "paired".into(), fp: s.fp.clone() }.link();
    h.get_by_label("https://agentbench.example.com").click();
    h.run_steps(2);
    h.event(egui::Event::Paste(link));
    h.run_steps(3);
    until_label(&mut h, "add");
    h.get_by_label("add").click();
    h.run_steps(3);
    let names = h.state().server_names();
    let (slot, _) = names.iter().find(|(_, n)| n == "paired").cloned().unwrap_or_else(|| panic!("{names:?}"));
    until(&mut h, "the paired workspace is up", |h| h.state().server_statuses().iter().any(|(s, up, _)| *s == slot && *up));
}

fn scroll_dialog(h: &mut egui_kittest::Harness<'_, agentbench::App>) {
    h.event(egui::Event::PointerMoved(egui::pos2(640.0, 950.0)));
    h.step();
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        source: egui::MouseWheelSource::Unknown,
        delta: egui::vec2(0.0, -600.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
    });
    h.run_steps(3);
}

#[test]
fn pairing_from_a_link_keeps_its_fingerprint_and_an_old_link_without_one_still_connects() {
    let s = secure();
    let build = build_lock();
    let mut h = Harness::builder().with_size([450.0, 900.0]).build_eframe(move |cc| App::with_pairing(&cc.egui_ctx, None, None, None, None));
    drop(build);
    h.run_steps(2);
    let ctx = h.ctx.clone();
    h.state_mut().pair(&ctx, agentbench_core::pairing::Pairing { url: s.url.clone(), token: TOKEN.into(), name: String::new(), fp: s.fp.clone() });
    assert_eq!(h.state().connected_pin().as_deref(), Some(s.fp.as_str()));
    until(&mut h, "the overview over tls", |h| h.state().overview().is_some());
    let rig = rig();
    h.state_mut().pair(&ctx, agentbench_core::pairing::Pairing { url: rig.url.clone(), token: TOKEN.into(), ..Default::default() });
    assert_eq!(h.state().connected_pin().as_deref(), Some(""));
    until(&mut h, "the overview over plain http", |h| h.state().overview().is_some_and(|o| o.projects.iter().any(|p| p.name == "demo")));
}

#[test]
fn a_changed_certificate_is_refused_and_trusting_the_new_one_needs_the_token_again() {
    let first = rig();
    let s = secure();
    let servers = serde_json::json!([{"slot": 1, "name": "tls box", "url": s.url, "token": TOKEN, "pin": "AA:BB:CC"}]);
    let mut h = harness_cfg(
        vec![("url".into(), first.url.clone()), ("servers".into(), servers.to_string())],
        Cfg { size: [1280.0, 1900.0], ..Cfg::default() },
    );
    until(&mut h, "the changed certificate is reported", |h| {
        h.state().server_statuses().iter().any(|(slot, up, text)| *slot == 1 && !*up && text.contains("AA:BB:CC") && text.contains(&s.fp))
    });
    h.get_by_label("settings").click();
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains("the certificate changed").is_some());
    h.get_by_label_contains("the certificate changed");
    scroll_dialog(&mut h);
    h.get_by_label("trust new certificate").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().settings_server_pin(1).as_deref(), Some("AA:BB:CC"), "an empty token does not trust");
    h.get_by_label("token again").click();
    h.run_steps(2);
    h.event(egui::Event::Paste("wrong".into()));
    run_settled(&mut h, 3);
    shot(&mut h, "retrust-clicked");
    h.get_by_label("trust new certificate").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().settings_server_pin(1).as_deref(), Some("AA:BB:CC"), "a wrong token does not trust");
    let retype = h.get_by_label("token again");
    retype.click();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Paste(TOKEN.into()));
    h.run_steps(3);
    until_label(&mut h, "trust new certificate");
    h.get_by_label("trust new certificate").click();
    run_settled(&mut h, 3);
    assert_eq!(h.state().settings_server_pin(1).as_deref(), Some(s.fp.as_str()));
    h.get_by_label("save").click();
    until(&mut h, "the workspace is up with the new pin", |h| h.state().server_statuses().iter().any(|(slot, up, _)| *slot == 1 && *up));
}

#[test]
fn a_plain_http_workspace_on_another_machine_shows_the_warning() {
    let first = rig();
    let mut h = harness(first.url.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_add_workspace_form();
    h.run_steps(3);
    until_label(&mut h, "https://agentbench.example.com");
    h.get_by_label("https://agentbench.example.com").click();
    h.run_steps(2);
    h.event(egui::Event::Paste("http://10.9.9.9:7420".into()));
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains("the token travels in clear").is_some());
    h.get_by_label_contains("the token travels in clear");
    assert_eq!(
        agentbench_core::pin::trust_of("http://10.9.9.9:7420", ""),
        agentbench_core::pin::Trust::PlainRemote
    );
}
