use super::*;
use agentbench_core::Session;
use std::process::Command;

struct World {
    store: Store,
    boss: Session,
    worker: Session,
    main: std::path::PathBuf,
    project: i64,
    _dir: tempfile::TempDir,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("r");
    crate::git::testing::repo(&main);
    let store = Store::memory().unwrap();
    let p = crate::projects::add(&store, &main, None, false).unwrap();
    let tree = store.main_worktree(p.id).unwrap();
    let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
    let sup_tree = store.main_worktree(sup.id).unwrap();
    let boss = store.add_session(sup_tree.id, "boss", "boss", None, None).unwrap();
    let worker = store.add_session(tree.id, "worker", "worker", None, None).unwrap();
    store.set_parent(worker.id, Some(boss.id)).unwrap();
    World { store, boss, worker, main, project: p.id, _dir: dir }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

const LATER: i64 = 120_000;

fn delivered_with_head(store: &Store, supervisor: agentbench_core::SessionId, worker: Option<agentbench_core::SessionId>, head: Option<&str>, text: &str) {
    let log_id = super::log_arrival(store, supervisor, "judge", "judge", worker, text, true);
    let target = worker.map(|w| w.to_string());
    store.add_open_item(supervisor, "judge", target.as_deref(), head, text, log_id).unwrap();
}

fn watched(w: &World, text: &str) {
    delivered(&w.store, w.boss.id, "watch", Some(w.worker.id), text);
}

fn watches(w: &World) -> Vec<String> {
    w.store.open_items_targeting("watch", &w.worker.id.to_string()).unwrap().into_iter().map(|i| i.text).collect()
}

#[test]
fn a_failed_watch_item_closes_when_the_session_runs_again_and_stays_while_it_is_failed() {
    use agentbench_core::SessionStatus;
    let w = world();
    w.store.set_status(w.worker.id, SessionStatus::Failed).unwrap();
    watched(&w, "changed state to failed");
    sweep(&w.store, w.boss.id);
    worker_resumed(&w.store, w.boss.id);
    assert_eq!(watches(&w), ["changed state to failed"]);
    worker_resumed(&w.store, w.worker.id);
    assert!(watches(&w).is_empty(), "the resume closes it");
    watched(&w, "changed state to failed");
    w.store.set_status(w.worker.id, SessionStatus::Running).unwrap();
    assert_eq!(pending_block(&w.store, w.boss.id, crate::store::now() + LATER), "");
    assert!(watches(&w).is_empty(), "the sweep closes it");
}

#[test]
fn a_watch_item_of_a_session_waiting_on_a_question_stays() {
    let w = world();
    w.store.set_status(w.worker.id, agentbench_core::SessionStatus::Waiting).unwrap();
    watched(&w, "changed state to waiting on a question");
    sweep(&w.store, w.boss.id);
    assert_eq!(watches(&w).len(), 1);
}

#[test]
fn a_newer_state_change_replaces_the_older_watch_item() {
    let w = world();
    watched(&w, "changed state to failed");
    watched(&w, "changed state to idle");
    assert_eq!(watches(&w), ["changed state to idle"]);
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    assert!(watches(&w).is_empty());
}

#[test]
fn a_judged_or_deleted_session_leaves_no_watch_item() {
    let w = world();
    watched(&w, "changed state to failed");
    closed_by(&w.store, "judge_session", &serde_json::json!({"id": w.worker.id.to_string()}), w.boss.id, &Value::Null);
    assert!(watches(&w).is_empty(), "the judge tool closes it");
    watched(&w, "changed state to failed");
    w.store.add_verdict(w.worker.id, None, None, "concluded_fail", "red", None, "", w.boss.id).unwrap();
    sweep(&w.store, w.boss.id);
    assert!(watches(&w).is_empty(), "a verdict recorded elsewhere closes it");
    watched(&w, "changed state to failed again");
    w.store.delete_session(w.worker.id).unwrap();
    sweep(&w.store, w.boss.id);
    assert!(watches(&w).is_empty(), "a deleted session closes it");
}

#[test]
fn the_ledger_notices_classify_as_notices() {
    use agentbench_core::notice::{Item, classify};
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let now = crate::store::now();
    let block = pending_block(&w.store, w.boss.id, now + LATER);
    let nudge = match at_turn_end(&w.store, w.boss.id, now) {
        Hold::Nudge(text) => text,
        _ => panic!("expected a nudge"),
    };
    for (what, text) in [("pending", block), ("nudge", nudge)] {
        let items = classify(&text);
        assert!(!items.is_empty() && items.iter().all(|i| matches!(i, Item::Notice(_))), "{what}: {items:?}");
    }
}

#[test]
fn an_item_older_than_a_minute_shows_in_the_pending_block_oldest_first() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "where is the thing");
    delivered(&w.store, w.boss.id, "check_in", Some(w.worker.id), "check on it");
    let open = w.store.open_items(w.boss.id).unwrap();
    let newest = open.iter().map(|i| i.delivered_at).max().unwrap();
    let at = crate::store::now().max(newest);
    assert_eq!(pending_block(&w.store, w.boss.id, at), "", "fresh items are not listed");
    let block = pending_block(&w.store, w.boss.id, at + LATER);
    assert!(block.starts_with("<pending>") && block.ends_with("</pending>"), "{block}");
    assert!(block.find("where is the thing").unwrap() < block.find("check on it").unwrap(), "{block}");
    assert!(block.contains("waited 2 minutes"), "{block}");
}

