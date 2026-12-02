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
