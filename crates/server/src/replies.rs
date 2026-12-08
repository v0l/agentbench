use crate::store::Store;
use agentbench_core::{Entry, Id, Reply, ReplyStatus, SHOWN_PER_ROW, SessionId};

pub const CUTOFF_SETTING: &str = "reply_cutoff";
pub const MIGRATED_SETTING: &str = "reply_migrated";

fn nudged_key(session: SessionId) -> String {
    format!("reply_nudged_{session}")
}

pub fn cutoff(store: &Store) -> Option<Id> {
    store.setting(CUTOFF_SETTING).ok().flatten().and_then(|v| v.parse().ok())
}

pub fn open_for(store: &Store, session: SessionId) -> Vec<Id> {
    let Some(cut) = cutoff(store) else { return Vec::new() };
    let shown = agentbench_core::shown(&store.messages(session, cut).unwrap_or_default());
    agentbench_core::reply::open_messages(&shown)
        .into_iter()
        .filter(|id| id.div_euclid(SHOWN_PER_ROW) > cut)
        .collect()
}

pub fn open_list(store: &Store, session: SessionId) -> Vec<agentbench_core::OpenMessage> {
    let ids = open_for(store, session);
    let from = cutoff(store).unwrap_or(0);
    let shown = agentbench_core::shown(&store.messages(session, from).unwrap_or_default());
    shown
        .iter()
        .filter(|m| ids.contains(&m.id))
        .map(|m| agentbench_core::OpenMessage {
            id: m.id,
            text: m.entry.text().to_string(),
            at: m.created_at,
            later: agentbench_core::reply::latest_status(&shown, m.id).is_some(),
        })
        .collect()
}

pub fn supervisor_sessions(store: &Store) -> Vec<SessionId> {
    let Some(project) = store.supervisor_project().ok().flatten() else { return Vec::new() };
    store
        .sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.project_id == project.id)
        .map(|s| s.id)
        .collect()
}

pub fn open_count(store: &Store) -> usize {
    supervisor_sessions(store).into_iter().map(|s| open_for(store, s).len()).sum()
}

pub fn nudge(store: &Store, session: SessionId) -> Option<String> {
    let open = open_for(store, session);
    let key = nudged_key(session);
    if open.is_empty() {
        let _ = store.set_setting(&key, "");
        return None;
    }
    let ids = open.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    if store.setting(&key).ok().flatten().as_deref() == Some(ids.as_str()) {
        return None;
    }
    let _ = store.set_setting(&key, &ids);
    Some(format!(
        "You have {} open messages: reply_to each with answered, logged or declined. Open message ids: {ids}.",
        open.len()
    ))
}