#[test]
fn a_store_error_that_is_not_a_missing_session_does_not_drop_a_judge_request() {
    let w = world();
    w.store.db().execute_batch("ALTER TABLE sessions RENAME TO sessions_gone").unwrap();
    let err = w.store.session(w.worker.id).unwrap_err();
    assert!(!err.is_missing(), "{err}");
    assert!(!duplicate_judge(&w.store, w.worker.id));
    assert!(w.store.autopilot_log(10).unwrap().iter().any(|a| a.text.contains("could not read session")));
}

#[test]
fn a_deferred_judge_item_hides_until_the_waited_session_stops() {
    use agentbench_core::SessionStatus;
    let w = world();
    let tree = w.store.worktree(w.worker.worktree_id).unwrap();
    let review = w.store.add_session(tree.id, "worker", "review", None, None).unwrap();
    w.store.set_status(review.id, SessionStatus::Running).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let item = w.store.open_items(w.boss.id).unwrap().into_iter().find(|i| i.kind == "judge").unwrap();
    w.store.set_open_item_defer_until(item.id, Some(review.id)).unwrap();
    let now = crate::store::now();
    assert_eq!(pending_block(&w.store, w.boss.id, now + LATER), "", "deferred judge item is hidden");
    assert!(matches!(at_turn_end(&w.store, w.boss.id, now), Hold::Clear), "deferred judge item does not hold the turn");
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1, "deferral keeps the item");
    w.store.set_status(review.id, SessionStatus::Idle).unwrap();
    let block = pending_block(&w.store, w.boss.id, now + LATER);
    assert!(block.contains("judge for session"), "item returns when the waited session ends: {block}");
    assert!(matches!(at_turn_end(&w.store, w.boss.id, now), Hold::Nudge(_)), "returned item holds the turn again");
}

#[test]
fn a_newer_judge_request_supersedes_a_deferred_item() {
    use agentbench_core::SessionStatus;
    let w = world();
    let tree = w.store.worktree(w.worker.worktree_id).unwrap();
    let review = w.store.add_session(tree.id, "worker", "review", None, None).unwrap();
    w.store.set_status(review.id, SessionStatus::Running).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let item = w.store.open_items(w.boss.id).unwrap().into_iter().find(|i| i.kind == "judge").unwrap();
    w.store.set_open_item_defer_until(item.id, Some(review.id)).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge the new head");
    let open = w.store.open_items(w.boss.id).unwrap();
    assert_eq!(open.len(), 1, "the newer request replaces the deferred one");
    assert_eq!(open[0].defer_until, None, "a new head needs a new look, not the old deferral");
    assert_eq!(open[0].text, "judge the new head");
    let now = crate::store::now();
    assert!(pending_block(&w.store, w.boss.id, now + LATER).contains("judge the new head"), "the fresh item nags again");
}

#[test]
fn judge_session_closes_the_judge_item() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    closed_by(&w.store, "judge_session", &serde_json::json!({"id": w.worker.id.to_string()}), w.boss.id, &serde_json::Value::Null);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_worker_resuming_closes_its_judge_item_and_the_next_turn_end_opens_a_new_one() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    delivered(&w.store, w.boss.id, "check_in", Some(w.worker.id), "check on it");
    let judge_log = w.store.open_items(w.boss.id).unwrap()[0].log_id.unwrap();
    worker_resumed(&w.store, w.worker.id);
    let open = w.store.open_items(w.boss.id).unwrap();
    assert_eq!(open.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(), ["check_in"]);
    let log = w.store.log_item(judge_log).unwrap().unwrap();
    assert_eq!(log.action, "resumed");
    assert_eq!(log.outcome, "worker resumed, judge on next turn end");
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert!(!block.contains("judge for session"), "{block}");
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge again");
    let kinds: Vec<_> = w.store.open_items(w.boss.id).unwrap().into_iter().map(|i| i.kind).collect();
    assert_eq!(kinds, ["check_in", "judge"]);
}

#[test]
fn check_in_closes_the_judge_item_of_a_running_session() {
    let w = world();
    w.store.set_status(w.worker.id, agentbench_core::SessionStatus::Running).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    closed_by(&w.store, "check_in", &serde_json::json!({"id": w.worker.id.to_string(), "action": "continue"}), w.boss.id, &serde_json::Value::Null);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_judge_item_of_an_already_judged_head_never_reaches_the_pending_block() {
    let w = world();
    let s = w.store.session(w.worker.id).unwrap();
    let head = crate::autopilot::head_of(&w.store, &s).unwrap();
    w.store.add_verdict(s.id, None, Some(&head), "concluded_pass", "x", None, "", w.boss.id).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    w.store.set_status(w.worker.id, agentbench_core::SessionStatus::Running).unwrap();
    let at = crate::store::now() + LATER;
    let block = pending_block(&w.store, w.boss.id, at);
    assert!(!block.contains("judge for session"), "{block}");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    assert!(w.store.autopilot_log(10).unwrap().iter().any(|a| a.text.contains("dropped judge items")));
}

#[test]
fn a_judge_item_of_a_newer_head_survives_a_judged_head() {
    let w = world();
    let s = w.store.session(w.worker.id).unwrap();
    let head = crate::autopilot::head_of(&w.store, &s).unwrap();
    w.store.add_verdict(s.id, None, Some(&head), "concluded_pass", "x", None, "", w.boss.id).unwrap();
    let new_head = format!("{head}ff");
    delivered_with_head(&w.store, w.boss.id, Some(w.worker.id), Some(&new_head), "judge it");
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert!(block.contains("judge for session"), "{block}");
}

#[test]
fn check_in_continue_closes_an_already_judged_judge_item() {
    let w = world();
    let s = w.store.session(w.worker.id).unwrap();
    let head = crate::autopilot::head_of(&w.store, &s).unwrap();
    w.store.add_verdict(s.id, None, Some(&head), "concluded_pass", "x", None, "", w.boss.id).unwrap();
    w.store.set_status(w.worker.id, agentbench_core::SessionStatus::Running).unwrap();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    closed_by(
        &w.store,
        "check_in",
        &serde_json::json!({"id": w.worker.id.to_string(), "action": "continue"}),
        w.boss.id,
        &serde_json::Value::Null,
    );
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn the_turn_end_drops_a_judge_item_whose_head_was_judged_while_it_waited() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let s = w.store.session(w.worker.id).unwrap();
    let head = crate::autopilot::head_of(&w.store, &s).unwrap();
    w.store.add_verdict(s.id, None, Some(&head), "concluded_pass", "x", None, "", w.boss.id).unwrap();
    let now = crate::store::now();
    assert!(matches!(at_turn_end(&w.store, w.boss.id, now), Hold::Clear));
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_judge_item_is_kept_while_its_head_has_no_verdict() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let at = crate::store::now() + LATER;
    assert!(pending_block(&w.store, w.boss.id, at).contains("judge for session"));
}

#[test]
fn check_in_keeps_the_judge_item_of_an_idle_session() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    closed_by(&w.store, "check_in", &serde_json::json!({"id": w.worker.id.to_string(), "action": "continue"}), w.boss.id, &serde_json::Value::Null);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
}

