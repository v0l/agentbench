use super::{merge, outbox};
use crate::store::{OutboxItem, Store};
use agentbench_core::{Automation, Entry, Id, PostMode, PullRequest, Question, SessionId};
use serde_json::{Value, json};

pub const ASK_PREFIX: &str = "ghpr-";
pub const MERGE: &str = "Merge";
pub const LEAVE: &str = "Leave it open";
const APPROVER: &str = "ship";
const REVIEWER: &str = "reviewer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Draft,
    WaitingReview,
    ReviewFailed,
    WaitingPost,
    NotPosted,
    CommentPosted,
    MergeAsked,
    Merged,
    Closed,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Draft => "draft",
            Stage::WaitingReview => "waiting for review",
            Stage::ReviewFailed => "review failed",
            Stage::WaitingPost => "review waiting to be posted",
            Stage::NotPosted => "review not posted",
            Stage::CommentPosted => "comment posted",
            Stage::MergeAsked => "merge question open",
            Stage::Merged => "merged",
            Stage::Closed => "closed",
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Asked {
    head: String,
    session: Option<SessionId>,
    message: Id,
    text: String,
    answer: Option<String>,
}

pub fn ships(store: &Store, project: Id) -> bool {
    crate::autopilot::level(store, project) >= Automation::Ship
}

pub fn since(store: &Store, project: Id) -> Option<i64> {
    let key = format!("gh_ship_since_{project}");
    if !ships(store, project) {
        let _ = store.delete_setting(&key);
        return None;
    }
    if let Some(at) = store.setting(&key).ok().flatten().and_then(|v| v.parse().ok()) {
        return Some(at);
    }
    let at = crate::store::now();
    if let Err(e) = store.set_setting(&key, &at.to_string()) {
        tracing::warn!("could not record when project {project} reached ship level: {}", e.0);
    }
    Some(at)
}

fn releasable(store: &Store, row: &OutboxItem) -> bool {
    row.status == "proposed" && since(store, row.project_id).is_some_and(|at| row.created_at >= at)
}

fn key(project: Id, number: i64) -> String {
    format!("gh_pr_ask_{project}_{number}")
}

