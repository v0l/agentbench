use super::*;

pub(super) async fn supervisor_log(
    State(api): State<Api>,
    Query(p): Query<crate::supervisor_log::LogParams>,
) -> Reply<agentbench_core::SupervisorLog> {
    let q = p.query(crate::store::now()).map_err(bad)?;
    Ok(Json(crate::supervisor_log::list(api.runner.store(), &q)?))
}

pub(super) async fn supervisor_log_item(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::LogItem> {
    match api.runner.store().log_item(id)? {
        Some(i) => Ok(Json(i)),
        None => Err(Failure(StatusCode::NOT_FOUND, format!("log item {id} not found"))),
    }
}

pub(super) async fn supervisor_log_export(
    State(api): State<Api>,
    Query(p): Query<crate::supervisor_log::LogParams>,
) -> Result<Response, Failure> {
    let q = p.query(crate::store::now()).map_err(bad)?;
    let md = crate::supervisor_log::markdown(api.runner.store(), &q, crate::store::now())?;
    Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], md).into_response())
}

pub(super) async fn get_supervisor_log_settings(State(api): State<Api>) -> Reply<agentbench_core::LogSettings> {
    Ok(Json(crate::supervisor_log::settings(api.runner.store())))
}

pub(super) async fn put_supervisor_log_settings(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::LogSettings>,
) -> Reply<agentbench_core::LogSettings> {
    crate::supervisor_log::save(api.runner.store(), &body).map(Json).map_err(bad)
}

#[derive(Deserialize)]
pub(super) struct OpenSupervisor {
    agent: String,
}

pub(super) async fn open_supervisor(
    State(api): State<Api>,
    Json(open): Json<OpenSupervisor>,
) -> Reply<agentbench_core::Session> {
    let runner = api.runner.clone();
    let session = tokio::task::spawn_blocking(move || runner.open_supervisor(&open.agent))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(Failure::from)?;
    Ok(Json(session))
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/supervisor", post(open_supervisor))
        .route("/api/supervisor/log", get(supervisor_log))
        .route("/api/supervisor/log/export", get(supervisor_log_export))
        .route("/api/supervisor/log/{id}", get(supervisor_log_item))
        .route("/api/settings/supervisor-log", get(get_supervisor_log_settings).put(put_supervisor_log_settings))
}