#[test]
fn a_tool_for_another_session_leaves_the_item_open() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    closed_by(&w.store, "judge_session", &serde_json::json!({"id": "other"}), w.boss.id, &serde_json::Value::Null);
    closed_by(&w.store, "check_in", &serde_json::json!({"id": w.worker.id.to_string()}), w.boss.id, &serde_json::Value::Null);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
}

#[test]
fn a_merged_branch_closes_its_judge_item() {
    let w = world();
    let tree = crate::projects::add_worktree(&w.store, w.project, "feat", None).unwrap();
    let session = w.store.add_session(tree.id, "worker", "feat", None, None).unwrap();
    w.store.set_parent(session.id, Some(w.boss.id)).unwrap();
    std::fs::write(Path::new(&tree.path).join("a.txt"), "a").unwrap();
    git(Path::new(&tree.path), &["add", "."]);
    git(Path::new(&tree.path), &["commit", "-qm", "work"]);
    delivered(&w.store, w.boss.id, "judge", Some(session.id), "judge feat");
    sweep(&w.store, w.boss.id);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1, "unmerged stays open");
    git(&w.main, &["merge", "-q", "--no-edit", "feat"]);
    sweep(&w.store, w.boss.id);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_removed_session_closes_its_items() {
    let w = world();
    let tree = crate::projects::add_worktree(&w.store, w.project, "gone", None).unwrap();
    let session = w.store.add_session(tree.id, "worker", "gone", None, None).unwrap();
    delivered(&w.store, w.boss.id, "check_in", Some(session.id), "check");
    w.store.delete_session(session.id).unwrap();
    sweep(&w.store, w.boss.id);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_second_judge_item_for_one_worker_replaces_the_first() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "first");
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "second");
    let open = w.store.open_items(w.boss.id).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "second");
}

#[test]
fn a_user_message_closes_only_on_a_supervisor_reply() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "hello");
    closed_by(&w.store, "judge_session", &serde_json::json!({"id": w.worker.id.to_string()}), w.boss.id, &serde_json::Value::Null);
    close_replied(&w.store, w.boss.id);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
    std::thread::sleep(std::time::Duration::from_millis(5));
    w.store.add_message(w.boss.id, &Entry::Assistant { text: "done".into() }).unwrap();
    close_replied(&w.store, w.boss.id);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_wire_logged_reply_closes_the_user_ask() {
    use agentbench_core::{Said, Sent};
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "what about the sessions");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let tool_only = Sent {
        message: serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{"id": "1"}]}),
        said: Said::Plain,
        media: Vec::new(),
    };
    w.store.add_message(w.boss.id, &Entry::Wire { messages: vec![tool_only] }).unwrap();
    close_replied(&w.store, w.boss.id);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
    let reply = Sent { message: serde_json::json!({"role": "assistant", "content": "closed them"}), said: Said::Plain, media: Vec::new() };
    w.store.add_message(w.boss.id, &Entry::Wire { messages: vec![reply] }).unwrap();
    close_replied(&w.store, w.boss.id);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn file_issue_closes_an_open_user_item() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "please track this");
    closed_by(&w.store, "file_issue", &serde_json::json!({"title": "t"}), w.boss.id, &serde_json::Value::Null);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn file_issue_closes_only_the_oldest_user_item() {
    let w = world();
    for t in ["one", "two", "three"] {
        delivered(&w.store, w.boss.id, "user", None, t);
    }
    closed_by(&w.store, "file_issue", &serde_json::json!({"title": "t"}), w.boss.id, &serde_json::Value::Null);
    let open = w.store.open_items(w.boss.id).unwrap();
    assert_eq!(open.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["two", "three"]);
}

#[test]
fn start_session_closes_one_user_item() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "one");
    delivered(&w.store, w.boss.id, "user", None, "two");
    closed_by(&w.store, "start_session", &serde_json::json!({}), w.boss.id, &serde_json::Value::Null);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
}

#[test]
fn update_issue_and_comment_on_issue_close_nothing() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "one");
    delivered(&w.store, w.boss.id, "user", None, "two");
    closed_by(&w.store, "update_issue", &serde_json::json!({"id": 1}), w.boss.id, &serde_json::Value::Null);
    closed_by(&w.store, "comment_on_issue", &serde_json::json!({"id": 1}), w.boss.id, &serde_json::Value::Null);
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 2);
}