pub fn migrate(store: &Store) -> usize {
    if store.setting(MIGRATED_SETTING).ok().flatten().is_some() {
        return 0;
    }
    let newest = store.newest_message_id().unwrap_or(0);
    let _ = store.set_setting(CUTOFF_SETTING, &newest.to_string());
    let sessions = supervisor_sessions(store);
    let mut made = 0;
    for item in store.answered_user_log().unwrap_or_default() {
        let wanted = item.question.trim();
        if wanted.is_empty() {
            continue;
        }
        let mut best: Option<(i64, Id)> = None;
        for s in &sessions {
            let shown = agentbench_core::shown(&store.messages(*s, 0).unwrap_or_default());
            for m in shown {
                if let Entry::User { text, .. } = &m.entry
                    && m.reply.is_none()
                    && text.trim().starts_with(wanted)
                {
                    let gap = (m.created_at - item.arrived_at).abs();
                    if best.is_none_or(|(g, _)| gap < g) {
                        best = Some((gap, m.id));
                    }
                }
            }
        }
        if let Some((_, id)) = best {
            let reply =
                Reply { to: id, status: ReplyStatus::Answered, issue: item.issue_id, due: None };
            if store.set_reply_if_none(id.div_euclid(SHOWN_PER_ROW), &reply).unwrap_or(false) {
                made += 1;
            }
        }
    }
    let _ = store.set_setting(MIGRATED_SETTING, "1");
    made
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewLogItem;

    struct World {
        store: Store,
        boss: SessionId,
        _dir: tempfile::TempDir,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::memory().unwrap();
        let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let tree = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(tree.id, "native", "boss", None, None).unwrap();
        World { store, boss: boss.id, _dir: dir }
    }

    fn reset(w: &World) {
        w.store.delete_setting(MIGRATED_SETTING).unwrap();
        w.store.delete_setting(CUTOFF_SETTING).unwrap();
    }

    fn log(w: &World, question: &str, close: bool) {
        let id = w
            .store
            .add_log(&NewLogItem {
                supervisor: Some(w.boss),
                kind: "user",
                asker: "user",
                question,
                needs_answer: true,
                ..Default::default()
            })
            .unwrap();
        if close {
            w.store.close_log(id, &crate::store::Closing::new("replied")).unwrap();
        }
    }

    #[test]
    fn the_migration_turns_answered_log_rows_into_replies_and_runs_once() {
        let w = world();
        let old = w.store.add_message(w.boss, &Entry::user("is the build green")).unwrap();
        let open = w.store.add_message(w.boss, &Entry::user("what about the app")).unwrap();
        log(&w, "is the build green", true);
        log(&w, "what about the app", false);
        reset(&w);
        assert_eq!(migrate(&w.store), 1);
        assert_eq!(migrate(&w.store), 0, "the second run changes nothing");
        reset(&w);
        assert_eq!(migrate(&w.store), 0, "even a forced rerun adds nothing");
        let rows = w.store.messages(w.boss, 0).unwrap();
        let first = rows.iter().find(|m| m.id == old.id).unwrap();
        assert_eq!(first.reply.as_ref().unwrap().status, ReplyStatus::Answered);
        assert!(rows.iter().find(|m| m.id == open.id).unwrap().reply.is_none());
        assert_eq!(w.store.answered_user_log().unwrap().len(), 1, "the old table is still there");
    }

    #[test]
    fn an_open_message_before_the_cutoff_is_not_open_and_one_after_it_is_found_with_its_later_reply()
     {
        let w = world();
        let before = w.store.add_message(w.boss, &Entry::user("asked before the cutoff?")).unwrap();
        w.store.set_setting(CUTOFF_SETTING, &before.id.to_string()).unwrap();
        let after = w.store.add_message(w.boss, &Entry::user("asked after the cutoff?")).unwrap();
        let open: Vec<Id> = open_list(&w.store, w.boss).into_iter().map(|m| m.id).collect();
        assert_eq!(
            open,
            vec![after.id * SHOWN_PER_ROW],
            "only the message after the cutoff is listed"
        );
        let reply = Reply {
            to: after.id * SHOWN_PER_ROW,
            status: ReplyStatus::Answered,
            issue: None,
            due: None,
        };
        w.store.add_reply(w.boss, &Entry::Assistant { text: "yes".into() }, &reply).unwrap();
        assert!(open_list(&w.store, w.boss).is_empty());
    }

    #[test]
    fn a_session_with_no_reply_lists_its_open_message_the_same_as_a_full_scan() {
        let w = world();
        w.store.set_setting(CUTOFF_SETTING, "0").unwrap();
        let a = w.store.add_message(w.boss, &Entry::user("first?")).unwrap();
        let b = w.store.add_message(w.boss, &Entry::user("second?")).unwrap();
        let listed: Vec<Id> = open_list(&w.store, w.boss).into_iter().map(|m| m.id).collect();
        let full = agentbench_core::shown(&w.store.messages(w.boss, 0).unwrap());
        let expected: Vec<Id> = agentbench_core::reply::open_messages(&full);
        assert_eq!(listed, expected);
        assert_eq!(listed, vec![a.id * SHOWN_PER_ROW, b.id * SHOWN_PER_ROW]);
    }

    #[test]
    fn the_nudge_ignores_messages_from_before_the_cutoff_and_fires_once() {
        let w = world();
        for n in 0..5 {
            w.store.add_message(w.boss, &Entry::user(format!("old question {n}?"))).unwrap();
        }
        reset(&w);
        migrate(&w.store);
        assert!(open_for(&w.store, w.boss).is_empty(), "existing messages are not open");
        assert_eq!(open_count(&w.store), 0);
        assert!(nudge(&w.store, w.boss).is_none());
        let fresh = w.store.add_message(w.boss, &Entry::user("is it shipped?")).unwrap();
        assert_eq!(open_count(&w.store), 1);
        let text = nudge(&w.store, w.boss).unwrap();
        assert!(text.starts_with("You have 1 open messages"), "{text}");
        assert!(nudge(&w.store, w.boss).is_none(), "once for the same open set");
        let reply = Reply {
            to: fresh.id * SHOWN_PER_ROW,
            status: ReplyStatus::Answered,
            issue: None,
            due: None,
        };
        w.store.add_reply(w.boss, &Entry::Assistant { text: "yes".into() }, &reply).unwrap();
        assert_eq!(open_count(&w.store), 0);
        assert!(nudge(&w.store, w.boss).is_none());
    }
}
