use super::*;

#[cfg(unix)]
fn pid_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    let found = unsafe { libc::kill(pid, 0) };
    found == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn pid_exists(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        CloseHandle(handle);
        true
    }
}

pub(super) fn holder_alive(holder: &str) -> bool {
    let Some(pid) = holder.split(':').next().and_then(|p| p.parse::<u32>().ok()) else { return false };
    pid != std::process::id() && pid_exists(pid)
}

impl Runner {
    pub(super) fn begin_turn(&self, session: SessionId) -> Result<i64, StoreError> {
        match self.store.take_turn_lease(session, &self.instance, holder_alive) {
            Ok(epoch) => Ok(epoch),
            Err(e) => {
                tracing::warn!("refused a second turn for {session}: {}", e.0);
                let _ = self.store.add_message(session, &Entry::Warning { text: format!("a second turn was refused: {}", e.0) });
                let _ = self.store.log_autopilot(None, None, &format!("refused a second turn for session {session}: {}", e.0));
                self.changed.notify_waiters();
                Err(e)
            }
        }
    }

    pub(super) fn end_turn(&self, session: SessionId, epoch: i64) {
        let _ = self.store.release_turn_lease(session, epoch);
    }

    fn resumed(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, bool>> {
        self.resumed.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn claim_resume(&self, ids: Vec<SessionId>) -> Vec<SessionId> {
        let mut seen = self.resumed();
        ids.into_iter()
            .filter(|id| {
                let fresh = !seen.contains_key(id);
                if fresh {
                    seen.insert(*id, true);
                } else {
                    tracing::warn!("session {id} was already resumed by this server, not resuming it again");
                }
                fresh
            })
            .collect()
    }

    pub(super) fn resume_done(&self, id: SessionId) {
        if let Some(pending) = self.resumed().get_mut(&id) {
            *pending = false;
        }
    }

    pub(super) fn resume_pending(&self, id: SessionId) -> bool {
        self.resumed().get(&id).copied().unwrap_or(false)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use agentbench_core::SessionStatus;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Seen {
        active: AtomicUsize,
        most: AtomicUsize,
        runs: Mutex<Vec<String>>,
        steers: Mutex<Vec<String>>,
    }

    struct Counting {
        seen: Arc<Seen>,
        ms: u64,
    }

    #[async_trait]
    impl Agent for Counting {
        fn name(&self) -> &str {
            "count"
        }
        fn label(&self) -> &str {
            "count"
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
        async fn run(&self, turn: &Turn<'_>, io: &dyn Io) -> Result<(), String> {
            let now = self.seen.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.seen.most.fetch_max(now, Ordering::SeqCst);
            self.seen.runs.lock().unwrap().push(turn.prompt.to_string());
            let end = Instant::now() + Duration::from_millis(self.ms);
            while Instant::now() < end {
                if let Some(s) = io.steer() {
                    self.seen.steers.lock().unwrap().push(s.text);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            io.emit(Event::Text { delta: "ok".into() });
            self.seen.active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct Rig {
        runner: Runner,
        store: Store,
        session: Session,
        seen: Arc<Seen>,
        _dir: tempfile::TempDir,
    }

    fn rig(ms: u64) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::memory().unwrap();
        let (_, main) = crate::store::testing::project(&store, dir.path().to_str().unwrap());
        let session = store.add_session(main.id, "count", "t", None, None).unwrap();
        let seen = Arc::new(Seen::default());
        let runner = Runner::new(store.clone(), vec![Box::new(Counting { seen: seen.clone(), ms })]);
        Rig { runner, store, session, seen, _dir: dir }
    }

    async fn finished(r: &Rig) {
        for _ in agent_core::testing::polls() {
            if !r.runner.is_running(r.session.id) {
                tokio::time::sleep(Duration::from_millis(40)).await;
                if !r.runner.is_running(r.session.id) {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the session never finished");
    }

    async fn started(r: &Rig) {
        for _ in agent_core::testing::polls() {
            if r.runner.is_running(r.session.id) && !r.seen.runs.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the session never started");
    }

    fn cut_by_restart(r: &Rig) -> Vec<SessionId> {
        r.store.set_status(r.session.id, SessionStatus::Running).unwrap();
        r.store.reset_running().unwrap()
    }

    #[tokio::test]
    async fn resuming_twice_runs_one_turn_and_steers_nothing_into_it() {
        let r = rig(300);
        let stale = cut_by_restart(&r);
        r.runner.resume(&stale);
        r.runner.resume(&stale);
        finished(&r).await;
        assert_eq!(r.seen.runs.lock().unwrap().len(), 1, "{:?}", r.seen.runs.lock().unwrap());
        assert!(r.seen.steers.lock().unwrap().is_empty(), "{:?}", r.seen.steers.lock().unwrap());
        assert_eq!(r.seen.most.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn resuming_while_the_old_turn_is_still_running_adds_no_second_copy() {
        let r = rig(400);
        r.runner.send(&r.session, "build").unwrap();
        started(&r).await;
        r.runner.resume(&[r.session.id]);
        finished(&r).await;
        assert_eq!(r.seen.runs.lock().unwrap().len(), 1, "{:?}", r.seen.runs.lock().unwrap());
        assert!(r.seen.steers.lock().unwrap().is_empty(), "no restart note for a turn that never stopped: {:?}", r.seen.steers.lock().unwrap());
        assert_eq!(r.seen.most.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_second_start_is_refused_while_another_server_holds_the_turn_lease() {
        let r = rig(100);
        let epoch = r.store.take_turn_lease(r.session.id, "1:elsewhere", |_| false).unwrap();
        let refused = r.runner.send(&r.session, "build").unwrap_err();
        assert!(refused.0.contains("turn lease"), "{}", refused.0);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(r.seen.runs.lock().unwrap().is_empty());
        assert!(!r.runner.is_running(r.session.id));
        assert_eq!(r.store.turn_lease(r.session.id).unwrap(), Some((epoch, "1:elsewhere".to_string())));
        let warned = r.store.messages(r.session.id, 0).unwrap().into_iter().any(|m| matches!(m.entry, Entry::Warning { text } if text.contains("second turn was refused")));
        assert!(warned, "the refusal is logged on the session");
        assert!(r.store.autopilot_log(10).unwrap().iter().any(|a| a.text.contains("refused a second turn")));
    }

    #[tokio::test]
    async fn a_lease_left_by_a_dead_server_is_taken_over_with_a_new_epoch() {
        let r = rig(50);
        r.store.take_turn_lease(r.session.id, "2147483000:gone", |_| false).unwrap();
        r.runner.send(&r.session, "build").unwrap();
        finished(&r).await;
        assert_eq!(r.seen.runs.lock().unwrap().len(), 1);
        assert!(r.store.turn_lease(r.session.id).unwrap().is_none(), "released when the turn ends");
    }

    #[tokio::test]
    async fn a_nudge_during_a_pending_resume_waits_instead_of_starting_a_turn() {
        let r = rig(250);
        let stale = cut_by_restart(&r);
        r.runner.claim_resume(stale.clone());
        r.runner.tell(&r.session, "Autopilot: no output for 10 minutes.", Origin::new("autopilot", Some(r.session.id))).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(r.seen.runs.lock().unwrap().is_empty(), "the nudge started a turn of its own");
        assert!(!r.runner.is_running(r.session.id));
        assert_eq!(r.store.deferred_count(r.session.id).unwrap(), 1);
        let again = rig_resume(&r, &stale);
        again.await;
        finished(&r).await;
        let runs = r.seen.runs.lock().unwrap().clone();
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(runs[0].contains("The server restarted"), "{runs:?}");
        assert!(runs[1].contains("no output for 10 minutes"), "{runs:?}");
        assert_eq!(r.seen.most.load(Ordering::SeqCst), 1);
        assert_eq!(r.store.deferred_count(r.session.id).unwrap(), 0);
    }

    async fn rig_resume(r: &Rig, stale: &[SessionId]) {
        r.runner.resumed().clear();
        r.runner.resume(stale);
    }
}