#[test]
fn a_wire_logged_user_message_after_the_verdict_needs_a_new_one() {
    let w = world();
    let s = w.store.session(w.worker.id).unwrap();
    let head = crate::autopilot::head_of(&w.store, &s);
    w.store.add_verdict(s.id, None, head.as_deref(), "concluded_pass", "x", None, "", w.boss.id).unwrap();
    assert!(crate::autopilot::already_judged(&w.store, &s));
    std::thread::sleep(std::time::Duration::from_millis(5));
    crate::test_support::wire_user(&w.store, s.id, "one more thing");
    assert!(!crate::autopilot::already_judged(&w.store, &s));
}

#[test]
fn the_turn_end_nudges_three_times_then_gives_up_with_the_list() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let now = crate::store::now();
    for _ in 0..MAX_NUDGES {
        match at_turn_end(&w.store, w.boss.id, now) {
            Hold::Nudge(text) => {
                assert!(text.contains("You still have 1 open items") && text.contains("judge it"), "{text}")
            }
            _ => panic!("expected a nudge"),
        }
    }
    match at_turn_end(&w.store, w.boss.id, now) {
        Hold::GiveUp(lines) => assert!(lines[0].contains("judge it")),
        _ => panic!("expected the give up"),
    }
    assert!(matches!(at_turn_end(&w.store, w.boss.id, now), Hold::Clear));
    let log = only_log(&w);
    assert_eq!((log.action.as_str(), log.outcome.as_str()), ("stale", "still open after 3 reminders"));
}

fn only_log(w: &World) -> agentbench_core::LogItem {
    let all = w.store.log_items(&Default::default()).unwrap().items;
    assert_eq!(all.len(), 1, "{all:?}");
    all.into_iter().next().unwrap()
}

fn closes_with(tool: &str, kind: &str, args: serde_json::Value, out: serde_json::Value) -> agentbench_core::LogItem {
    let w = world();
    delivered(&w.store, w.boss.id, kind, Some(w.worker.id), &format!("{kind} for the worker"));
    let open = only_log(&w);
    assert!(open.open() && open.needs_answer, "{open:?}");
    assert_eq!(open.asker, w.worker.id.to_string());
    assert_eq!(open.project_id, Some(w.project));
    let mut args = args;
    args["id"] = serde_json::json!(w.worker.id.to_string());
    closed_by(&w.store, tool, &args, w.boss.id, &out);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = only_log(&w);
    assert!(!log.open(), "{log:?}");
    assert_eq!(log.action, tool);
    log
}

#[test]
fn judge_session_records_the_verdict_and_the_followup() {
    let log = closes_with(
        "judge_session",
        "judge",
        serde_json::json!({"verdict": "needs_followup", "reason": "no tests ran", "followup": "run the suite"}),
        serde_json::Value::Null,
    );
    assert_eq!(log.detail, "needs_followup");
    assert_eq!(log.outcome, "no tests ran. Followup: run the suite");
}

#[test]
fn check_in_records_its_action_and_text() {
    let log = closes_with("check_in", "check_in", serde_json::json!({"action": "Message", "text": "commit now"}), serde_json::Value::Null);
    assert_eq!((log.detail.as_str(), log.outcome.as_str()), ("message", "commit now"));
}

#[test]
fn answer_session_records_the_answer_sent() {
    let log = closes_with("answer_session", "question", serde_json::json!({"answer": "use sqlite"}), serde_json::Value::Null);
    assert_eq!(log.outcome, "use sqlite");
}

#[test]
fn escalate_question_records_the_recommendation() {
    let log = closes_with("escalate_question", "question", serde_json::json!({"recommendation": "say yes"}), serde_json::Value::Null);
    assert_eq!(log.outcome, "say yes");
}

#[test]
fn an_answer_summary_replaces_the_outcome() {
    let log = closes_with(
        "judge_session",
        "judge",
        serde_json::json!({"verdict": "concluded_pass", "reason": "long reason", "answer_summary": "merged it"}),
        serde_json::Value::Null,
    );
    assert_eq!(log.outcome, "merged it");
}

#[test]
fn file_issue_records_the_new_issue_number() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "please track the login bug");
    closed_by(&w.store, "file_issue", &serde_json::json!({"title": "Login bug"}), w.boss.id, &serde_json::json!({"filed": 42}));
    let log = only_log(&w);
    assert_eq!((log.action.as_str(), log.detail.as_str(), log.outcome.as_str()), ("file_issue", "#42", "Login bug"));
    assert_eq!(log.asker, "user");
    assert_eq!(log.issue_id, Some(42));
}

#[test]
fn start_session_records_the_new_session() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "start on it");
    let out = serde_json::json!({"session": "0123456789abcdef", "title": "Fix the login"});
    closed_by(&w.store, "start_session", &serde_json::json!({}), w.boss.id, &out);
    let log = only_log(&w);
    assert_eq!((log.detail.as_str(), log.outcome.as_str()), ("01234567", "Fix the login"));
}

#[test]
fn a_reply_closes_the_user_message_with_its_first_sentence() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "how is the release going");
    std::thread::sleep(std::time::Duration::from_millis(5));
    w.store
        .add_message(w.boss.id, &Entry::Assistant { text: "It shipped at noon. The tag is v2.".into() })
        .unwrap();
    close_replied(&w.store, w.boss.id);
    let log = only_log(&w);
    assert_eq!(log.action, "replied");
    assert_eq!(log.outcome, "It shipped at noon.");
    assert_eq!(log.reply, "It shipped at noon. The tag is v2.");
}

#[test]
fn a_filed_ask_also_gets_the_reply_that_followed() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "track it");
    closed_by(&w.store, "file_issue", &serde_json::json!({"title": "t"}), w.boss.id, &serde_json::json!({"filed": 7}));
    std::thread::sleep(std::time::Duration::from_millis(5));
    w.store.add_message(w.boss.id, &Entry::Assistant { text: "Filed it as 7. More later.".into() }).unwrap();
    close_replied(&w.store, w.boss.id);
    let log = only_log(&w);
    assert_eq!((log.action.as_str(), log.outcome.as_str()), ("file_issue", "t"));
    assert_eq!(log.reply, "Filed it as 7. More later.");
}

