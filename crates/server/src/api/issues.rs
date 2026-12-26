use super::*;

#[derive(Deserialize, Default)]
pub(super) struct IssuesQuery {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    project: Option<Id>,
    #[serde(default)]
    cursor: Option<Id>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    summary: bool,
    #[serde(default)]
    rows: Option<String>,
}

impl IssuesQuery {
    fn page(&self) -> Option<crate::store::IssuePage> {
        let paged = self.state.is_some() || self.project.is_some() || self.cursor.is_some() || self.limit.is_some() || self.offset.is_some() || self.summary;
        let default_limit = if self.offset.is_some() { i64::MAX as usize } else { agentbench_core::DONE_PAGE };
        paged.then(|| crate::store::IssuePage {
            state: self.state.as_deref().map(|s| agentbench_core::IssueState::parse(s).unwrap_or(agentbench_core::IssueState::Unknown)),
            project: self.project,
            cursor: self.cursor,
            limit: self.limit.unwrap_or(default_limit).clamp(1, i64::MAX as usize),
            offset: self.offset.unwrap_or(0),
            summary: self.summary,
        })
    }
}

pub fn has_label(issue: &agentbench_core::Issue, label: &str) -> bool {
    issue.labels.iter().any(|l| l.trim().eq_ignore_ascii_case(label.trim()))
}

pub(super) async fn issues(
    State(api): State<Api>,
    scope: Option<axum::Extension<SessionScope>>,
    headers: header::HeaderMap,
    uri: axum::http::Uri,
    Query(q): Query<IssuesQuery>,
) -> Result<Response, Failure> {
    let scope_key = scope.as_ref().map(|axum::Extension(SessionScope(p))| *p).unwrap_or(0);
    let query_key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        uri.query().unwrap_or("").hash(&mut h);
        h.finish()
    };
    let etag = strong_etag(&[&"i", &agentbench_core::API_VERSION, &api.runner.store().cursor()?, &scope_key, &format_args!("{query_key:x}")]);
    if let Some(res) = not_modified(&headers, &etag) {
        return Ok(res);
    }
    let body = issues_body(api, scope, q).await?;
    Ok(tagged(body.into_response(), &etag))
}

async fn issues_body(
    api: Api,
    scope: Option<axum::Extension<SessionScope>>,
    q: IssuesQuery,
) -> Reply<serde_json::Value> {
    if q.rows.as_deref().map(|r| r == "1" || r.eq_ignore_ascii_case("true")).unwrap_or(false) {
        let page = crate::store::IssuePage {
            state: q.state.as_deref().map(|s| agentbench_core::IssueState::parse(s).unwrap_or(agentbench_core::IssueState::Unknown)),
            project: q.project,
            cursor: q.cursor,
            limit: q.limit.unwrap_or(agentbench_core::DONE_PAGE),
            offset: 0,
            summary: true,
        };
        let rows: Vec<agentbench_core::IssueList> = api
            .runner
            .store()
            .issue_rows(&page)?
            .into_iter()
            .filter(|i| match q.label.as_deref().filter(|l| !l.trim().is_empty()) {
                Some(l) => has_label(&i.clone().into_issue(), l),
                None => true,
            })
            .filter(|i| match &scope {
                Some(axum::Extension(SessionScope(project))) => i.project_id == *project,
                None => true,
            })
            .collect();
        return Ok(Json(serde_json::to_value(rows).map_err(|e| StoreError(e.to_string()))?));
    }
    let mut all = match q.page() {
        Some(page) => api.runner.store().issue_page(&page)?,
        None => api.runner.store().issues()?,
    };
    if let Some(label) = q.label.as_deref().filter(|l| !l.trim().is_empty()) {
        all.retain(|i| has_label(i, label));
    }
    if let Some(axum::Extension(SessionScope(project))) = scope {
        all.retain(|i| i.project_id == project);
    }
    Ok(Json(serde_json::to_value(all).map_err(|e| StoreError(e.to_string()))?))
}

