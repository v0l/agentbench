use crate::store::{Result, Store, StoreError, now};
use agent_native::secrets::{Guarded, guard};
use agentbench_core::Id;
use agentbench_core::nodes::Node;
use rusqlite::{OptionalExtension, params};

pub const LINK_TTL_MS: i64 = 15 * 60 * 1000;

pub fn random_token() -> std::result::Result<String, StoreError> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| StoreError(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn hash(secret: &str) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub url: String,
    pub fp: String,
    pub node_id: Id,
    pub secret: String,
}

pub fn make_link(store: &Store, url: &str, name: &str) -> Result<agentbench_core::nodes::NodeLinkMade> {
    let (token, expires_at) = store.new_node_link(name)?;
    let fp = store.setting("tls_fingerprint")?.unwrap_or_default();
    let link = agentbench_core::pairing::Pairing { url: url.to_string(), token, name: name.to_string(), fp }.link();
    Ok(agentbench_core::nodes::NodeLinkMade { link, name: name.to_string(), expires_at, url: url.to_string(), source: String::new() })
}

pub struct Chosen {
    pub url: String,
    pub source: String,
}

pub fn choose_url(
    given: Option<&str>,
    public: Option<&str>,
    listen: Option<std::net::SocketAddr>,
    tls: bool,
    route: impl FnOnce() -> Option<std::net::IpAddr>,
) -> std::result::Result<Chosen, String> {
    if let Some(url) = given.map(str::trim).filter(|u| !u.is_empty()) {
        let found = crate::connect::url_for(Some(url), "0.0.0.0:0".parse().expect("address"), route, tls)?;
        return Ok(Chosen { url: found.url, source: "the --url you gave".into() });
    }
    if let Some(url) = public.map(str::trim).filter(|u| !u.is_empty()) {
        let found = crate::connect::url_for(Some(url), "0.0.0.0:0".parse().expect("address"), route, tls)?;
        return Ok(Chosen { url: found.url, source: "the public url in the server settings (node_link_url)".into() });
    }
    let listen = listen.ok_or("the server does not know which address it listens on; pass --url")?;
    let scheme = if tls { "https" } else { "http" };
    if listen.ip().is_loopback() {
        return Ok(match route() {
            Some(ip) => Chosen {
                url: format!("{scheme}://{}", std::net::SocketAddr::new(ip, listen.port())),
                source: format!("this machine's address {ip}, though the server listens on {listen} and only answers on this machine"),
            },
            None => Chosen {
                url: format!("{scheme}://{listen}"),
                source: format!("the listen address {listen}, which a node on another machine cannot reach; pass --url"),
            },
        });
    }
    let found = crate::connect::url_for(None, listen, route, tls)?;
    let source = if found.guessed { "this machine's own network address" } else { "the address the server listens on" };
    Ok(Chosen { url: found.url, source: source.into() })
}

fn same(a: &str, b: &str) -> bool {
    let mut acc = a.len() ^ b.len();
    for (x, y) in a.bytes().zip(b.bytes()) {
        acc |= (x ^ y) as usize;
    }
    acc == 0
}

#[derive(Debug, PartialEq)]
pub enum Pair {
    Paired { id: Id, secret: String },
    Refused(String),
}

#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub version: String,
    pub api_version: u32,
    pub os: String,
    pub arch: String,
}

fn node_row(r: &rusqlite::Row) -> rusqlite::Result<Node> {
    Ok(Node {
        id: r.get(0)?,
        name: r.get(1)?,
        created_at: r.get(2)?,
        last_seen: r.get(3)?,
        version: r.get(4)?,
        api_version: r.get::<_, i64>(5)? as u32,
        os: r.get(6)?,
        arch: r.get(7)?,
        revoked: r.get::<_, i64>(8)? != 0,
        drained: r.get::<_, i64>(9)? != 0,
        ..Default::default()
    })
}

const COLUMNS: &str = "id, name, created_at, last_seen, version, api_version, os, arch, revoked, drained";

impl Store {
    pub fn new_node_link(&self, name: &str) -> Result<(String, i64)> {
        let token = random_token()?;
        guard(Guarded::NodeToken, &token);
        let expires = now() + LINK_TTL_MS;
        self.db().execute(
            "INSERT INTO node_links (token_hash, name, expires_at) VALUES (?1, ?2, ?3)",
            params![hash(&token), name, expires],
        )?;
        Ok((token, expires))
    }