#[test]
fn a_second_judge_request_supersedes_the_first_in_the_log() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "first");
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "second");
    let items = w.store.log_items(&Default::default()).unwrap().items;
    assert_eq!(items.len(), 2);
    assert_eq!((items[0].question.as_str(), items[0].open()), ("second", true));
    assert_eq!((items[1].question.as_str(), items[1].action.as_str()), ("first", "superseded"));
}

#[test]
fn a_removed_session_settles_its_log_item() {
    let w = world();
    let tree = crate::projects::add_worktree(&w.store, w.project, "gone2", None).unwrap();
    let session = w.store.add_session(tree.id, "worker", "gone", None, None).unwrap();
    delivered(&w.store, w.boss.id, "check_in", Some(session.id), "check");
    w.store.delete_session(session.id).unwrap();
    sweep(&w.store, w.boss.id);
    let log = only_log(&w);
    assert_eq!((log.action.as_str(), log.outcome.as_str()), ("settled", "the session is gone"));
}

#[test]
fn a_message_that_needs_no_answer_is_kept_and_marked() {
    let w = world();
    delivered(&w.store, w.boss.id, "autopilot", Some(w.worker.id), "paused for pressure");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = only_log(&w);
    assert!(!log.needs_answer && !log.open());
    assert_eq!(log.action, "no_action_needed");
    let q = agentbench_core::LogQuery { needs_answer: Some(true), ..Default::default() };
    assert!(w.store.log_items(&q).unwrap().items.is_empty());
}

#[test]
fn a_groom_request_is_logged_under_its_project() {
    let w = world();
    let name = w.store.project(w.project).unwrap().name;
    delivered(&w.store, w.boss.id, &format!("groom {name}"), None, "groom it");
    let log = only_log(&w);
    assert_eq!((log.kind.as_str(), log.asker.as_str(), log.project_id), ("groom", "autopilot", Some(w.project)));
    closed_by(&w.store, "groom_done", &serde_json::json!({"summary": "promoted two"}), w.boss.id, &serde_json::Value::Null);
    assert_eq!(only_log(&w).outcome, "promoted two");
}

#[test]
fn each_idle_project_is_its_own_item_closed_by_its_own_action() {
    let w = world();
    let other_dir = w._dir.path().join("o");
    crate::git::testing::repo(&other_dir);
    let other = crate::projects::add(&w.store, &other_dir, Some("other"), false).unwrap().id;
    let name = w.store.project(w.project).unwrap().name;
    let idle_targets = |w: &World| -> Vec<String> {
        w.store.open_items(w.boss.id).unwrap().into_iter().filter(|i| i.kind == "idle").filter_map(|i| i.target).collect()
    };
    let both = || vec![(w.project, name.clone()), (other, "other".to_string())];
    let null = serde_json::Value::Null;

    idle_delivered(&w.store, w.boss.id, &both());
    assert_eq!(idle_targets(&w), vec![w.project.to_string(), other.to_string()]);
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert!(block.contains(&format!("idle project {}", w.project)) && block.contains("other is idle"), "{block}");

    closed_by(&w.store, "pause_project", &serde_json::json!({"project": "other", "reason": "no vision"}), w.boss.id, &null);
    assert_eq!(idle_targets(&w), vec![w.project.to_string()], "pause_project closes only its project");

    closed_by(&w.store, "groom_done", &serde_json::json!({"project": name, "summary": "promoted two"}), w.boss.id, &null);
    assert!(idle_targets(&w).is_empty(), "groom_done");

    idle_delivered(&w.store, w.boss.id, &both());
    closed_by(&w.store, "groom_done", &serde_json::json!({"projects": [name, "other"], "summary": "quiet"}), w.boss.id, &null);
    assert!(idle_targets(&w).is_empty(), "groom_done with projects");

    idle_delivered(&w.store, w.boss.id, &both());
    let filed = w.store.add_issue(&agentbench_core::NewIssue { project_id: other, title: "scoped".into(), ..Default::default() }).unwrap();
    closed_by(&w.store, "file_issue", &serde_json::json!({"title": "scoped", "project": "other"}), w.boss.id, &serde_json::json!({"filed": filed.id}));
    assert_eq!(idle_targets(&w), vec![w.project.to_string()], "file_issue closes the project it filed in");

    closed_by(&w.store, "start_session", &serde_json::json!({"prompt": "scope it"}), w.boss.id, &serde_json::json!({"session": w.worker.id.to_string()}));
    assert!(idle_targets(&w).is_empty(), "start_session closes the project the session runs in");

    idle_delivered(&w.store, w.boss.id, &both());
    idle_delivered(&w.store, w.boss.id, &both());
    assert_eq!(idle_targets(&w).len(), 2, "a repeat replaces the item");
    let logged = w.store.log_items(&agentbench_core::LogQuery { kind: Some("idle".into()), ..Default::default() }).unwrap().items;
    assert!(logged.iter().any(|l| l.project_id == Some(other) && l.action == "pause_project"), "{logged:?}");
}

