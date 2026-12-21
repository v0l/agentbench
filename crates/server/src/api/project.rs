use super::*;

pub(super) async fn list_projects(State(api): State<Api>, scope: Option<axum::Extension<SessionScope>>) -> Reply<Vec<agentbench_core::Project>> {
    let only = scope.map(|axum::Extension(SessionScope(project))| project);
    Ok(Json(
        api.runner
            .store()
            .projects()?
            .into_iter()
            .filter(|p| !p.supervisor && only.is_none_or(|id| p.id == id))
            .collect(),
    ))
}

pub(super) async fn add_project(
    State(api): State<Api>,
    Json(new): Json<NewProject>,
) -> Reply<agentbench_core::Project> {
    let store = api.runner.store().clone();
    let project = tokio::task::spawn_blocking(move || {
        if new.folder {
            return projects::add_folder(&store, std::path::Path::new(new.path.trim()), new.name.as_deref());
        }
        projects::add(
            &store,
            std::path::Path::new(new.path.trim()),
            new.name.as_deref(),
            new.create,
        )
    })
    .await
    .map_err(|e| bad(e.to_string()))??;
    changed(&api);
    Ok(Json(project))
}

pub(super) async fn update_project(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(patch): Json<ProjectPatch>,
) -> Reply<agentbench_core::Project> {
    let project = crate::autopilot::set_project(api.runner.store(), id, &patch)?;
    changed(&api);
    Ok(Json(project))
}

#[derive(Deserialize, Default)]
pub(super) struct PauseBody {
    #[serde(default)]
    reason: Option<String>,
}

pub(super) async fn pause_project(
    State(api): State<Api>,
    Path(id): Path<Id>,
    body: Option<Json<PauseBody>>,
) -> Reply<agentbench_core::Project> {
    let reason = body.and_then(|b| b.0.reason).filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "paused by the user".into());
    let project = api.runner.store().pause_project(id, &reason, "user")?;
    changed(&api);
    Ok(Json(project))
}

pub(super) async fn resume_project(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::Project> {
    api.runner.store().resume_project(id, "the user resumed it")?;
    changed(&api);
    Ok(Json(api.runner.store().project(id)?))
}

pub(super) async fn project_icon(State(api): State<Api>, Path(id): Path<Id>) -> Result<Response, Failure> {
    let project = api.runner.store().project(id)?;
    let path = std::path::PathBuf::from(project.path);
    let found = tokio::task::spawn_blocking(move || crate::projects::icon(&path))
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let Some((mime, bytes)) = found else {
        return Err(Failure(StatusCode::NOT_FOUND, "no icon".into()));
    };
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, mime.to_string()),
            (axum::http::header::CACHE_CONTROL, "private, max-age=600".to_string()),
        ],
        bytes,
    )
        .into_response())
}

