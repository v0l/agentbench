use super::{merge, outbox, safety};
use crate::store::{OutboxItem, Store};
use agentbench_core::{Automation, Entry, Id, PostMode, PullRequest, Question, SessionId};
use serde_json::{Value, json};

pub const ASK_PREFIX: &str = "ghpr-";
pub const ASKQ_PREFIX: &str = "ghpq-";
pub const CI_PREFIX: &str = "ghci-";
pub const MERGE: &str = "Merge";
pub const LEAVE: &str = "Leave it open";
pub const RETRY: &str = "Review again";
pub const RUN_CI: &str = "Run CI";
const APPROVER: &str = "ship";
pub(super) const REVIEWER: &str = "reviewer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    Merge,
    Review,
    Ci,
}

impl Card {
    const ALL: [Card; 3] = [Card::Merge, Card::Review, Card::Ci];

    fn prefix(self) -> &'static str {
        match self {
            Card::Merge => ASK_PREFIX,
            Card::Review => ASKQ_PREFIX,
            Card::Ci => CI_PREFIX,
        }
    }

    fn key(self, project: Id, number: i64) -> String {
        let name = match self {
            Card::Merge => "ask",
            Card::Review => "askq",
            Card::Ci => "askci",
        };
        format!("gh_pr_{name}_{project}_{number}")
    }

    fn yes(self) -> &'static str {
        match self {
            Card::Merge => MERGE,
            Card::Review => RETRY,
            Card::Ci => RUN_CI,
        }
    }

    fn about(self) -> &'static str {
        match self {
            Card::Merge => "whether to merge",
            Card::Review => "about the review of",
            Card::Ci => "whether to run CI for",
        }
    }
}