#[test]
fn a_question_for_the_user_is_logged_once_answered_by_a_comment_and_carried_to_the_next_brief() {
    let w = world();
    let issue = w.store.add_issue(&agentbench_core::NewIssue { project_id: w.project, title: "pick a key".into(), ..Default::default() }).unwrap().id;
    assert!(ask_user(&w.store, issue, "which vendor key", Some(w.worker.id)));
    assert!(!ask_user(&w.store, issue, "which vendor key", Some(w.worker.id)), "asked once");
    let log = only_log(&w);
    assert_eq!((log.kind.as_str(), log.issue_id, log.project_id, log.open()), ("user_ask", Some(issue), Some(w.project), true));
    assert!(waiting_on_user(&w.store).contains(&issue));
    let open = w.store.open_items(w.boss.id).unwrap();
    assert_eq!(open.len(), 1);
    assert!(open[0].text.contains("which vendor key"));
    assert!(pending_block(&w.store, w.boss.id, crate::store::now() + LATER).is_empty(), "it waits on the user, not the supervisor");
    assert!(asks_text(&w.store, issue).contains("Answer: none yet."));
    closed_by(&w.store, "comment_on_issue", &serde_json::json!({"id": issue, "body": "Use the staging key."}), w.boss.id, &serde_json::Value::Null);
    let log = only_log(&w);
    assert_eq!((log.open(), log.action.as_str(), log.reply.as_str()), (false, "answered", "Use the staging key."));
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    assert!(!waiting_on_user(&w.store).contains(&issue));
    let brief = asks_text(&w.store, issue);
    assert!(brief.contains("Asked: which vendor key") && brief.contains("Answer: Use the staging key."), "{brief}");
}

#[test]
fn a_question_settles_when_its_issue_is_done() {
    let w = world();
    let issue = w.store.add_issue(&agentbench_core::NewIssue { project_id: w.project, title: "t".into(), ..Default::default() }).unwrap().id;
    ask_user(&w.store, issue, "which one", None);
    w.store.update_issue(issue, &agentbench_core::IssuePatch { state: Some(IssueState::Done), ..Default::default() }).unwrap();
    sweep(&w.store, w.boss.id);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    assert_eq!(only_log(&w).action, "settled");
}

#[test]
fn the_log_keeps_only_the_configured_days() {
    let w = world();
    delivered(&w.store, w.boss.id, "user", None, "old one");
    w.store.set_setting(LOG_DAYS_SETTING, "1").unwrap();
    w.store.prune_log(crate::store::now() + 1).unwrap();
    delivered(&w.store, w.boss.id, "user", None, "new one");
    assert_eq!(only_log(&w).question, "new one");
}

#[test]
fn a_merge_lands_on_the_judge_item_of_that_worker() {
    let w = world();
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    w.store.set_log_merge(w.worker.id, "merged feat into the main branch").unwrap();
    assert_eq!(only_log(&w).merge, "merged feat into the main branch");
}

fn chat(w: &World) -> (crate::runner::Runner, Session) {
    let tree = w.store.worktree(w.boss.worktree_id).unwrap();
    let s = w.store.add_session(tree.id, "native", "chat", None, None).unwrap();
    w.store.set_parent(w.worker.id, Some(s.id)).unwrap();
    let model = crate::agent::native::Model { url: "http://127.0.0.1:9/v1".into(), model: "m".into(), ..Default::default() };
    let native = crate::agent::native::Native::new(model);
    (crate::runner::Runner::new(w.store.clone(), vec![Box::new(native)]), s)
}

fn asked(w: &World, session: agentbench_core::SessionId, text: &str) -> agentbench_core::Id {
    tick();
    delivered(&w.store, session, "user", None, text);
    tick();
    crate::test_support::wire_user(&w.store, session, text);
    w.store.messages(session, 0).unwrap().last().unwrap().id
}

fn pending_later(w: &World, session: agentbench_core::SessionId) -> String {
    pending_block(&w.store, session, crate::store::now() + LATER)
}

#[test]
fn a_rewind_of_the_supervisor_chat_closes_the_asks_of_the_removed_messages() {
    let w = world();
    let (runner, s) = chat(&w);
    asked(&w, s.id, "kept ask");
    let removed = asked(&w, s.id, "removed ask");
    asked(&w, s.id, "later ask");
    delivered(&w.store, s.id, "judge", Some(w.worker.id), "judge it");
    runner.rewind(s.id, removed, None, &[]).unwrap();
    let open = w.store.open_items(s.id).unwrap();
    assert_eq!(open.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["kept ask"], "{open:?}");
    let block = pending_later(&w, s.id);
    assert!(!block.contains("removed ask") && !block.contains("later ask"), "{block}");
    let log = w.store.log_items(&Default::default()).unwrap().items;
    let judged = log.iter().find(|l| l.kind == "judge").unwrap();
    assert_eq!((judged.action.as_str(), judged.outcome.as_str()), ("rewound", "the chat was rewound past this item"));
}

#[test]
fn a_failed_resend_keeps_the_old_messages_visible() {
    let w = world();
    let (runner, s) = chat(&w);
    asked(&w, s.id, "kept ask");
    let removed = asked(&w, s.id, "old ask");
    asked(&w, s.id, "later ask");
    #[cfg(windows)]
    let mut holder = Command::new("powershell").args(["-NoProfile", "-Command", "Start-Sleep -Seconds 60"]).spawn().unwrap();
    #[cfg(not(windows))]
    let mut holder = Command::new("sleep").arg("60").spawn().unwrap();
    w.store.take_turn_lease(s.id, &format!("{}:foreign", holder.id()), |_| true).unwrap();
    let result = runner.rewind(s.id, removed, Some("edited ask"), &[]);
    let _ = holder.kill();
    let _ = holder.wait();
    assert!(result.is_err());
    let texts: Vec<String> = w.store.messages(s.id, 0).unwrap().into_iter().map(|m| m.entry.text().to_string()).collect();
    assert!(texts.contains(&"old ask".to_string()), "{texts:?}");
    assert!(texts.contains(&"later ask".to_string()), "{texts:?}");
    assert!(!texts.contains(&"edited ask".to_string()), "{texts:?}");
}