pub(super) async fn issue(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::Issue> {
    Ok(Json(api.runner.store().issue(id)?))
}

fn grantable(api: &Api, project: Id, level: Option<agentbench_core::ModelLevel>) -> Result<(), Failure> {
    let agent = crate::autopilot::worker_agent(api.runner.store());
    match level.and_then(|l| crate::models::barred(&api.runner, &agent, project, l.as_str())) {
        Some(hit) => Err(bad(hit.refusal())),
        None => Ok(()),
    }
}

pub(super) async fn add_issue(
    State(api): State<Api>,
    scope: Option<axum::Extension<SessionScope>>,
    Json(new): Json<NewIssue>,
) -> Reply<agentbench_core::Issue> {
    crate::parking::refuse(&new.labels).map_err(bad)?;
    if scope.is_some() {
        grantable(&api, new.project_id, agentbench_core::wanted_level(new.model_level, &new.labels))?;
    }
    let issue = api.runner.store().add_issue(&new)?;
    crate::work::note_estimate_later(api.runner.store(), &issue);
    changed(&api);
    Ok(Json(issue))
}

pub(super) async fn issue_work(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::work::IssueWork> {
    Ok(Json(api.runner.store().issue_work(id)?))
}

#[derive(serde::Deserialize, Default)]
pub(super) struct WorkParams {
    project: Option<Id>,
    label: Option<String>,
    model: Option<String>,
    since: Option<String>,
    goal: Option<String>,
    by: Option<String>,
    format: Option<String>,
}

pub(super) async fn work_summary(State(api): State<Api>, Query(p): Query<WorkParams>) -> Result<Response, Failure> {
    let now = crate::store::now();
    let since = match p.since.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(s) => Some(crate::work::parse_since(s, now).ok_or_else(|| bad(format!("cannot read since={s}; use 30m, 2h, 1d, 1w or a time in ms")))?),
        None => None,
    };
    let by = p.by.as_deref().unwrap_or("label");
    if !matches!(by, "label" | "model" | "goal" | "project" | "kind" | "all") {
        return Err(bad(format!("by is label, model, goal, project, kind or all, not {by}")));
    }
    let filter = crate::work::SummaryFilter { project: p.project, label: p.label, model: p.model, since, goal: p.goal };
    let summary = api.runner.store().work_summary(&filter, by)?;
    if p.format.as_deref() == Some("csv") {
        return Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8")], agentbench_core::work::summary_csv(&summary)).into_response());
    }
    Ok(Json(summary).into_response())
}

pub(super) async fn work_estimate(
    State(api): State<Api>,
    Json(q): Json<agentbench_core::work::EstimateQuery>,
) -> Reply<agentbench_core::work::Estimate> {
    Ok(Json(api.runner.store().work_estimate(&q)?))
}

pub(super) async fn update_issue(
    State(api): State<Api>,
    Path(id): Path<Id>,
    scope: Option<axum::Extension<SessionScope>>,
    Json(patch): Json<IssuePatch>,
) -> Reply<agentbench_core::Issue> {
    crate::parking::refuse(patch.labels.as_deref().unwrap_or_default()).map_err(bad)?;
    let before = api.runner.store().issue(id)?;
    if scope.is_some() {
        let wanted = agentbench_core::wanted_level(
            patch.model_level.unwrap_or(before.model_level),
            patch.labels.as_deref().unwrap_or(&before.labels),
        );
        grantable(&api, before.project_id, wanted.filter(|l| before.wanted_level() != Some(*l)))?;
    }
    let mut issue = api.runner.store().update_issue(id, &patch)?;
    if issue.state != before.state {
        issue = moved(&api, issue).await?;
    }
    changed(&api);
    Ok(Json(issue))
}

pub(super) async fn issue_deps(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    Ok(Json(deps_json(&api.runner.store().issue(id)?)))
}

pub(super) fn deps_json(i: &agentbench_core::Issue) -> serde_json::Value {
    json!({ "depends_on": i.depends_on, "waiting_on": i.waiting_on, "blocks": i.blocks })
}

pub(super) async fn set_issue_deps(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(deps): Json<Vec<Id>>,
) -> Reply<serde_json::Value> {
    api.runner.store().set_deps(id, &deps)?;
    changed(&api);
    Ok(Json(deps_json(&api.runner.store().issue(id)?)))
}

pub(super) async fn moved(
    api: &Api,
    issue: agentbench_core::Issue,
) -> Result<agentbench_core::Issue, Failure> {
    let store = api.runner.store();
    if store.setting("autorun")?.as_deref() != Some("1") {
        return Ok(issue);
    }
    match issue.state {
        IssueState::Review => {
            crate::tools::desktop_notice(
                "ready for review",
                &format!("#{} {}", issue.id, issue.title),
            );
            Ok(issue)
        }
        IssueState::Todo => {
            let running = store.sessions()?.into_iter().any(|s| {
                s.issue_id == Some(issue.id) && s.status != agentbench_core::SessionStatus::Stopped
            });
            if running {
                return Ok(issue);
            }
            let agent = store.setting("autorun_agent")?.unwrap_or_else(|| AUTORUN_AGENT.into());
            let new = NewSession {
                project_id: issue.project_id,
                agent,
                place: agentbench_core::Place::New { branch: String::new() },
                issue_id: Some(issue.id),
                ..Default::default()
            };
            match spawn(api, new).await {
                Ok(_) => Ok(store.update_issue(
                    issue.id,
                    &IssuePatch { state: Some(IssueState::Doing), ..Default::default() },
                )?),
                Err(e) => {
                    store.add_comment(
                        issue.id,
                        &agentbench_core::NewComment {
                            author: Some("agentbench".into()),
                            body: format!("auto-run could not start an agent: {}", e.1),
                        },
                    )?;
                    Ok(issue)
                }
            }
        }
        _ => Ok(issue),
    }
}

pub(super) async fn delete_issue(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    api.runner.store().delete_issue(id)?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn comments(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Comment>> {
    api.runner.store().issue(id)?;
    Ok(Json(api.runner.store().comments(id)?))
}

pub(super) async fn add_comment(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(new): Json<NewComment>,
) -> Reply<agentbench_core::Comment> {
    let c = api.runner.store().add_comment(id, &new)?;
    if new.author.as_deref().is_none_or(|a| a.trim().is_empty()) {
        crate::ledger::answered(api.runner.store(), id, &new.body);
    }
    changed(&api);
    Ok(Json(c))
}

pub(super) async fn start_issue(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(mut new): Json<NewSession>,
) -> Reply<agentbench_core::Session> {
    let issue = api.runner.store().issue(id)?;
    new.issue_id = Some(id);
    new.project_id = issue.project_id;
    let session = spawn(&api, new).await?;
    if issue.state != IssueState::Doing {
        api.runner.store().update_issue(
            id,
            &IssuePatch { state: Some(IssueState::Doing), ..Default::default() },
        )?;
        changed(&api);
    }
    Ok(Json(session))
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/issues", get(issues).post(add_issue))
        .route("/api/issues/{id}", get(issue).patch(update_issue).delete(delete_issue))
        .route("/api/issues/{id}/comments", get(comments).post(add_comment))
        .route("/api/issues/{id}/deps", get(issue_deps).put(set_issue_deps))
        .route("/api/issues/{id}/work", get(issue_work))
        .route("/api/work/summary", get(work_summary))
        .route("/api/work/estimate", post(work_estimate))
        .route("/api/issues/{id}/start", post(start_issue))
}
