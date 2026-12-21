use crate::projects;
use crate::runner::Runner;
use crate::store::StoreError;
use agentbench_core::{
    Answer, ApiError, Id, IssuePatch, IssueState, NewComment, NewIssue, NewProject, NewSession,
    NewWorktree, Overview, ProjectPatch, SendMessage, SessionId,
};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

mod routes;
mod timing;

pub use routes::{RouteRow, table};
pub use timing::{measure, refuse_live_store, routes_json, routes_text, timing_json, timing_text};

pub fn timing_runs() -> usize {
    timing::RUNS
}

mod admin;
mod audio;
mod autopilot;
mod github;
mod issues;
mod layers;
mod nodes;
mod onboarding;
mod overview;
mod project;
mod sessions;
mod settings;
mod supervisor;

pub use admin::watch_worktrees;
pub use issues::has_label;

use github::*;
use issues::*;
use layers::*;
use nodes::*;
use overview::*;
use sessions::*;
use settings::*;

#[cfg(all(test, unix))]
mod tests;

const LONG_POLL: Duration = Duration::from_secs(25);

#[derive(Clone)]
pub struct Api {
    pub runner: Runner,
    pub token: String,
    pub model: Option<crate::agent::native::Shared>,
    pub engines: crate::engine::Engines,
    pub overview: std::sync::Arc<tokio::sync::Mutex<OverviewCache>>,
    pub home: std::path::PathBuf,
}

pub struct Failure(StatusCode, String);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(ApiError { error: self.1 })).into_response()
    }
}

impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        let status = if e.is_missing() { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
        Failure(status, e.0)
    }
}

fn bad(text: impl Into<String>) -> Failure {
    Failure(StatusCode::BAD_REQUEST, text.into())
}

type Reply<T> = Result<Json<T>, Failure>;

fn resource_routes() -> Vec<(&'static str, Router<Api>)> {
    vec![
        ("admin", admin::routes()),
        ("audio", audio::routes()),
        ("autopilot", autopilot::routes()),
        ("github", github::routes()),
        ("issues", issues::routes()),
        ("nodes", nodes::routes()),
        ("onboarding", onboarding::routes()),
        ("overview", overview::routes()),
        ("project", project::routes()),
        ("sessions", sessions::routes()),
        ("settings", settings::routes()),
        ("supervisor", supervisor::routes()),
    ]
}

fn open_routes() -> Router<Api> {
    Router::new()
        .route("/health", get(health))
        .route("/api/nodes/link", get(node_link))
        .route(
            "/api/github/webhook/{id}",
            post(github_webhook).layer(axum::extract::DefaultBodyLimit::max(crate::github::webhook::BODY_MAX)),
        )
}

async fn health(State(api): State<Api>) -> Json<serde_json::Value> {
    let notes = api.runner.store().setting("tls_notes").ok().flatten().unwrap_or_default();
    let warnings: Vec<&str> = notes.lines().filter(|l| !l.is_empty()).collect();
    Json(json!({ "ok": true, "tls_warnings": warnings }))
}

pub fn route_modules() -> Vec<(String, String, &'static str)> {
    let mut rows: Vec<(String, String, &'static str)> = resource_routes()
        .iter()
        .chain(std::iter::once(&("mod", open_routes())))
        .flat_map(|(module, router)| routes::table(router).into_iter().map(move |row| (row.method, row.path, *module)))
        .collect();
    rows.sort();
    rows
}

pub fn router(api: Api) -> Router {
    let protected = resource_routes()
        .into_iter()
        .fold(Router::new(), |all, (_, module_routes)| all.merge(module_routes))
        .layer(axum::extract::DefaultBodyLimit::max(BODY_MAX))
        .layer(compression())
        .layer(middleware::from_fn_with_state(api.clone(), scoped_body))
        .layer(middleware::from_fn_with_state(api.clone(), auth));
    Router::new()
        .merge(open_routes())
        .merge(protected)
        .layer(middleware::from_fn(nosniff))
        .layer(middleware::from_fn(slow_requests))
        .layer(middleware::from_fn(api_header))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(api)
}

fn changed(api: &Api) {
    api.runner.changed.notify_waiters();
}