#[test]
fn clear_closes_the_users_asks_and_keeps_the_worker_items() {
    let w = world();
    let (runner, s) = chat(&w);
    asked(&w, s.id, "an ask typed before clear");
    delivered(&w.store, s.id, "judge", Some(w.worker.id), "judge it");
    delivered(&w.store, s.id, "check_in", Some(w.worker.id), "how is it going");
    child_stopped(&w.store, s.id, w.worker.id, "child is done");
    runner.send(&s, "/clear").unwrap();
    let kinds: Vec<String> = w.store.open_items(s.id).unwrap().into_iter().map(|i| i.kind).collect();
    assert_eq!(kinds, ["judge", "check_in", CHILD], "{kinds:?}");
    let block = pending_later(&w, s.id);
    assert!(!block.contains("typed before clear"), "{block}");
}

#[tokio::test]
async fn a_reword_of_a_row_that_carried_the_pending_block_sends_only_the_new_text() {
    let w = world();
    let (runner, s) = chat(&w);
    let old = asked(&w, s.id, "old ask");
    let block = pending_later(&w, s.id);
    let resent = format!("{block}\n\nnew ask\n\n{}short", agentbench_core::notice::VOICE_MARK);
    assert!(resent.contains("old ask"), "{resent}");
    runner.rewind(s.id, old, Some(&resent), &[]).unwrap();
    let sent = || {
        let shown = agentbench_core::shown(&w.store.messages(s.id, 0).unwrap());
        let mine = shown.into_iter().filter(|m| matches!(m.entry, Entry::User { .. }));
        mine.map(|m| m.entry.text().to_string()).collect::<Vec<_>>()
    };
    for _ in agent_core::testing::polls() {
        if !sent().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    runner.interrupt_by(s.id, crate::runner::StopBy::User);
    let mine = sent();
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert!(mine[0].contains("new ask") && !mine[0].contains("old ask") && !mine[0].contains("<pending>"), "{mine:?}");
    let open: Vec<String> = w.store.open_items(s.id).unwrap().into_iter().map(|i| i.text).collect();
    assert_eq!(open, ["new ask"]);
}

#[test]
fn messages_from_before_clear_are_no_longer_open() {
    let w = world();
    let (runner, s) = chat(&w);
    w.store.set_setting(crate::replies::CUTOFF_SETTING, "0").unwrap();
    asked(&w, s.id, "an open ask");
    assert_eq!(crate::replies::open_for(&w.store, s.id).len(), 1);
    runner.send(&s, "/clear").unwrap();
    assert!(crate::replies::open_for(&w.store, s.id).is_empty());
}

#[test]
fn a_todo_list_written_before_clear_is_gone() {
    let w = world();
    let (runner, s) = chat(&w);
    let input = serde_json::json!({"items": [{"text": "the old plan", "status": "pending"}]});
    let tool = Entry::Tool { call_id: "c".into(), name: "todo_write".into(), input, output: None, error: false, live: None, media: Vec::new() };
    w.store.add_message(s.id, &tool).unwrap();
    assert_eq!(pending_todos(&w.store, s.id), ["the old plan"]);
    runner.send(&s, "/clear").unwrap();
    assert!(pending_todos(&w.store, s.id).is_empty());
}

fn stranger(w: &World) -> Session {
    let tree = w.store.main_worktree(w.project).unwrap();
    w.store.add_session(tree.id, "stranger", "stranger", None, None).unwrap()
}

fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(10));
}

#[test]
fn harness_rows_do_not_make_a_session_user_driven_and_a_user_row_does() {
    let w = world();
    let worker = w.store.session(w.worker.id).unwrap();
    for (text, from) in [("The server restarted at 10:00 UTC; continue", "server"), ("say merge or leave", "judge")] {
        tick();
        w.store.add_message(worker.id, &crate::test_support::wire_user_row(text, &[from])).unwrap();
    }
    assert!(!crate::autopilot::user_driven(&w.store, &worker));
    assert!(!crate::autopilot::human_wrote_after(&w.store, &worker, 0));
    assert!(!crate::autopilot::human_ahead_of_supervisor(&w.store, &worker));
    tick();
    crate::test_support::wire_user(&w.store, worker.id, "do this instead");
    crate::autopilot::mark_human(&w.store, &worker);
    assert!(crate::autopilot::user_driven(&w.store, &worker));
    assert!(crate::autopilot::human_wrote_after(&w.store, &worker, 0));
}

#[test]
fn a_restart_note_after_the_user_typed_does_not_hand_the_session_back() {
    let w = world();
    let worker = w.store.session(w.worker.id).unwrap();
    tick();
    crate::test_support::wire_user(&w.store, worker.id, "do this instead");
    crate::autopilot::mark_human(&w.store, &worker);
    tick();
    w.store.add_message(worker.id, &crate::test_support::wire_user_row("The server restarted at 10:00 UTC; continue", &["server"])).unwrap();
    assert!(crate::autopilot::human_ahead_of_supervisor(&w.store, &worker));
}

