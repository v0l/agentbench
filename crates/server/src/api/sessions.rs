use super::*;

pub(super) async fn sessions(State(api): State<Api>, scope: Option<axum::Extension<SessionScope>>) -> Reply<Vec<agentbench_core::Session>> {
    let mut all = api.runner.store().sessions()?;
    if let Some(axum::Extension(SessionScope(project))) = scope {
        all.retain(|s| s.project_id == project);
    }
    Ok(Json(api.runner.with_queued(all)))
}

pub(super) async fn session(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<agentbench_core::Session> {
    let session = api.runner.store().session(id)?;
    Ok(Json(api.runner.with_queued(vec![session]).remove(0)))
}

pub(super) async fn rename_session(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    scope: Option<axum::Extension<SessionScope>>,
    Json(patch): Json<agentbench_core::SessionPatch>,
) -> Reply<agentbench_core::Session> {
    let by_session = scope.is_some();
    if let Some(title) = &patch.title {
        api.runner.store().set_title(id, title, true)?;
        changed(&api);
    }
    if let Some(on) = patch.queue_system {
        api.runner.store().set_queue_system(id, on)?;
        changed(&api);
    }
    if let Some(model) = &patch.model {
        if by_session {
            let session = api.runner.store().session(id)?;
            let level = model.as_deref().unwrap_or_default().trim().to_string();
            if let Some(hit) = crate::models::barred(&api.runner, &session.agent, session.project_id, &level) {
                return Err(bad(hit.refusal()));
            }
        }
        let (session, _) = api.runner.set_session_model(id, model.as_deref().unwrap_or_default()).map_err(bad)?;
        let _ = session;
        changed(&api);
    }
    if let Some(effort) = &patch.effort {
        let effort = effort.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_lowercase);
        if let Some(e) = &effort
            && !agentbench_core::EFFORTS.contains(&e.as_str())
        {
            return Err(crate::api::bad(format!("effort is one of {}", agentbench_core::EFFORTS.join(", "))));
        }
        api.runner.store().set_effort(id, effort.as_deref())?;
        changed(&api);
    }
    let session = api.runner.store().session(id)?;
    Ok(Json(api.runner.with_queued(vec![session]).remove(0)))
}

pub(super) async fn spawn(api: &Api, new: NewSession) -> Result<agentbench_core::Session, Failure> {
    let runner = api.runner.clone();
    tokio::task::spawn_blocking(move || runner.start_session(new))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(Failure::from)
}

pub(super) async fn add_session(
    State(api): State<Api>,
    Json(new): Json<NewSession>,
) -> Reply<agentbench_core::Session> {
    Ok(Json(spawn(&api, new).await?))
}