pub(super) async fn delete_project(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    for s in api.runner.store().sessions()?.iter().filter(|s| s.project_id == id) {
        api.runner.interrupt_by(s.id, crate::runner::StopBy::User);
    }
    api.runner.store().delete_project(id)?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn sync_project(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Worktree>> {
    let store = api.runner.store().clone();
    let moved = tokio::task::spawn_blocking(move || projects::sync(&store, id, None))
        .await
        .map_err(|e| bad(e.to_string()))??;
    if moved {
        changed(&api);
    }
    Ok(Json(api.runner.store().worktrees(Some(id))?))
}

pub(super) async fn list_notes(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::NoteHistory>> {
    let store = api.runner.store();
    store.project(id)?;
    let current = store.notes(id)?;
    let mut out = Vec::new();
    for topic in store.note_topics(id)? {
        let body = current.iter().find(|(t, _)| *t == topic).map(|(_, b)| b.clone());
        out.push(agentbench_core::NoteHistory { topic, current: body, versions: Vec::new() });
    }
    Ok(Json(out))
}

#[derive(serde::Deserialize)]
pub(super) struct RestoreNote {
    version: Id,
}

pub(super) async fn restore_note(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(req): Json<RestoreNote>,
) -> Reply<()> {
    api.runner.store().restore_note(id, req.version)?;
    changed(&api);
    Ok(Json(()))
}

pub(super) async fn list_prompts(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::prompts::Template>> {
    let project = api.runner.store().project(id)?;
    let home = dirs::home_dir().unwrap_or_default();
    Ok(Json(agentbench_core::prompts::load(&home, Some(std::path::Path::new(&project.path)))))
}

pub(super) async fn get_vision(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Option<agentbench_core::Vision>> {
    let store = api.runner.store();
    store.project(id)?;
    Ok(Json(store.vision(id)?))
}

pub(super) async fn put_vision(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(body): Json<agentbench_core::VisionBody>,
) -> Reply<agentbench_core::Vision> {
    let v = api.runner.store().set_vision(id, body, "user")?;
    changed(&api);
    Ok(Json(v))
}

pub(super) async fn vision_history(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Vision>> {
    let store = api.runner.store();
    store.project(id)?;
    Ok(Json(store.vision_versions(id)?))
}

#[derive(serde::Deserialize)]
pub(super) struct RestoreVision {
    version: Id,
}

pub(super) async fn restore_vision(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(req): Json<RestoreVision>,
) -> Reply<agentbench_core::Vision> {
    let store = api.runner.store();
    let old = store
        .vision_versions(id)?
        .into_iter()
        .find(|v| v.id == req.version)
        .ok_or_else(|| bad(format!("no vision version {}", req.version)))?;
    let v = store.set_vision(id, old.body, "user")?;
    changed(&api);
    Ok(Json(v))
}

pub(super) async fn list_worktrees(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Worktree>> {
    api.runner.store().project(id)?;
    Ok(Json(api.runner.store().worktrees(Some(id))?))
}

pub(super) async fn add_worktree(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(new): Json<NewWorktree>,
) -> Reply<agentbench_core::Worktree> {
    let store = api.runner.store().clone();
    let w = tokio::task::spawn_blocking(move || {
        projects::add_worktree(&store, id, &new.branch, new.base.as_deref())
    })
    .await
    .map_err(|e| bad(e.to_string()))??;
    changed(&api);
    Ok(Json(w))
}

#[derive(Deserialize)]
pub(super) struct Force {
    #[serde(default)]
    force: bool,
}

pub(super) async fn remove_worktree(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Query(q): Query<Force>,
) -> Result<StatusCode, Failure> {
    let busy = api
        .runner
        .store()
        .sessions()?
        .into_iter()
        .any(|s| s.worktree_id == id && api.runner.is_running(s.id));
    if busy {
        return Err(Failure(StatusCode::CONFLICT, "a session is working in this worktree".into()));
    }
    let store = api.runner.store().clone();
    tokio::task::spawn_blocking(move || projects::remove_worktree(&store, id, q.force))
        .await
        .map_err(|e| bad(e.to_string()))??;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/projects", get(list_projects).post(add_project))
        .route("/api/projects/{id}", delete(delete_project).patch(update_project))
        .route("/api/projects/{id}/sync", post(sync_project))
        .route("/api/projects/{id}/pause", post(pause_project))
        .route("/api/projects/{id}/resume", post(resume_project))
        .route("/api/projects/{id}/notes", get(list_notes))
        .route("/api/projects/{id}/prompts", get(list_prompts))
        .route("/api/projects/{id}/notes/restore", post(restore_note))
        .route("/api/projects/{id}/vision", get(get_vision).put(put_vision))
        .route("/api/projects/{id}/vision/versions", get(vision_history))
        .route("/api/projects/{id}/vision/restore", post(restore_vision))
        .route("/api/projects/{id}/icon", get(project_icon))
        .route("/api/projects/{id}/worktrees", get(list_worktrees).post(add_worktree))
        .route("/api/worktrees/{id}", delete(remove_worktree))
}