#[test]
fn a_question_from_a_session_of_the_supervisor_is_shown_and_closable() {
    let w = world();
    delivered(&w.store, w.boss.id, "question", Some(w.worker.id), "which database");
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
    let args = serde_json::json!({"id": w.worker.id.to_string(), "answer": "sqlite"});
    closed_by(&w.store, "answer_session", &args, w.boss.id, &serde_json::Value::Null);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_question_from_a_session_the_user_drives_is_not_a_supervisor_item() {
    let w = world();
    let other = stranger(&w);
    delivered(&w.store, w.boss.id, "question", Some(other.id), "which database");
    delivered(&w.store, w.boss.id, "judge", Some(other.id), "judge it");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    w.store.set_parent(w.worker.id, None).unwrap();
    delivered(&w.store, w.boss.id, "question", Some(w.worker.id), "released one");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_question_the_user_answered_in_the_session_closes() {
    let w = world();
    delivered(&w.store, w.boss.id, "question", Some(w.worker.id), "which database");
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
    tick();
    crate::test_support::wire_user(&w.store, w.worker.id, "use sqlite");
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert_eq!(block, "");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = w.store.log_items(&Default::default()).unwrap().items;
    assert_eq!(log[0].action, "user_owned");
}

#[test]
fn a_judge_request_for_a_session_the_user_typed_into_is_not_delivered() {
    let w = world();
    tick();
    crate::test_support::wire_user(&w.store, w.worker.id, "also do this");
    crate::autopilot::mark_human(&w.store, &w.store.session(w.worker.id).unwrap());
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
}

#[test]
fn a_main_dirty_item_closes_when_the_dirty_checkout_belongs_to_the_user() {
    let w = world();
    w.store.set_parent(w.worker.id, None).unwrap();
    delivered(&w.store, w.boss.id, "main_dirty", Some(w.worker.id), "Dirty main checkout: tracked changes in main");
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert_eq!(block, "");
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = w.store.log_items(&Default::default()).unwrap().items;
    assert_eq!(log[0].action, "user_owned");
}

#[test]
fn a_main_dirty_item_for_a_supervisor_worker_stays_open() {
    let w = world();
    delivered(&w.store, w.boss.id, "main_dirty", Some(w.worker.id), "Dirty main checkout: tracked changes in main");
    let block = pending_block(&w.store, w.boss.id, crate::store::now() + LATER);
    assert!(block.contains("main_dirty"), "{block}");
    assert_eq!(w.store.open_items(w.boss.id).unwrap().len(), 1);
}

#[test]
fn file_issue_closes_the_main_dirty_item_of_the_project_it_filed_in() {
    let w = world();
    delivered(&w.store, w.boss.id, "main_dirty", Some(w.worker.id), "Dirty main checkout: tracked changes in main");
    let filed = w
        .store
        .add_issue(&agentbench_core::NewIssue { project_id: w.project, title: "blocker".into(), ..Default::default() })
        .unwrap();
    closed_by(
        &w.store,
        "file_issue",
        &serde_json::json!({"title": "blocker"}),
        w.boss.id,
        &serde_json::json!({"filed": filed.id}),
    );
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = w.store.log_items(&Default::default()).unwrap().items;
    assert_eq!(log.iter().find(|l| l.kind == "main_dirty").unwrap().action, "file_issue");
}

#[test]
fn only_structural_refusals_close_an_item_and_the_still_working_one_keeps_it() {
    let table = [
        ("that session is not one of yours, so the user or its owner answers it; this item is closed", true),
        ("refused: the user wrote to session x, so they are driving it. Do not steer it.", true),
        ("session abc not found", true),
        ("abc is not a session id; list_sessions gives them", true),
        ("that session is still working; judge it when its turn ends", false),
        ("that session has no question waiting on you", false),
        ("missing `answer`", false),
        ("only the supervisor chat can use judge_session", false),
        ("needs_followup needs `followup`, the message the worker gets", false),
    ];
    for (why, closes) in table {
        let w = world();
        delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
        refused(&w.store, w.boss.id, w.worker.id, why);
        assert_eq!(w.store.open_items(w.boss.id).unwrap().is_empty(), closes, "{why}");
    }
}

#[test]
fn a_refused_closing_call_does_not_leave_the_item_pending() {
    let w = world();
    delivered(&w.store, w.boss.id, "question", Some(w.worker.id), "which database");
    delivered(&w.store, w.boss.id, "judge", Some(w.worker.id), "judge it");
    let why = "that session is not one of yours, so the user or its owner answers it; this item is closed";
    refused(&w.store, w.boss.id, w.worker.id, why);
    assert!(w.store.open_items(w.boss.id).unwrap().is_empty());
    let log = w.store.log_items(&Default::default()).unwrap().items;
    assert!(log.iter().all(|l| l.action == "refused"), "{log:?}");
}

fn todo_list(w: &World, items: &[(&str, &str)]) {
    let list: Vec<serde_json::Value> = items.iter().map(|(t, s)| serde_json::json!({"text": t, "status": s})).collect();
    let entry = Entry::Tool { call_id: "t".into(), name: "todo_write".into(), input: serde_json::json!({"items": list}), output: Some(String::new()), error: false, live: None, media: Vec::new() };
    w.store.add_message(w.worker.id, &entry).unwrap();
}

#[test]
fn a_todo_list_with_open_items_gets_the_continuation_once_per_list() {
    let w = world();
    assert!(todo_continuation(&w.store, w.worker.id).is_none(), "no list, no nudge");
    todo_list(&w, &[("edit", "done"), ("run tests", "pending"), ("report", "in_progress")]);
    let text = todo_continuation(&w.store, w.worker.id).expect("open items");
    assert!(text.contains("Do not stop with items you can do yourself") && text.contains("- run tests") && text.contains("- report") && !text.contains("- edit"), "{text}");
    assert!(todo_continuation(&w.store, w.worker.id).is_none(), "the same list is not nudged twice");
    todo_list(&w, &[("run tests", "pending")]);
    assert!(todo_continuation(&w.store, w.worker.id).is_some(), "a changed list is nudged once more");
    todo_list(&w, &[("run tests", "done")]);
    assert!(todo_continuation(&w.store, w.worker.id).is_none());
    todo_list(&w, &[("run tests", "pending")]);
    assert!(todo_continuation(&w.store, w.worker.id).is_some(), "a finished list resets the memory");
}