pub(super) async fn delete_session(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Result<StatusCode, Failure> {
    api.runner.interrupt_by(id, crate::runner::StopBy::User);
    api.runner.end(id);
    let tree = api.runner.store().session(id).map(|s| s.worktree_id);
    api.runner.store().delete_session(id)?;
    if let Ok(tree) = tree {
        let _ = crate::projects::tidy_worktree(api.runner.store(), tree, false, None);
    }
    let _ = std::fs::remove_dir_all(crate::runner::attachment_dir(id));
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct After {
    #[serde(default)]
    after: Id,
    before: Option<Id>,
    limit: Option<usize>,
}

pub(super) async fn messages(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Query(q): Query<After>,
) -> Reply<Vec<agentbench_core::Message>> {
    api.runner.store().session(id)?;
    let mut rows = match (q.limit, q.before) {
        (None, None) => api.runner.store().messages(id, q.after)?,
        (limit, before) => api.runner.store().messages_page(
            id,
            q.after,
            before,
            limit.unwrap_or(usize::MAX >> 1),
        )?,
    };
    let ids: Vec<Id> = rows.iter().map(|m| m.id).collect();
    let linked = api.runner.store().client_ids_of(id, &ids)?;
    for row in &mut rows {
        if let Some(c) = linked.get(&row.id) {
            row.client_ids = c.clone();
        }
        if let agentbench_core::Entry::Wire { messages } = &mut row.entry {
            for sent in messages {
                strip_inline_images(&mut sent.message);
            }
        }
    }
    Ok(Json(rows))
}

#[derive(Deserialize)]
pub(super) struct SearchParams {
    #[serde(default)]
    q: String,
    project: Option<Id>,
}

pub(super) async fn search(
    State(api): State<Api>,
    Query(p): Query<SearchParams>,
) -> Reply<agentbench_core::SearchResults> {
    let store = api.runner.store().clone();
    let found = tokio::task::spawn_blocking(move || crate::search::search(&store, &p.q, p.project))
        .await
        .map_err(|e| bad(e.to_string()))??;
    Ok(Json(found))
}

pub(super) fn strip_inline_images(message: &mut serde_json::Value) {
    let Some(parts) = message["content"].as_array_mut() else {
        return;
    };
    for part in parts.iter_mut().filter(|p| p["type"] == "image_url") {
        let url = &mut part["image_url"]["url"];
        if url.as_str().is_some_and(|u| u.starts_with("data:")) {
            *url = serde_json::Value::String("data:omitted".into());
        }
    }
}

pub(super) async fn send(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(msg): Json<SendMessage>,
) -> Result<(StatusCode, Json<agentbench_core::SendAck>), Failure> {
    let session = api.runner.store().session(id)?;
    api.runner.check_session_dir(&session).map_err(|e| bad(e.0))?;
    let duplicate = match msg.client_id.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => api.runner.store().client_send_seen(id, c)?,
        None => false,
    };
    if duplicate {
        let client_id = msg.client_id.as_deref().map(str::trim).unwrap_or_default();
        return Ok((StatusCode::ACCEPTED, Json(settled(api.runner.store(), id, client_id)?)));
    }
    crate::autopilot::mark_human(api.runner.store(), &session);
    api.runner
        .send_reply(&session, &msg.text, &msg.attachments, msg.voice, msg.reply_to, msg.client_id.as_deref())
        .map_err(|e| if e.is_missing() { bad(e.0) } else { Failure(StatusCode::CONFLICT, e.0) })?;
    crate::process::correction(api.runner.store(), &session, &msg.text);
    Ok((StatusCode::ACCEPTED, Json(agentbench_core::SendAck::default())))
}

fn settled(store: &crate::store::Store, id: SessionId, client_id: &str) -> Result<agentbench_core::SendAck, Failure> {
    let mut ack = agentbench_core::SendAck { duplicate: true, ..Default::default() };
    let Some(row) = store.client_send_message(id, client_id)? else { return Ok(ack) };
    match store.message_row(id, row).map(|m| m.entry) {
        Ok(agentbench_core::Entry::Notice { text }) => {
            let why = text.split(':').next().unwrap_or_default();
            ack.not_sent = Some(if why.starts_with(agentbench_core::NOT_SENT) {
                why.to_string()
            } else {
                format!("{}, {why}", agentbench_core::NOT_SENT)
            });
        }
        _ => ack.delivered = true,
    }
    Ok(ack)
}

pub(super) async fn answer(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(a): Json<Answer>,
) -> Result<StatusCode, Failure> {
    let session = api.runner.store().session(id)?;
    let mut answers: Vec<String> = a.answers.iter().map(|s| s.trim().to_string()).collect();
    if answers.is_empty() {
        answers.push(a.answer.trim().to_string());
    }
    if answers.iter().all(|s| s.is_empty()) {
        return Err(bad("an answer is needed"));
    }
    crate::autopilot::mark_human(api.runner.store(), &session);
    if crate::github::ship::is_card(&a.question) {
        let store = api.runner.store().clone();
        let (question, choice) = (a.question.clone(), answers[0].clone());
        tokio::task::spawn_blocking(move || crate::github::ship::answer(&store, &crate::github::gh_program(), id, &question, &choice))
            .await
            .map_err(|e| bad(e.to_string()))?
            .map_err(|e| Failure(StatusCode::CONFLICT, e))?;
        api.runner.changed.notify_waiters();
        return Ok(StatusCode::ACCEPTED);
    }
    api.runner.answer(id, &a.question, answers).map_err(|e| Failure(StatusCode::CONFLICT, e.0))?;
    Ok(StatusCode::ACCEPTED)
}

pub(super) async fn attachment(
    State(api): State<Api>,
    Path((id, file)): Path<(SessionId, Id)>,
) -> Result<Response, Failure> {
    let (a, data) = api.runner.store().session_attachment(id, file)?;
    let disposition = format!("inline; filename=\"{}\"", a.name.replace(['"', '\\'], "_"));
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, a.mime),
            (axum::http::header::CONTENT_DISPOSITION, disposition),
            (axum::http::header::CACHE_CONTROL, "private, max-age=31536000, immutable".into()),
        ],
        data,
    )
        .into_response())
}

