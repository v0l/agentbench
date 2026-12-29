use super::*;

#[derive(Deserialize, Default)]
pub(super) struct OutboxApprove {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct Paused {
    #[serde(default)]
    paused: bool,
}

pub(super) async fn outbox_list(State(api): State<Api>, Query(q): Query<OutboxQuery>) -> Reply<agentbench_core::OutboxList> {
    let store = api.runner.store();
    Ok(Json(agentbench_core::OutboxList {
        paused: crate::github::outbox::is_paused(store),
        items: crate::github::outbox::linked(store, q.project)?,
    }))
}

#[derive(Deserialize, Default)]
pub(super) struct OutboxQuery {
    #[serde(default)]
    project: Option<Id>,
}

pub(super) async fn webhook_secret(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::WebhookSecret> {
    let made = crate::github::webhook::rotate(api.runner.store(), id).map_err(bad)?;
    changed(&api);
    Ok(Json(made))
}

pub(super) async fn webhook_create(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    let store = api.runner.store().clone();
    let done = tokio::task::spawn_blocking(move || crate::github::webhook::create(&store, &crate::github::gh_program(), id))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(bad)?;
    Ok(Json(done))
}

pub(super) fn github_settings_now(store: &crate::store::Store) -> agentbench_core::GithubSettings {
    agentbench_core::GithubSettings {
        poll_secs: Some(crate::github::poll_secs(store)),
        webhook_base: crate::github::webhook::base(store),
        model: Some(crate::github::model_name(store)),
    }
}

pub(super) async fn get_github_settings(State(api): State<Api>) -> Reply<agentbench_core::GithubSettings> {
    Ok(Json(github_settings_now(api.runner.store())))
}

pub(super) async fn put_github_settings(State(api): State<Api>, Json(s): Json<agentbench_core::GithubSettings>) -> Reply<agentbench_core::GithubSettings> {
    let store = api.runner.store();
    if let Some(p) = s.poll_secs {
        if p < 5 {
            return Err(bad("the poll interval is at least 5 seconds"));
        }
        store.set_setting(crate::github::POLL_SETTING, &p.to_string())?;
    }
    if let Some(m) = s.model {
        store.set_setting(crate::github::MODEL_SETTING, m.trim())?;
    }
    if let Some(b) = s.webhook_base {
        let b = b.trim();
        if !b.is_empty() && !(b.starts_with("https://") || b.starts_with("http://")) {
            return Err(bad("the webhook base is an http or https address"));
        }
        store.set_setting(crate::github::webhook::BASE_SETTING, b)?;
    }
    changed(&api);
    Ok(Json(github_settings_now(store)))
}

pub(super) async fn github_webhook(State(api): State<Api>, Path(id): Path<Id>, headers: HeaderMap, body: axum::body::Bytes) -> StatusCode {
    use crate::github::webhook::{Delivery, Received, receive};
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (event, delivery, signature) = (header("x-github-event"), header("x-github-delivery"), header("x-hub-signature-256"));
    let store = api.runner.store().clone();
    let (again, name, bytes) = (api.clone(), event.clone().unwrap_or_default(), body.clone());
    let got = tokio::task::spawn_blocking(move || {
        let d = Delivery { event: event.as_deref(), id: delivery.as_deref(), signature: signature.as_deref(), body: &body };
        receive(&store, &crate::github::gh_program(), id, &d, crate::store::now())
    })
    .await;
    match got {
        Ok(Received::Unauthorized) => StatusCode::UNAUTHORIZED,
        Ok(Received::Refetched) => {
            changed(&api);
            if let Some(target) = crate::github::target(&api.runner) {
                tokio::spawn(async move {
                    let store = again.runner.store().clone();
                    let gh = crate::github::gh_program();
                    match crate::github::webhook::label_new_issue(&store, &gh, &target, id, &name, &bytes, crate::store::now()).await {
                        Ok(true) => changed(&again),
                        Ok(false) => {}
                        Err(e) => tracing::warn!("tags and priority for a delivery to project {id} failed: {e}"),
                    }
                });
            } else {
                tracing::warn!("no model is set, so a delivery to project {id} gets no tags or priority");
            }
            StatusCode::NO_CONTENT
        }
        Ok(Received::Ignored(_)) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(super) async fn outbox_approve(State(api): State<Api>, Path(id): Path<Id>, body: Option<Json<OutboxApprove>>) -> Reply<serde_json::Value> {
    let text = body.and_then(|b| b.0.text);
    crate::github::outbox::approve(api.runner.store(), id, text.as_deref(), "user").map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "approved": id })))
}