    pub fn pair_node(&self, token: &str, claimed: &str, seen: &Seen) -> Result<Pair> {
        let db = self.db();
        let row: Option<(String, i64, i64)> = db
            .query_row(
                "SELECT name, expires_at, used FROM node_links WHERE token_hash = ?1",
                [hash(token)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((name, expires, used)) = row else {
            return Ok(Pair::Refused("the pairing token is not known to this primary".into()));
        };
        if used != 0 {
            return Ok(Pair::Refused("the pairing token was already used; make a new link".into()));
        }
        if expires < now() {
            return Ok(Pair::Refused("the pairing token has expired; make a new link".into()));
        }
        db.execute("UPDATE node_links SET used = 1 WHERE token_hash = ?1", [hash(token)])?;
        let name = if name.is_empty() { claimed.to_string() } else { name };
        let secret = random_token()?;
        guard(Guarded::NodeToken, token);
        guard(Guarded::NodeToken, &secret);
        db.execute(
            "INSERT INTO nodes (name, secret_hash, created_at, last_seen, version, api_version, os, arch)
             VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7)",
            params![name, hash(&secret), now(), seen.version, seen.api_version as i64, seen.os, seen.arch],
        )?;
        Ok(Pair::Paired { id: db.last_insert_rowid(), secret })
    }

    pub fn node_login(&self, id: Id, secret: &str, seen: &Seen) -> Result<std::result::Result<Node, String>> {
        guard(Guarded::NodeToken, secret);
        let db = self.db();
        let row: Option<(String, bool)> = db
            .query_row("SELECT secret_hash, revoked FROM nodes WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
            .optional()?;
        let Some((stored, revoked)) = row else {
            return Ok(Err(format!("node {id} is not known to this primary")));
        };
        if revoked {
            return Ok(Err("this node was revoked".into()));
        }
        if !same(&stored, &hash(secret)) {
            return Ok(Err("the node secret is wrong".into()));
        }
        db.execute(
            "UPDATE nodes SET last_seen = ?2, version = ?3, api_version = ?4, os = ?5, arch = ?6 WHERE id = ?1",
            params![id, now(), seen.version, seen.api_version as i64, seen.os, seen.arch],
        )?;
        let node = db.query_row(&format!("SELECT {COLUMNS} FROM nodes WHERE id = ?1"), [id], node_row)?;
        Ok(Ok(node))
    }

    pub fn touch_node(&self, id: Id) -> Result<()> {
        self.db().execute("UPDATE nodes SET last_seen = ?2 WHERE id = ?1", params![id, now()])?;
        Ok(())
    }

    pub fn nodes(&self) -> Result<Vec<Node>> {
        let db = self.read_db();
        let mut stmt = db.prepare(&format!("SELECT {COLUMNS} FROM nodes ORDER BY id"))?;
        let rows = stmt.query_map([], node_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn node(&self, id: Id) -> Result<Node> {
        self.db()
            .query_row(&format!("SELECT {COLUMNS} FROM nodes WHERE id = ?1"), [id], node_row)
            .optional()?
            .ok_or_else(|| StoreError(format!("node {id} not found")))
    }

    pub fn revoke_node(&self, id: Id) -> Result<()> {
        let n = self.db().execute("UPDATE nodes SET revoked = 1 WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(StoreError(format!("node {id} not found")));
        }
        Ok(())
    }

    pub fn remove_node(&self, id: Id, online: bool) -> Result<agentbench_core::nodes::NodeForgotten> {
        let node = self.node(id).map_err(|_| StoreError(format!("node {id} is not known to this primary")))?;
        if online && !node.revoked {
            return Err(StoreError(format!("node {} is online and not revoked; revoke it first", node.name)));
        }
        let paths: Vec<String> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT path FROM worktree_nodes WHERE node_id = ?1")?;
            let rows = stmt.query_map([id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for s in self.sessions()? {
            if matches!(s.status, agentbench_core::SessionStatus::Running | agentbench_core::SessionStatus::Waiting) && paths.contains(&s.cwd) {
                return Err(StoreError(format!("node {} holds a worktree with a live session: session {} ({}); stop it first", node.name, s.id, s.cwd)));
            }
        }
        let mut db = self.db();
        let tx = db.transaction()?;
        let kept: i64 = tx.query_row(
            "SELECT COUNT(*) FROM worktree_nodes n JOIN worktrees w ON w.path = n.path WHERE n.node_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        let removed = tx.execute("DELETE FROM worktree_nodes WHERE node_id = ?1", [id])?;
        tx.execute("DELETE FROM nodes WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(agentbench_core::nodes::NodeForgotten {
            id,
            name: node.name,
            placements_removed: removed as u32,
            orphans_removed: (removed as i64 - kept).max(0) as u32,
        })
    }

    pub fn clear_orphan_placements(&self) -> Result<usize> {
        Ok(self.db().execute("DELETE FROM worktree_nodes WHERE node_id NOT IN (SELECT id FROM nodes)", [])?)
    }

    pub fn place_worktree(&self, path: &str, node: Option<Id>) -> Result<()> {
        match node {
            Some(n) => self.db().execute(
                "INSERT INTO worktree_nodes (path, node_id) VALUES (?1, ?2) ON CONFLICT(path) DO UPDATE SET node_id = ?2",
                params![path, n],
            )?,
            None => self.db().execute("DELETE FROM worktree_nodes WHERE path = ?1", [path])?,
        };
        Ok(())
    }

    pub fn node_of_path(&self, path: &str) -> Result<Option<Id>> {
        Ok(self
            .db()
            .query_row("SELECT node_id FROM worktree_nodes WHERE path = ?1", [path], |r| r.get(0))
            .optional()?)
    }

    pub fn mark_node_worktrees_missing(&self, node: Id) -> Result<usize> {
        let n = self.db().execute(
            "UPDATE worktrees SET missing = 1 WHERE path IN (SELECT path FROM worktree_nodes WHERE node_id = ?1)",
            [node],
        )?;
        Ok(n)
    }

    pub fn note_head(&self, path: &str, head: &str) -> Result<()> {
        self.db().execute("UPDATE worktrees SET head = ?2 WHERE path = ?1 AND ?2 != ''", params![path, head])?;
        Ok(())
    }

    pub fn drain_node(&self, id: Id) -> Result<()> {
        let n = self.db().execute("UPDATE nodes SET drained = 1 WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(StoreError(format!("node {id} not found")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen() -> Seen {
        Seen { version: "1".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into() }
    }

    #[test]
    fn a_link_token_pairs_once() {
        let s = Store::memory().unwrap();
        let (token, _) = s.new_node_link("box").unwrap();
        let Pair::Paired { id, secret } = s.pair_node(&token, "", &seen()).unwrap() else { panic!("not paired") };
        assert_eq!(s.node(id).unwrap().name, "box");
        match s.pair_node(&token, "", &seen()).unwrap() {
            Pair::Refused(why) => assert!(why.contains("already used"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(s.node_login(id, &secret, &seen()).unwrap().is_ok());
    }

    #[test]
    fn a_link_for_a_wildcard_listener_carries_the_lan_address_and_https() {
        let lan = || Some("10.100.2.73".parse().unwrap());
        let listen = Some("0.0.0.0:7420".parse().unwrap());
        let c = choose_url(None, None, listen, true, lan).unwrap();
        assert_eq!(c.url, "https://10.100.2.73:7420");
        let c = choose_url(None, None, Some("127.0.0.1:7420".parse().unwrap()), true, lan).unwrap();
        assert_eq!(c.url, "https://10.100.2.73:7420");
        let c = choose_url(None, None, listen, false, lan).unwrap();
        assert_eq!(c.url, "http://10.100.2.73:7420");
        let c = choose_url(None, Some("https://ab.example.com/"), listen, true, lan).unwrap();
        assert_eq!(c.url, "https://ab.example.com");
    }

    #[test]
    fn url_overrides_and_the_link_reads_back_in_the_worker() {
        let lan = || Some("10.100.2.73".parse().unwrap());
        let listen = Some("0.0.0.0:7420".parse().unwrap());
        let c = choose_url(Some("https://10.9.9.9:7420"), Some("https://pub.example"), listen, true, lan).unwrap();
        assert_eq!(c.url, "https://10.9.9.9:7420");
        let store = Store::memory().unwrap();
        store.set_setting("tls_fingerprint", "AB:CD").unwrap();
        let made = make_link(&store, &c.url, "i9").unwrap();
        assert_eq!(made.url, "https://10.9.9.9:7420");
        let dir = tempfile::tempdir().unwrap();
        let w = crate::worker::Worker::from_link(dir.path(), &made.link, None).unwrap();
        assert_eq!(w.saved.url, "https://10.9.9.9:7420");
        assert_eq!(w.saved.fp, "AB:CD");
    }

    #[test]
    fn a_link_with_a_bare_url_is_refused() {
        assert!(choose_url(Some("10.0.0.2:7420"), None, None, true, || None).is_err());
    }

    #[test]
    fn an_expired_or_unknown_token_is_refused() {
        let s = Store::memory().unwrap();
        let (token, _) = s.new_node_link("box").unwrap();
        s.db().execute("UPDATE node_links SET expires_at = 1", []).unwrap();
        assert!(matches!(s.pair_node(&token, "", &seen()).unwrap(), Pair::Refused(w) if w.contains("expired")));
        assert!(matches!(s.pair_node("nope", "", &seen()).unwrap(), Pair::Refused(w) if w.contains("not known")));
    }

    #[test]
    fn a_wrong_secret_or_a_revoked_node_cannot_log_in() {
        let s = Store::memory().unwrap();
        let (token, _) = s.new_node_link("box").unwrap();
        let Pair::Paired { id, secret } = s.pair_node(&token, "", &seen()).unwrap() else { panic!() };
        assert!(s.node_login(id, "wrong", &seen()).unwrap().is_err());
        s.revoke_node(id).unwrap();
        assert!(s.node_login(id, &secret, &seen()).unwrap().unwrap_err().contains("revoked"));
        assert!(s.node(id).unwrap().revoked);
        s.drain_node(id).unwrap();
        assert!(s.node(id).unwrap().drained);
        assert!(s.revoke_node(99).is_err());
    }

    fn paired(s: &Store) -> Id {
        let (token, _) = s.new_node_link("box").unwrap();
        let Pair::Paired { id, .. } = s.pair_node(&token, "", &seen()).unwrap() else { panic!() };
        id
    }

    fn project(s: &Store) -> (tempfile::TempDir, Id) {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let p = crate::projects::add(s, &main, None, false).unwrap();
        (dir, p.id)
    }

    #[test]
    fn removing_a_revoked_node_deletes_its_row_and_orphan_placements_but_keeps_fetched_worktrees() {
        let s = Store::memory().unwrap();
        let (_dir, project) = project(&s);
        let id = paired(&s);
        s.place_worktree("/Users/k/orphan-a", Some(id)).unwrap();
        s.place_worktree("/Users/k/orphan-b", Some(id)).unwrap();
        let tree = s.add_node_worktree(project, "/Users/k/fetched", Some("feat"), None, id).unwrap();
        s.revoke_node(id).unwrap();
        let done = s.remove_node(id, false).unwrap();
        assert_eq!((done.name.as_str(), done.placements_removed, done.orphans_removed), ("box", 3, 2));
        assert!(s.node(id).is_err());
        assert_eq!(s.node_of_path("/Users/k/orphan-a").unwrap(), None);
        assert_eq!(s.node_of_path("/Users/k/orphan-b").unwrap(), None);
        assert!(s.worktree(tree.id).is_ok());
        assert_eq!(s.worktree(tree.id).unwrap().node, 0);
    }

    #[test]
    fn removing_a_node_with_a_live_session_is_refused_and_names_the_session() {
        let s = Store::memory().unwrap();
        let (_dir, project) = project(&s);
        let id = paired(&s);
        let tree = s.add_node_worktree(project, "/Users/k/live", Some("feat"), None, id).unwrap();
        let session = s.add_session(tree.id, "x", "w", None, None).unwrap();
        s.set_status(session.id, agentbench_core::SessionStatus::Running).unwrap();
        s.revoke_node(id).unwrap();
        let why = s.remove_node(id, false).unwrap_err().0;
        assert!(why.contains(&format!("session {}", session.id)), "{why}");
        assert!(s.node(id).is_ok());
    }

    #[test]
    fn removing_an_online_unrevoked_node_is_refused_with_the_reason() {
        let s = Store::memory().unwrap();
        let id = paired(&s);
        let why = s.remove_node(id, true).unwrap_err().0;
        assert!(why.contains("online and not revoked"), "{why}");
        assert!(s.remove_node(id, false).is_ok());
    }

    #[test]
    fn removing_an_unknown_node_says_so() {
        let s = Store::memory().unwrap();
        let why = s.remove_node(42, false).unwrap_err().0;
        assert!(why.contains("node 42 is not known"), "{why}");
    }

    #[test]
    fn orphan_placements_of_a_missing_node_are_cleared() {
        let s = Store::memory().unwrap();
        let id = paired(&s);
        s.place_worktree("/a", Some(id)).unwrap();
        s.place_worktree("/b", Some(99)).unwrap();
        assert_eq!(s.clear_orphan_placements().unwrap(), 1);
        assert_eq!(s.node_of_path("/a").unwrap(), Some(id));
        assert_eq!(s.node_of_path("/b").unwrap(), None);
    }
}
