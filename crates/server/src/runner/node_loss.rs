use super::*;
use agentbench_core::NewComment;

const RESUME_NOTICE: &str = "node back: carrying on from the parked call";

impl Runner {
    pub(super) fn node_parked(&self) -> std::sync::MutexGuard<'_, Vec<SessionId>> {
        self.node_parked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn node_of_session(&self, session: SessionId) -> Option<Id> {
        let s = self.store.session(session).ok()?;
        self.store.node_of_path(&s.cwd).ok().flatten()
    }

    pub(super) fn refresh_node_main(&self, session: SessionId) -> Option<String> {
        self.node_of_session(session)?;
        let tree = self.store.session(session).and_then(|s| self.store.worktree(s.worktree_id)).ok()?;
        match crate::node_git::refresh_tree(&self.store, &tree) {
            Ok(Some(r)) => {
                let notice = r.notice();
                let _ = self.store.add_message(session, &Entry::Notice { text: notice.clone() });
                Some(notice)
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("could not refresh the node's default branch for {session}: {e}");
                None
            }
        }
    }

    pub(super) fn with_node_news(&self, session: SessionId, mut text: String) -> String {
        if let Some(notice) = self.refresh_node_main(session) {
            text.push_str("\n\n");
            text.push_str(&notice);
        }
        text
    }

    pub fn node_lost_for(&self, session: SessionId) -> bool {
        match self.node_of_session(session) {
            Some(node) => !self.links.state(node).online,
            None => false,
        }
    }

    pub(super) fn node_stalled(&self, session: SessionId) -> bool {
        self.node_lost_for(session)
    }