pub(super) async fn outbox_approve_all(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    let done = crate::github::outbox::approve_all(api.runner.store(), id, "user").map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "approved": done })))
}

pub(super) async fn outbox_reject(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    crate::github::outbox::reject(api.runner.store(), id).map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "rejected": id })))
}

pub(super) async fn github_pause(State(api): State<Api>, body: Option<Json<Paused>>) -> Reply<serde_json::Value> {
    let paused = body.map(|b| b.0.paused).unwrap_or(true);
    crate::github::outbox::set_paused(api.runner.store(), paused).map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "paused": paused })))
}

pub(super) async fn pulls_list(State(api): State<Api>, Path(id): Path<Id>) -> Reply<Vec<serde_json::Value>> {
    Ok(Json(crate::github::ship::listed(api.runner.store(), id)?))
}

pub(super) async fn pull_review(State(api): State<Api>, Path((id, number)): Path<(Id, i64)>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    store.pull_request(id, number)?.ok_or_else(|| Failure(StatusCode::NOT_FOUND, format!("no mirrored pull request #{number}")))?;
    store.ask_pr_review(id, number)?;
    changed(&api);
    Ok(Json(json!({ "review_asked": number })))
}

pub(super) async fn pull_merge(State(api): State<Api>, Path((id, number)): Path<(Id, i64)>) -> Reply<serde_json::Value> {
    let store = api.runner.store().clone();
    let done = tokio::task::spawn_blocking(move || {
        crate::github::merge::merge(&store, &crate::github::gh_program(), id, number, crate::github::merge::OWNER)
    })
    .await
    .map_err(|e| bad(e.to_string()))?
    .map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "merged": number, "result": done })))
}

pub(super) async fn github_sync_now(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::GithubStatus> {
    let store = api.runner.store().clone();
    let project = store.project(id)?;
    if !project.tracker.is_github() {
        return Err(bad("this project does not use GitHub"));
    }
    let s = store.clone();
    tokio::task::spawn_blocking(move || {
        crate::github::sync_project(&s, &crate::github::gh_program(), id, crate::store::now(), true)
    })
    .await
    .map_err(|e| bad(e.to_string()))?;
    changed(&api);
    github_status(State(api), Path(id)).await
}

pub(super) async fn github_status(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::GithubStatus> {
    let store = api.runner.store().clone();
    let project = store.project(id)?;
    let last_sync = store.setting(&format!("github_last_sync_{id}")).ok().flatten().and_then(|v| v.parse().ok());
    let status = tokio::task::spawn_blocking(move || {
        crate::github::status(&store, &crate::github::gh_program(), &project, last_sync)
    })
    .await
    .map_err(|e| bad(e.to_string()))?;
    Ok(Json(status))
}

async fn github_issues(State(api): State<Api>, Query(q): Query<OutboxQuery>) -> Reply<agentbench_core::GithubIssueList> {
    let items = crate::github::outside::rows(api.runner.store(), q.project)?;
    Ok(Json(agentbench_core::GithubIssueList { items }))
}

#[derive(serde::Deserialize)]
struct Decision {
    #[serde(default)]
    work: bool,
}

async fn github_issue_decide(State(api): State<Api>, Path(id): Path<Id>, Json(d): Json<Decision>) -> Reply<agentbench_core::GithubIssueList> {
    let store = api.runner.store();
    crate::github::outside::decide(store, id, d.work).map_err(bad)?;
    let project = store.issue(id)?.project_id;
    changed(&api);
    Ok(Json(agentbench_core::GithubIssueList { items: crate::github::outside::rows(store, Some(project))? }))
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/projects/{id}/github", get(github_status))
        .route("/api/projects/{id}/github/webhook", post(webhook_secret))
        .route("/api/projects/{id}/outbox/approve-all", post(outbox_approve_all))
        .route("/api/projects/{id}/github/webhook/create", post(webhook_create))
        .route("/api/settings/github", get(get_github_settings).put(put_github_settings))
        .route("/api/projects/{id}/github/sync", post(github_sync_now))
        .route("/api/projects/{id}/pulls", get(pulls_list))
        .route("/api/projects/{id}/pulls/{number}/review", post(pull_review))
        .route("/api/projects/{id}/pulls/{number}/merge", post(pull_merge))
        .route("/api/outbox", get(outbox_list))
        .route("/api/outbox/{id}/approve", post(outbox_approve))
        .route("/api/outbox/{id}/reject", post(outbox_reject))
        .route("/api/github/pause", post(github_pause))
        .route("/api/github/issues", get(github_issues))
        .route("/api/github/issues/{id}", post(github_issue_decide))
}