fn asked(store: &Store, project: Id, number: i64) -> Option<Asked> {
    store.setting(&key(project, number)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

fn save(store: &Store, project: Id, number: i64, a: &Asked) {
    if let Err(e) = store.set_setting(&key(project, number), &serde_json::to_string(a).unwrap_or_default()) {
        tracing::warn!("could not record the merge question of pull request #{number}: {}", e.0);
    }
}

fn review_row(store: &Store, pr: &PullRequest) -> Option<OutboxItem> {
    pr.review_row.and_then(|id| store.outbox_item(id).ok())
}

pub fn stage(store: &Store, pr: &PullRequest) -> Stage {
    match pr.state.as_str() {
        "merged" => return Stage::Merged,
        "open" => {}
        _ => return Stage::Closed,
    }
    if pr.draft {
        return Stage::Draft;
    }
    if super::review::due(pr) {
        return if pr.review_error.is_some() { Stage::ReviewFailed } else { Stage::WaitingReview };
    }
    if asked(store, pr.project_id, pr.number).is_some_and(|a| a.head == pr.head_sha && a.answer.is_none()) {
        return Stage::MergeAsked;
    }
    match review_row(store, pr) {
        Some(row) if matches!(row.status.as_str(), "done" | "superseded") => Stage::CommentPosted,
        Some(row) if matches!(row.status.as_str(), "failed" | "rejected" | "local") => Stage::NotPosted,
        _ => Stage::WaitingPost,
    }
}

pub fn listed(store: &Store, project: Id) -> crate::store::Result<Vec<Value>> {
    Ok(store
        .pull_requests(project)?
        .into_iter()
        .map(|pr| {
            let stage = stage(store, &pr).as_str();
            let mut v = json!(pr);
            v["stage"] = json!(stage);
            v
        })
        .collect())
}

pub fn release(store: &Store, row: Id) {
    let Ok(item) = store.outbox_item(row) else { return };
    if item.asked_by != REVIEWER || item.kind != "review" || !releasable(store, &item) {
        return;
    }
    if let Err(e) = outbox::approve(store, row, None, APPROVER) {
        tracing::warn!("could not release the review in outbox row {row}: {e}");
    }
}

fn release_waiting(store: &Store, pr: &PullRequest) {
    let Some(row) = review_row(store, pr).filter(|r| releasable(store, r)) else { return };
    let payload: Value = serde_json::from_str(&row.payload).unwrap_or(Value::Null);
    if outbox::review_event(&payload) != "approve" {
        release(store, row.id);
    } else if outbox::reject(store, row.id).is_ok() {
        let _ = store.ask_pr_review(pr.project_id, pr.number);
    }
}

fn close(store: &Store, pr: &PullRequest, mut a: Asked, why: &str) {
    a.answer = Some(why.to_string());
    let entry = card(pr, &a);
    if let Err(e) = store.update_message(a.message, &entry) {
        tracing::warn!("could not close the merge question of pull request #{}: {}", pr.number, e.0);
    }
    save(store, pr.project_id, pr.number, &a);
}

fn card(pr: &PullRequest, a: &Asked) -> Entry {
    Entry::Question {
        id: format!("{ASK_PREFIX}{}-{}-{}", pr.project_id, pr.number, a.head),
        question: Question { text: a.text.clone(), options: vec![MERGE.into(), LEAVE.into()], ..Default::default() },
        answer: a.answer.clone(),
    }
}

fn merge_question(store: &Store, pr: &PullRequest) -> Option<String> {
    let row = review_row(store, pr).filter(|r| r.status == "done")?;
    let payload: Value = serde_json::from_str(&row.payload).ok()?;
    let head = pr.head_sha.as_str();
    if payload.get("sha").and_then(Value::as_str) != Some(head)
        || payload.get("merge").and_then(Value::as_bool) != Some(true)
        || pr.checks_sha.as_deref() != Some(head)
        || merge::checks_line(&pr.checks).is_some()
    {
        return None;
    }
    let project = store.project(pr.project_id).ok()?.name;
    let mut text = format!("{project} pull request #{} by {} is reviewed and clean. Merge it? {}", pr.number, pr.author, pr.url);
    let change = payload.get("change").and_then(Value::as_str).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if !change.is_empty() {
        text.push_str(&format!("\nIt adds a feature or changes behaviour: {change}"));
    }
    Some(text)
}

pub fn tick(store: &Store, supervisor: Option<SessionId>) -> usize {
    let mut raised = 0;
    for p in store.projects().unwrap_or_default().into_iter().filter(|p| p.tracker.is_github()) {
        let ship = ships(store, p.id) && p.post_mode != PostMode::Off;
        for pr in store.pull_requests(p.id).unwrap_or_default() {
            let old = asked(store, p.id, pr.number);
            if let Some(a) = old.clone().filter(|a| a.answer.is_none()) {
                if pr.state != "open" {
                    close(store, &pr, a, &format!("the pull request is {}", pr.state));
                } else if a.head != pr.head_sha {
                    close(store, &pr, a, "a new commit was pushed");
                }
            }
            if !ship || pr.state != "open" || pr.draft || super::review::due(&pr) {
                continue;
            }
            release_waiting(store, &pr);
            if old.is_some_and(|a| a.head == pr.head_sha) {
                continue;
            }
            let (Some(session), Some(text)) = (supervisor, merge_question(store, &pr)) else { continue };
            let mut a = Asked { head: pr.head_sha.clone(), session: Some(session), text, ..Default::default() };
            match store.add_message(session, &card(&pr, &a)) {
                Ok(m) => {
                    a.message = m.id;
                    save(store, p.id, pr.number, &a);
                    tracing::info!("asked the user whether to merge pull request #{} of project {}", pr.number, p.id);
                    raised += 1;
                }
                Err(e) => tracing::warn!("could not ask about merging pull request #{}: {}", pr.number, e.0),
            }
        }
    }
    raised
}

pub fn answer(store: &Store, gh: &str, session: SessionId, question: &str, choice: &str) -> Result<(), String> {
    let gone = || "that question is no longer waiting".to_string();
    let mut parts = question.strip_prefix(ASK_PREFIX).ok_or_else(gone)?.splitn(3, '-');
    let project: Id = parts.next().and_then(|v| v.parse().ok()).ok_or_else(gone)?;
    let number: i64 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(gone)?;
    let head = parts.next().ok_or_else(gone)?;
    let a = asked(store, project, number)
        .filter(|a| a.head == head && a.answer.is_none() && a.session == Some(session))
        .ok_or_else(gone)?;
    let pr = store.pull_request(project, number).map_err(|e| e.0)?.ok_or_else(gone)?;
    if choice != MERGE && choice != LEAVE {
        return Err(format!("answer {MERGE} or {LEAVE}"));
    }
    if choice == MERGE {
        if pr.head_sha != head {
            return Err("a new commit was pushed; it is reviewed first".into());
        }
        let row = pr.review_row.ok_or("the review row is missing")?;
        store.outbox_set_approver(row, merge::OWNER).map_err(|e| e.0)?;
        merge::merge(store, gh, project, number, merge::OWNER)
            .inspect_err(|e| tracing::warn!("the user's merge of pull request #{number} of project {project} failed: {e}"))?;
    }
    close(store, &pr, a, choice);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::github::testing::Rig;
    use crate::titles::Target;
    use crate::titles::fake::{completion, server};
    use agentbench_core::{ProjectPatch, Trust};

    fn rig(level: Automation) -> (Rig, SessionId) {
        let r = Rig::new(PostMode::Draft, "");
        r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(level)), ..Default::default() }).unwrap();
        let tree = r.store.main_worktree(r.project).unwrap().id;
        let chat = r.store.add_session(tree, "echo", "supervisor", None, None).unwrap().id;
        (r, chat)
    }

    async fn review(r: &Rig, number: i64, reply: &str) {
        let (url, _) = server(vec![(200, completion(reply))]);
        let target = Target { url, model: "high".into(), key: String::new() };
        crate::github::review::review_pr(&r.store, &r.gh, &target, r.project, number, 1).await.unwrap();
    }

    fn open(r: &Rig, number: i64, trust: Trust) {
        r.pr(number, "stranger", trust, &r.head);
        r.checks(number, &r.head, &["success"]);
    }

    fn pr(r: &Rig, number: i64) -> PullRequest {
        r.store.pull_request(r.project, number).unwrap().unwrap()
    }

    fn post(r: &Rig) {
        r.put("review", "{\"id\":1}");
        crate::github::outbox::drain(&r.store, &r.gh, crate::store::now());
    }

    const CLEAN: &str = r#"{"verdict":"approve","summary":"Looks right.","comments":[],"merge":true,"change":"add now takes three numbers"}"#;
    const FINDING: &str = r#"{"verdict":"request_changes","summary":"add subtracts.","comments":[{"path":"src/lib.rs","line":2,"code":"let sum = a - b;","body":"This subtracts."}],"merge":true}"#;

    fn questions(r: &Rig, chat: SessionId) -> Vec<(String, String, Option<String>)> {
        r.store
            .messages(chat, 0)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.entry {
                Entry::Question { id, question, answer } => Some((id, question.text, answer)),
                _ => None,
            })
            .collect()
    }

    fn merges(r: &Rig) -> usize {
        r.calls().iter().filter(|c| c.starts_with("pr merge")).count()
    }

    #[tokio::test]
    async fn a_draft_on_a_head_this_account_already_reviewed_posts_nothing() {
        let (r, chat) = rig(Automation::Ship);
        open(&r, 9, Trust::Trusted);
        r.put("reviews.json", &json!([{"id": 5, "user": {"login": "Me"}, "commit_id": r.head, "state": "COMMENTED", "body": "by hand"}]).to_string());
        review(&r, 9, CLEAN).await;
        post(&r);
        tick(&r.store, Some(chat));
        post(&r);
        assert_eq!(r.posts(), Vec::<String>::new());
        assert_eq!(r.reviews()[0].status, "superseded");
        assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::CommentPosted);
    }

    #[tokio::test]
    async fn a_review_of_an_older_head_or_by_someone_else_does_not_stop_the_post() {
        let (r, _) = rig(Automation::Ship);
        open(&r, 9, Trust::Trusted);
        let others = json!([
            {"id": 5, "user": {"login": "me"}, "commit_id": "older", "state": "COMMENTED"},
            {"id": 6, "user": {"login": "someone"}, "commit_id": r.head, "state": "APPROVED"},
            {"id": 7, "user": {"login": "me"}, "commit_id": r.head, "state": "PENDING"},
        ]);
        r.put("reviews.json", &others.to_string());
        review(&r, 9, CLEAN).await;
        post(&r);
        assert_eq!(r.posts().len(), 1);
        assert_eq!(r.reviews()[0].status, "done");
    }

    #[tokio::test]
    async fn a_draft_from_before_ship_level_is_never_released() {
        let (r, chat) = rig(Automation::Delegate);
        open(&r, 9, Trust::Trusted);
        review(&r, 9, CLEAN).await;
        r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() }).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        tick(&r.store, Some(chat));
        post(&r);
        assert_eq!(r.posts(), Vec::<String>::new());
        assert_eq!(r.reviews()[0].status, "proposed");
        open(&r, 10, Trust::Trusted);
        review(&r, 10, CLEAN).await;
        post(&r);
        assert_eq!(r.posts().len(), 1, "a draft made at ship level is released");
    }

    #[tokio::test]
    async fn every_pull_request_ends_posted_asked_merged_or_closed() {
        let (r, chat) = rig(Automation::Ship);
        for n in [9, 10, 11, 12] {
            open(&r, n, Trust::Untrusted);
        }
        review(&r, 9, FINDING).await;
        review(&r, 10, CLEAN).await;
        review(&r, 11, CLEAN).await;
        review(&r, 12, CLEAN).await;
        post(&r);
        assert!(r.bodies().contains("REQUEST_CHANGES"), "{}", r.bodies());
        assert!(!r.bodies().contains("\"APPROVE\""), "{}", r.bodies());
        r.store.set_pr_state(r.project, 12, "closed").unwrap();
        assert_eq!(tick(&r.store, Some(chat)), 2);
        assert_eq!(tick(&r.store, Some(chat)), 0, "one question per head");
        assert_eq!(merges(&r), 0, "nothing merges before the user chooses");
        let asked = questions(&r, chat);
        assert!(asked[0].1.contains("#10") && asked[0].1.contains("changes behaviour: add now takes three numbers"), "{asked:?}");

        r.put("pull_11.json", &format!("{{\"number\":11,\"state\":\"open\",\"draft\":false,\"head\":{{\"sha\":\"{}\"}}}}", r.head));
        answer(&r.store, &r.gh, chat, &asked[1].0, MERGE).unwrap();
        assert!(answer(&r.store, &r.gh, chat, &asked[1].0, MERGE).is_err());
        assert_eq!(merges(&r), 1);

        let ended: Vec<Stage> = [9, 10, 11, 12].iter().map(|n| stage(&r.store, &pr(&r, *n))).collect();
        assert_eq!(ended, [Stage::CommentPosted, Stage::MergeAsked, Stage::Merged, Stage::Closed]);

        answer(&r.store, &r.gh, chat, &asked[0].0, LEAVE).unwrap();
        assert_eq!(stage(&r.store, &pr(&r, 10)), Stage::CommentPosted);
        assert_eq!(merges(&r), 1);
    }

    #[tokio::test]
    async fn a_new_head_closes_the_question_and_below_ship_the_review_stays_a_draft() {
        let (r, chat) = rig(Automation::Ship);
        open(&r, 9, Trust::Untrusted);
        review(&r, 9, CLEAN).await;
        post(&r);
        assert_eq!(tick(&r.store, Some(chat)), 1);
        r.pr(9, "stranger", Trust::Untrusted, "b2");
        tick(&r.store, Some(chat));
        assert_eq!(questions(&r, chat)[0].2.as_deref(), Some("a new commit was pushed"));
        assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::WaitingReview);

        let (r, chat) = rig(Automation::Delegate);
        open(&r, 9, Trust::Untrusted);
        review(&r, 9, CLEAN).await;
        post(&r);
        assert_eq!(tick(&r.store, Some(chat)), 0);
        assert_eq!(r.reviews()[0].status, "proposed");
        assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::WaitingPost);
    }
}
