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

const SAID_CHUNK: usize = 64;

fn has_plain_assistant_text(row: &agentbench_core::Message) -> bool {
    agentbench_core::shown(std::slice::from_ref(row))
        .iter()
        .any(|m| m.reply.is_none() && matches!(&m.entry, Entry::Assistant { text } if !text.trim().is_empty()))
}

fn last_said_row(store: &Store, session: SessionId, cut: Id) -> Id {
    let mut before = None;
    loop {
        let page = store.messages_page(session, cut, before, SAID_CHUNK).unwrap_or_default();
        let Some(first) = page.first() else { return cut };
        if let Some(row) = page.iter().rev().find(|m| has_plain_assistant_text(m)) {
            return row.id;
        }
        before = Some(first.id);
    }
}

fn open_slice(store: &Store, session: SessionId, cut: Id) -> Vec<agentbench_core::Message> {
    let tail_from = last_said_row(store, session, cut).saturating_sub(1).max(cut);
    let mut rows = store.messages(session, tail_from).unwrap_or_default();
    let mut known: std::collections::HashSet<Id> = rows.iter().map(|m| m.id).collect();
    let replied = store.replied_messages(session, cut).unwrap_or_default();
    let mut targets = std::collections::BTreeSet::new();
    for m in &replied {
        if let Some(r) = &m.reply {
            targets.insert(r.to.div_euclid(SHOWN_PER_ROW));
        }
    }
    for m in replied {
        if known.insert(m.id) {
            rows.push(m);
        }
    }
    let targets: Vec<Id> = targets.into_iter().filter(|id| *id > cut && !known.contains(id)).collect();
    rows.extend(store.message_rows(session, &targets).unwrap_or_default());
    rows.sort_by_key(|m| m.id);
    rows
}

pub fn open_for(store: &Store, session: SessionId) -> Vec<Id> {
    open_list(store, session).into_iter().map(|m| m.id).collect()
}

pub fn open_list(store: &Store, session: SessionId) -> Vec<agentbench_core::OpenMessage> {
    let Some(cut) = cutoff(store) else { return Vec::new() };
    let cut = cut.max(store.cleared_at(session).unwrap_or_default());
    let shown = agentbench_core::shown(&open_slice(store, session, cut));
    let ids: std::collections::HashSet<Id> = agentbench_core::reply::open_messages(&shown)
        .into_iter()
        .filter(|id| id.div_euclid(SHOWN_PER_ROW) > cut)
        .collect();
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

    fn generated(w: &World, rows: usize) {
        let mut seed = 7u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let mut users: Vec<Id> = Vec::new();
        for n in 0..rows {
            match next() % 12 {
                0 | 1 => {
                    let m = w.store.add_message(w.boss, &Entry::user(format!("question {n}?"))).unwrap();
                    users.push(m.id);
                }
                2 => {
                    w.store.add_message(w.boss, &Entry::user("thanks")).unwrap();
                }
                3 => {
                    w.store.add_message(w.boss, &Entry::Assistant { text: format!("said {n}") }).unwrap();
                }
                4 if !users.is_empty() => {
                    let to = users[next() % users.len()] * SHOWN_PER_ROW;
                    let status = [ReplyStatus::Answered, ReplyStatus::Later, ReplyStatus::Logged][next() % 3];
                    let reply = Reply { to, status, issue: None, due: None };
                    w.store.add_reply(w.boss, &Entry::Assistant { text: "r".into() }, &reply).unwrap();
                }
                5 => {
                    w.store.add_message(w.boss, &Entry::Notice { text: format!("notice {n}") }).unwrap();
                }
                6 if n % 97 == 0 && !users.is_empty() => {
                    let at = users[next() % users.len()];
                    w.store.rewind_from(w.boss, at).unwrap();
                    users.retain(|u| *u < at);
                }
                _ => {
                    w.store.add_message(w.boss, &Entry::Thinking { text: format!("t{n}") }).unwrap();
                }
            }
        }
    }

    fn full_scan(w: &World, cut: Id) -> Vec<Id> {
        let shown = agentbench_core::shown(&w.store.messages(w.boss, cut).unwrap());
        agentbench_core::reply::open_messages(&shown)
            .into_iter()
            .filter(|id| id.div_euclid(SHOWN_PER_ROW) > cut)
            .collect()
    }

    #[test]
    fn the_bounded_open_set_equals_the_full_scan_over_a_generated_store() {
        let w = world();
        generated(&w, 4000);
        for cut in [0, 500, 2000, 3900] {
            w.store.set_setting(CUTOFF_SETTING, &cut.to_string()).unwrap();
            let got = open_for(&w.store, w.boss);
            let want = full_scan(&w, cut);
            assert_eq!(got, want, "cutoff {cut}");
            assert_eq!(open_list(&w.store, w.boss).len(), want.len());
        }
    }

    #[test]
    fn one_open_list_call_loads_a_bounded_number_of_rows_from_a_forty_thousand_row_session() {
        let w = world();
        w.store.set_setting(CUTOFF_SETTING, "0").unwrap();
        generated(&w, 40_000);
        let before = crate::store::rows_loaded_on_this_thread();
        let _ = open_list(&w.store, w.boss);
        let loaded = crate::store::rows_loaded_on_this_thread() - before;
        assert!(loaded < 40_000 / 2, "loaded {loaded} rows of 40000, one old load was all of them");
    }

    #[test]
    fn every_change_kind_the_server_writes_has_a_declared_client_reaction() {
        let api_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
        let api_sources: Vec<String> = std::fs::read_dir(api_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        let mut sources: Vec<&str> = vec![include_str!("store.rs"), include_str!("git.rs")];
        sources.extend(api_sources.iter().map(String::as_str));
        let mut written = std::collections::BTreeSet::new();
        for source in sources {
            for call in source.split("Store::changed(").skip(1) {
                let args: String = call.chars().take(80).collect();
                let mut parts = args.splitn(3, ',');
                parts.next();
                if let Some(kind) = parts.next().map(str::trim).and_then(|k| k.strip_prefix('"')?.split('"').next()) {
                    written.insert(kind.to_string());
                }
            }
        }
        assert!(written.len() >= 8, "found only {written:?}");
        for kind in &written {
            assert!(
                agentbench_core::CHANGE_KINDS.iter().any(|(k, _)| k == kind),
                "change kind {kind} has no declared client reaction in agentbench_core::CHANGE_KINDS"
            );
        }
    }

    #[test]
    #[ignore]
    fn measure_open_list_on_a_store_copy() {
        let path = std::env::var("STORE_COPY").unwrap();
        let store = Store::open(std::path::Path::new(&path)).unwrap();
        for id in std::env::var("SESSIONS").unwrap().split(',') {
            let session: SessionId = id.parse().unwrap();
            for _ in 0..2 {
                let before = crate::store::rows_loaded_on_this_thread();
                let started = std::time::Instant::now();
                let n = open_list(&store, session).len();
                println!("MEASURED {id} open {n} rows_loaded {} ms {:.1}", crate::store::rows_loaded_on_this_thread() - before, started.elapsed().as_secs_f64() * 1000.0);
            }
        }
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
