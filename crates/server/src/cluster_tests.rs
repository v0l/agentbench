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
    for _ in 0..150 {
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
    assert!(until(|| async { p.nodes().await.first().is_some_and(|n| n.online && n.readings.is_some()) }).await, "no readings arrived");
    let nodes = p.nodes().await;
    assert_eq!(nodes[0].name, "builder");
    assert_eq!(nodes[0].version, env!("CARGO_PKG_VERSION"));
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
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 3, "{listed}");
    for col in ["NODE", "STATE", "LOAD", "SESSIONS", "DISK FREE", "VERSION"] {
        assert!(lines[0].contains(col), "{listed}");
    }
    for (line, name) in [(lines[1], "alpha"), (lines[2], "beta")] {
        assert!(line.starts_with(name) && line.contains(env!("CARGO_PKG_VERSION")) && line.contains(" GB"), "{listed}");
    }

    let said = run(Some(crate::cli::NodesAction::Drain { node: "alpha".into() })).await.unwrap();
    assert!(said.contains("alpha") && said.contains("finishes its running ones"), "{said}");
    let listed = run(None).await.unwrap();
    assert!(listed.lines().nth(1).unwrap().contains("drained"), "{listed}");
    assert!(!listed.lines().nth(2).unwrap().contains("drained"), "{listed}");
    let nodes = p.nodes().await;
    assert!(nodes[0].drained && !nodes[1].drained);
    assert!(nodes[0].disk_free > 0 && !nodes[0].reason.is_empty());

    let link = run(Some(crate::cli::NodesAction::Link { name: Some("gamma".into()), url: None })).await.unwrap();
    assert!(link.starts_with("agentbench://pair?") && link.contains("gamma"), "{link}");

    assert!(run(Some(crate::cli::NodesAction::Revoke { node: "nope".into() })).await.unwrap_err().contains("no node named nope"));
    run(Some(crate::cli::NodesAction::Revoke { node: "beta".into() })).await.unwrap();
    assert!(until(|| async { !p.nodes().await[1].online }).await);
    let listed = run(None).await.unwrap();
    assert!(listed.lines().nth(2).unwrap().contains("revoked"), "{listed}");
    let refused = run(Some(crate::cli::NodesAction::Forget { node: "alpha".into() })).await.unwrap_err();
    assert!(refused.contains("online and not revoked"), "{refused}");
    p.store.place_worktree("/Users/k/orphan", Some(p.nodes().await[1].id)).unwrap();
    let said = run(Some(crate::cli::NodesAction::Forget { node: "beta".into() })).await.unwrap();
    assert!(said.contains("beta forgotten") && said.contains("1 worktree placements (1 orphans"), "{said}");
    let listed = run(None).await.unwrap();
    assert_eq!(listed.lines().count(), 2, "{listed}");
    assert!(!listed.contains("beta"), "{listed}");
    for r in runs {
        r.abort();
    }
}
