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
            self.node_parked().retain(|s| *s != id);
            let Ok(session) = self.store.session(id) else { continue };
            if let Some(host) = self.node_of_session(id).and_then(|n| self.links.host(n)) {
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

    pub fn refuse_busy_worktree(&self, worktree_id: Id) -> Result<(), StoreError> {
        let busy = self.store.sessions()?.into_iter().any(|s| s.worktree_id == worktree_id && self.is_running(s.id));
        if busy {
            return Err(StoreError("that worktree already has a running session".into()));
        }
        Ok(())
    }
}