pub fn is_card(question: &str) -> bool {
    Card::ALL.iter().any(|c| question.starts_with(c.prefix()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Draft,
    WaitingCi,
    CiHeld,
    WaitingReview,
    ReviewFailed,
    WaitingPost,
    NotPosted,
    CommentPosted,
    ChangesRequested,
    NotApproved,
    MergeAsked,
    Merged,
    Closed,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Draft => "draft",
            Stage::WaitingCi => "waiting for CI",
            Stage::CiHeld => "CI not approved: waiting for you",
            Stage::WaitingReview => "waiting for review",
            Stage::ReviewFailed => "review failed",
            Stage::WaitingPost => "review waiting to be posted",
            Stage::NotPosted => "review not posted",
            Stage::CommentPosted => "comment posted",
            Stage::ChangesRequested => "changes requested",
            Stage::NotApproved => "not approved: waiting for you",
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
    round: i64,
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

fn asked(store: &Store, card: Card, project: Id, number: i64) -> Option<Asked> {
    store.setting(&card.key(project, number)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

fn save(store: &Store, card: Card, project: Id, number: i64, a: &Asked) {
    if let Err(e) = store.set_setting(&card.key(project, number), &serde_json::to_string(a).unwrap_or_default()) {
        tracing::warn!("could not record the question {} pull request #{number}: {}", card.about(), e.0);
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
        if let Some(read) = safety::read_of(store, pr).filter(|_| safety::active(store, pr.project_id)) {
            if read.held() {
                return Stage::CiHeld;
            }
            if read.waiting_for_ci() {
                return Stage::WaitingCi;
            }
        }
        return if pr.review_error.is_some() { Stage::ReviewFailed } else { Stage::WaitingReview };
    }
    if asked(store, Card::Merge, pr.project_id, pr.number).is_some_and(|a| a.head == pr.head_sha && a.answer.is_none()) {
        return Stage::MergeAsked;
    }
    match review_row(store, pr) {
        Some(row) if matches!(row.status.as_str(), "done" | "superseded") => {
            let payload: Value = serde_json::from_str(&row.payload).unwrap_or(Value::Null);
            match outbox::review_event(&payload) {
                "request_changes" => Stage::ChangesRequested,
                "comment" if payload.get("not_approved").is_some() => Stage::NotApproved,
                _ => Stage::CommentPosted,
            }
        }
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

fn reviews_head(store: &Store, item: &OutboxItem) -> bool {
    item.kind == "review" && store.pull_request(item.project_id, item.number).ok().flatten().is_some_and(|pr| pr.review_row == Some(item.id))
}

pub fn release(store: &Store, row: Id) {
    let Ok(item) = store.outbox_item(row) else { return };
    if !reviews_head(store, &item) || !releasable(store, &item) {
        return;
    }
    if let Err(e) = outbox::approve(store, row, None, APPROVER) {
        tracing::warn!("could not release the review in outbox row {row}: {e}");
    }
}

fn release_waiting(store: &Store, pr: &PullRequest) {
    let Some(row) = review_row(store, pr).filter(|r| releasable(store, r)) else { return };
    release(store, row.id);
}

fn close(store: &Store, card: Card, pr: &PullRequest, mut a: Asked, why: &str) {
    a.answer = Some(why.to_string());
    if let Err(e) = store.update_message(a.message, &entry(card, pr, &a)) {
        tracing::warn!("could not close the question {} pull request #{}: {}", card.about(), pr.number, e.0);
    }
    save(store, card, pr.project_id, pr.number, &a);
}

pub fn settle(store: &Store, pr: &PullRequest, card: Card, why: &str) {
    if let Some(a) = asked(store, card, pr.project_id, pr.number).filter(|a| a.answer.is_none()) {
        close(store, card, pr, a, why);
    }
}

fn question_id(card: Card, pr: &PullRequest, a: &Asked) -> String {
    let id = format!("{}{}-{}-{}", card.prefix(), pr.project_id, pr.number, a.head);
    if a.round == 0 { id } else { format!("{id}-{}", a.round) }
}

fn entry(card: Card, pr: &PullRequest, a: &Asked) -> Entry {
    Entry::Question {
        id: question_id(card, pr, a),
        question: Question { text: a.text.clone(), options: vec![card.yes().into(), LEAVE.into()], ..Default::default() },
        answer: a.answer.clone(),
    }
}

fn ask(store: &Store, card: Card, pr: &PullRequest, session: SessionId, round: i64, text: String) -> bool {
    if asked(store, card, pr.project_id, pr.number).is_some_and(|a| a.head == pr.head_sha && a.round == round) {
        return false;
    }
    settle(store, pr, card, "asked again below");
    let mut a = Asked { head: pr.head_sha.clone(), session: Some(session), text, round, ..Default::default() };
    match store.add_message(session, &entry(card, pr, &a)) {
        Ok(m) => {
            a.message = m.id;
            save(store, card, pr.project_id, pr.number, &a);
            tracing::info!("asked the user {} pull request #{} of project {}", card.about(), pr.number, pr.project_id);
            true
        }
        Err(e) => {
            tracing::warn!("could not ask {} pull request #{}: {}", card.about(), pr.number, e.0);
            false
        }
    }
}

pub(super) fn reviewed_without_ci(store: &Store, pr: &PullRequest) -> bool {
    let left = asked(store, Card::Review, pr.project_id, pr.number).is_some_and(|a| a.head == pr.head_sha && a.answer.as_deref() == Some(LEAVE));
    !left && pr.reviewed_sha.as_deref() == Some(pr.head_sha.as_str()) && stage(store, pr) == Stage::NotApproved
}

fn blocked(store: &Store, pr: &PullRequest) -> Option<String> {
    let head = pr.head_sha.as_str();
    if pr.reviewed_sha.as_deref() == Some(head) {
        if let Some(row) = review_row(store, pr).filter(|r| r.status == "done") {
            let payload: Value = serde_json::from_str(&row.payload).unwrap_or(Value::Null);
            let why = payload.get("not_approved").and_then(Value::as_str).filter(|w| !w.is_empty());
            if let Some(why) = why.filter(|_| payload.get("sha").and_then(Value::as_str) == Some(head)) {
                return Some(format!(
                    "{project} pull request #{} by {} was reviewed with no findings but not approved: {why}. What should I do? {}",
                    pr.number,
                    pr.author,
                    pr.url,
                    project = store.project(pr.project_id).ok()?.name
                ));
            }
        }
        return None;
    }
    let error = pr.review_error.as_deref()?;
    if pr.review_failures < agentbench_core::REVIEW_ATTEMPTS {
        return None;
    }
    (error.contains("diff was not read whole") || error.contains("diff too large")).then(|| {
        format!("The review of pull request #{} by {} could not read the diff, so it did not approve: {}. {}", pr.number, pr.author, error.trim_end_matches('.'), pr.url)
    })
}

fn merge_question(store: &Store, pr: &PullRequest) -> Option<String> {
    let row = review_row(store, pr).filter(|r| r.status == "done")?;
    let payload: Value = serde_json::from_str(&row.payload).ok()?;
    let head = pr.head_sha.as_str();
    if payload.get("sha").and_then(Value::as_str) != Some(head) || outbox::review_event(&payload) != "approve" {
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
            for card in Card::ALL {
                if pr.state != "open" {
                    settle(store, &pr, card, &format!("the pull request is {}", pr.state));
                } else if asked(store, card, p.id, pr.number).is_some_and(|a| a.head != pr.head_sha) {
                    settle(store, &pr, card, "a new commit was pushed");
                }
            }
            if !ship || pr.state != "open" || pr.draft {
                continue;
            }
            if super::review::due(&pr) {
                if let (Some(session), Some((round, text))) = (supervisor, safety::question(store, &pr)) {
                    raised += usize::from(ask(store, Card::Ci, &pr, session, round, text));
                }
                continue;
            }
            release_waiting(store, &pr);
            let Some(session) = supervisor else { continue };
            if let Some(text) = blocked(store, &pr) {
                raised += usize::from(ask(store, Card::Review, &pr, session, pr.review_asked, text));
            }
            if let Some(text) = merge_question(store, &pr) {
                raised += usize::from(ask(store, Card::Merge, &pr, session, 0, text));
            }
        }
    }
    raised
}

pub fn pickup(store: &Store) -> usize {
    let mut picked = 0;
    for p in store.projects().unwrap_or_default().into_iter().filter(|p| p.tracker.is_github()) {
        if !ships(store, p.id) || p.post_mode == PostMode::Off {
            continue;
        }
        for pr in store.pull_requests(p.id).unwrap_or_default() {
            if pr.state != "open" || pr.draft || pr.head_sha.is_empty() || pr.reviewed_sha.as_deref() != Some(pr.head_sha.as_str()) {
                continue;
            }
            let Some(row) = review_row(store, &pr).filter(|r| r.status == "done") else { continue };
            let payload: Value = serde_json::from_str(&row.payload).unwrap_or(Value::Null);
            let clean = outbox::review_event(&payload) == "comment"
                && payload.get("comments").and_then(Value::as_array).is_none_or(|c| c.is_empty())
                && payload.get("not_approved").is_none()
                && payload.get("sha").and_then(Value::as_str) == Some(pr.head_sha.as_str());
            if !clean {
                continue;
            }
            let key = format!("gh_pr_pickup_{}_{}_{}", p.id, pr.number, pr.head_sha);
            if store.setting(&key).ok().flatten().is_some() {
                continue;
            }
            if store.set_setting(&key, "1").is_ok() && store.ask_pr_review(p.id, pr.number).is_ok() {
                tracing::info!("asking for a new review of pull request #{} of project {}: it ended as a bare comment", pr.number, p.id);
                picked += 1;
            }
        }
    }
    picked
}

pub fn answer(store: &Store, gh: &str, session: SessionId, question: &str, choice: &str) -> Result<(), String> {
    let gone = || "that question is no longer waiting".to_string();
    let card = Card::ALL.into_iter().find(|c| question.starts_with(c.prefix())).ok_or_else(gone)?;
    let mut parts = question[card.prefix().len()..].splitn(3, '-');
    let project: Id = parts.next().and_then(|v| v.parse().ok()).ok_or_else(gone)?;
    let number: i64 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(gone)?;
    let pr = store.pull_request(project, number).map_err(|e| e.0)?.ok_or_else(gone)?;
    let a = asked(store, card, project, number)
        .filter(|a| a.answer.is_none() && a.session == Some(session) && question_id(card, &pr, a) == question)
        .ok_or_else(gone)?;
    if choice != card.yes() && choice != LEAVE {
        return Err(format!("answer {} or {LEAVE}", card.yes()));
    }
    if choice != LEAVE {
        if pr.head_sha != a.head && card != Card::Review {
            return Err("a new commit was pushed; it is reviewed first".into());
        }
        match card {
            Card::Merge => {
                let row = pr.review_row.ok_or("the review row is missing")?;
                store.outbox_set_approver(row, merge::OWNER).map_err(|e| e.0)?;
                merge::merge(store, gh, project, number, merge::OWNER)
                    .inspect_err(|e| tracing::warn!("the user's merge of pull request #{number} of project {project} failed: {e}"))?;
            }
            Card::Review => store.ask_pr_review(project, number).map_err(|e| e.0)?,
            Card::Ci => safety::allow(store, gh, &pr)
                .inspect_err(|e| tracing::warn!("the user's CI approval for pull request #{number} of project {project} failed: {e}"))?,
        }
    }
    close(store, card, &pr, a, choice);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::github::testing::Rig;
    use crate::titles::Target;
    use crate::titles::fake::{completion, listing_server};
    use agentbench_core::{ProjectPatch, Trust};

    fn rig(level: Automation) -> (Rig, SessionId) {
        let r = Rig::new(PostMode::Draft, "");
        r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(level)), ..Default::default() }).unwrap();
        let tree = r.store.main_worktree(r.project).unwrap().id;
        let chat = r.store.add_session(tree, "echo", "supervisor", None, None).unwrap().id;
        (r, chat)
    }

    async fn review(r: &Rig, number: i64, reply: &str) {
        let (url, _) = listing_server(serde_json::json!({"id": "high"}), vec![(200, completion(reply))]);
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
        assert_eq!(r.bodies().matches("\"APPROVE\"").count(), 3, "{}", r.bodies());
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
        assert_eq!(ended, [Stage::ChangesRequested, Stage::MergeAsked, Stage::Merged, Stage::Closed]);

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

    const CI: &str = "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n";

    async fn each_case(trust: Trust, reply: &str, checks: Option<&str>, ci: bool) -> (Rig, SessionId, i64) {
        let (r, chat) = if ci {
            let r = Rig::new(PostMode::Draft, CI);
            r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() }).unwrap();
            let tree = r.store.main_worktree(r.project).unwrap().id;
            let chat = r.store.add_session(tree, "echo", "supervisor", None, None).unwrap().id;
            (r, chat)
        } else {
            rig (Automation::Ship)
        };
        r.pr(9, "stranger", trust, &r.head);
        if let Some(c) = checks {
            r.checks(9, &r.head, &[c]);
        } else {
            r.checks(9, &r.head, &[]);
            r.put("suites.json", r#"{"total_count":1,"check_suites":[{"status":"completed","conclusion":"action_required"}]}"#);
        }
        review(&r, 9, reply).await;
        post(&r);
        (r, chat, 9)
    }

    #[tokio::test]
    async fn no_review_ends_as_a_bare_comment() {
        type Case = (&'static str, Trust, &'static str, Option<&'static str>, bool, &'static str, Stage, bool);
        let cases: Vec<Case> = vec![
            ("clean outside", Trust::Untrusted, CLEAN, Some("success"), false, "approve", Stage::MergeAsked, false),
            ("clean trusted", Trust::Trusted, CLEAN, Some("success"), false, "approve", Stage::MergeAsked, false),
            ("findings", Trust::Trusted, FINDING, Some("success"), false, "request_changes", Stage::ChangesRequested, false),
            ("no check run", Trust::Untrusted, CLEAN, None, true, "comment", Stage::NotApproved, true),
        ];
        for (name, trust, reply, checks, ci, event, _end, ask) in cases {
            let (r, chat, n) = each_case(trust, reply, checks, ci).await;
            let rows = r.reviews();
            assert_eq!(rows.len(), 1, "{name}");
            let payload: Value = serde_json::from_str(&rows[0].payload).unwrap();
            assert_eq!(payload["event"], event, "{name}");
            assert_eq!(rows[0].status, "done", "{name}: the server posted it");
            let bodies = r.bodies();
            if ask {
                assert!(!bodies.contains("REQUEST_CHANGES"), "{name}: nothing to change, so no change request: {bodies}");
            } else {
                assert!(!bodies.contains("\"event\":\"COMMENT\""), "{name}: posted as a bare comment: {bodies}");
            }
            if name == "no check run" {
                assert!(bodies.contains("waiting for approval to run"), "{name}: says why: {bodies}");
            }
            tick(&r.store, Some(chat));
            let got = stage(&r.store, &pr(&r, n));
            if ask {
                assert_ne!(got, Stage::ChangesRequested, "{name}");
            }
            assert_eq!(got, _end, "{name}");
            let listed = listed(&r.store, r.project).unwrap();
            assert_eq!(listed[0]["stage"], got.as_str(), "{name}: the listing shows the end state");
            let q = questions(&r, chat);
            if event == "approve" {
                assert!(q.iter().any(|(_, t, a)| a.is_none() && t.contains(&format!("#{}", n))), "{name}: the merge question is waiting: {q:?}");
            }
            if ask {
                assert!(
                    q.iter().any(|(id, t, a)| a.is_none() && id.starts_with(ASKQ_PREFIX) && t.contains("waiting for approval to run")),
                    "{name}: the review question is open with the reason: {q:?}"
                );
            }
        }
    }

    fn ci_on_main(r: &Rig, workflow: &str) {
        let dir = r.repo.join(".github/workflows");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ci.yml"), workflow).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&r.repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["add", "."]);
        git(&["commit", "-qm", "ci"]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_clean_review_that_cannot_approve_posts_a_comment_and_asks_the_user() {
        const ENV_FAIL: &str =
            "name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: PATH=/nonexistent pip install pytest\n";
        let cases: [(&str, bool, bool, &str); 3] = [
            ("checks awaiting approval", false, true, "waiting for approval to run"),
            ("a step could not run here", true, false, "could not run on the review machine"),
            ("no check result", false, false, "no GitHub check has run"),
        ];
        for (name, env_fail, awaiting, reason) in cases {
            let r = Rig::new(PostMode::Draft, ENV_FAIL);
            r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() }).unwrap();
            let tree = r.store.main_worktree(r.project).unwrap().id;
            let chat = r.store.add_session(tree, "echo", "supervisor", None, None).unwrap().id;
            ci_on_main(&r, ENV_FAIL);
            let trust = if env_fail { Trust::Trusted } else { Trust::Untrusted };
            r.pr(9, "stranger", trust, &r.head);
            r.checks(9, &r.head, &[]);
            if awaiting {
                r.put("suites.json", r#"{"total_count":1,"check_suites":[{"status":"completed","conclusion":"action_required"}]}"#);
            }
            review(&r, 9, CLEAN).await;
            post(&r);
            let body = r.bodies();
            assert!(!body.contains("REQUEST_CHANGES"), "{name}: nothing for the author to change: {body}");
            assert!(body.contains("\"event\":\"COMMENT\""), "{name}: the reason is posted as a comment: {body}");
            assert!(body.contains(reason), "{name}: says why in one sentence: {body}");
            tick(&r.store, Some(chat));
            let q = questions(&r, chat);
            assert!(
                q.iter().any(|(id, t, a)| a.is_none() && id.starts_with(ASKQ_PREFIX) && t.contains(reason)),
                "{name}: the question is open with the reason: {q:?}"
            );
            assert_eq!(tick(&r.store, Some(chat)), 0, "{name}: one question per head");
            assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::NotApproved, "{name}");
        }
        let r = Rig::new(PostMode::Draft, CI);
        r.store.update_project(r.project, &ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() }).unwrap();
        let tree = r.store.main_worktree(r.project).unwrap().id;
        let chat = r.store.add_session(tree, "echo", "supervisor", None, None).unwrap().id;
        ci_on_main(&r, CI);
        r.pr(9, "stranger", Trust::Untrusted, &r.head);
        r.checks(9, &r.head, &["failure"]);
        review(&r, 9, CLEAN).await;
        post(&r);
        let body = r.bodies();
        assert!(body.contains("REQUEST_CHANGES") && body.contains("checks failed"), "GitHub's checks failed, so a change request says why: {body}");
        tick(&r.store, Some(chat));
        assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::ChangesRequested);
        assert!(questions(&r, chat).is_empty(), "no question when GitHub's checks failed");
    }

    #[tokio::test]
    async fn a_review_that_ended_as_a_bare_comment_is_picked_up_once() {
        let (r, _) = rig(Automation::Ship);
        open(&r, 9, Trust::Untrusted);
        let payload = json!({"event": "comment", "comments": [], "sha": r.head, "merge": false, "change": ""}).to_string();
        let row = r
            .store
            .outbox_insert(&crate::store::NewOutbox {
                project_id: r.project,
                kind: "review",
                payload: &payload,
                status: "done",
                asked_by: "reviewer",
                trusted: false,
                number: 9,
                text: "Reviewed, no problems found.",
            })
            .unwrap();
        r.store.set_pr_review(r.project, 9, &r.head, "comment", row, 0).unwrap();
        assert!(!crate::github::review::due(&pr(&r, 9)), "the head is already reviewed");
        assert_eq!(pickup(&r.store), 1);
        assert!(crate::github::review::due(&pr(&r, 9)), "it is reviewed again");
        assert_eq!(pickup(&r.store), 0, "picked up once per head");
        assert_eq!(stage(&r.store, &pr(&r, 9)), Stage::WaitingReview);
    }
}