pub(super) async fn put_session_cap(State(api): State<Api>, Path(id): Path<SessionId>) -> Reply<Vec<agent_core::cap::Usage>> {
    api.runner.store().session(id)?;
    Ok(Json(agent_core::cap::usage()))
}

pub(super) async fn release(State(api): State<Api>, Path(id): Path<SessionId>) -> Reply<agentbench_core::Session> {
    let store = api.runner.store();
    store.session(id)?;
    crate::autopilot::release(store, id, "user")?;
    changed(&api);
    Ok(Json(store.session(id)?))
}

pub(super) async fn adopt(State(api): State<Api>, Path(id): Path<SessionId>) -> Reply<agentbench_core::Session> {
    let store = api.runner.store();
    let session = store.session(id)?;
    let supervisor = api
        .runner
        .supervisor_session()
        .ok_or_else(|| bad("there is no supervisor chat to hand it to"))?;
    if session.project_id == supervisor.project_id {
        return Err(bad("the supervisor chat cannot be handed to itself"));
    }
    crate::autopilot::adopt(store, id, supervisor.id)?;
    changed(&api);
    Ok(Json(store.session(id)?))
}

pub(super) async fn interrupt(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<agentbench_core::Interrupted> {
    api.runner.store().session(id)?;
    let queued = api.runner.interrupt_returning_queued(id, crate::runner::StopBy::User);
    let interrupted = queued.is_some();
    let (queued, queued_ids) = queued.unwrap_or_default();
    Ok(Json(agentbench_core::Interrupted { interrupted, queued, queued_ids }))
}

#[derive(Deserialize)]
pub(super) struct Rewind {
    message_id: Id,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    attachments: Vec<agentbench_core::Upload>,
    #[serde(default)]
    keep_attachments: bool,
}

pub(super) async fn open_messages(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<Vec<agentbench_core::OpenMessage>> {
    api.runner.store().session(id)?;
    Ok(Json(crate::replies::open_list(api.runner.store(), id)))
}

pub(super) async fn close_message(
    State(api): State<Api>,
    Path((id, mid)): Path<(SessionId, Id)>,
) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let row = store.message_row(id, mid).map_err(|e| Failure(StatusCode::NOT_FOUND, e.0))?;
    let reply = agentbench_core::Reply { to: mid, status: agentbench_core::ReplyStatus::Answered, issue: None, due: None };
    store.set_reply_if_none(row.id, &reply)?;
    changed(&api);
    Ok(Json(json!({ "closed": mid })))
}

pub(super) async fn queued_messages(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    store.session(id).map_err(|e| Failure(StatusCode::NOT_FOUND, e.0))?;
    let unread = store.unread_client_sends(id)?;
    Ok(Json(unread.into_iter().map(|(client_id, created_at)| json!({ "client_id": client_id, "created_at": created_at })).collect()))
}

pub(super) async fn discard_message(
    State(api): State<Api>,
    Path((id, mid)): Path<(SessionId, String)>,
) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    store.session(id).map_err(|e| Failure(StatusCode::NOT_FOUND, e.0))?;
    if let Ok(row_id) = mid.parse::<Id>()
        && store.message_row(id, row_id).is_ok()
    {
        tracing::info!("discard of message {row_id} of session {id} refused: the turn already read it");
        return Err(Failure(StatusCode::CONFLICT, agentbench_core::ALREADY_READ.into()));
    }
    if let Some(row) = store.client_send_message(id, &mid)? {
        let unread = store
            .message_row(id, row)
            .is_ok_and(|m| matches!(m.entry, agentbench_core::Entry::Notice { .. }));
        if unread {
            tracing::info!("discard of message {mid} of session {id}: it was never sent");
            return Ok(Json(json!({ "discarded": mid })));
        }
        tracing::info!("discard of message {mid} of session {id} refused: the turn already read it (row {row})");
        return Err(Failure(StatusCode::CONFLICT, agentbench_core::ALREADY_READ.into()));
    }
    if api.runner.discard_queued(id, &mid) {
        changed(&api);
        return Ok(Json(json!({ "discarded": mid })));
    }
    tracing::info!("discard of message {mid} of session {id}: nothing queued under that id");
    Err(Failure(StatusCode::NOT_FOUND, "no queued message with that id".into()))
}

