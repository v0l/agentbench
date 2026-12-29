use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};

use agentbench_core::{Automation, Session, SessionId};

use crate::runner::{Origin, Runner};
use crate::store::Store;
use crate::tools::{Merged, StoreApi};

const SETTING: &str = "pending_merges";

static LIST: Mutex<()> = Mutex::new(());
static BUSY: Mutex<Option<HashSet<SessionId>>> = Mutex::new(None);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Pending {
    pub session: SessionId,
    pub by: SessionId,
    pub branch: String,
    pub at_ship: bool,
    #[serde(default)]
    pub report: Option<String>,
}

pub(crate) struct Claim(SessionId);

fn busy() -> MutexGuard<'static, Option<HashSet<SessionId>>> {
    BUSY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn claim(session: SessionId) -> Option<Claim> {
    busy().get_or_insert_default().insert(session).then_some(Claim(session))
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(set) = busy().as_mut() {
            set.remove(&self.0);
        }
    }
}

fn all(store: &Store) -> Vec<Pending> {
    store.setting(SETTING).ok().flatten().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

fn change(store: &Store, edit: impl FnOnce(&mut Vec<Pending>)) -> Result<(), String> {
    let _held = LIST.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = all(store);
    edit(&mut list);
    let text = serde_json::to_string(&list).map_err(|e| e.to_string())?;
    store.set_setting(SETTING, &text).map_err(|e| e.0)
}

pub(crate) fn waiting(store: &Store, session: SessionId) -> bool {
    all(store).iter().any(|p| p.session == session)
}

pub(crate) fn add(store: &Store, pending: Pending) -> Result<(), String> {
    change(store, |list| {
        list.retain(|p| p.session != pending.session);
        list.push(pending);
    })
}

pub(crate) fn remove(store: &Store, session: SessionId) {
    if waiting(store, session)
        && let Err(e) = change(store, |list| list.retain(|p| p.session != session))
    {
        tracing::error!("the pending merge of {session} could not be cleared: {e}");
    }
}

fn red_key(session: SessionId) -> String {
    format!("merge_red/{session}")
}

pub(crate) fn holds(store: &Store, session: &Session) -> bool {
    waiting(store, session.id)
        || store
            .setting(&red_key(session.id))
            .ok()
            .flatten()
            .is_some_and(|head| crate::autopilot::head_of(store, session).as_deref() == Some(head.as_str()))
}

pub(crate) fn drive(runner: &Runner) {
    let store = runner.store();
    for queued in all(store) {
        let Some(_claim) = claim(queued.session) else { continue };
        let Some(mut pending) = all(store).into_iter().find(|p| p.session == queued.session) else { continue };
        let text = match pending.report.clone() {
            Some(text) => text,
            None => {
                let began = std::time::Instant::now();
                let text = match finish(runner, &pending) {
                    Ok(None) => continue,
                    Ok(Some(done)) => format!("merge_branch of {} finished: {done}", pending.branch),
                    Err(why) => {
                        crate::merging::abandon(store, pending.session, &why);
                        format!("merge_branch of {} did not merge: {why}", pending.branch)
                    }
                };
                tracing::info!("{text} (last step {:?})", began.elapsed());
                pending.report = Some(text.clone());
                if let Err(e) = add(store, pending.clone()) {
                    tracing::error!("the merge result of {} could not be saved: {e}", pending.branch);
                }
                text
            }
        };
        match store.session(pending.by) {
            Ok(by) => {
                if let Err(e) = runner.tell(&by, &text, Origin::new("merge", None).urgent(true)) {
                    tracing::error!("could not tell {} about the merge of {}, retrying: {}", pending.by, pending.branch, e.0);
                    continue;
                }
            }
            Err(e) => tracing::warn!("nobody to tell about the merge of {}: {}", pending.branch, e.0),
        }
        remove(store, pending.session);
    }
}

fn finish(runner: &Runner, pending: &Pending) -> Result<Option<String>, String> {
    let store = runner.store();
    let by = store.session(pending.by).map_err(|e| e.0)?;
    let other = store
        .session(pending.session)
        .map_err(|e| format!("session {} is gone, so check the default branch for its commits: {}", pending.session, e.0))?;
    if pending.at_ship && crate::autopilot::level(store, other.project_id) < Automation::Ship {
        return Err("the project was lowered below ship while the tests ran".into());
    }
    let api = StoreApi::notifying(store.clone(), runner.changed.clone(), runner.tools_handle());
    match api.merge_for(&by, &other)? {
        Merged::Running(_) => Ok(None),
        Merged::Done(out) => Ok(Some(out.to_string())),
        Merged::Red(why) => {
            let head = crate::autopilot::head_of(store, &other).unwrap_or_default();
            let kept = store.set_setting(&red_key(other.id), &head).and_then(|_| store.settle_verdicts(other.id));
            if let Err(e) = kept {
                tracing::error!("the red run of {} could not be noted: {}", other.id, e.0);
            }
            Err(why)
        }
    }
}