    pub fn node_sessions(&self, node: Id) -> Vec<Session> {
        self.store
            .sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| self.store.node_of_path(&s.cwd).ok().flatten() == Some(node))
            .collect()
    }

    pub fn mark_lost_sessions(&self) {
        for node in self.links.ids() {
            let state = self.links.state(node);
            if state.online {
                continue;
            }
            for s in self.node_sessions(node) {
                if !self.is_running(s.id) {
                    continue;
                }
                let already = self.store.messages(s.id, 0).ok().is_some_and(|m| {
                    m.last().is_some_and(|m| matches!(&m.entry, Entry::Notice { text } if text.starts_with("node lost")))
                });
                if !already {
                    let _ = self.store.add_message(s.id, &Entry::Notice { text: format!("node lost: node {node} stopped answering") });
                    self.changed.notify_waiters();
                }
            }
        }
    }

    pub fn resume_after_nodes(&self) {
        let waiting: Vec<SessionId> = self.node_parked().clone();
        for id in waiting {
            if self.node_lost_for(id) || self.is_running(id) {
                continue;
            }
            let host = self.node_of_session(id).and_then(|n| self.links.host(n));
            if host.as_ref().is_some_and(|h| h.waiting_on(&id.to_string())) {
                continue;
            }
            self.node_parked().retain(|s| *s != id);
            let Ok(session) = self.store.session(id) else { continue };
            if let Some(host) = host {
                for r in host.take_recovered_for(&id.to_string()) {
                    let text = format!("{} finished while the node was away ({}):\n{}", r.tool, if r.ok { "ok" } else { "failed" }, r.text);
                    let _ = self.store.add_message(id, &Entry::Notice { text });
                }
            }
            let _ = self.store.add_message(id, &Entry::Notice { text: RESUME_NOTICE.into() });
            if let Err(e) = self.carry_on(&session) {
                tracing::warn!("could not resume {id} after its node came back: {}", e.0);
            }
        }
    }

    pub fn watch_nodes(&self) -> tokio::task::JoinHandle<()> {
        let runner = self.clone();
        let notify = self.links.notify.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
                runner.mark_lost_sessions();
                runner.resume_after_nodes();
                crate::nodeupdate::update_stale(&runner);
            }
        })
    }

    pub async fn remove_node(&self, node: Id) -> Result<usize, StoreError> {
        self.store.revoke_node(node)?;
        self.links.command(node, agentbench_core::nodes::Wire::Bye { reason: "removed".into() });
        let mut ended = 0;
        for s in self.node_sessions(node) {
            let head = self.store.worktree(s.worktree_id).ok().and_then(|w| w.head);
            if let Some(l) = self.live().get(&s.id) {
                l.stop.cancel();
                *l.stopped_by.lock().unwrap_or_else(|e| e.into_inner()) = Some(StopBy::NodeLost);
            }
            for _ in 0..100 {
                if !self.is_running(s.id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            self.node_parked().retain(|x| *x != s.id);
            let _ = self.store.set_status(s.id, SessionStatus::Stopped);
            let text = format!(
                "node removed: this session ended; its branch can be re-run from the last head the primary fetched{}",
                head.as_deref().map(|h| format!(" ({})", &h[..h.len().min(12)])).unwrap_or_default()
            );
            let _ = self.store.add_message(s.id, &Entry::Notice { text: text.clone() });
            if let Some(issue) = s.issue_id {
                let _ = self.store.add_comment(issue, &NewComment { author: Some("agentbench".into()), body: text });
                let _ = self.store.remove_worker(s.id);
            }
            ended += 1;
        }
        let _ = self.store.mark_node_worktrees_missing(node);
        self.changed.notify_waiters();
        Ok(ended)
    }

    pub fn forget_node(&self, node: Id) -> Result<agentbench_core::nodes::NodeForgotten, StoreError> {
        let online = self.links.state(node).online;
        let done = self.store.remove_node(node, online)?;
        self.links.forget(node);
        self.changed.notify_waiters();
        Ok(done)
    }

    pub fn is_busy(&self, session: SessionId) -> bool {
        self.is_running(session) || self.node_parked().contains(&session)
    }

    pub fn worktree_busy(&self, worktree_id: Id) -> bool {
        self.store
            .sessions()
            .map(|sessions| {
                sessions.into_iter().any(|s| s.worktree_id == worktree_id && self.is_busy(s.id))
            })
            .unwrap_or(true)
    }

    pub fn refuse_busy_worktree(&self, worktree_id: Id) -> Result<(), StoreError> {
        let busy = self.store.sessions()?.into_iter().any(|s| s.worktree_id == worktree_id && self.is_busy(s.id));
        if busy {
            return Err(StoreError("that worktree already has a running session".into()));
        }
        Ok(())
    }

    pub fn check_session_dir(&self, session: &Session) -> Result<(), StoreError> {
        let w = self.store.worktree(session.worktree_id)?;
        if w.node != 0 {
            if !self.links.state(w.node).online {
                return Err(StoreError(format!(
                    "the node {} is offline, the message was not delivered",
                    w.node_name
                )));
            }
            return Ok(());
        }
        if !std::path::Path::new(&session.cwd).is_dir() {
            return Err(StoreError(format!("{} no longer exists", session.cwd)));
        }
        Ok(())
    }

    pub fn refuse_lost_node(&self, worktree_id: Id) -> Result<(), StoreError> {
        let w = self.store.worktree(worktree_id)?;
        if w.node != 0 && !self.links.state(w.node).online {
            return Err(StoreError(format!("node {} is lost, so nothing new is placed on it", w.node)));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::store::Store;

    fn paired(store: &Store) -> Id {
        let (token, _) = store.new_node_link("box").unwrap();
        let seen = crate::nodes::Seen { version: "1".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into() };
        match store.pair_node(&token, "box", &seen).unwrap() {
            crate::nodes::Pair::Paired { id, .. } => id,
            _ => panic!("not paired"),
        }
    }

    struct Rig {
        runner: Runner,
        store: Store,
        node: Id,
        tree: agentbench_core::Worktree,
        issue: Id,
        _dir: tempfile::TempDir,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let node = paired(&store);
        let path = dir.path().join("node-tree");
        std::fs::create_dir_all(&path).unwrap();
        let tree = store
            .add_node_worktree(project.id, &path.to_string_lossy(), Some("feat"), Some("abcdef1234567890"), node)
            .unwrap();
        let issue = store
            .add_issue(&agentbench_core::NewIssue { project_id: project.id, title: "on a node".into(), ..Default::default() })
            .unwrap()
            .id;
        let agent: Box<dyn Agent> = Box::new(crate::agent::JsonCommand {
            name: "slow".into(),
            label: None,
            program: "sh".into(),
            args: vec!["-c".into(), "read p; sleep 600".into(), "sh".into()],
            resume_args: vec!["{session}".into()],
            model_args: vec![],
            prompt_on_stdin: true,
            session: Some("/session".into()),
            text: Some("/text".into()),
            error: Some("/error".into()),
            input_tokens: Some("/in".into()),
            output_tokens: None,
            plain: false,
        });
        let runner = Runner::new(store.clone(), vec![agent]);
        Rig { runner, store, node, tree, issue, _dir: dir }
    }

    async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let began = std::time::Instant::now();
        while !done() {
            assert!(began.elapsed() < agent_core::testing::LOADED_CEILING, "never reached: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn running(r: &Rig, session: &Session) {
        r.runner.send(session, "go").unwrap();
        started(r, session).await;
    }

    async fn started(r: &Rig, session: &Session) {
        wait_for("start", || r.runner.is_busy(session.id)).await;
    }

    fn slow_caps() -> Vec<String> {
        std::thread::sleep(Duration::from_secs(2));
        Vec::new()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_parks_when_its_node_is_lost_mid_build_and_resumes_with_the_output_when_it_is_back() {
        use crate::agent::native::{Model, Native};
        use crate::link::tests::{pair, until};
        use crate::link::{greet, hello, primary_version, serve};
        use serde_json::json;
        let build = json!({"command": "echo one; sleep 4; echo two"}).to_string();
        let call = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash", "arguments": build}}]}}]})
        );
        let said = format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": {"content": "build done"}}]}));
        let (url, asked) = crate::titles::fake::server(vec![(200, call), (200, said)]);
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let mut runner = Runner::new(store.clone(), vec![Box::new(native)]);
        runner.links.every = Duration::from_secs(1);
        runner.links.sources = crate::link::Sources::default();
        let links = runner.links.clone();
        let (mut client, server) = pair().await;
        let first = tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = crate::link::tests::test_worker_probing(home.path(), &w.secret, w.node_id, slow_caps);
        let beating = tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        let tree_path = home.path().join("tree");
        std::fs::create_dir_all(&tree_path).unwrap();
        let tree = store
            .add_node_worktree(project.id, &tree_path.to_string_lossy(), Some("feat"), None, w.node_id)
            .unwrap();
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let watcher = runner.watch_nodes();
        let session = store.add_session(tree.id, "native", "w", None, None).unwrap();
        runner.send(&session, "build it").unwrap();
        let started = |r: &Runner| {
            r.store().messages(session.id, 0).unwrap().iter().any(|m| format!("{:?}", m.entry).contains("tool_calls"))
        };
        assert!(until(|| started(&runner)).await, "the build never started: {:?}", store.messages(session.id, 0).unwrap().iter().skip(1).map(|m| format!("{:?}", m.entry).chars().take(300).collect::<String>()).collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(500)).await;

        beating.abort();
        let _ = beating.await;
        let _ = first.await;
        assert!(until(|| !links.state(w.node_id).online).await);
        assert!(until(|| runner.node_parked().contains(&session.id)).await, "the turn did not park");
        assert_eq!(store.session(session.id).unwrap().status, SessionStatus::Running);
        let listed = runner.with_queued(vec![store.session(session.id).unwrap()]);
        assert!(listed[0].node_lost, "the session reads node_lost as data");
        let texts = || -> Vec<String> {
            store
                .messages(session.id, 0)
                .unwrap()
                .into_iter()
                .filter_map(|m| match m.entry {
                    Entry::Notice { text } => Some(text),
                    _ => None,
                })
                .collect()
        };
        assert!(texts().iter().any(|t| t.starts_with("node lost")), "{:?}", texts());
        let again = NewSession {
            project_id: project.id,
            agent: "native".into(),
            place: Place::Existing { worktree_id: tree.id },
            ..Default::default()
        };
        let refused = runner.start_session(again).unwrap_err();
        assert!(refused.0.contains("already has a running session") || refused.0.contains("lost"), "{}", refused.0);

        let (mut client2, server2) = pair().await;
        tokio::spawn(serve(server2, store.clone(), links.clone()));
        greet(&mut client2, hello(w.node_id, &w.secret, "box", primary_version())).await.unwrap();
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client2).await }
        });
        let done = {
            assert!(until(|| !runner.node_parked().contains(&session.id)).await, "never resumed");
            wait_for("resume to idle", || {
                !runner.is_running(session.id) && store.session(session.id).unwrap().status == SessionStatus::Idle
            })
            .await;
            store.session(session.id).unwrap()
        };
        assert_eq!(done.status, SessionStatus::Idle);
        let all = texts();
        assert!(all.iter().any(|t| t.contains("one\ntwo")), "{all:?}");
        assert!(all.iter().any(|t| t.starts_with("node back")), "{all:?}");
        assert!(!runner.node_parked().contains(&session.id));
        let last = asked.lock().unwrap().last().cloned().unwrap();
        assert!(last.to_string().contains("one"), "the model saw the recovered output");
        watcher.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_to_a_session_on_a_lost_node_reaches_the_model_when_the_node_is_back() {
        use crate::agent::native::{Model, Native};
        use crate::link::tests::{pair, until};
        use crate::link::{greet, hello, primary_version, serve};
        use serde_json::{Value, json};
        let said = |text: &str| (200, format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": {"content": text}}]})));
        let (url, asked) = crate::titles::fake::server(vec![said("the report"), said("carried on")]);
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
        let mut runner = Runner::new(store.clone(), vec![Box::new(native)]);
        runner.links.every = Duration::from_secs(1);
        runner.links.sources = crate::link::Sources::default();
        let links = runner.links.clone();
        let (mut client, server) = pair().await;
        let first = tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = crate::link::tests::test_worker_probing(home.path(), &w.secret, w.node_id, slow_caps);
        let beating = tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        let tree_path = home.path().join("tree");
        std::fs::create_dir_all(&tree_path).unwrap();
        let tree = store
            .add_node_worktree(project.id, &tree_path.to_string_lossy(), Some("feat"), None, w.node_id)
            .unwrap();
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let watcher = runner.watch_nodes();
        let session = store.add_session(tree.id, "native", "w", None, None).unwrap();
        let idle = || !runner.is_running(session.id) && store.session(session.id).unwrap().status == SessionStatus::Idle;
        runner.send(&session, "build it").unwrap();
        wait_for("the report", idle).await;

        beating.abort();
        let _ = beating.await;
        let _ = first.await;
        assert!(until(|| !links.state(w.node_id).online).await);
        runner.send(&store.session(session.id).unwrap(), "the server restarted").unwrap();
        runner.send(&store.session(session.id).unwrap(), "and ship it").unwrap();
        wait_for("park", || runner.node_parked().contains(&session.id) && !runner.is_running(session.id)).await;

        let (mut client2, server2) = pair().await;
        tokio::spawn(serve(server2, store.clone(), links.clone()));
        greet(&mut client2, hello(w.node_id, &w.secret, "box", primary_version())).await.unwrap();
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client2).await }
        });
        wait_for("resume", || !runner.node_parked().contains(&session.id) && idle()).await;
        let sent: Value = serde_json::from_str(&asked.lock().unwrap().last().unwrap().to_string()).unwrap();
        let messages = sent["messages"].as_array().unwrap();
        let tail: Vec<(&str, &str)> = messages[messages.len() - 3..]
            .iter()
            .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
            .collect();
        let expected = [("assistant", "the report"), ("user", "the server restarted"), ("user", "and ship it")];
        assert_eq!(tail, expected, "{messages:?}");
        watcher.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_send_waiting_on_a_silent_node_does_not_block_the_session_list() {
        use crate::link::tests::pair;
        use crate::link::{greet, hello, primary_version, serve};
        let r = rig();
        let (token, _) = r.store.new_node_link("silent").unwrap();
        let (mut client, server) = pair().await;
        tokio::spawn(serve(server, r.store.clone(), r.runner.links.clone()));
        let w = greet(&mut client, hello(0, &token, "silent", primary_version())).await.unwrap();
        let path = r._dir.path().join("silent-tree");
        std::fs::create_dir_all(&path).unwrap();
        let tree = r
            .store
            .add_node_worktree(r.tree.project_id, &path.to_string_lossy(), Some("feat2"), Some("abcdef1234567890"), w.node_id)
            .unwrap();
        let session = r.store.add_session(tree.id, "slow", "w", None, None).unwrap();
        let sending = {
            let (runner, session) = (r.runner.clone(), session.clone());
            tokio::task::spawn_blocking(move || runner.send(&session, "go"))
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (runner, id) = (r.runner.clone(), session.id);
        let listing = tokio::task::spawn_blocking(move || runner.is_running(id));
        let answered = tokio::time::timeout(Duration::from_secs(5), listing).await;
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(30), sending).await;
        assert!(answered.is_ok(), "the live session table stayed locked while a send waited on a silent node");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_node_ends_its_sessions_and_the_issue_shows_the_last_head() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "w", None, Some(r.issue)).unwrap();
        running(&r, &session).await;
        let ended = r.runner.remove_node(r.node).await.unwrap();
        assert_eq!(ended, 1);
        wait_for("stop", || !r.runner.is_running(session.id)).await;
        assert_eq!(r.store.session(session.id).unwrap().status, SessionStatus::Stopped);
        let comments = r.store.comments(r.issue).unwrap();
        assert!(comments.iter().any(|c| c.body.contains("node removed") && c.body.contains("abcdef123456")), "{comments:?}");
        assert!(r.store.node(r.node).unwrap().revoked);
        assert!(r.store.worktree(r.tree.id).unwrap().missing);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_rewind_of_a_session_on_an_offline_node_is_refused_and_changes_nothing() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "w", None, None).unwrap();
        let first = r.store.add_message(session.id, &Entry::user("ask")).unwrap();
        r.store.add_message(session.id, &Entry::Assistant { text: "done".into() }).unwrap();
        let e = r.runner.rewind(session.id, first.id, None, &[]).unwrap_err();
        assert_eq!(e.0, "the node box is offline, the message was not delivered");
        let rows = r.store.messages(session.id, 0).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|m| m.rewound.is_none()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_to_a_session_on_an_offline_node_is_refused_and_not_stored() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "w", None, None).unwrap();
        let before = r.store.messages(session.id, 0).unwrap().len();
        let e = r.runner.check_session_dir(&session).unwrap_err();
        assert_eq!(e.0, "the node box is offline, the message was not delivered");
        assert_eq!(r.store.messages(session.id, 0).unwrap().len(), before);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_primary_session_whose_path_is_missing_keeps_the_old_error() {
        let r = rig();
        let tree = crate::projects::add_worktree(&r.store, r.tree.project_id, "gone-branch", None).unwrap();
        let gone = std::path::PathBuf::from(&tree.path);
        let session = r.store.add_session(tree.id, "slow", "w", None, None).unwrap();
        assert!(r.runner.check_session_dir(&session).is_ok());
        std::fs::remove_dir_all(&gone).unwrap();
        let e = r.runner.check_session_dir(&session).unwrap_err();
        assert!(e.0.ends_with("no longer exists"), "{}", e.0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_to_a_session_on_an_online_node_passes_the_check_though_its_path_is_not_here() {
        use crate::link::tests::{pair, test_worker, until};
        use crate::link::{greet, hello, primary_version, serve};
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let mut runner = Runner::new(store.clone(), vec![]);
        runner.links.every = Duration::from_secs(1);
        runner.links.sources = crate::link::Sources::default();
        let links = runner.links.clone();
        let (mut client, server) = pair().await;
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = test_worker(home.path(), &w.secret, w.node_id);
        tokio::spawn(async move { worker.beat(&mut client).await });
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let tree = store
            .add_node_worktree(project.id, "/only/on/the/node", Some("feat"), None, w.node_id)
            .unwrap();
        let session = store.add_session(tree.id, "slow", "w", None, None).unwrap();
        assert!(!std::path::Path::new(&session.cwd).exists());
        runner.check_session_dir(&session).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_session_on_a_worktree_with_a_running_one_is_refused() {
        let r = rig();
        let first = r.store.add_session(r.tree.id, "slow", "a", None, None).unwrap();
        running(&r, &first).await;
        let new = agentbench_core::NewSession {
            project_id: r.tree.project_id,
            agent: "slow".into(),
            place: Place::Existing { worktree_id: r.tree.id },
            ..Default::default()
        };
        let e = r.runner.start_session(new).unwrap_err();
        assert!(e.0.contains("already has a running session"), "{}", e.0);
        r.runner.interrupt_by(first.id, StopBy::User);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_parked_before_the_first_look_still_counts_as_started() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "a", None, None).unwrap();
        r.runner.send(&session, "go").unwrap();
        wait_for("the parked turn", || !r.runner.is_running(session.id)).await;
        started(&r, &session).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_on_an_offline_node_parks_and_the_worktree_stays_busy_once_it_is_not_running() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "a", None, None).unwrap();
        r.runner.send(&session, "go").unwrap();
        wait_for("park", || r.runner.node_parked().contains(&session.id) && !r.runner.is_running(session.id)).await;
        assert!(!r.runner.is_running(session.id));
        assert!(r.runner.is_busy(session.id));
        assert!(r.runner.refuse_busy_worktree(r.tree.id).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_takeover_of_a_session_on_a_lost_node_is_refused_and_never_placed_on_the_primary() {
        let r = rig();
        let session = r.store.add_session(r.tree.id, "slow", "a", None, None).unwrap();
        let takeover = crate::checkin::Takeover { level: agentbench_core::ModelLevel::Med, why: "test" };
        let err = crate::checkin::escalate(&r.runner, &session, "brief", &takeover).unwrap_err();
        assert!(err.0.contains("lost"), "{}", err.0);
        assert!(r.store.sessions().unwrap().iter().all(|s| s.id == session.id));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_takeover_of_a_session_on_an_online_node_runs_on_that_node_never_the_primary() {
        use crate::link::tests::{pair, test_worker, until};
        use crate::link::{greet, hello, primary_version, serve};
        let store = Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let agent: Box<dyn Agent> = Box::new(crate::agent::JsonCommand {
            name: "slow".into(),
            label: None,
            program: "sh".into(),
            args: vec!["-c".into(), "read p; sleep 600".into(), "sh".into()],
            resume_args: vec!["{session}".into()],
            model_args: vec![],
            prompt_on_stdin: true,
            session: Some("/session".into()),
            text: Some("/text".into()),
            error: Some("/error".into()),
            input_tokens: Some("/in".into()),
            output_tokens: None,
            plain: false,
        });
        let mut runner = Runner::new(store.clone(), vec![agent]);
        runner.links.every = Duration::from_secs(1);
        runner.links.sources = crate::link::Sources::default();
        let links = runner.links.clone();
        let (mut client, server) = pair().await;
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = test_worker(home.path(), &w.secret, w.node_id);
        tokio::spawn(async move { worker.beat(&mut client).await });
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let tree = store.add_node_worktree(project.id, "/only/on/the/node", Some("feat"), None, w.node_id).unwrap();
        let session = store.add_session(tree.id, "slow", "a", None, None).unwrap();
        let takeover = crate::checkin::Takeover { level: agentbench_core::ModelLevel::Med, why: "test" };
        let taken = crate::checkin::escalate(&runner, &session, "brief", &takeover).unwrap();
        assert_eq!(taken.worktree_id, tree.id);
        assert_eq!(store.worktree(taken.worktree_id).unwrap().node, w.node_id);
        assert_ne!(store.worktree(taken.worktree_id).unwrap().node, 0);
    }

    #[derive(Clone, Default)]
    struct Script {
        steerable: bool,
        go: Arc<tokio::sync::Notify>,
        got: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        dest: Arc<std::sync::OnceLock<(Arc<agent_native::remote::RemoteHost>, std::path::PathBuf)>>,
    }

    impl Script {
        fn saw(&self, what: &str) {
            let (host, dest) = self.dest.get().unwrap();
            let head = crate::node_git::run_text(host, dest, &["rev-parse", "main"]).unwrap().trim().to_string();
            self.got.lock().unwrap().push((what.to_string(), head));
        }
    }

    #[async_trait]
    impl Agent for Script {
        fn name(&self) -> &str {
            "script"
        }
        fn label(&self) -> &str {
            "Script"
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
            self.steerable
        }
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            self.saw(turn.prompt);
            if turn.prompt == "ask" || turn.prompt == "secret" {
                let question = agentbench_core::Question { text: "next?".into(), secret: turn.prompt == "secret", ..Default::default() };
                let answer = io.ask(question).await?;
                self.saw(&answer);
            } else if turn.prompt == "wait" {
                self.go.notified().await;
                if let Some(steer) = io.steer() {
                    self.saw(&steer.text);
                }
            }
            Ok(())
        }
    }

    async fn primary_moves_while(steerable: bool, first: &str, then: impl FnOnce(&Runner, &Session)) -> (Vec<(String, String)>, String, Vec<agentbench_core::Message>) {
        use crate::link::tests::{pair, test_worker, until};
        use crate::link::{greet, hello, primary_version, serve};
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let script = Script { steerable, ..Default::default() };
        let mut runner = Runner::new(store.clone(), vec![Box::new(script.clone())]);
        runner.links.every = Duration::from_secs(1);
        runner.links.sources = crate::link::Sources::default();
        let (token, _) = store.new_node_link("box").unwrap();
        let (mut client, server) = pair().await;
        tokio::spawn(serve(server, store.clone(), runner.links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = test_worker(home.path(), &w.secret, w.node_id);
        tokio::spawn(async move { worker.beat(&mut client).await });
        assert!(until(|| runner.links.state(w.node_id).online).await);
        let node_home = tempfile::tempdir().unwrap();
        let (mine, theirs) = agent_native::remote::loopback();
        tokio::spawn(agent_native::remote::Node::at_home(node_home.path().to_path_buf()).serve(theirs));
        let host = Arc::new(agent_native::remote::RemoteHost::new("box", mine));
        let tree = crate::node_git::add_worktree(&store, &host, w.node_id, &project, "feat", None).unwrap();
        let dest = crate::node_git::clone_dir(&host, &project).unwrap();
        script.dest.set((host, dest)).ok().unwrap();
        let session = store.add_session(tree.id, "script", "w", None, None).unwrap();
        runner.send(&session, first).unwrap();
        wait_for("the first run", || !script.got.lock().unwrap().is_empty()).await;
        let commit = std::process::Command::new("git")
            .arg("-C")
            .arg(&main)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(["commit", "-q", "--allow-empty", "-m", "later"])
            .status()
            .unwrap();
        assert!(commit.success());
        let tip = crate::git::branch_tip(&main, &project.default_branch.clone().unwrap_or_else(|| "main".into())).unwrap();
        then(&runner, &session);
        script.go.notify_one();
        wait_for("the delivery", || script.got.lock().unwrap().len() == 2 && !runner.is_busy(session.id)).await;
        let got = script.got.lock().unwrap().clone();
        (got, tip, store.messages(session.id, 0).unwrap())
    }

    fn assert_refreshed_and_told(got: &[(String, String)], tip: &str, log: &[agentbench_core::Message]) {
        assert_ne!(got[0].1, tip);
        assert_eq!(got[1].1, tip, "the node's main is stale when the message arrives");
        let told = log.iter().filter(|m| matches!(&m.entry, Entry::Notice { text } if text.contains("git merge main"))).count();
        assert_eq!(told, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_steered_into_a_node_turn_finds_the_primarys_main() {
        let (got, tip, log) = primary_moves_while(true, "wait", |runner, s| runner.send(s, "merge main").unwrap()).await;
        assert_refreshed_and_told(&got, &tip, &log);
        assert!(got[1].0.starts_with("merge main") && got[1].0.contains("git merge main"), "{}", got[1].0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_queued_behind_a_node_turn_finds_the_primarys_main() {
        let (got, tip, log) = primary_moves_while(false, "wait", |runner, s| runner.send(s, "merge main").unwrap()).await;
        assert_refreshed_and_told(&got, &tip, &log);
    }

    fn answer_merge_main(runner: &Runner, s: &Session) {
        let find = || {
            runner.store().messages(s.id, 0).unwrap().into_iter().find_map(|m| match m.entry {
                Entry::Question { id, .. } => Some(id),
                _ => None,
            })
        };
        let began = std::time::Instant::now();
        while find().is_none() {
            assert!(began.elapsed() < agent_core::testing::LOADED_CEILING, "never asked");
            std::thread::sleep(Duration::from_millis(10));
        }
        runner.answer(s.id, &find().unwrap(), vec!["merge main".into()]).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_secret_answered_on_a_node_is_passed_on_untouched() {
        let (got, tip, log) = primary_moves_while(true, "secret", answer_merge_main).await;
        assert_refreshed_and_told(&got, &tip, &log);
        assert_eq!(got[1].0, "merge main");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_to_a_node_question_finds_the_primarys_main() {
        let (got, tip, log) = primary_moves_while(true, "ask", answer_merge_main).await;
        assert_refreshed_and_told(&got, &tip, &log);
        assert!(got[1].0.starts_with("merge main") && got[1].0.contains("git merge main"), "{}", got[1].0);
    }
}