pub(super) async fn rewind(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(req): Json<Rewind>,
) -> Reply<serde_json::Value> {
    let session = api.runner.store().session(id).map_err(|e| Failure(StatusCode::NOT_FOUND, e.0))?;
    crate::autopilot::mark_human(api.runner.store(), &session);
    let refused = |e: crate::store::StoreError| {
        let status = if e.is_missing() { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT };
        Failure(status, e.0)
    };
    let mut attachments = req.attachments;
    if req.keep_attachments {
        attachments.extend(api.runner.uploads_of(id, req.message_id).map_err(refused)?);
    }
    let rewound = api.runner.rewind(id, req.message_id, req.text.as_deref(), &attachments).map_err(refused)?;
    changed(&api);
    Ok(Json(json!({ "rewound": rewound })))
}

pub(super) async fn terminal_screen(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<agentbench_core::Screen> {
    let s = api.runner.store().session(id)?;
    api.runner
        .terminals
        .open(id, std::path::Path::new(&s.cwd), None)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    api.runner
        .terminals
        .screen(id)
        .map(Json)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "no terminal".into()))
}

pub(super) async fn terminal_input(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(input): Json<agentbench_core::TerminalInput>,
) -> Result<StatusCode, Failure> {
    api.runner.store().session(id)?;
    let t = &api.runner.terminals;
    if input.rows > 0 && input.cols > 0 {
        t.resize(id, input.rows, input.cols).map_err(bad)?;
    }
    if !input.data.is_empty() {
        t.write(id, input.data.as_bytes()).map_err(bad)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn terminal_close(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Result<StatusCode, Failure> {
    api.runner.store().session(id)?;
    api.runner.terminals.close(id);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn jobs(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<Vec<agentbench_core::Job>> {
    api.runner.store().session(id)?;
    Ok(Json(api.runner.jobs(id)))
}

pub(super) async fn kill_job(
    State(api): State<Api>,
    Path((id, handle)): Path<(SessionId, String)>,
) -> Reply<serde_json::Value> {
    api.runner.store().session(id)?;
    api.runner.kill_job(id, &handle).await.map_err(|e| Failure(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/sessions", get(sessions).post(add_session))
        .route("/api/sessions/{id}", get(session).patch(rename_session).delete(delete_session))
        .route("/api/sessions/{id}/messages", get(messages).post(send))
        .route("/api/sessions/{id}/queued-messages", get(queued_messages))
        .route("/api/sessions/{id}/open-messages", get(open_messages))
        .route("/api/sessions/{id}/messages/{mid}/close", post(close_message))
        .route("/api/sessions/{id}/messages/{mid}", axum::routing::delete(discard_message))
        .route("/api/search", get(search))
        .route("/api/sessions/{id}/interrupt", post(interrupt))
        .route("/api/sessions/{id}/rewind", post(rewind))
        .route("/api/sessions/{id}/release", post(release))
        .route("/api/sessions/{id}/cap", put(put_session_cap))
        .route("/api/sessions/{id}/adopt", post(adopt))
        .route( "/api/sessions/{id}/terminal", get(terminal_screen).post(terminal_input).delete(terminal_close), )
        .route("/api/sessions/{id}/jobs", get(jobs))
        .route("/api/sessions/{id}/jobs/{handle}/kill", post(kill_job))
        .route("/api/sessions/{id}/answer", post(answer))
        .route("/api/sessions/{id}/attachments/{file}", get(attachment))
}
