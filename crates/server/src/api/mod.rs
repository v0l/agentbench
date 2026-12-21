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

use admin::*;
use audio::*;
use autopilot::*;
use github::*;
use issues::*;
use layers::*;
use nodes::*;
use onboarding::*;
use overview::*;
use project::*;
use sessions::*;
use settings::*;
use supervisor::*;

#[cfg(all(test, unix))]
mod tests;

const LONG_POLL: Duration = Duration::from_secs(25);

#[derive(Clone)]
pub struct Api {
    pub runner: Runner,
    pub token: String,
    pub model: Option<crate::agent::native::Shared>,
    pub engines: crate::engine::Engines,
    pub overview: std::sync::Arc<tokio::sync::Mutex<Option<CachedOverview>>>,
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

pub fn router(api: Api) -> Router {
    let protected = Router::new()
        .route("/api/overview", get(overview))
        .route("/api/usage", get(usage))
        .route("/api/changes", get(changes))
        .route("/api/agents", get(agents))
        .route("/api/settings/model", get(get_model).put(put_model))
        .route("/api/settings/models", post(list_models))
        .route("/api/model-table", get(model_table))
        .route("/api/onboarding", get(get_onboarding).patch(patch_onboarding))
        .route("/api/onboarding/providers", get(get_providers).put(put_providers))
        .route("/api/onboarding/test", post(test_provider))
        .route("/api/onboarding/models", post(provider_models))
        .route("/api/onboarding/health", get(provider_health))
        .route("/api/onboarding/login", post(start_login))
        .route("/api/onboarding/login/screen", get(login_screen).post(login_input).delete(login_close))
        .route("/api/settings/cross-project", get(get_cross).delete(clear_cross))
        .route("/api/settings/autorun", get(get_autorun).put(put_autorun))
        .route("/api/settings/restart", get(get_restart).put(put_restart))
        .route("/api/settings/shell", get(get_shell).put(put_shell))
        .route("/api/web-search", get(get_web_search))
        .route("/api/web-search/test", post(test_web_search))
        .route("/api/server/restart", post(restart_server))
        .route("/api/global-notes", get(get_global_notes).put(put_global_note))
        .route("/api/autopilot", get(get_autopilot).patch(patch_autopilot))
        .route("/api/disk", get(get_disk))
        .route("/api/debug/connection", get(get_connection))
        .route("/api/debug/spawns", get(get_spawns))
        .route("/api/disk/sweep", post(post_disk_sweep))
        .route("/api/triage/{id}/accept", post(accept_proposal))
        .route("/api/triage/{id}/reject", post(reject_proposal))
        .route("/api/settings/title", get(get_title).put(put_title))
        .route("/api/settings/supervisor-model", get(get_supervisor_model).put(put_supervisor_model))
        .route("/api/settings/title/models", post(list_title_models))
        .route("/api/agents/{name}/models", get(agent_models))
        .route("/api/projects", get(list_projects).post(add_project))
        .route("/api/projects/{id}", delete(delete_project).patch(update_project))
        .route("/api/projects/{id}/sync", post(sync_project))
        .route("/api/projects/{id}/pause", post(pause_project))
        .route("/api/projects/{id}/resume", post(resume_project))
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
        .route("/api/projects/{id}/notes", get(list_notes))
        .route("/api/projects/{id}/prompts", get(list_prompts))
        .route("/api/projects/{id}/notes/restore", post(restore_note))
        .route("/api/memory/compact", post(compact_memory))
        .route("/api/memory/restore", post(restore_memory))
        .route("/api/settings/memory", get(get_memory_settings).put(put_memory_settings))
        .route("/api/projects/{id}/vision", get(get_vision).put(put_vision))
        .route("/api/projects/{id}/vision/versions", get(vision_history))
        .route("/api/projects/{id}/vision/restore", post(restore_vision))
        .route("/api/projects/{id}/icon", get(project_icon))
        .route("/api/projects/{id}/worktrees", get(list_worktrees).post(add_worktree))
        .route("/api/worktrees/{id}", delete(remove_worktree))
        .route("/api/issues", get(issues).post(add_issue))
        .route("/api/issues/{id}", get(issue).patch(update_issue).delete(delete_issue))
        .route("/api/issues/{id}/comments", get(comments).post(add_comment))
        .route("/api/issues/{id}/deps", get(issue_deps).put(set_issue_deps))
        .route("/api/issues/{id}/work", get(issue_work))
        .route("/api/nodes", get(list_nodes))
        .route("/api/nodes/link", post(make_node_link))
        .route("/api/nodes/{id}", delete(revoke_node))
        .route("/api/nodes/{id}/forget", post(forget_node))
        .route("/api/nodes/{id}/drain", post(drain_node))
        .route("/api/nodes/{id}/update", post(update_node))
        .route("/api/work/summary", get(work_summary))
        .route("/api/work/estimate", post(work_estimate))
        .route("/api/issues/{id}/start", post(start_issue))
        .route("/api/sessions", get(sessions).post(add_session))
        .route("/api/supervisor", post(open_supervisor))
        .route("/api/supervisor/log", get(supervisor_log))
        .route("/api/supervisor/log/export", get(supervisor_log_export))
        .route("/api/supervisor/log/{id}", get(supervisor_log_item))
        .route("/api/settings/supervisor-log", get(get_supervisor_log_settings).put(put_supervisor_log_settings))
        .route("/api/sessions/{id}", get(session).patch(rename_session).delete(delete_session))
        .route("/api/sessions/{id}/messages", get(messages).post(send))
        .route("/api/sessions/{id}/open-messages", get(open_messages))
        .route("/api/sessions/{id}/messages/{mid}/close", post(close_message))
        .route("/api/search", get(search))
        .route("/api/sessions/{id}/interrupt", post(interrupt))
        .route("/api/sessions/{id}/rewind", post(rewind))
        .route("/api/sessions/{id}/release", post(release))
        .route("/api/sessions/{id}/cap", put(put_session_cap))
        .route("/api/devices", get(get_devices))
        .route("/api/devices/{name}", get(get_device).post(post_device))
        .route("/api/caps", get(get_caps))
        .route("/api/sessions/{id}/adopt", post(adopt))
        .route(
            "/api/sessions/{id}/terminal",
            get(terminal_screen).post(terminal_input).delete(terminal_close),
        )
        .route("/api/sessions/{id}/jobs", get(jobs))
        .route("/api/sessions/{id}/jobs/{handle}/kill", post(kill_job))
        .route("/api/sessions/{id}/answer", post(answer))
        .route("/api/approvals", get(get_approvals))
        .route("/api/approvals/{id}", post(decide_approval))
        .route("/v1/audio/transcriptions", post(transcribe))
        .route("/v1/audio/speech", post(speak))
        .route("/v1/audio/voices", get(voices))
        .route("/v1/audio/models", get(speech_models))
        .route("/v1/audio/status", get(audio_status))
        .route("/api/sessions/{id}/attachments/{file}", get(attachment))
        .layer(axum::extract::DefaultBodyLimit::max(BODY_MAX))
        .layer(compression())
        .layer(middleware::from_fn_with_state(api.clone(), scoped_body))
        .layer(middleware::from_fn_with_state(api.clone(), auth));
    Router::new()
        .route("/health", get({
            let store = api.runner.store().clone();
            move || async move {
                let notes = store.setting("tls_notes").ok().flatten().unwrap_or_default();
                let warnings: Vec<&str> = notes.lines().filter(|l| !l.is_empty()).collect();
                Json(json!({ "ok": true, "tls_warnings": warnings }))
            }
        }))
        .route("/api/nodes/link", get(node_link))
        .route(
            "/api/github/webhook/{id}",
            post(github_webhook).layer(axum::extract::DefaultBodyLimit::max(crate::github::webhook::BODY_MAX)),
        )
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
