use crate::nodes::Saved;
use crate::store::Store;
use crate::tls::{Identity, ensure};
use crate::worker::Worker;
use agentbench_core::nodes::Node;
use std::time::Duration;

struct Primary {
    url: String,
    fp: String,
    store: Store,
    _dir: tempfile::TempDir,
}

async fn primary() -> Primary {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let id = ensure(&home, "127.0.0.1:0".parse().unwrap()).unwrap();
    let store = Store::open(&home.join("p.db")).unwrap();
    store.set_setting("token", "secret").unwrap();
    store.set_setting("tls_fingerprint", &id.fingerprint()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let id2 = Identity { cert_der: id.cert_der.clone(), key_der: id.key_der.clone() };
    let (s2, models) = (store.clone(), home.join("models"));
    tokio::spawn(async move {
        let _ = crate::serve_agents_secure(s2, vec![], &id2, listener, models, std::future::pending()).await;
    });
    Primary { url, fp: id.fingerprint(), store, _dir: dir }
}

impl Primary {
    fn link(&self, name: &str) -> String {
        crate::nodes::make_link(&self.store, &self.url, name).unwrap().link
    }

    async fn get(&self, path: &str) -> serde_json::Value {
        let r = crate::http::pinned(&self.fp).get(format!("{}{path}", self.url)).bearer_auth("secret").send().await.unwrap();
        r.json().await.unwrap()
    }

    async fn nodes(&self) -> Vec<Node> {
        serde_json::from_value(self.get("/api/nodes").await).unwrap()
    }

    async fn revoke(&self, id: i64) {
        let r = crate::http::pinned(&self.fp).delete(format!("{}/api/nodes/{id}", self.url)).bearer_auth("secret").send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    }
}

fn worker(home: &std::path::Path, link: &str) -> Worker {
    let mut w = Worker::from_link(home, link, None).unwrap();
    w.every = Duration::from_millis(100);
    w
}

async fn until<F: std::future::Future<Output = bool>>(mut f: impl FnMut() -> F) -> bool {
    for _ in agent_core::testing::polls() {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    false
}

#[tokio::test]
async fn a_node_pairs_sends_readings_and_is_cut_off_when_revoked() {
    let p = primary().await;
    let home = tempfile::tempdir().unwrap();
    let mut w = worker(home.path(), &p.link("builder"));
    let run = tokio::spawn(async move { w.session_once().await });
    let arrived = until(|| async { run.is_finished() || p.nodes().await.first().is_some_and(|n| n.online && n.readings.is_some()) }).await;
    if run.is_finished() {
        panic!("the link ended before it was revoked: {:?}", run.await);
    }
    assert!(arrived, "no readings arrived");
    let nodes = p.nodes().await;
    assert_eq!(nodes[0].name, "builder");
    assert_eq!(nodes[0].version, env!("CARGO_PKG_VERSION"));
    let labels: Vec<&str> = nodes[0].disks.iter().map(|d| d.label.as_str()).collect();
    assert_eq!(labels, ["temp", "target"]);
    let table = crate::cli::nodes_text(&nodes);
    assert!(table.contains(", temp ") && table.contains(", target "), "{table}");
    let saved = crate::worker::load(home.path()).unwrap();
    assert_eq!(saved.node_id, nodes[0].id);
    assert!(!saved.secret.is_empty());

    p.revoke(nodes[0].id).await;
    let ended = tokio::time::timeout(Duration::from_secs(5), run).await.expect("the link closed").unwrap();
    assert!(ended.is_err());
    assert!(until(|| async { !p.nodes().await[0].online }).await);

    let mut again = worker(home.path(), "");
    let refused = again.session_once().await.unwrap_err();
    assert!(refused.contains("revoked"), "{refused}");
}

#[tokio::test]
async fn a_node_finishes_its_slow_probes_before_it_dials() {
    static PROBED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let link = agentbench_core::pairing::Pairing { url, token: "t".into(), fp: "AA:BB".into(), ..Default::default() }.link();
    let home = tempfile::tempdir().unwrap();
    let mut w = worker(home.path(), &link);
    w.caps = || {
        std::thread::sleep(Duration::from_millis(300));
        PROBED.store(true, std::sync::atomic::Ordering::SeqCst);
        vec![]
    };
    let run = tokio::spawn(async move { w.session_once().await });
    let _dialled = listener.accept().await.unwrap();
    assert!(PROBED.load(std::sync::atomic::Ordering::SeqCst), "the primary's hello wait was running while the node still probed");
    run.abort();
}

#[tokio::test]
async fn a_one_time_token_works_once() {
    let p = primary().await;
    let link = p.link("one");
    let first = tempfile::tempdir().unwrap();
    let mut a = worker(first.path(), &link);
    let run = tokio::spawn(async move { a.session_once().await });
    assert!(until(|| async { !p.nodes().await.is_empty() }).await);
    run.abort();
    let second = tempfile::tempdir().unwrap();
    let mut b = worker(second.path(), &link);
    let e = b.session_once().await.unwrap_err();
    assert!(e.contains("already used"), "{e}");
}

#[tokio::test]
async fn a_wrong_pin_is_refused_with_both_fingerprints() {
    let p = primary().await;
    let home = tempfile::tempdir().unwrap();
    let wrong = "AA:BB:CC:DD";
    let mut w = worker(home.path(), &p.link("x"));
    w.saved = Saved { fp: wrong.into(), ..w.saved };
    let e = w.session_once().await.unwrap_err();
    assert!(e.contains("AA:BB:CC:DD") && e.contains(&p.fp), "{e}");
    assert!(p.nodes().await.is_empty());
}

#[tokio::test]
async fn the_nodes_command_lists_drains_links_and_revokes_against_a_primary() {
    let p = primary().await;
    p.store.set_setting("node_exclude", "alpha, beta").unwrap();
    let (ha, hb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut a, mut b) = (worker(ha.path(), &p.link("alpha")), worker(hb.path(), &p.link("beta")));
    let runs = [tokio::spawn(async move { a.session_once().await }), tokio::spawn(async move { b.session_once().await })];
    assert!(
        until(|| async {
            let n = p.nodes().await;
            n.len() == 2 && n.iter().all(|n| n.online && n.readings.is_some())
        })
        .await,
        "both nodes online"
    );
    let target = agentbench_core::pairing::Pairing { url: p.url.clone(), token: "secret".into(), name: String::new(), fp: p.fp.clone() }.link();
    let home = tempfile::tempdir().unwrap();
    let run = |action| crate::cli::nodes_command(home.path(), Some(target.clone()), None, action);

    let listed = run(None).await.unwrap();
    let lines: Vec<&str> = listed.split("\n\n").next().unwrap().lines().collect();
    assert!(listed.contains("alpha caps: ") && listed.contains("beta caps: "), "{listed}");
    assert_eq!(lines.len(), 3, "{listed}");
    for col in ["NODE", "STATE", "LOAD", "SESSIONS", "DISK FREE", "VERSION"] {
        assert!(lines[0].contains(col), "{listed}");
    }
    let line_for = |name: &str| lines.iter().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("no row for {name}: {listed}"));
    for name in ["alpha", "beta"] {
        assert!(line_for(name).contains(env!("CARGO_PKG_VERSION")) && line_for(name).contains(" GB"), "{listed}");
    }

    let said = run(Some(crate::cli::NodesAction::Drain { node: "alpha".into() })).await.unwrap();
    assert!(said.contains("alpha") && said.contains("finishes its running ones"), "{said}");
    let listed = run(None).await.unwrap();
    assert!(listed.lines().find(|l| l.starts_with("alpha")).unwrap().contains("drained"), "{listed}");
    assert!(!listed.lines().find(|l| l.starts_with("beta")).unwrap().contains("drained"), "{listed}");
    let nodes = p.nodes().await;
    assert!(nodes.iter().all(|n| if n.name == "alpha" { n.drained } else { !n.drained }), "{nodes:?}");
    let alpha = nodes.iter().find(|n| n.name == "alpha").unwrap();
    assert!(alpha.disk_free > 0 && alpha.reason.contains("drained"), "{alpha:?}");

    let link = run(Some(crate::cli::NodesAction::Link { name: Some("gamma".into()), url: None })).await.unwrap();
    assert!(link.starts_with("agentbench://pair?") && link.contains("gamma"), "{link}");

    assert!(run(Some(crate::cli::NodesAction::Revoke { node: "nope".into() })).await.unwrap_err().contains("no node named nope"));
    run(Some(crate::cli::NodesAction::Revoke { node: "beta".into() })).await.unwrap();
    assert!(until(|| async { !p.nodes().await.iter().find(|n| n.name == "beta").unwrap().online }).await);
    let listed = run(None).await.unwrap();
    assert!(listed.lines().find(|l| l.starts_with("beta")).unwrap().contains("revoked"), "{listed}");
    let refused = run(Some(crate::cli::NodesAction::Forget { node: "alpha".into() })).await.unwrap_err();
    assert!(refused.contains("online and not revoked"), "{refused}");
    p.store.place_worktree("/Users/k/orphan", Some(p.nodes().await.iter().find(|n| n.name == "beta").unwrap().id)).unwrap();
    let said = run(Some(crate::cli::NodesAction::Forget { node: "beta".into() })).await.unwrap();
    assert!(said.contains("beta forgotten") && said.contains("1 worktree placements (1 orphans"), "{said}");
    let listed = run(None).await.unwrap();
    assert_eq!(listed.split("\n\n").next().unwrap().lines().count(), 2, "{listed}");
    assert!(!listed.contains("beta"), "{listed}");
    for r in runs {
        r.abort();
    }
}

async fn old_node(p: &Primary, name: &str, sessions: u32, caps: Vec<String>) -> crate::link::Link<crate::link::Tls> {
    node_built(p, name, sessions, caps, agentbench_core::nodes::BUILD).await
}

async fn node_built(p: &Primary, name: &str, sessions: u32, caps: Vec<String>, build: &str) -> crate::link::Link<crate::link::Tls> {
    let mut ws = crate::link::dial(&p.url, &p.fp).await.unwrap();
    let token = agentbench_core::pairing::Pairing::parse(&p.link(name)).unwrap().token;
    let hello = match crate::link::hello_with(0, &token, name, crate::link::primary_version(), crate::link::capacity()) {
        agentbench_core::nodes::Wire::Hello { node_id, token, name, version, api_version, os, arch, capacity, .. } => {
            agentbench_core::nodes::Wire::Hello { node_id, token, name, version, api_version, os, arch, capacity, caps, build: build.to_string() }
        }
        other => other,
    };
    crate::link::greet(&mut ws, hello).await.unwrap();
    let readings = agentbench_core::PressureReadings::default();
    crate::link::send(&mut ws, &agentbench_core::nodes::Wire::Readings { readings, sessions, disks: Vec::new(), caps: Vec::new() }, &[]).await.unwrap();
    ws
}

fn target(p: &Primary) -> String {
    agentbench_core::pairing::Pairing { url: p.url.clone(), token: "secret".into(), name: String::new(), fp: p.fp.clone() }.link()
}

#[tokio::test]
async fn a_node_that_cannot_update_itself_shows_why_and_refuses_an_update_it_cannot_take() {
    let p = primary().await;
    let _old = old_node(&p, "i9", 0, Vec::new()).await;
    assert!(until(|| async { p.nodes().await.first().is_some_and(|n| n.online && n.readings.is_some()) }).await);
    let n = p.nodes().await.remove(0);
    assert!(n.outdated.contains("node i9 is on") && n.outdated.contains("by hand"), "{}", n.outdated);
    assert_eq!(n.reason, n.outdated);
    assert!(n.caps.is_empty());

    let home = tempfile::tempdir().unwrap();
    let listed = crate::cli::nodes_command(home.path(), Some(target(&p)), None, None).await.unwrap();
    assert!(listed.contains("cannot update itself"), "{listed}");
    let refused = crate::cli::nodes_command(home.path(), Some(target(&p)), None, Some(crate::cli::NodesAction::Update { node: "i9".into() })).await.unwrap_err();
    assert!(refused.contains("cannot update itself") && refused.contains("by hand"), "{refused}");
}

#[tokio::test]
async fn a_node_with_a_live_session_is_not_updated() {
    let p = primary().await;
    let _busy = old_node(&p, "busy", 1, agentbench_core::nodes::caps()).await;
    assert!(until(|| async { p.nodes().await.first().is_some_and(|n| n.sessions == 1) }).await);
    let home = tempfile::tempdir().unwrap();
    let refused = crate::cli::nodes_command(home.path(), Some(target(&p)), None, Some(crate::cli::NodesAction::Update { node: "busy".into() })).await.unwrap_err();
    assert!(refused.contains("live session"), "{refused}");
}

#[tokio::test]
async fn a_node_on_an_older_build_is_flagged_and_updated_once_its_sessions_finish() {
    let p = primary().await;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("primary-binary");
    std::fs::write(&source, b"new build").unwrap();
    p.store.set_setting("node_update_binary", source.to_str().unwrap()).unwrap();
    let mut node = node_built(&p, "i9", 1, agentbench_core::nodes::caps(), "0ld").await;
    assert!(until(|| async { p.nodes().await.first().is_some_and(|n| n.sessions == 1) }).await);
    let flagged = p.nodes().await[0].clone();
    assert!(flagged.outdated.contains("node i9 runs build 0ld") && flagged.outdated.contains("sessions finish"), "{}", flagged.outdated);
    assert_eq!(flagged.reason, flagged.outdated);
    let early = tokio::time::timeout(Duration::from_millis(1500), next_update(&mut node)).await;
    assert!(early.is_err(), "a busy node is left alone");
    let idle = agentbench_core::nodes::Wire::Readings { readings: Default::default(), sessions: 0, disks: Vec::new(), caps: Vec::new() };
    crate::link::send(&mut node, &idle, &[]).await.unwrap();
    let sent = tokio::time::timeout(Duration::from_secs(20), next_update(&mut node)).await.expect("an idle node gets the update");
    assert_eq!(sent, b"new build");
}

async fn next_update(node: &mut crate::link::Link<crate::link::Tls>) -> Vec<u8> {
    loop {
        let frame = crate::link::recv(node).await.expect("the link is open").unwrap();
        if matches!(frame.head, agentbench_core::nodes::Wire::Update { .. }) {
            return frame.tail;
        }
    }
}

#[tokio::test]
async fn nodes_update_sends_the_binary_the_node_verifies_and_installs() {
    let p = primary().await;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("primary-binary");
    std::fs::write(&source, b"#!/bin/sh\necho new build\n").unwrap();
    p.store.set_setting("node_update_binary", source.to_str().unwrap()).unwrap();
    let installed = dir.path().join("installed-binary");
    std::fs::write(&installed, b"old build").unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut w = worker(home.path(), &p.link("fresh"));
    w.replace = Some(installed.clone());
    let run = tokio::spawn(async move { w.session_once().await });
    assert!(until(|| async { p.nodes().await.first().is_some_and(|n| n.online && n.readings.is_some()) }).await);
    let n = p.nodes().await.remove(0);
    assert!(n.outdated.is_empty() && n.caps.contains(&"update".to_string()));

    let said = crate::cli::nodes_command(home.path(), Some(target(&p)), None, Some(crate::cli::NodesAction::Update { node: "fresh".into() })).await.unwrap();
    assert!(said.contains("fresh"), "{said}");
    assert_eq!(std::fs::read(&installed).unwrap(), std::fs::read(&source).unwrap());
    run.abort();
}

#[test]
fn the_worker_unit_restarts_on_the_update_exit_code() {
    let unit = include_str!("../../../packaging/linux/agentbench-worker.service");
    let value = |key: &str| unit.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
    assert_eq!(value("Restart="), Some("always"));
    let success = value("SuccessExitStatus=").unwrap_or_default();
    assert!(!success.split_whitespace().any(|c| c == crate::restart::SYSTEMD_RESTART.to_string()), "{success}");
}

#[test]
fn a_binary_with_the_wrong_hash_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bin");
    std::fs::write(&file, b"old").unwrap();
    let err = crate::worker::install_binary(&file, &crate::worker::sha256_hex(b"other"), b"new").unwrap_err();
    assert!(err.contains("nothing was replaced"), "{err}");
    assert_eq!(std::fs::read(&file).unwrap(), b"old");
    crate::worker::install_binary(&file, &crate::worker::sha256_hex(b"new"), b"new").unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"new");
}
