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

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    // Fold the length difference in so the comparison time does not depend on
    // the token length either.
    let mut acc = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b) {
        acc |= (x ^ y) as usize;
    }
    acc == 0
}

async fn nosniff(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    res
}

async fn auth(State(api): State<Api>, headers: HeaderMap, mut req: Request, next: Next) -> Response {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !constant_eq(given.trim().as_bytes(), api.token.as_bytes()) {
        let Some(session) = crate::scope::verify(&api.token, given) else {
            return Failure(StatusCode::UNAUTHORIZED, "missing or wrong token".into()).into_response();
        };
        match scoped(&api, session, req.method().as_str(), req.uri().path(), req.uri().query()) {
            Ok(project) => {
                req.extensions_mut().insert(SessionScope(project));
            }
            Err(why) => return Failure(StatusCode::FORBIDDEN, why).into_response(),
        }
    }
    note_client(&headers);
    next.run(req).await
}

#[derive(Clone, Copy)]
struct SessionScope(Id);

fn scoped(api: &Api, session: SessionId, method: &str, path: &str, query: Option<&str>) -> Result<Id, String> {
    let store = api.runner.store();
    let me = store.session(session).map_err(|_| "this session has ended, so its token no longer works".to_string())?;
    if !agentbench_core::nodes::session_may(method, path) {
        return Err(format!("a session token cannot {method} {path}"));
    }
    if let Some(issue) = crate::scope::issue_id_in(path) {
        let i = store.issue(issue).map_err(|e| e.0)?;
        if i.project_id != me.project_id {
            return Err(format!("issue #{issue} belongs to another project"));
        }
    }
    if let Some(project) = crate::scope::project_id_in(path)
        && project != me.project_id
    {
        return Err("that project is not this session's project".into());
    }
    if let Some(other) = crate::scope::session_id_in(path)
        && other != session
        && store.session(other).map_err(|e| e.0)?.project_id != me.project_id
    {
        return Err("that session belongs to another project".into());
    }
    let asked = query.into_iter().flat_map(|q| q.split('&')).find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == "project" || k == "project_id").then(|| v.parse::<Id>().ok())
    });
    if let Some(asked) = asked
        && asked != Some(me.project_id)
    {
        return Err("that project is not this session's project".into());
    }
    Ok(me.project_id)
}

async fn scoped_body(State(api): State<Api>, req: Request, next: Next) -> Response {
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .trim()
        .to_string();
    let Some(session) = crate::scope::verify(&api.token, &given) else {
        return next.run(req).await;
    };
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let path = parts.uri.path().to_string();
    if method != axum::http::Method::POST || path != "/api/issues" {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let Ok(me) = api.runner.store().session(session) else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let Ok(bytes) = axum::body::to_bytes(body, BODY_MAX).await else {
        return Failure(StatusCode::PAYLOAD_TOO_LARGE, "body too large".into()).into_response();
    };
    let project = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v.get("project_id").and_then(|p| p.as_i64()));
    if project != Some(me.project_id) {
        return Failure(StatusCode::FORBIDDEN, "a session token can only file issues in its own project".into()).into_response();
    }
    next.run(Request::from_parts(parts, axum::body::Body::from(bytes))).await
}

fn note_client(headers: &HeaderMap) {
    static WARNED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
    let Some(v) = headers
        .get(agentbench_core::API_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u32>().ok())
    else {
        return;
    };
    if v < agentbench_core::MIN_CLIENT_API {
        let mut seen = WARNED.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&v) {
            seen.push(v);
            tracing::warn!(
                "a client speaking api v{v} connected; this server needs v{} or newer, so that app must be updated",
                agentbench_core::MIN_CLIENT_API
            );
        }
    }
}

#[derive(Default)]
pub struct RequestTimes {
    window: std::collections::VecDeque<(std::time::Instant, Duration)>,
    cached: Option<(std::time::Instant, Duration)>,
}

impl RequestTimes {
    pub const WINDOW: Duration = Duration::from_secs(3600);
    const REFRESH: Duration = Duration::from_secs(10);

    pub fn limit(&self) -> Duration {
        let mut times: Vec<Duration> = self.window.iter().map(|(_, d)| *d).collect();
        if times.len() < 100 {
            return crate::jobs::SLOW_AFTER;
        }
        times.sort();
        times[(times.len() * 99 / 100).min(times.len() - 1)]
    }

    pub fn record(&mut self, now: std::time::Instant, took: Duration) -> Option<Duration> {
        while self.window.front().is_some_and(|(at, _)| now.duration_since(*at) > Self::WINDOW) {
            self.window.pop_front();
        }
        let limit = match self.cached {
            Some((at, limit)) if now.duration_since(at) < Self::REFRESH => limit,
            _ => {
                let limit = self.limit();
                self.cached = Some((now, limit));
                limit
            }
        };
        self.window.push_back((now, took));
        (took > limit).then_some(limit)
    }
}

static REQUEST_TIMES: std::sync::Mutex<Option<RequestTimes>> = std::sync::Mutex::new(None);

pub fn log_if_slow(method: &str, path: &str, took: Duration, rows_loaded: u64) -> bool {
    let mut guard = REQUEST_TIMES.lock().unwrap_or_else(|e| e.into_inner());
    let limit = guard.get_or_insert_with(RequestTimes::default).record(std::time::Instant::now(), took);
    drop(guard);
    if let Some(limit) = limit {
        tracing::warn!(method, path, rows_loaded, took_ms = took.as_millis() as u64, p99_ms = limit.as_millis() as u64, "request ran slow");
    }
    limit.is_some()
}

#[cfg(test)]
mod request_times_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_request_is_slow_above_the_p99_of_the_last_hour_and_the_job_limit_before_that() {
        let mut t = RequestTimes::default();
        let start = Instant::now();
        assert!(t.record(start, Duration::from_secs(7)).is_none());
        assert!(t.record(start, crate::jobs::SLOW_AFTER + Duration::from_secs(1)).is_some());
        let mut t = RequestTimes::default();
        for _ in 0..200 {
            t.record(start, Duration::from_millis(20));
        }
        assert_eq!(t.limit(), Duration::from_millis(20));
        assert!(t.record(start + Duration::from_secs(11), Duration::from_secs(7)).is_some());
    }

    #[test]
    fn samples_older_than_an_hour_leave_the_window() {
        let mut t = RequestTimes::default();
        let start = Instant::now();
        for _ in 0..200 {
            t.record(start, Duration::from_millis(20));
        }
        t.record(start + RequestTimes::WINDOW + Duration::from_secs(1), Duration::from_secs(7));
        assert_eq!(t.window.len(), 1);
        assert_eq!(t.limit(), crate::jobs::SLOW_AFTER);
    }

    #[test]
    fn log_if_slow_reports_a_slow_request() {
        assert!(log_if_slow("GET", "/api/overview", crate::jobs::SLOW_AFTER + Duration::from_secs(1), 0));
    }

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_slow_open_messages_request_logs_its_route_and_its_row_count() {
        let out = Captured::default();
        let sink = out.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || sink.clone()).with_ansi(false).finish();
        tracing::subscriber::with_default(subscriber, || {
            let path = "/api/sessions/92a409df/open-messages";
            assert!(log_if_slow("GET", path, crate::jobs::SLOW_AFTER + Duration::from_secs(60), 38_601));
        });
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("open-messages"), "{text}");
        assert!(text.contains("rows_loaded=38601"), "{text}");
    }

    #[tokio::test]
    async fn rows_loaded_by_a_request_are_counted_in_its_task() {
        let store = crate::store::Store::memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
        let tree = store.main_worktree(sup.id).unwrap();
        let s = store.add_session(tree.id, "native", "boss", None, None).unwrap();
        for n in 0..5 {
            store.add_message(s.id, &agentbench_core::Entry::user(format!("q{n}?"))).unwrap();
        }
        let counted = crate::store::REQUEST_ROWS
            .scope(std::cell::Cell::new(0), async {
                store.messages(s.id, 0).unwrap();
                tokio::task::yield_now().await;
                crate::store::REQUEST_ROWS.with(|c| c.get())
            })
            .await;
        assert_eq!(counted, 5);
    }
}

async fn slow_requests(req: Request, next: Next) -> Response {
    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    let started = std::time::Instant::now();
    let res = crate::store::REQUEST_ROWS
        .scope(std::cell::Cell::new(0), async {
            let res = next.run(req).await;
            (res, crate::store::REQUEST_ROWS.with(|c| c.get()))
        })
        .await;
    let (res, rows) = res;
    log_if_slow(&method, &path, started.elapsed(), rows);
    res
}

async fn api_header(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        agentbench_core::API_HEADER,
        header::HeaderValue::from(agentbench_core::API_VERSION),
    );
    res
}

/// Room for a message with every attachment it may carry, base64 encoded.
const BODY_MAX: usize =
    agentbench_core::ATTACHMENTS_MAX * agentbench_core::ATTACHMENT_MAX * 4 / 3 + (1 << 20);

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

/// OpenAI's speech to text, answered with Whisper on this machine. Takes a multipart form with a
/// `file` (WAV) and optionally `model`; answers `{"text": "..."}`.
async fn transcribe(
    State(api): State<Api>,
    mut form: axum::extract::Multipart,
) -> Result<Json<serde_json::Value>, Failure> {
    let (mut wav, mut asked, mut extra) = (None, String::new(), Vec::new());
    while let Some(field) = form.next_field().await.map_err(|e| bad(e.to_string()))? {
        match field.name().unwrap_or_default().to_string().as_str() {
            "file" => wav = Some(field.bytes().await.map_err(|e| bad(e.to_string()))?),
            "model" => asked = field.text().await.map_err(|e| bad(e.to_string()))?,
            name @ ("language" | "prompt" | "temperature") => {
                let v = field.text().await.map_err(|e| bad(e.to_string()))?;
                extra.push((name.to_string(), v));
            }
            _ => {}
        }
    }
    let wav = wav.ok_or_else(|| bad("the form has no file"))?;
    let (pcm, rate) = agent_voice::voice::audio::read_wav(&wav).map_err(bad)?;
    let pcm = agent_voice::voice::audio::to_whisper_rate(&pcm, rate);
    let started = std::time::Instant::now();
    let seconds = pcm.len() as f32 / agent_voice::voice::audio::SPEECH_RATE as f32;
    let id = api.engines.pick(&asked);
    let (h, _) = crate::audio::read(&api.engines, &id, &pcm, &extra).await.map_err(|(s, e)| Failure(s, e))?;
    tracing::info!("read {seconds:.1}s of speech with {id} through the engine in {:.1}s", started.elapsed().as_secs_f32());
    Ok(Json(json!({ "text": h.text, "no_speech_prob": h.no_speech, "avg_logprob": h.avg_logprob })))
}

#[derive(Deserialize)]
struct SpeechRequest {
    input: String,
    #[serde(default)]
    voice: String,
    /// `pcm` streams raw 16 bit little endian mono samples as each sentence is made; anything
    /// else is one WAV when all of it is made.
    #[serde(default)]
    response_format: String,
    #[serde(default)]
    seed: Option<u64>,
}

fn compression() -> tower_http::compression::CompressionLayer<
    impl tower_http::compression::Predicate,
> {
    use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
    tower_http::compression::CompressionLayer::new()
        .gzip(true)
        .compress_when(DefaultPredicate::new().and(NotForContentType::const_new("audio/")))
}

pub const INPUT_MAX: usize = 20_000;

/// OpenAI's text to speech, answered with Phonon by the engine child. Takes `{"input": "...",
/// "voice": "Hadley"}` and answers a 16 bit mono WAV. With `"response_format": "pcm"` it
/// answers raw samples instead, a frame at a time as they are made, with the rate in the
/// `x-sample-rate` header, so the first words can be played while the rest are still coming.
async fn speak(
    State(api): State<Api>,
    Json(req): Json<SpeechRequest>,
) -> Result<Response, Failure> {
    let text = req.input.trim();
    if text.is_empty() {
        return Err(bad("there is nothing to say"));
    }
    if text.len() > INPUT_MAX {
        return Err(bad(format!("too long to say in one go: {INPUT_MAX} characters at most")));
    }
    let started = std::time::Instant::now();
    let stream = req.response_format.eq_ignore_ascii_case("pcm");
    let res = crate::audio::speak(&api.engines, text, &req.voice, stream, req.seed).await.map_err(|(s, e)| Failure(s, e))?;
    tracing::info!("speech through the engine, first bytes in {:.1}s", started.elapsed().as_secs_f32());
    Ok(res)
}

/// Where the speech models run: the device a model loaded now would use, and what each is using
/// once it has been used.
async fn audio_status(State(api): State<Api>) -> Json<agentbench_core::AudioStatus> {
    Json(crate::audio::status(&api.engines).await)
}

/// The speech to text models this server reads with, in OpenAI's `/v1/models` shape plus what a
/// picker needs: `{"data": [{"id", "label", "size_mb", "installed", "default"}]}`.
async fn speech_models(State(api): State<Api>) -> Json<serde_json::Value> {
    let (have, default) = (api.engines.whisper_installed(), api.engines.default_model());
    let data: Vec<_> = agent_voice::voice::LOCAL_MODELS
        .iter()
        .map(|m| json!({ "id": m.0, "object": "model", "label": m.2, "size_mb": m.3, "installed": have.iter().any(|h| h == m.0), "default": m.0 == default }))
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

/// The voices this server can speak in: `{"voices": [{"id", "label", "installed"}]}`.
async fn voices(State(api): State<Api>) -> Json<serde_json::Value> {
    Json(crate::audio::voices(&api.engines).await)
}

fn changed(api: &Api) {
    api.runner.changed.notify_waiters();
}

fn usage_report(api: &Api) -> Result<agentbench_core::UsageReport, StoreError> {
    let now = crate::quota::now();
    Ok(agentbench_core::UsageReport {
        spend: api.runner.store().spend(now)?,
        quotas: api.runner.quotas.all().into_iter().filter(|q| !q.expired(now)).collect(),
    })
}

async fn usage(State(api): State<Api>) -> Reply<agentbench_core::UsageReport> {
    Ok(Json(usage_report(&api)?))
}

fn pending_cards(store: &crate::store::Store) -> agentbench_core::TriageState {
    let proposals = store
        .proposals(agentbench_core::ProposalState::Pending)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            matches!(
                p.kind,
                agentbench_core::ProposalKind::AddProject | agentbench_core::ProposalKind::GlobalNote
            )
        })
        .collect();
    agentbench_core::TriageState { proposals, ..Default::default() }
}

#[derive(Deserialize, Default)]
struct OverviewQuery {
    #[serde(default)]
    issues: Option<String>,
    #[serde(default)]
    list: Option<String>,
    #[serde(default)]
    bodies: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OverviewKey {
    listing: bool,
    open_only: bool,
    bodies: bool,
    cursor: Id,
}

pub fn overview_cached(key: &OverviewKey, held: Option<&CachedOverview>) -> bool {
    match held {
        Some(cached) => &cached.key == key,
        None => false,
    }
}

pub struct CachedOverview {
    key: OverviewKey,
    body: serde_json::Value,
}

async fn overview(State(api): State<Api>, Query(q): Query<OverviewQuery>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let listing = q.list.as_deref() == Some("1") || q.list.as_deref() == Some("true");
    let open_only = q.issues.as_deref() == Some("open");
    let live = api.runner.agents_disabled().is_none();
    let cursor = store.cursor()?;
    let key = OverviewKey { listing, open_only, bodies: q.bodies.as_deref() == Some("1"), cursor };
    let held = api.overview.lock().await;
    let hit = held
        .as_ref()
        .filter(|cached| overview_cached(&key, Some(cached)))
        .filter(|_| live)
        .map(|cached| cached.body.clone());
    drop(held);
    if let Some(body) = hit {
        return Ok(Json(body));
    }
    let body = build_overview(&api, store, &key)?;
    let value = serde_json::to_value(&body).map_err(|e| StoreError(e.to_string()))?;
    if live {
        *api.overview.lock().await = Some(CachedOverview { key, body: value.clone() });
    }
    Ok(Json(value))
}

fn build_overview(api: &Api, store: &crate::store::Store, key: &OverviewKey) -> Result<Overview, StoreError> {
    let hidden = store.supervisor_project()?.map(|p| p.id);
    let (issues, list_issues) = if key.listing {
        (Vec::new(), store.open_issue_list_rows()?)
    } else {
        let issues = if key.open_only { store.open_issue_summaries()? } else { store.issues()? };
        let rows: Vec<agentbench_core::IssueList> = issues.iter().map(agentbench_core::IssueList::from).collect();
        (issues, rows)
    };
    let mut issues = issues;
    if key.bodies {
        for i in issues.iter_mut() {
            i.body = store.issue(i.id).map(|full| full.body).unwrap_or_default();
        }
    }
    let issue_tally = if key.open_only || key.listing { store.issue_tally()? } else { Vec::new() };
    Ok(Overview {
        version: env!("CARGO_PKG_VERSION").to_string(),
        api_version: agentbench_core::API_VERSION,
        min_client_api: agentbench_core::MIN_CLIENT_API,
        agents: api.runner.agents().iter().map(|a| a.info()).collect(),
        projects: store.projects()?.into_iter().filter(|p| !p.supervisor).collect(),
        worktrees: store
            .worktrees(None)?
            .into_iter()
            .filter(|w| Some(w.project_id) != hidden)
            .collect(),
        issues,
        list_issues,
        sessions: api.runner.with_queued(store.sessions()?),
        supervisor: api.runner.supervisor_session().map(|s| s.id),
        autopilot: Some(crate::autopilot::state_for(&api.runner)),
        triage: Some(pending_cards(store)),
        visions: store.visions()?,
        usage: Some(usage_report(api)?),
        host: Some(crate::host::sample()).map(|mut h| {
            h.nodes = crate::placing::node_hosts(&api.runner);
            h
        }),
        cursor: key.cursor,
        agents_disabled: api.runner.agents_disabled(),
        leases: store.leases()?,
        issue_tally,
    })
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: Id,
    #[serde(default)]
    wait: Option<u64>,
    #[serde(default)]
    kinds: Option<String>,
    #[serde(default)]
    epoch: Option<u64>,
}

const ATTENTION_SETTLE: Duration = Duration::from_millis(400);

const CHANGE_GROUP_LIMIT: usize = 1000;

async fn attention_feed(api: &Api, q: &Since) -> Result<serde_json::Value, StoreError> {
    let store = api.runner.store();
    let wait = Duration::from_secs(q.wait.unwrap_or(0)).min(LONG_POLL);
    let deadline = tokio::time::Instant::now() + wait;
    let since = q.since.max(0) as u64;
    loop {
        let notified = api.runner.changed.notified();
        api.runner.attention.refresh(store.attention_rows()?);
        let feed = api.runner.attention.feed(since, q.epoch);
        if feed.wakes() || tokio::time::Instant::now() >= deadline {
            return Ok(feed.json());
        }
        if tokio::time::timeout_at(deadline, notified).await.is_ok() {
            tokio::time::sleep(ATTENTION_SETTLE.min(deadline - tokio::time::Instant::now())).await;
        }
    }
}

async fn changes(State(api): State<Api>, Query(q): Query<Since>) -> Reply<serde_json::Value> {
    if q.kinds.as_deref().map(|k| k.split(',').any(|k| k.trim() == "attention")).unwrap_or(false) {
        return Ok(Json(attention_feed(&api, &q).await?));
    }

    let store = api.runner.store();
    let wait = Duration::from_secs(q.wait.unwrap_or(0)).min(LONG_POLL);
    if !wait.is_zero() && store.cursor()? <= q.since {
        let notified = api.runner.changed.notified();
        if store.cursor()? <= q.since {
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }
    let grouped = agentbench_core::server_has(agentbench_core::API_VERSION, agentbench_core::API_CHANGE_FEED_GROUPED);
    if grouped {
        let (cursor, entries) = store.changes_grouped(q.since, CHANGE_GROUP_LIMIT)?;
        return Ok(Json(json!({
            "cursor": cursor,
            "changes": [],
            "entries": entries
                .into_iter()
                .map(|e| json!({ "kind": e.kind, "ref": e.r#ref, "last_id": e.last_id, "rows": e.rows }))
                .collect::<Vec<_>>(),
        })));
    }
    let changes = store.changes_since(q.since)?;
    let cursor = changes.last().map(|c| c.0).unwrap_or(q.since);
    let changes: Vec<_> = changes
        .into_iter()
        .map(|(id, kind, ref_id)| json!({ "id": id, "kind": kind, "ref": ref_id }))
        .collect();
    Ok(Json(json!({ "cursor": cursor, "changes": changes })))
}

async fn agents(State(api): State<Api>) -> Reply<Vec<agentbench_core::AgentInfo>> {
    Ok(Json(api.runner.agents().iter().map(|a| a.info()).collect()))
}

fn level_masked(l: &crate::agent::native::Level) -> agentbench_core::LevelSettings {
    agentbench_core::LevelSettings {
        url: l.url.clone(),
        model: l.model.clone(),
        key: String::new(),
        has_key: !l.key.trim().is_empty(),
        effort: l.effort.clone(),
    }
}

fn masked(m: &crate::agent::native::Model) -> agentbench_core::ModelSettings {
    agentbench_core::ModelSettings {
        url: m.url.clone(),
        model: m.model.clone(),
        key: String::new(),
        has_key: !m.key.trim().is_empty(),
        steps: m.steps,
        compact_at: m.compact_at,
        fold_idle_secs: m.fold_idle_secs,
        fold_at: m.fold_at,
        fold_keep: m.fold_keep,
        context_warn_share: m.context_warn_share,
        context_stop_share: m.context_stop_share,
        degenerate_completions: m.degenerate_completions,
        low: level_masked(&m.low),
        medium: level_masked(&m.medium),
        high: level_masked(&m.high),
        effort: m.effort.clone(),
        max_tokens: m.max_tokens,
        slow_secs: m.slow_secs,
        cycle_share_pct: m.cycle_share_pct,
    }
}

/// Apply what the window sent for one level. A blank key keeps the saved one
/// unless the window says none is kept, and a level with no server of its own
/// has no key to keep.
fn level_merged(
    old: &crate::agent::native::Level,
    new: &agentbench_core::LevelSettings,
) -> crate::agent::native::Level {
    let url = new.url.trim().to_string();
    let key = if url.is_empty() {
        String::new()
    } else if !new.key.trim().is_empty() {
        new.key.trim().to_string()
    } else if new.has_key {
        old.key.clone()
    } else {
        String::new()
    };
    crate::agent::native::Level {
        url,
        model: new.model.trim().to_string(),
        key,
        effort: clean_effort(&new.effort),
    }
}

fn clean_effort(effort: &str) -> String {
    let effort = effort.trim().to_lowercase();
    if agentbench_core::EFFORTS.contains(&effort.as_str()) { effort } else { String::new() }
}

async fn get_model(State(api): State<Api>) -> Reply<agentbench_core::ModelSettings> {
    let shared = api.model.as_ref().ok_or_else(|| bad("this server has no native agent"))?;
    Ok(Json(masked(&shared.get())))
}

async fn put_model(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::ModelSettings>,
) -> Reply<agentbench_core::ModelSettings> {
    let shared = api.model.as_ref().ok_or_else(|| bad("this server has no native agent"))?;
    let mut m = shared.get();
    m.url = new.url.trim().to_string();
    m.model = new.model.trim().to_string();
    if !new.key.trim().is_empty() {
        m.key = new.key.trim().to_string();
    } else if !new.has_key {
        m.key.clear();
    }
    if new.steps > 0 {
        m.steps = new.steps.min(100_000);
    }
    m.compact_at = new.compact_at.min(100);
    m.fold_idle_secs = new.fold_idle_secs.min(3600);
    m.fold_at = new.fold_at.min(100);
    m.fold_keep = new.fold_keep.clamp(10, 90);
    m.context_warn_share = new.context_warn_share.min(100);
    m.context_stop_share = new.context_stop_share.min(100);
    m.degenerate_completions = new.degenerate_completions.clamp(1, 100);
    m.effort = clean_effort(&new.effort);
    m.max_tokens = new.max_tokens.min(10_000_000);
    m.slow_secs = new.slow_secs.clamp(1, 86_400);
    m.cycle_share_pct = new.cycle_share_pct.clamp(1, 100);
    m.low = level_merged(&m.low, &new.low);
    m.medium = level_merged(&m.medium, &new.medium);
    m.high = level_merged(&m.high, &new.high);
    if m.url.is_empty() {
        return Err(bad("the server address is empty"));
    }
    let text = serde_json::to_string(&m).map_err(|e| bad(e.to_string()))?;
    api.runner.store().set_setting("model", &text)?;
    shared.set(m.clone());
    changed(&api);
    Ok(Json(masked(&m)))
}

fn title_masked(t: &crate::titles::TitleModel) -> agentbench_core::TitleSettings {
    agentbench_core::TitleSettings {
        enabled: t.enabled,
        url: t.url.clone(),
        model: t.model.clone(),
        key: String::new(),
        has_key: !t.key.trim().is_empty(),
    }
}

fn titles_of(api: &Api) -> Result<&crate::titles::Titles, Failure> {
    api.runner.titles().ok_or_else(|| bad("this server has no title model"))
}

/// Which projects agents may start sessions in without asking.
async fn get_cross(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let any = store.setting("start_session_any_project")?.as_deref() == Some("1");
    let ids: Vec<Id> = store
        .setting("start_session_projects")?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(Json(json!({ "any": any, "projects": ids })))
}

/// Take back every "always allow" and ask again.
async fn clear_cross(State(api): State<Api>) -> Result<StatusCode, Failure> {
    let store = api.runner.store();
    store.delete_setting("start_session_any_project")?;
    store.delete_setting("start_session_projects")?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_supervisor_model(State(api): State<Api>) -> Reply<serde_json::Value> {
    let model = api
        .runner
        .store()
        .setting(crate::providers::SUPERVISOR_SETTING)?
        .unwrap_or_default();
    Ok(Json(json!({ "model": model, "default": crate::providers::SUPERVISOR_DEFAULT })))
}

async fn put_supervisor_model(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let model = body["model"].as_str().unwrap_or_default().trim();
    let store = api.runner.store();
    if model.is_empty() {
        store.delete_setting(crate::providers::SUPERVISOR_SETTING)?;
    } else {
        store.set_setting(crate::providers::SUPERVISOR_SETTING, model)?;
    }
    changed(&api);
    get_supervisor_model(State(api)).await
}

async fn get_title(State(api): State<Api>) -> Reply<agentbench_core::TitleSettings> {
    Ok(Json(title_masked(&titles_of(&api)?.config())))
}

async fn put_title(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::TitleSettings>,
) -> Reply<agentbench_core::TitleSettings> {
    let titles = titles_of(&api)?;
    let mut t = titles.config();
    t.enabled = new.enabled;
    t.url = new.url.trim().to_string();
    t.model = new.model.trim().to_string();
    if !new.key.trim().is_empty() {
        t.key = new.key.trim().to_string();
    } else if !new.has_key || t.url.is_empty() {
        t.key.clear();
    }
    let text = serde_json::to_string(&t).map_err(|e| bad(e.to_string()))?;
    api.runner.store().set_setting("title_model", &text)?;
    titles.set_config(t.clone());
    changed(&api);
    Ok(Json(title_masked(&t)))
}

async fn list_title_models(
    State(api): State<Api>,
    Json(probe): Json<agentbench_core::TitleSettings>,
) -> Reply<Vec<String>> {
    let titles = titles_of(&api)?;
    let saved = titles.config();
    let key = if probe.key.trim().is_empty() && probe.has_key { saved.key } else { probe.key };
    // Ask whichever server the title model would use: its own, else the native agent's.
    let ask = crate::titles::TitleModel { enabled: true, url: probe.url, model: "-".into(), key };
    let target = ask.resolve(&titles.main()).ok_or_else(|| bad("no server to ask"))?;
    let url = target.url.trim().trim_end_matches('/').to_string();
    let list = crate::agent::native::models(&url, &target.key).await.map_err(bad)?;
    Ok(Json(list))
}

async fn agent_models(State(api): State<Api>, Path(name): Path<String>) -> Reply<Vec<String>> {
    let agent = api.runner.agent(&name).ok_or_else(|| bad(format!("no agent {name}")))?;
    Ok(Json(agent.models().await.map_err(bad)?))
}

async fn list_models(
    State(api): State<Api>,
    Json(probe): Json<agentbench_core::ModelSettings>,
) -> Reply<Vec<String>> {
    let saved = api.model.as_ref().map(|m| m.get()).unwrap_or_default();
    let key = if probe.key.trim().is_empty() && probe.has_key { saved.key } else { probe.key };
    let url = probe.url.trim().trim_end_matches('/').to_string();
    let list = crate::agent::native::models(&url, &key).await.map_err(bad)?;
    Ok(Json(list))
}

fn saved_with_keys(api: &Api, mut p: agentbench_core::Provider) -> agentbench_core::Provider {
    if p.key.trim().is_empty() && p.has_key {
        let old = crate::providers::saved(api.runner.store());
        p.key = old.iter().find(|o| o.kind == p.kind).map(|o| o.key.clone()).unwrap_or_default();
    }
    p
}

async fn get_onboarding(State(api): State<Api>) -> Reply<agentbench_core::Onboarding> {
    let store = api.runner.store().clone();
    let model_set = api.model.as_ref().is_some_and(|m| !m.get().model.trim().is_empty());
    let (claude, codex) = tokio::task::spawn_blocking(|| {
        (crate::providers::detect_claude(), crate::providers::detect_codex())
    })
    .await
    .map_err(|e| bad(e.to_string()))?;
    Ok(Json(crate::providers::onboarding(&store, model_set, claude, codex)))
}

async fn patch_onboarding(
    State(api): State<Api>,
    Json(patch): Json<agentbench_core::OnboardingPatch>,
) -> Result<StatusCode, Failure> {
    let store = api.runner.store();
    let status = patch.status.unwrap_or_else(|| crate::providers::status(store));
    crate::providers::set_status(store, &status, patch.step.as_deref())?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_providers(State(api): State<Api>) -> Reply<Vec<agentbench_core::Provider>> {
    Ok(Json(crate::providers::masked(&crate::providers::saved(api.runner.store()))))
}

async fn put_providers(
    State(api): State<Api>,
    Json(new): Json<Vec<agentbench_core::Provider>>,
) -> Reply<Vec<agentbench_core::Provider>> {
    let store = api.runner.store();
    let old = crate::providers::saved(store);
    let list = crate::providers::merged(&old, new);
    crate::providers::save(store, &list)?;
    crate::providers::apply(store, api.model.as_ref())?;
    changed(&api);
    Ok(Json(crate::providers::masked(&list)))
}

async fn test_provider(
    State(api): State<Api>,
    Json(p): Json<agentbench_core::Provider>,
) -> Reply<agentbench_core::ProviderCheck> {
    let p = saved_with_keys(&api, p);
    Ok(Json(crate::providers::test(&p).await))
}

async fn provider_models(
    State(api): State<Api>,
    Json(p): Json<agentbench_core::Provider>,
) -> Reply<Vec<String>> {
    let p = saved_with_keys(&api, p);
    Ok(Json(crate::providers::models(&p).await.map_err(bad)?))
}

async fn provider_health(State(api): State<Api>) -> Reply<Vec<agentbench_core::ProviderHealth>> {
    let list = crate::providers::saved(api.runner.store());
    let got = crate::providers::health(list).await;
    Ok(Json(
        got.into_iter()
            .map(|(kind, c)| agentbench_core::ProviderHealth { kind, ok: c.ok, message: c.message })
            .collect(),
    ))
}

const LOGIN_TERMINAL: SessionId = SessionId(uuid::Uuid::from_u128(0x1844_0000_0000_4000_8000_0000_0000_0184));

async fn start_login(
    State(api): State<Api>,
    Json(start): Json<agentbench_core::LoginStart>,
) -> Result<StatusCode, Failure> {
    let (program, args) = crate::providers::login_command(&start.cli).ok_or_else(|| {
        bad(format!("{} is not installed on this machine", start.cli))
    })?;
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    api.runner.terminals.close(LOGIN_TERMINAL);
    api.runner
        .terminals
        .open_command(LOGIN_TERMINAL, &home, Some(&program.display().to_string()), &args)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn login_screen(State(api): State<Api>) -> Reply<agentbench_core::Screen> {
    api.runner
        .terminals
        .screen(LOGIN_TERMINAL)
        .map(Json)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "no login is running".into()))
}

async fn login_input(
    State(api): State<Api>,
    Json(input): Json<agentbench_core::TerminalInput>,
) -> Result<StatusCode, Failure> {
    let t = &api.runner.terminals;
    if input.rows > 0 && input.cols > 0 {
        t.resize(LOGIN_TERMINAL, input.rows, input.cols).map_err(bad)?;
    }
    if !input.data.is_empty() {
        t.write(LOGIN_TERMINAL, input.data.as_bytes()).map_err(bad)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn login_close(State(api): State<Api>) -> Result<StatusCode, Failure> {
    api.runner.terminals.close(LOGIN_TERMINAL);
    Ok(StatusCode::NO_CONTENT)
}

async fn list_projects(State(api): State<Api>, scope: Option<axum::Extension<SessionScope>>) -> Reply<Vec<agentbench_core::Project>> {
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

async fn add_project(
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

async fn update_project(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(patch): Json<ProjectPatch>,
) -> Reply<agentbench_core::Project> {
    let project = crate::autopilot::set_project(api.runner.store(), id, &patch)?;
    changed(&api);
    Ok(Json(project))
}

#[derive(Deserialize, Default)]
struct PauseBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn pause_project(
    State(api): State<Api>,
    Path(id): Path<Id>,
    body: Option<Json<PauseBody>>,
) -> Reply<agentbench_core::Project> {
    let reason = body.and_then(|b| b.0.reason).filter(|r| !r.trim().is_empty()).unwrap_or_else(|| "paused by the user".into());
    let project = api.runner.store().pause_project(id, &reason, "user")?;
    changed(&api);
    Ok(Json(project))
}

async fn resume_project(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::Project> {
    api.runner.store().resume_project(id, "the user resumed it")?;
    changed(&api);
    Ok(Json(api.runner.store().project(id)?))
}

#[derive(Deserialize, Default)]
struct OutboxApprove {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize, Default)]
struct Paused {
    #[serde(default)]
    paused: bool,
}

async fn outbox_list(State(api): State<Api>, Query(q): Query<OutboxQuery>) -> Reply<agentbench_core::OutboxList> {
    let store = api.runner.store();
    Ok(Json(agentbench_core::OutboxList {
        paused: crate::github::outbox::is_paused(store),
        items: crate::github::outbox::linked(store, q.project)?,
    }))
}

#[derive(Deserialize, Default)]
struct OutboxQuery {
    #[serde(default)]
    project: Option<Id>,
}

async fn supervisor_log(
    State(api): State<Api>,
    Query(p): Query<crate::supervisor_log::LogParams>,
) -> Reply<agentbench_core::SupervisorLog> {
    let q = p.query(crate::store::now()).map_err(bad)?;
    Ok(Json(crate::supervisor_log::list(api.runner.store(), &q)?))
}

async fn supervisor_log_item(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::LogItem> {
    match api.runner.store().log_item(id)? {
        Some(i) => Ok(Json(i)),
        None => Err(Failure(StatusCode::NOT_FOUND, format!("log item {id} not found"))),
    }
}

async fn supervisor_log_export(
    State(api): State<Api>,
    Query(p): Query<crate::supervisor_log::LogParams>,
) -> Result<Response, Failure> {
    let q = p.query(crate::store::now()).map_err(bad)?;
    let md = crate::supervisor_log::markdown(api.runner.store(), &q, crate::store::now())?;
    Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], md).into_response())
}

async fn get_supervisor_log_settings(State(api): State<Api>) -> Reply<agentbench_core::LogSettings> {
    Ok(Json(crate::supervisor_log::settings(api.runner.store())))
}

async fn put_supervisor_log_settings(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::LogSettings>,
) -> Reply<agentbench_core::LogSettings> {
    crate::supervisor_log::save(api.runner.store(), &body).map(Json).map_err(bad)
}

async fn webhook_secret(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::WebhookSecret> {
    let made = crate::github::webhook::rotate(api.runner.store(), id).map_err(bad)?;
    changed(&api);
    Ok(Json(made))
}

async fn webhook_create(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    let store = api.runner.store().clone();
    let done = tokio::task::spawn_blocking(move || crate::github::webhook::create(&store, &crate::github::gh_program(), id))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(bad)?;
    Ok(Json(done))
}

fn github_settings_now(store: &crate::store::Store) -> agentbench_core::GithubSettings {
    agentbench_core::GithubSettings {
        poll_secs: Some(crate::github::poll_secs(store)),
        webhook_base: crate::github::webhook::base(store),
    }
}

async fn get_github_settings(State(api): State<Api>) -> Reply<agentbench_core::GithubSettings> {
    Ok(Json(github_settings_now(api.runner.store())))
}

async fn put_github_settings(State(api): State<Api>, Json(s): Json<agentbench_core::GithubSettings>) -> Reply<agentbench_core::GithubSettings> {
    let store = api.runner.store();
    if let Some(p) = s.poll_secs {
        if p < 5 {
            return Err(bad("the poll interval is at least 5 seconds"));
        }
        store.set_setting(crate::github::POLL_SETTING, &p.to_string())?;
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

async fn github_webhook(State(api): State<Api>, Path(id): Path<Id>, headers: HeaderMap, body: axum::body::Bytes) -> StatusCode {
    use crate::github::webhook::{Delivery, Received, receive};
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (event, delivery, signature) = (header("x-github-event"), header("x-github-delivery"), header("x-hub-signature-256"));
    let store = api.runner.store().clone();
    let got = tokio::task::spawn_blocking(move || {
        let d = Delivery { event: event.as_deref(), id: delivery.as_deref(), signature: signature.as_deref(), body: &body };
        receive(&store, &crate::github::gh_program(), id, &d, crate::store::now())
    })
    .await;
    match got {
        Ok(Received::Unauthorized) => StatusCode::UNAUTHORIZED,
        Ok(Received::Refetched) => {
            changed(&api);
            StatusCode::NO_CONTENT
        }
        Ok(Received::Ignored(_)) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn outbox_approve(State(api): State<Api>, Path(id): Path<Id>, body: Option<Json<OutboxApprove>>) -> Reply<serde_json::Value> {
    let text = body.and_then(|b| b.0.text);
    crate::github::outbox::approve(api.runner.store(), id, text.as_deref(), "user").map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "approved": id })))
}

async fn outbox_approve_all(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    let done = crate::github::outbox::approve_all(api.runner.store(), id, "user").map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "approved": done })))
}

async fn outbox_reject(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    crate::github::outbox::reject(api.runner.store(), id).map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "rejected": id })))
}

async fn github_pause(State(api): State<Api>, body: Option<Json<Paused>>) -> Reply<serde_json::Value> {
    let paused = body.map(|b| b.0.paused).unwrap_or(true);
    crate::github::outbox::set_paused(api.runner.store(), paused).map_err(bad)?;
    changed(&api);
    Ok(Json(json!({ "paused": paused })))
}

async fn pulls_list(State(api): State<Api>, Path(id): Path<Id>) -> Reply<Vec<agentbench_core::PullRequest>> {
    Ok(Json(api.runner.store().pull_requests(id)?))
}

async fn pull_review(State(api): State<Api>, Path((id, number)): Path<(Id, i64)>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    store.pull_request(id, number)?.ok_or_else(|| Failure(StatusCode::NOT_FOUND, format!("no mirrored pull request #{number}")))?;
    store.ask_pr_review(id, number)?;
    changed(&api);
    Ok(Json(json!({ "review_asked": number })))
}

async fn pull_merge(State(api): State<Api>, Path((id, number)): Path<(Id, i64)>) -> Reply<serde_json::Value> {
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

async fn github_sync_now(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::GithubStatus> {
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

async fn github_status(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::GithubStatus> {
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

async fn project_icon(State(api): State<Api>, Path(id): Path<Id>) -> Result<Response, Failure> {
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

async fn delete_project(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    for s in api.runner.store().sessions()?.iter().filter(|s| s.project_id == id) {
        api.runner.interrupt_by(s.id, crate::runner::StopBy::User);
    }
    api.runner.store().delete_project(id)?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

async fn sync_project(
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

async fn list_notes(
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
struct RestoreNote {
    version: Id,
}

async fn restore_note(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(req): Json<RestoreNote>,
) -> Reply<()> {
    api.runner.store().restore_note(id, req.version)?;
    changed(&api);
    Ok(Json(()))
}

async fn list_prompts(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::prompts::Template>> {
    let project = api.runner.store().project(id)?;
    let home = dirs::home_dir().unwrap_or_default();
    Ok(Json(agentbench_core::prompts::load(&home, Some(std::path::Path::new(&project.path)))))
}

async fn compact_memory(
    State(api): State<Api>,
    Json(req): Json<agentbench_core::MemoryCompactRequest>,
) -> Reply<agentbench_core::MemoryCompaction> {
    let store = api.runner.store();
    let (project, global) = match req.scope.trim().to_lowercase().as_str() {
        "" | "project" => (Some(req.project.ok_or_else(|| bad("name the project"))?), false),
        "global" => (None, true),
        "all" => (None, true),
        other => return Err(bad(format!("{other} is not a scope: project, global or all"))),
    };
    let mut scopes = crate::compact::scopes(store, project, global);
    if req.scope.trim().eq_ignore_ascii_case("global") {
        scopes.retain(|(s, _)| *s == crate::memory::Scope::Global);
    }
    let target = crate::compact::target(&api.runner).map_err(bad)?;
    let done = crate::compact::run(store, &target, scopes, true).await;
    changed(&api);
    Ok(Json(done))
}

#[derive(serde::Deserialize)]
struct RestoreMemory {
    #[serde(default)]
    project: Option<Id>,
    version: String,
}

async fn restore_memory(State(api): State<Api>, Json(req): Json<RestoreMemory>) -> Reply<()> {
    let scope = match req.project {
        Some(id) => crate::memory::Scope::Project(id),
        None => crate::memory::Scope::Global,
    };
    api.runner.store().memory_store().restore(scope, &req.version).map_err(bad)?;
    changed(&api);
    Ok(Json(()))
}

async fn get_memory_settings(State(api): State<Api>) -> Reply<agentbench_core::MemorySettings> {
    Ok(Json(crate::compact::settings(api.runner.store())))
}

async fn put_memory_settings(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::MemorySettings>,
) -> Reply<agentbench_core::MemorySettings> {
    Ok(Json(crate::compact::save_settings(api.runner.store(), new).map_err(bad)?))
}

async fn get_vision(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Option<agentbench_core::Vision>> {
    let store = api.runner.store();
    store.project(id)?;
    Ok(Json(store.vision(id)?))
}

async fn put_vision(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(body): Json<agentbench_core::VisionBody>,
) -> Reply<agentbench_core::Vision> {
    let v = api.runner.store().set_vision(id, body, "user")?;
    changed(&api);
    Ok(Json(v))
}

async fn vision_history(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Vision>> {
    let store = api.runner.store();
    store.project(id)?;
    Ok(Json(store.vision_versions(id)?))
}

#[derive(serde::Deserialize)]
struct RestoreVision {
    version: Id,
}

async fn restore_vision(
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

async fn list_worktrees(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Worktree>> {
    api.runner.store().project(id)?;
    Ok(Json(api.runner.store().worktrees(Some(id))?))
}

async fn add_worktree(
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
struct Force {
    #[serde(default)]
    force: bool,
}

async fn remove_worktree(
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

#[derive(Deserialize, Default)]
struct IssuesQuery {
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

async fn issues(
    State(api): State<Api>,
    scope: Option<axum::Extension<SessionScope>>,
    Query(q): Query<IssuesQuery>,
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

async fn issue(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::Issue> {
    Ok(Json(api.runner.store().issue(id)?))
}

async fn add_issue(
    State(api): State<Api>,
    Json(new): Json<NewIssue>,
) -> Reply<agentbench_core::Issue> {
    crate::parking::refuse(&new.labels).map_err(bad)?;
    let issue = api.runner.store().add_issue(&new)?;
    crate::work::note_estimate_later(api.runner.store(), &issue);
    changed(&api);
    Ok(Json(issue))
}

async fn list_nodes(State(api): State<Api>) -> Reply<Vec<agentbench_core::nodes::Node>> {
    Ok(Json(crate::placing::node_list(&api.runner)))
}

async fn make_node_link(
    State(api): State<Api>,
    body: Option<Json<agentbench_core::nodes::NewNodeLink>>,
) -> Reply<agentbench_core::nodes::NodeLinkMade> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    let public = api.runner.store().setting("node_link_url").ok().flatten();
    let base = api.runner.base.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let chosen = crate::nodes::choose_url(ask.url.as_deref(), public.as_deref(), base.listen, base.tls, crate::connect::route_address).map_err(bad)?;
    let name = ask.name.unwrap_or_default();
    let mut made = crate::nodes::make_link(api.runner.store(), &chosen.url, name.trim())?;
    made.source = chosen.source;
    Ok(Json(made))
}

async fn revoke_node(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    api.runner.store().revoke_node(id)?;
    api.runner.links.command(id, agentbench_core::nodes::Wire::Bye { reason: "revoked".into() });
    api.runner.remove_node(id).await?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

async fn update_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::Node> {
    let store = api.runner.store();
    let node = store.node(id)?;
    if node.revoked {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is revoked", node.name)));
    }
    let live = api.runner.links.state(id);
    if !live.online {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is offline", node.name)));
    }
    let busy = store.sessions()?.into_iter().any(|s| api.runner.is_running(s.id) && store.worktree(s.worktree_id).is_ok_and(|t| t.node == id));
    if busy || live.sessions > 0 {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} has a live session; wait for it to finish or drain the node first", node.name)));
    }
    if !live.caps.iter().any(|c| c == agentbench_core::nodes::CAP_UPDATE) {
        return Err(Failure(StatusCode::CONFLICT, agentbench_core::nodes::outdated_line(&node.name, &live.version, &live.caps)));
    }
    if node.os != std::env::consts::OS || node.arch != std::env::consts::ARCH {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is {} {} and the primary is {} {}, so its binary does not run there", node.name, node.os, node.arch, std::env::consts::OS, std::env::consts::ARCH)));
    }
    let path = store.setting("node_update_binary").ok().flatten().filter(|p| !p.trim().is_empty()).map(std::path::PathBuf::from).unwrap_or_else(crate::restart::program);
    let bytes = tokio::fs::read(&path).await.map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", path.display())))?;
    let head = agentbench_core::nodes::Wire::Update { sha256: crate::worker::sha256_hex(&bytes), version: crate::link::primary_version().to_string(), os: node.os.clone(), arch: node.arch.clone() };
    api.runner.links.push_update(id, head, bytes, std::time::Duration::from_secs(120)).await.map_err(|e| Failure(StatusCode::BAD_GATEWAY, e))?;
    changed(&api);
    Ok(Json(store.node(id)?))
}

async fn forget_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::NodeForgotten> {
    let done = api.runner.forget_node(id)?;
    changed(&api);
    Ok(Json(done))
}

async fn drain_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::Node> {
    api.runner.store().drain_node(id)?;
    api.runner.links.command(id, agentbench_core::nodes::Wire::Drain {});
    changed(&api);
    Ok(Json(api.runner.store().node(id)?))
}

async fn node_link(State(api): State<Api>, mut req: Request) -> Response {
    use hyper_util::rt::TokioIo;
    let key = match req.headers().get(header::SEC_WEBSOCKET_KEY).and_then(|v| v.to_str().ok()) {
        Some(k) if req.headers().get(header::UPGRADE).is_some_and(|u| u.as_bytes().eq_ignore_ascii_case(b"websocket")) => k.to_string(),
        _ => return Failure(StatusCode::BAD_REQUEST, "this endpoint upgrades to a websocket".into()).into_response(),
    };
    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
    let upgrade = hyper::upgrade::on(&mut req);
    let (store, links) = (api.runner.store().clone(), api.runner.links.clone());
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            TokioIo::new(io),
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            Some(crate::link::socket_config()),
        )
        .await;
        crate::link::serve(ws, store, links).await;
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(axum::body::Body::empty())
        .unwrap_or_default()
}

async fn issue_work(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::work::IssueWork> {
    Ok(Json(api.runner.store().issue_work(id)?))
}

#[derive(serde::Deserialize, Default)]
struct WorkParams {
    project: Option<Id>,
    label: Option<String>,
    model: Option<String>,
    since: Option<String>,
    goal: Option<String>,
    by: Option<String>,
    format: Option<String>,
}

async fn work_summary(State(api): State<Api>, Query(p): Query<WorkParams>) -> Result<Response, Failure> {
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

async fn work_estimate(
    State(api): State<Api>,
    Json(q): Json<agentbench_core::work::EstimateQuery>,
) -> Reply<agentbench_core::work::Estimate> {
    Ok(Json(api.runner.store().work_estimate(&q)?))
}

async fn update_issue(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(patch): Json<IssuePatch>,
) -> Reply<agentbench_core::Issue> {
    crate::parking::refuse(patch.labels.as_deref().unwrap_or_default()).map_err(bad)?;
    let before = api.runner.store().issue(id)?;
    let mut issue = api.runner.store().update_issue(id, &patch)?;
    if issue.state != before.state {
        issue = moved(&api, issue).await?;
    }
    changed(&api);
    Ok(Json(issue))
}

async fn issue_deps(State(api): State<Api>, Path(id): Path<Id>) -> Reply<serde_json::Value> {
    Ok(Json(deps_json(&api.runner.store().issue(id)?)))
}

fn deps_json(i: &agentbench_core::Issue) -> serde_json::Value {
    json!({ "depends_on": i.depends_on, "waiting_on": i.waiting_on, "blocks": i.blocks })
}

async fn set_issue_deps(
    State(api): State<Api>,
    Path(id): Path<Id>,
    Json(deps): Json<Vec<Id>>,
) -> Reply<serde_json::Value> {
    api.runner.store().set_deps(id, &deps)?;
    changed(&api);
    Ok(Json(deps_json(&api.runner.store().issue(id)?)))
}

async fn get_spawns() -> Json<serde_json::Value> {
    let mut by_name: std::collections::BTreeMap<String, u64> = Default::default();
    for (call, n) in crate::git::spawn_counts() {
        let name = call.split(' ').next().unwrap_or_default().to_string();
        *by_name.entry(name).or_default() += n;
    }
    let by_call: Vec<serde_json::Value> =
        by_name.into_iter().map(|(k, n)| json!({ "call": k, "count": n })).collect();
    Json(json!({ "total": crate::git::spawn_total(), "by_call": by_call }))
}

async fn get_connection(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let db = store.db_path().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    let available = crate::host::mem_available();
    let settings = crate::store::connection_settings(db, available);
    let pragmas: Vec<serde_json::Value> = crate::store::pragmas(&settings)
        .into_iter()
        .map(|(name, value, why)| json!({ "name": name, "value": value, "reason": why }))
        .collect();
    let plans = [
        (
            "overview",
            format!("SELECT {} FROM issues WHERE state != 'done' ORDER BY priority DESC, updated_at DESC", crate::store::ISSUE_LIST_PROBE),
        ),
        ("sessions", crate::store::SESSION_PROBE.to_string()),
        ("autopilot", "SELECT id, kind, ref_id, created_at FROM changes WHERE id > 0 ORDER BY id LIMIT 1000".to_string()),
        ("changes", "SELECT id, kind, ref_id FROM changes WHERE id > 0 ORDER BY id LIMIT 1000".to_string()),
    ];
    let mut plan_rows = Vec::new();
    for (name, sql) in plans {
        let plan = store.query_plan(&sql).unwrap_or_else(|e| format!("cannot plan: {e}"));
        plan_rows.push(json!({ "read": name, "sql": sql, "plan": plan }));
    }
    Ok(Json(json!({
        "database_bytes": db,
        "memory_available": available,
        "cache_kib": settings.cache_kib,
        "mmap_bytes": settings.mmap_bytes,
        "reason": settings.reason,
        "pragmas": pragmas,
        "plans": plan_rows,
    })))
}

async fn get_disk(State(api): State<Api>) -> Reply<agentbench_core::disk::DiskReport> {
    let store = api.runner.store().clone();
    let sizer = crate::disk::shared_sizer();
    let report = tokio::task::spawn_blocking(move || crate::disk::report(&store, &crate::target_dirs::Ctx::system(&store), &sizer))
        .await
        .map_err(|e| StoreError(e.to_string()))?;
    Ok(Json(report))
}

async fn post_disk_sweep(State(api): State<Api>, body: Option<Json<agentbench_core::disk::DiskSweepRequest>>) -> Reply<agentbench_core::disk::DiskSweep> {
    let req = body.map(|b| b.0).unwrap_or(agentbench_core::disk::DiskSweepRequest { dry_run: true, pressure: false });
    let store = api.runner.store().clone();
    let out = tokio::task::spawn_blocking(move || {
        let ctx = crate::target_dirs::Ctx::system(&store);
        let cfg = crate::disk::config(&store);
        let root = ctx.root.clone();
        let mode = if req.pressure { crate::disk::Mode::Pressure } else { crate::disk::Mode::Policy };
        let out = crate::disk::sweep(&store, &ctx, &cfg, &|| crate::target_dirs::free_space(&root), mode, req.dry_run, true);
        if !req.dry_run {
            for r in &out.removed {
                let _ = store.log_autopilot(None, None, &crate::disk::log_line(r));
            }
        }
        out
    })
    .await
    .map_err(|e| StoreError(e.to_string()))?;
    changed(&api);
    Ok(Json(out))
}

async fn get_autopilot(State(api): State<Api>) -> Reply<agentbench_core::AutopilotState> {
    Ok(Json(crate::autopilot::state_for(&api.runner)))
}

async fn model_table(
    State(api): State<Api>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Reply<agentbench_core::ModelTable> {
    let store = api.runner.store();
    let projects = store.projects().map_err(Failure::from)?;
    let project = match q.get("project").map(String::as_str).filter(|n| !n.is_empty()) {
        Some(name) => projects
            .iter()
            .find(|p| p.name == *name || p.id.to_string() == *name)
            .map(|p| p.id)
            .ok_or_else(|| crate::api::bad(format!("no project named {name}")))?,
        None => projects.first().map(|p| p.id).ok_or_else(|| crate::api::bad("there are no projects"))?,
    };
    Ok(Json(crate::models::table(&api.runner, "native", project)))
}

async fn patch_autopilot(
    State(api): State<Api>,
    Json(patch): Json<agentbench_core::AutopilotPatch>,
) -> Reply<agentbench_core::AutopilotState> {
    crate::autopilot::apply(api.runner.store(), &patch)?;
    let state = crate::autopilot::state_for(&api.runner);
    changed(&api);
    Ok(Json(state))
}

async fn accept_proposal(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<agentbench_core::Proposal> {
    let store = api.runner.store();
    let proposal = store.proposal(id)?;
    if proposal.state != agentbench_core::ProposalState::Pending {
        return Err(bad("that proposal was already decided"));
    }
    if crate::add_project::request_of(&proposal).is_some() {
        return Ok(Json(decide_add_project(&api, id, true).await?));
    }
    for change in &proposal.changes {
        match change {
            agentbench_core::Change::Update { issue_id, patch } => {
                let before = store.issue(*issue_id)?;
                let mut issue = store.update_issue(*issue_id, patch)?;
                if issue.state != before.state {
                    issue = moved(&api, issue).await?;
                }
                let _ = issue;
            }
            agentbench_core::Change::Comment { issue_id, body } => {
                store.add_comment(
                    *issue_id,
                    &NewComment { author: Some("triage".into()), body: body.clone() },
                )?;
            }
            agentbench_core::Change::Create { issue } => {
                store.add_issue(issue)?;
            }
            agentbench_core::Change::AddProject { .. } => {}
            agentbench_core::Change::GlobalNote { topic, note } => {
                store.set_global_note(topic, note)?;
                crate::compact::after_write(&api.runner, crate::memory::Scope::Global);
            }
        }
    }
    let decided = store.decide_proposal(id, agentbench_core::ProposalState::Accepted)?;
    changed(&api);
    Ok(Json(decided))
}

async fn reject_proposal(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<agentbench_core::Proposal> {
    if crate::add_project::request_of(&api.runner.store().proposal(id)?).is_some() {
        return Ok(Json(decide_add_project(&api, id, false).await?));
    }
    let decided =
        api.runner.store().decide_proposal(id, agentbench_core::ProposalState::Rejected)?;
    changed(&api);
    Ok(Json(decided))
}

async fn decide_add_project(
    api: &Api,
    id: Id,
    accept: bool,
) -> Result<agentbench_core::Proposal, Failure> {
    let store = api.runner.store();
    let request = crate::add_project::request_of(&store.proposal(id)?).cloned();
    let home = dirs::home_dir().unwrap_or_default();
    let outcome = {
        let (store, home) = (store.clone(), home.clone());
        tokio::task::spawn_blocking(move || crate::add_project::decide(&store, &home, id, accept))
            .await
            .map_err(|e| bad(e.to_string()))?
    }
    .map_err(bad)?;
    if let Some(session) = request.and_then(|r| r.requester).and_then(|s| store.session(s).ok()) {
        let note = crate::add_project::requester_message(&outcome);
        let _ = api.runner.tell(&session, &note, crate::runner::Origin::new("add_project", None));
    }
    changed(api);
    Ok(store.proposal(id)?)
}

const AUTORUN_AGENT: &str = "native";

async fn get_global_notes(State(api): State<Api>) -> Reply<serde_json::Value> {
    let notes = api.runner.store().global_notes()?;
    let notes: Vec<_> = notes.into_iter().map(|(t, n)| json!({ "topic": t, "note": n })).collect();
    Ok(Json(json!(notes)))
}

async fn put_global_note(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let topic = body["topic"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let topic = topic.ok_or_else(|| bad("missing `topic`"))?;
    let note = body["note"].as_str().unwrap_or_default();
    api.runner.store().set_global_note(topic, note)?;
    crate::compact::after_write(&api.runner, crate::memory::Scope::Global);
    changed(&api);
    get_global_notes(State(api)).await
}

async fn get_web_search() -> Reply<agentbench_core::WebSearchStatus> {
    Ok(Json(crate::web_search::status()))
}

async fn test_web_search(
    body: Option<Json<agentbench_core::WebSearchTest>>,
) -> Reply<agentbench_core::WebSearchTestResult> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(crate::web_search::test(ask.queries).await))
}

async fn get_shell(State(api): State<Api>) -> Reply<agentbench_core::ShellSettings> {
    Ok(Json(crate::shell_setting::settings(api.runner.store())))
}

async fn put_shell(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::ShellSettings>,
) -> Reply<agentbench_core::ShellSettings> {
    crate::shell_setting::save(api.runner.store(), &body).map(Json).map_err(bad)
}

async fn get_restart(State(api): State<Api>) -> Reply<agentbench_core::RestartSettings> {
    Ok(Json(crate::restart::settings(api.runner.store())))
}

async fn put_restart(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::RestartSettings>,
) -> Reply<agentbench_core::RestartSettings> {
    crate::restart::save(api.runner.store(), &body).map(Json).map_err(bad)
}

async fn restart_server(
    State(api): State<Api>,
    body: Option<Json<agentbench_core::RestartRequest>>,
) -> Reply<agentbench_core::Restarted> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(crate::restart::restart(&api.runner, ask.drain_secs, ask.session).await))
}

async fn get_autorun(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let enabled = store.setting("autorun")?.as_deref() == Some("1");
    let agent = store.setting("autorun_agent")?.unwrap_or_else(|| AUTORUN_AGENT.into());
    Ok(Json(json!({ "enabled": enabled, "agent": agent })))
}

async fn put_autorun(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let enabled = body["enabled"].as_bool().unwrap_or(false);
    store.set_setting("autorun", if enabled { "1" } else { "0" })?;
    if let Some(agent) = body["agent"].as_str().filter(|a| !a.trim().is_empty()) {
        store.set_setting("autorun_agent", agent.trim())?;
    }
    get_autorun(State(api)).await
}

async fn moved(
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

async fn delete_issue(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    api.runner.store().delete_issue(id)?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

async fn comments(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<Vec<agentbench_core::Comment>> {
    api.runner.store().issue(id)?;
    Ok(Json(api.runner.store().comments(id)?))
}

async fn add_comment(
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

async fn sessions(State(api): State<Api>, scope: Option<axum::Extension<SessionScope>>) -> Reply<Vec<agentbench_core::Session>> {
    let mut all = api.runner.store().sessions()?;
    if let Some(axum::Extension(SessionScope(project))) = scope {
        all.retain(|s| s.project_id == project);
    }
    Ok(Json(api.runner.with_queued(all)))
}

async fn session(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<agentbench_core::Session> {
    let session = api.runner.store().session(id)?;
    Ok(Json(api.runner.with_queued(vec![session]).remove(0)))
}

async fn rename_session(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(patch): Json<agentbench_core::SessionPatch>,
) -> Reply<agentbench_core::Session> {
    if let Some(title) = &patch.title {
        api.runner.store().set_title(id, title, true)?;
        changed(&api);
    }
    if let Some(on) = patch.queue_system {
        api.runner.store().set_queue_system(id, on)?;
        changed(&api);
    }
    if let Some(model) = &patch.model {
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

async fn spawn(api: &Api, new: NewSession) -> Result<agentbench_core::Session, Failure> {
    let runner = api.runner.clone();
    tokio::task::spawn_blocking(move || runner.start_session(new))
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(Failure::from)
}

#[derive(Deserialize)]
struct OpenSupervisor {
    agent: String,
}

async fn open_supervisor(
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

async fn add_session(
    State(api): State<Api>,
    Json(new): Json<NewSession>,
) -> Reply<agentbench_core::Session> {
    Ok(Json(spawn(&api, new).await?))
}

async fn start_issue(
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

async fn delete_session(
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
struct After {
    #[serde(default)]
    after: Id,
    before: Option<Id>,
    limit: Option<usize>,
}

async fn messages(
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
struct SearchParams {
    #[serde(default)]
    q: String,
    project: Option<Id>,
}

async fn search(
    State(api): State<Api>,
    Query(p): Query<SearchParams>,
) -> Reply<agentbench_core::SearchResults> {
    let store = api.runner.store().clone();
    let found = tokio::task::spawn_blocking(move || crate::search::search(&store, &p.q, p.project))
        .await
        .map_err(|e| bad(e.to_string()))??;
    Ok(Json(found))
}

fn strip_inline_images(message: &mut serde_json::Value) {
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

async fn send(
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
        return Ok((StatusCode::ACCEPTED, Json(agentbench_core::SendAck { duplicate: true })));
    }
    crate::autopilot::mark_human(api.runner.store(), &session);
    api.runner
        .send_reply(&session, &msg.text, &msg.attachments, msg.voice, msg.reply_to, msg.client_id.as_deref())
        .map_err(|e| if e.is_missing() { bad(e.0) } else { Failure(StatusCode::CONFLICT, e.0) })?;
    crate::process::correction(api.runner.store(), &session, &msg.text);
    Ok((StatusCode::ACCEPTED, Json(agentbench_core::SendAck::default())))
}

async fn get_approvals(State(api): State<Api>) -> Json<Vec<agentbench_core::OpenApproval>> {
    Json(api.runner.open_approvals())
}

async fn decide_approval(
    State(api): State<Api>,
    Path(id): Path<String>,
    Json(d): Json<agentbench_core::Decide>,
) -> Result<StatusCode, Failure> {
    let open = api
        .runner
        .open_approvals()
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "that approval is no longer open".into()))?;
    if let Ok(session) = open.session_id.parse::<SessionId>().map_err(|_| ()).and_then(|s| api.runner.store().session(s).map_err(|_| ())) {
        crate::autopilot::mark_human(api.runner.store(), &session);
    }
    api.runner.decide_approval(&id, d.choice, &d.reason).map_err(|e| Failure(StatusCode::CONFLICT, e.0))?;
    Ok(StatusCode::ACCEPTED)
}

async fn answer(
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
    api.runner.answer(id, &a.question, answers).map_err(|e| Failure(StatusCode::CONFLICT, e.0))?;
    Ok(StatusCode::ACCEPTED)
}

async fn attachment(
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

#[derive(serde::Deserialize)]
struct DeviceBody {
    action: String,
    session: SessionId,
    #[serde(default)]
    reason: String,
}

async fn get_devices(State(api): State<Api>) -> Reply<Vec<agentbench_core::DeviceLease>> {
    Ok(Json(api.runner.store().leases()?))
}

async fn get_device(State(api): State<Api>, Path(name): Path<String>) -> Reply<serde_json::Value> {
    let held = api.runner.store().lease(&name)?;
    Ok(Json(match held {
        Some((lease, live)) => json!({ "device": name, "lease": lease, "stale": !live }),
        None => json!({ "device": name, "lease": null, "stale": false }),
    }))
}

async fn post_device(State(api): State<Api>, Path(name): Path<String>, Json(body): Json<DeviceBody>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let me = store.session(body.session)?;
    let listed = store.project(me.project_id)?.devices.iter().any(|d| d.name == name);
    if !listed {
        return Err(bad(format!("no shared device named {name} in this project; list them with agentbench projects set-devices")));
    }
    let out = match body.action.as_str() {
        "acquire" | "steal" => {
            if body.reason.trim().is_empty() {
                return Err(bad("a reason is needed"));
            }
            match store.acquire_device(&name, me.id, body.reason.trim())? {
                crate::devices::Taken::Acquired(lease) => json!({ "message": format!("acquired by {}", me.id), "lease": lease }),
                crate::devices::Taken::Refused(lease) => return Err(Failure(StatusCode::CONFLICT, crate::devices::refused_text(&name, &lease))),
            }
        }
        "release" => match store.lease(&name)? {
            Some((lease, _)) if lease.session != Some(me.id) => {
                return Err(Failure(StatusCode::CONFLICT, format!("not yours: held by {}", crate::devices::holder_text(&lease))));
            }
            Some(_) => {
                store.release_device(&name, me.id)?;
                json!({ "message": "released" })
            }
            None => json!({ "message": "already free" }),
        },
        other => return Err(bad(format!("unknown device action {other}"))),
    };
    changed(&api);
    Ok(Json(out))
}

async fn get_caps(State(api): State<Api>) -> Json<Vec<agent_core::cap::Usage>> {
    Json(crate::caps::usage(api.runner.store()))
}

#[derive(serde::Deserialize)]
struct CapBody {
    mb: u64,
}

async fn put_session_cap(State(api): State<Api>, Path(id): Path<SessionId>, Json(body): Json<CapBody>) -> Reply<Vec<agent_core::cap::Usage>> {
    let store = api.runner.store();
    store.session(id)?;
    crate::caps::set_floor(store, &id.to_string(), body.mb).map_err(|e| bad(&e))?;
    for note in agent_core::cap::refresh() {
        let _ = store.log_autopilot(None, None, &note);
    }
    Ok(Json(crate::caps::usage(store)))
}

async fn release(State(api): State<Api>, Path(id): Path<SessionId>) -> Reply<agentbench_core::Session> {
    let store = api.runner.store();
    store.session(id)?;
    crate::autopilot::release(store, id, "user")?;
    changed(&api);
    Ok(Json(store.session(id)?))
}

async fn adopt(State(api): State<Api>, Path(id): Path<SessionId>) -> Reply<agentbench_core::Session> {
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

async fn interrupt(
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
struct Rewind {
    message_id: Id,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    attachments: Vec<agentbench_core::Upload>,
}

async fn open_messages(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<Vec<agentbench_core::OpenMessage>> {
    api.runner.store().session(id)?;
    Ok(Json(crate::replies::open_list(api.runner.store(), id)))
}

async fn close_message(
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

async fn rewind(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
    Json(req): Json<Rewind>,
) -> Reply<serde_json::Value> {
    let session = api.runner.store().session(id).map_err(|e| Failure(StatusCode::NOT_FOUND, e.0))?;
    crate::autopilot::mark_human(api.runner.store(), &session);
    let rewound = api
        .runner
        .rewind(id, req.message_id, req.text.as_deref(), &req.attachments)
        .map_err(|e| {
            let status = if e.is_missing() { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT };
            Failure(status, e.0)
        })?;
    changed(&api);
    Ok(Json(json!({ "rewound": rewound })))
}

async fn terminal_screen(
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

async fn terminal_input(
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

async fn terminal_close(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Result<StatusCode, Failure> {
    api.runner.store().session(id)?;
    api.runner.terminals.close(id);
    Ok(StatusCode::NO_CONTENT)
}

async fn jobs(
    State(api): State<Api>,
    Path(id): Path<SessionId>,
) -> Reply<Vec<agentbench_core::Job>> {
    api.runner.store().session(id)?;
    Ok(Json(api.runner.jobs(id)))
}

async fn kill_job(
    State(api): State<Api>,
    Path((id, handle)): Path<(SessionId, String)>,
) -> Reply<serde_json::Value> {
    api.runner.store().session(id)?;
    api.runner.kill_job(id, &handle).await.map_err(|e| Failure(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub fn watch_worktrees(api: Api, every: Duration) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let store = api.runner.store().clone();
            if let Ok(Ok(true)) =
                tokio::task::spawn_blocking(move || crate::jobs::timed("worktree sync", || projects::sync_all(&store))).await
            {
                changed(&api);
            }
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agent::JsonCommand;
    use crate::git::testing::repo;
    use crate::store::Store;
    use crate::store::{connection_settings, pragmas};
    use agentbench_core::Entry;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn the_spawn_counts_need_the_bearer_token_and_name_no_directories() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("secret-repo-name");
        crate::git::testing::repo(&repo);
        let _ = crate::git::worktrees(&repo);
        assert_eq!(call(&f.app, "GET", "/api/debug/spawns", None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&f.app, "GET", "/api/debug/spawns", None, Some("wrong")).await.0, StatusCode::UNAUTHORIZED);
        let (status, body) = call(&f.app, "GET", "/api/debug/spawns", None, Some("secret")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["total"].as_u64().unwrap() > 0, "{body}");
        let text = body.to_string();
        assert!(!text.contains("secret-repo-name") && !text.contains('/'), "{text}");
        assert!(body["by_call"].as_array().unwrap().iter().any(|r| r["call"] == "worktree"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_overview_answers_while_the_writer_is_busy_with_a_long_chat_job() {
        const LIVE_SUPERVISOR_ROWS: usize = 49_314;
        const LIVE_ROWS_AFTER_LAST_SUMMARY: usize = 2_045;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("agentbench.db")).unwrap();
        let f = fixture_on(store.clone());
        let (_, main) = crate::store::testing::project(&store, "/chat");
        let chat = store.add_session(main.id, "native", "chat", None, None).unwrap();
        let wire = serde_json::to_string(&Entry::Notice { text: "x".repeat(2000) }).unwrap();
        let summary = serde_json::to_string(&Entry::Summary { text: "s".into() }).unwrap();
        {
            let db = store.db_for_test();
            let tx = db.unchecked_transaction().unwrap();
            for n in 0..LIVE_SUPERVISOR_ROWS {
                let entry = if n == LIVE_SUPERVISOR_ROWS - LIVE_ROWS_AFTER_LAST_SUMMARY { &summary } else { &wire };
                tx.execute("INSERT INTO messages (session_id, entry, created_at) VALUES (?1, ?2, 0)", rusqlite::params![chat.id, entry]).unwrap();
            }
            tx.commit().unwrap();
        }
        let started = std::time::Instant::now();
        let kept = store.messages_since_summary(chat.id).unwrap();
        let job = started.elapsed();
        assert_eq!(kept.len(), LIVE_ROWS_AFTER_LAST_SUMMARY);
        let (held, release) = std::sync::mpsc::channel::<()>();
        let writer = store.clone();
        let holder = std::thread::spawn(move || {
            let guard = writer.db_for_test();
            held.send(()).unwrap();
            std::thread::sleep(job.max(std::time::Duration::from_millis(200)) * 4);
            drop(guard);
        });
        release.recv().unwrap();
        let asked = std::time::Instant::now();
        let (status, _) = call(&f.app, "GET", "/api/overview", None, T).await;
        let answered = asked.elapsed();
        holder.join().unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(answered < job.max(std::time::Duration::from_millis(200)) * 2, "the overview waited {answered:?} on the writer, the job costs {job:?}");
    }

    #[tokio::test]
    async fn responses_carry_nosniff() {
        let f = fixture();
        for (uri, token) in [("/health", None), ("/api/projects", Some("secret")), ("/api/projects", Some("wrong"))] {
            let mut req = axum::http::Request::builder().uri(uri);
            if let Some(t) = token {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let res = f.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(res.headers()["x-content-type-options"], "nosniff", "{uri} {token:?}");
        }
    }

    #[test]
    fn constant_eq_rejects_prefixes_and_other_lengths() {
        assert!(constant_eq(b"secret", b"secret"));
        assert!(!constant_eq(b"secre", b"secret"));
        assert!(!constant_eq(b"secret", b"secre"));
        assert!(!constant_eq(b"", b"secret"));
        assert!(!constant_eq(b"secret", b"secreT"));
        let long = vec![b'a'; 256];
        assert!(!constant_eq(&long, b""));
    }

    struct Fixture {
        app: Router,
        api: Api,
        _dir: tempfile::TempDir,
        repo: std::path::PathBuf,
    }

    fn test_engines() -> crate::engine::Engines {
        let dir = std::env::temp_dir().join(format!("agentbench-api-engines-{}", std::process::id()));
        crate::engine::Engines::new(
            crate::engine::Settings { program: "/no/engine/in/these/tests".into(), cpu: true, ..Default::default() },
            dir.join("models"),
            "whisper-base.en",
            dir.join("engine"),
        )
    }

    fn fixture() -> Fixture {
        fixture_on(Store::memory().unwrap())
    }

    fn fixture_on(store: Store) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let repo_path = dir.path().join("demo");
        repo(&repo_path);
        let echo = JsonCommand {
            name: "echo".into(),
            label: Some("Echo".into()),
            program: "sh".into(),
            args: vec![
                "-c".into(),
                r#"read p; echo "{\"text\":\"echo: $p in $(basename $PWD)\"}""#.into(),
            ],
            resume_args: vec![],
            model_args: vec![],
            prompt_on_stdin: true,
            session: None,
            text: Some("/text".into()),
            error: None,
            input_tokens: None,
            output_tokens: None,
            plain: false,
        };
        let api = Api {
            overview: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
            runner: Runner::new(
                store,
                vec![
                    Box::new(echo),
                    Box::new(crate::agent::native::Native::new(
                        crate::agent::native::Model {
                            url: "http://127.0.0.1:9/v1".into(),
                            model: "test-model".into(),
                            ..Default::default()
                        },
                    )),
                ],
            ),
            token: "secret".into(),
            model: None,
            engines: test_engines(),
        };
        Fixture { app: router(api.clone()), api, _dir: dir, repo: repo_path }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
        token: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = axum::http::Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let req = match body {
            Some(b) => {
                req.header("content-type", "application/json").body(Body::from(b.to_string()))
            }
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    const T: Option<&str> = Some("secret");

    async fn slim_overview_bytes(f: &Fixture) -> usize {
        let req = axum::http::Request::builder()
            .uri(agentbench_core::OVERVIEW_PATH)
            .header("authorization", "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        res.into_body().collect().await.unwrap().to_bytes().len()
    }

    fn file_issues(f: &Fixture, pid: Id, n: usize, state: agentbench_core::IssueState) {
        let body = "a long description that is never shown on the first screen. ".repeat(40);
        for i in 0..n {
            let new = NewIssue { project_id: pid, title: format!("issue {i}"), body: body.clone(), state: Some(state), ..Default::default() };
            f.api.runner.store().add_issue(&new).unwrap();
        }
    }

    #[tokio::test]
    async fn the_overview_stays_small_as_done_issues_pile_up() {
        let f = fixture();
        let pid = project(&f).await;
        file_issues(&f, pid, 20, agentbench_core::IssueState::Todo);
        let open_only = slim_overview_bytes(&f).await;
        file_issues(&f, pid, 300, agentbench_core::IssueState::Done);
        let with_done = slim_overview_bytes(&f).await;
        assert!(with_done < open_only + 512, "done issues grew the overview from {open_only} to {with_done} bytes");
        let bound = 20 * 600 + 64 * 1024;
        assert!(open_only < bound, "20 open issues took {open_only} bytes, over {bound}");
        let (_, o) = call(&f.app, "GET", agentbench_core::OVERVIEW_PATH, None, T).await;
        let o: Overview = serde_json::from_value(o).unwrap();
        assert!(o.issues.iter().all(|i| i.body.is_empty() && i.state.is_open()));
        assert_eq!(o.issues.len(), 20);
        let done: usize = o.issue_tally.iter().filter(|t| t.state == agentbench_core::IssueState::Done).map(|t| t.count).sum();
        assert_eq!(done, 300);
    }

    #[tokio::test]
    async fn an_old_client_still_gets_every_issue_with_its_body() {
        let f = fixture();
        let pid = project(&f).await;
        file_issues(&f, pid, 2, agentbench_core::IssueState::Todo);
        file_issues(&f, pid, 3, agentbench_core::IssueState::Done);
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        let o: Overview = serde_json::from_value(o).unwrap();
        assert_eq!(o.issues.len(), 5);
        assert!(o.issues.iter().all(|i| !i.body.is_empty()));
        let (_, all) = call(&f.app, "GET", "/api/issues", None, T).await;
        assert_eq!(all.as_array().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn done_issues_come_in_pages_and_one_issue_brings_its_body() {
        let f = fixture();
        let pid = project(&f).await;
        file_issues(&f, pid, 5, agentbench_core::IssueState::Done);
        file_issues(&f, pid, 1, agentbench_core::IssueState::Todo);
        let path = agentbench_core::issue_page_path(Some(pid), agentbench_core::IssueState::Done, None, 2);
        let (_, first) = call(&f.app, "GET", &path, None, T).await;
        let first: Vec<agentbench_core::Issue> = serde_json::from_value(first).unwrap();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|i| i.body.is_empty() && i.state == agentbench_core::IssueState::Done));
        let mut seen: Vec<Id> = first.iter().map(|i| i.id).collect();
        let mut cursor = first.last().map(|i| i.id);
        while let Some(c) = cursor {
            let path = agentbench_core::issue_page_path(Some(pid), agentbench_core::IssueState::Done, Some(c), 2);
            let (_, page) = call(&f.app, "GET", &path, None, T).await;
            let page: Vec<agentbench_core::Issue> = serde_json::from_value(page).unwrap();
            cursor = page.last().map(|i| i.id);
            seen.extend(page.iter().map(|i| i.id));
        }
        assert_eq!(seen.len(), 5);
        let (_, one) = call(&f.app, "GET", &format!("/api/issues/{}", seen[0]), None, T).await;
        assert!(one["body"].as_str().unwrap().starts_with("a long description"));
        let (_, other) = call(&f.app, "GET", &agentbench_core::issue_page_path(Some(pid + 1), agentbench_core::IssueState::Done, None, 10), None, T).await;
        assert_eq!(other.as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn the_list_overview_carries_no_bodies_and_the_issue_route_still_brings_one() {
        let f = fixture();
        let pid = project(&f).await;
        file_issues(&f, pid, 8, agentbench_core::IssueState::Todo);
        let (_, listed) = call(&f.app, "GET", &agentbench_core::overview_list_path(), None, T).await;
        let rows = listed["list_issues"].as_array().cloned().unwrap();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|r| r.get("body").is_none()), "{rows:?}");
        assert!(rows.iter().all(|r| r["body_length"].as_u64().unwrap_or(0) > 0), "{rows:?}");
        let id = rows[0]["id"].as_i64().unwrap();
        let (_, one) = call(&f.app, "GET", &format!("/api/issues/{id}"), None, T).await;
        assert!(one["body"].as_str().unwrap().starts_with("a long description"), "{one}");
        let (_, full) = call(&f.app, "GET", "/api/overview", None, T).await;
        let full: Overview = serde_json::from_value(full).unwrap();
        let body_bytes: usize = full.issues.iter().map(|i| i.body.len()).sum();
        assert!(body_bytes > 3000, "{} body characters came down with the old path", body_bytes);
        let listed_bytes = serde_json::to_string(&listed).unwrap().len();
        let full_bytes = serde_json::to_string(&full).unwrap().len();
        assert!(listed_bytes * 3 < full_bytes, "the list answer is {listed_bytes} bytes, the full one {full_bytes}");
    }

    #[tokio::test]
    async fn an_old_server_answer_without_list_rows_is_still_read() {
        let mut o: Overview = serde_json::from_value(serde_json::json!({
            "version": "x", "agents": [], "projects": [], "worktrees": [], "issues": [], "sessions": [], "cursor": 1,
        }))
        .unwrap();
        assert!(o.list_issues.is_empty());
        o.issues.push(agentbench_core::Issue {
            id: 4,
            project_id: 1,
            title: "old".into(),
            body: "the text".into(),
            state: agentbench_core::IssueState::Todo,
            priority: 0,
            labels: vec![],
            goal: None,
            off_vision: false,
            depends_on: vec![],
            waiting_on: vec![],
            blocks: vec![],
            source: Default::default(),
            external_number: None,
            external_url: None,
            external_author: None,
            external_updated_at: None,
            trust: Default::default(),
            ready_by: None,
            held: None,
            model_level: None,
            created_at: 0,
            updated_at: 0,
        });
        let json = serde_json::to_value(&o).unwrap();
        let back: Overview = serde_json::from_value(json).unwrap();
        assert_eq!(back.issues.len(), 1);
    }

    #[tokio::test]
    async fn the_overview_is_held_until_a_change_arrives() {
        let f = fixture();
        let pid = project(&f).await;
        file_issues(&f, pid, 2, agentbench_core::IssueState::Todo);
        let path = agentbench_core::overview_list_path();
        let (_, first) = call(&f.app, "GET", &path, None, T).await;
        let second = call(&f.app, "GET", &path, None, T).await.1;
        assert_eq!(first, second, "the same cursor answered twice without a read");
        call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "new"})), T).await;
        let (_, after) = call(&f.app, "GET", &path, None, T).await;
        assert!(after["cursor"].as_i64().unwrap() > first["cursor"].as_i64().unwrap(), "{after}");
        let rows = after["list_issues"].as_array().unwrap();
        assert!(rows.iter().any(|r| r["title"].as_str() == Some("new")), "{rows:?}");
    }

    #[test]
    fn the_connection_settings_come_from_the_database_and_the_memory() {
        let meg = 1024 * 1024;
        let cases: [(&str, u64, Option<u64>, i64, u64); 6] = [
            ("the measured store and 4 GiB free", 669 * meg, Some(4 * 1024 * meg), (669 * meg / 4 / 1024) as i64, 669 * meg / 4),
            ("a big database and little memory", 8 * 1024 * meg, Some(512 * meg), (512 * meg / 4 / 1024) as i64, 8 * 1024 * meg / 4),
            ("no memory reading", 100 * meg, None, 4 * 1024, 100 * meg / 4),
            ("a tiny database", 1024, Some(8 * 1024 * meg), 4 * 1024, 1024 / 4),
            ("no memory and no database", 0, None, 4 * 1024, 0),
            ("memory smaller than a kibibyte of share", 10 * 1024 * meg, Some(1024), 4 * 1024, 10 * 1024 * meg / 4),
        ];
        for (name, db, available, want_cache, want_mmap) in cases {
            let s = connection_settings(db, available);
            assert_eq!(s.cache_kib, want_cache, "{name}: cache");
            assert_eq!(s.mmap_bytes, want_mmap, "{name}: mapping");
            assert!(s.reason.contains("quarter"), "{name}: {}", s.reason);
        }
        let set = pragmas(&connection_settings(669 * meg, Some(4 * 1024 * meg)));
        let names: Vec<String> = set.iter().map(|(n, _, _)| n.clone()).collect();
        assert_eq!(names, ["journal_mode", "foreign_keys", "busy_timeout", "temp_store", "cache_size", "mmap_size"]);
        assert!(set.iter().all(|(_, _, why)| !why.is_empty()), "every setting says why");
        assert_eq!(set[0].1, "WAL", "WAL stays");
    }

    #[tokio::test]
    async fn the_connection_read_shows_what_was_chosen_and_the_plans() {
        let f = fixture();
        let (_, c) = call(&f.app, "GET", "/api/debug/connection", None, T).await;
        assert!(c["reason"].as_str().unwrap().contains("quarter"), "{c}");
        assert!(c["pragmas"].as_array().unwrap().iter().any(|p| p["name"] == "journal_mode" && p["value"] == "WAL"), "{c}");
        let plans = c["plans"].as_array().unwrap();
        assert_eq!(plans.len(), 4);
        let by = |name: &str| plans.iter().find(|p| p["read"] == name).unwrap()["plan"].as_str().unwrap().to_string();
        assert!(by("changes").contains("INTEGER PRIMARY KEY"), "{}", by("changes"));
        assert!(!by("sessions").contains("SCAN w"), "{}", by("sessions"));
    }

    #[tokio::test]
    async fn the_issue_rows_of_a_project_carry_the_number_and_no_body() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        store
            .mirror_issue(
            pid,
            &crate::store::MirrorIssue {
                number: 41,
                title: "Crash when the config file is empty".into(),
                body: "the stack".into(),
                state: agentbench_core::IssueState::Todo,
                priority: 3,
                labels: vec!["bug".into()],
                author: "alice".into(),
                url: "https://github.com/o/r/issues/41".into(),
                updated_at: crate::store::now(),
                trust: agentbench_core::Trust::Untrusted,
            },
        )
        .expect("the mirrored issue is stored");
        let (status, rows) = call(&f.app, "GET", &agentbench_core::issue_rows_path(Some(pid), None, None, 100), None, T).await;
        assert!(rows.is_array(), "{status} {rows}");
        let rows = rows.as_array().cloned().expect("the answer is a list");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].get("body").is_none(), "{rows:?}");
        assert_eq!(rows[0]["external_number"], json!(41), "{rows:?}");
        assert_eq!(rows[0]["external_author"], json!("alice"), "{rows:?}");
        assert_eq!(rows[0]["body_length"], json!(9), "{rows:?}");
        let (_, other) = call(&f.app, "GET", &agentbench_core::issue_rows_path(Some(pid + 7), None, None, 100), None, T).await;
        assert!(other.as_array().unwrap().is_empty(), "{other}");
    }

    async fn project(f: &Fixture) -> Id {
        let (s, p) = call(
            &f.app,
            "POST",
            "/api/projects",
            Some(json!({"path": f.repo.to_string_lossy()})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{p}");
        p["id"].as_i64().unwrap()
    }

    fn sid(v: &serde_json::Value) -> SessionId {
        v["id"].as_str().expect("a session id").parse().unwrap()
    }

    async fn settle(api: &Api, sid: SessionId) {
        for _ in 0..200 {
            if !api.runner.is_running(sid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("session {sid} never settled");
    }

    #[tokio::test]
    async fn speech_is_sent_as_it_is_and_json_is_still_gzipped() {
        let app = Router::new()
            .route("/a", get(|| async { ([(header::CONTENT_TYPE, "audio/L16")], vec![0u8; 4096]) }))
            .route("/j", get(|| async { Json(json!({ "text": "a".repeat(4096) })) }))
            .layer(compression());
        for (uri, gzipped) in [("/a", false), ("/j", true)] {
            let req = axum::http::Request::get(uri)
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.headers().contains_key("content-encoding"), gzipped, "{uri}");
        }
    }

    #[tokio::test]
    async fn speech_needs_the_token_and_something_to_say() {
        let f = fixture();
        let body = json!({"input": "hello", "voice": "af_heart"});
        let (code, _) = call(&f.app, "POST", "/v1/audio/speech", Some(body), None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        let blank = json!({"input": "   "});
        let (code, _) = call(&f.app, "POST", "/v1/audio/speech", Some(blank), Some("secret")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "nothing to say");
        let long = json!({"input": "a".repeat(INPUT_MAX + 1)});
        let (code, _) = call(&f.app, "POST", "/v1/audio/speech", Some(long), Some("secret")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "too long");
    }

    #[tokio::test]
    async fn the_audio_status_names_a_device_behind_the_token() {
        let f = fixture();
        let (code, _) = call(&f.app, "GET", "/v1/audio/status", None, None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        let (code, v) = call(&f.app, "GET", "/v1/audio/status", None, Some("secret")).await;
        assert_eq!(code, StatusCode::OK);
        assert!(matches!(v["device"].as_str(), Some("GPU" | "CPU")), "{v}");
        assert!(v["speaking_on"].is_null() && v["reading_on"].is_null(), "nothing has run yet");
    }

    #[tokio::test]
    async fn the_speech_models_are_listed_behind_the_token() {
        let f = fixture();
        let (code, _) = call(&f.app, "GET", "/v1/audio/models", None, None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        let (code, v) = call(&f.app, "GET", "/v1/audio/models", None, Some("secret")).await;
        assert_eq!(code, StatusCode::OK);
        let data = v["data"].as_array().unwrap();
        assert!(!data.is_empty());
        assert_eq!(data.iter().filter(|m| m["default"] == true).count(), 1, "one default");
        assert!(data.iter().all(|m| m["id"].is_string() && m["installed"].is_boolean()), "{v}");
    }

    #[tokio::test]
    async fn the_voices_are_listed_behind_the_token() {
        let f = fixture();
        let (code, _) = call(&f.app, "GET", "/v1/audio/voices", None, None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        let (code, v) = call(&f.app, "GET", "/v1/audio/voices", None, Some("secret")).await;
        assert_eq!(code, StatusCode::OK);
        assert!(v["voices"].is_array());
    }

    #[tokio::test]
    async fn an_attached_file_is_kept_shown_and_handed_to_the_agent() {
        use base64::Engine;
        let f = fixture();
        let pid = project(&f).await;
        let png = b"\x89PNG fake bytes";
        let body = json!({
            "project_id": pid,
            "agent": "echo",
            "place": {"kind": "main"},
            "prompt": "look at this",
            "attachments": [{
                "name": "../shot.png",
                "mime": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(png),
            }],
        });
        let (s, session) = call(&f.app, "POST", "/api/sessions", Some(body), T).await;
        assert_eq!(s, StatusCode::OK, "{session}");
        let id = sid(&session);
        settle(&f.api, id).await;
        let (_, msgs) = call(&f.app, "GET", &format!("/api/sessions/{id}/messages"), None, T).await;
        let first = &msgs[0]["entry"];
        assert_eq!(first["text"], "look at this");
        let file = &first["attachments"][0];
        assert_eq!(
            (file["name"].as_str(), file["mime"].as_str()),
            (Some("shot.png"), Some("image/png"))
        );
        let aid = file["id"].as_i64().unwrap();
        let said = msgs[1]["entry"]["text"].as_str().unwrap();
        assert!(said.contains("look at this"), "{said}");
        let path =
            std::env::temp_dir().join("agentbench").join(id.to_string()).join(format!("{aid}.png"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            png,
            "the file is written where the agent is told"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            assert_eq!(mode(&path), 0o600);
        }

        let req = axum::http::Request::builder()
            .uri(format!("/api/sessions/{id}/attachments/{aid}"))
            .header("authorization", "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "image/png");
        assert_eq!(&res.into_body().collect().await.unwrap().to_bytes()[..], png);

        let (_, other) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}})),
            T,
        )
        .await;
        let (s, _) = call(
            &f.app,
            "GET",
            &format!("/api/sessions/{}/attachments/{aid}", sid(&other)),
            None,
            T,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "another chat cannot read it");

        let (s, _) = call(&f.app, "DELETE", &format!("/api/sessions/{id}"), None, T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(!path.parent().unwrap().exists(), "deleting the session removes its files");
    }

    #[tokio::test]
    async fn a_slash_template_is_stored_expanded() {
        let f = fixture();
        let dir = f.repo.join(".agents/prompts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zz-greet.md"), "---\ndescription: Greet\n---\nHello ${1:-world} and $2\n").unwrap();
        let pid = project(&f).await;
        let (_, listed) = call(&f.app, "GET", &format!("/api/projects/{pid}/prompts"), None, T).await;
        assert!(listed.as_array().unwrap().iter().any(|t| t["name"] == "zz-greet" && t["description"] == "Greet"), "{listed}");
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}})),
            T,
        )
        .await;
        let id = sid(&session);
        let (s, e) = call(
            &f.app,
            "POST",
            &format!("/api/sessions/{id}/messages"),
            Some(json!({"text": "/zz-greet \"big team\" now"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{e}");
        settle(&f.api, id).await;
        let (_, msgs) = call(&f.app, "GET", &format!("/api/sessions/{id}/messages"), None, T).await;
        let text = msgs.to_string();
        assert!(text.contains("Hello big team and now"), "{text}");
        assert!(!text.contains("/zz-greet \\\"big"), "{text}");
    }

    #[tokio::test]
    async fn a_reply_to_round_trips_through_the_messages_api_and_refuses_a_stranger() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "first"})),
            T,
        )
        .await;
        let id = sid(&session);
        settle(&f.api, id).await;
        let path = format!("/api/sessions/{id}/messages");
        let (_, msgs) = call(&f.app, "GET", &path, None, T).await;
        let first = msgs.as_array().unwrap().iter().find(|m| m["entry"]["kind"] == "user" || m["entry"]["kind"] == "wire").unwrap()["id"].as_i64().unwrap();
        let (s, e) = call(&f.app, "POST", &path, Some(json!({"text": "and this", "reply_to": first})), T).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{e}");
        settle(&f.api, id).await;
        let (_, msgs) = call(&f.app, "GET", &path, None, T).await;
        let replied: Vec<_> = msgs.as_array().unwrap().iter().filter(|m| m["reply"]["to"] == first * agentbench_core::SHOWN_PER_ROW).collect();
        assert_eq!(replied.len(), 1, "{msgs}");
        assert_eq!(replied[0]["reply"]["status"], "answered");
        let (s, _) = call(&f.app, "POST", &path, Some(json!({"text": "x", "reply_to": 999_999})), T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn search_finds_the_session_and_message_across_chats_and_scopes_to_a_project() {
        let f = fixture();
        let pid = project(&f).await;
        let mut ids = Vec::new();
        for word in ["pomegranate", "quince"] {
            let (_, session) = call(
                &f.app,
                "POST",
                "/api/sessions",
                Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": format!("remember the {word}")})),
                T,
            )
            .await;
            let id = sid(&session);
            settle(&f.api, id).await;
            ids.push(id);
        }
        let (s, found) = call(&f.app, "GET", &format!("/api/search?q=POMEGRANATE&project={pid}"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{found}");
        let hits = found["hits"].as_array().unwrap();
        assert!(!hits.is_empty(), "{found}");
        assert!(hits.iter().all(|h| h["session_id"] == json!(ids[0].to_string())), "{found}");
        assert!(hits[0]["snippet"].as_str().unwrap().contains("pomegranate"));
        assert!(hits[0]["message_id"].as_i64().unwrap() > 0 && hits[0]["at"].as_i64().unwrap() > 0);
        let (_, none) = call(&f.app, "GET", &format!("/api/search?q=pomegranate&project={}", pid + 1000), None, T).await;
        assert!(none["hits"].as_array().unwrap().is_empty());
        let (_, empty) = call(&f.app, "GET", "/api/search?q=", None, T).await;
        assert!(empty["hits"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_send_to_a_session_on_an_offline_node_is_refused_and_does_not_mark_the_user_as_driving() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store().clone();
        let (token, _) = store.new_node_link("box").unwrap();
        let seen = crate::nodes::Seen { version: "1".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into() };
        let node = match store.pair_node(&token, "box", &seen).unwrap() {
            crate::nodes::Pair::Paired { id, .. } => id,
            _ => panic!("not paired"),
        };
        let path = f._dir.path().join("node-tree");
        std::fs::create_dir_all(&path).unwrap();
        let tree = store.add_node_worktree(pid, &path.to_string_lossy(), Some("feat"), Some("abcdef1234567890"), node).unwrap();
        let session = store.add_session(tree.id, "echo", "w", None, None).unwrap();
        let (s, e) = call(
            &f.app,
            "POST",
            &format!("/api/sessions/{}/messages", session.id),
            Some(json!({"text": "hello"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        assert!(e.to_string().contains("offline"), "{e}");
        assert!(!crate::autopilot::user_driven(&store, &session));
        assert!(!crate::autopilot::human_ahead_of_supervisor(&store, &session));
    }

    #[tokio::test]
    async fn a_file_that_is_not_base64_is_refused() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}})),
            T,
        )
        .await;
        let body = json!({"text": "x", "attachments": [{"name": "a.png", "mime": "image/png", "data": "%%%"}]});
        let (s, e) = call(
            &f.app,
            "POST",
            &format!("/api/sessions/{}/messages", sid(&session)),
            Some(body),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{e}");
        assert!(e["error"].as_str().unwrap().contains("base64"), "{e}");
    }

    #[tokio::test]
    async fn only_a_title_cut_from_the_prompt_may_be_replaced_later() {
        let f = fixture();
        let pid = project(&f).await;
        let start = |extra: serde_json::Value| {
            let mut body = json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            call(&f.app, "POST", "/api/sessions", Some(body), T)
        };
        let (_, cut) = start(json!({"prompt": "fix the login loop"})).await;
        let (_, named) = start(json!({"prompt": "fix the login loop", "title": "Mine"})).await;
        let (_, blank) = start(json!({})).await;
        let store = f.api.runner.store();
        assert!(store.title_is_auto(sid(&cut)).unwrap());
        assert!(!store.title_is_auto(sid(&named)).unwrap());
        assert!(store.title_is_auto(sid(&blank)).unwrap());
    }

    #[tokio::test]
    async fn onboarding_saves_providers_hides_keys_and_is_finished_once() {
        let f = fixture();
        let (s, o) = call(&f.app, "GET", "/api/onboarding", None, T).await;
        assert_eq!(s, StatusCode::OK, "{o}");
        assert_eq!(o["needed"], true);
        assert_eq!(o["status"], "new");

        let put = json!([
            {"kind": "openai_key", "key": "sk-secret", "default": true, "medium": "gpt-x"},
            {"kind": "claude_subscription"}
        ]);
        let (s, got) = call(&f.app, "PUT", "/api/onboarding/providers", Some(put), T).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        assert_eq!(got[0]["key"], "");
        assert_eq!(got[0]["has_key"], true);
        let stored = crate::providers::saved(f.api.runner.store());
        assert_eq!(stored[0].key, "sk-secret");

        let again = json!([{"kind": "openai_key", "has_key": true, "default": true, "medium": "gpt-y"}]);
        let (_, got) = call(&f.app, "PUT", "/api/onboarding/providers", Some(again), T).await;
        assert_eq!(got[0]["has_key"], true);
        assert_eq!(crate::providers::saved(f.api.runner.store())[0].key, "sk-secret");

        call(&f.app, "PATCH", "/api/onboarding", Some(json!({"status": "done"})), T).await;
        let (_, o) = call(&f.app, "GET", "/api/onboarding", None, T).await;
        assert_eq!(o["needed"], false);
        assert_eq!(o["status"], "done");
        assert_eq!(o["providers"][0]["key"], "");
        assert_eq!(o["default_agent"], "native");
    }

    #[tokio::test]
    async fn the_test_endpoint_reports_pass_and_the_real_error() {
        let f = fixture();
        let up = crate::providers::tests::fake_server(vec![
            ("/models", 200, r#"{"data":[{"id":"m1"}]}"#),
            ("/chat/completions", 200, r#"{"choices":[]}"#),
        ]);
        let ok = json!({"kind": "endpoint", "url": up});
        let (_, got) = call(&f.app, "POST", "/api/onboarding/test", Some(ok), T).await;
        assert_eq!(got["ok"], true, "{got}");
        let down = crate::providers::tests::fake_server(vec![
            ("/models", 200, r#"{"data":[{"id":"m1"}]}"#),
            ("/chat/completions", 500, r#"{"error":{"message":"model overloaded"}}"#),
        ]);
        let bad = json!({"kind": "endpoint", "url": down});
        let (s, got) = call(&f.app, "POST", "/api/onboarding/test", Some(bad), T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(got["ok"], false);
        assert!(got["message"].as_str().unwrap().contains("model overloaded"), "{got}");
    }

    #[tokio::test]
    async fn the_title_model_is_set_live_and_its_key_never_read_back() {
        use crate::agent::native::{Model, Shared};
        use crate::titles::{TitleModel, Titles};
        let f = fixture();
        let titles = Titles::new(TitleModel::default(), Shared::new(Model::default()));
        let runner = f.api.runner.clone().with_titles(titles.clone());
        let app = router(Api { runner, ..f.api.clone() });
        let url = "http://10.0.0.5:11434/v1";

        let (s, got) = call(&app, "GET", "/api/settings/title", None, T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!((got["enabled"].clone(), got["has_key"].clone()), (json!(true), json!(false)));

        let put = json!({"enabled": true, "url": format!(" {url} "), "model": "tiny", "key": "sk-2", "has_key": false});
        let (s, got) = call(&app, "PUT", "/api/settings/title", Some(put), T).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        assert_eq!((got["key"].clone(), got["has_key"].clone()), (json!(""), json!(true)));
        assert_eq!((titles.config().url.as_str(), titles.config().key.as_str()), (url, "sk-2"));
        assert!(f.api.runner.store().setting("title_model").unwrap().is_some());

        let keep =
            json!({"enabled": false, "url": url, "model": "tiny", "key": "", "has_key": true});
        let (_, got) = call(&app, "PUT", "/api/settings/title", Some(keep), T).await;
        assert_eq!(got["enabled"], false);
        assert_eq!(titles.config().key, "sk-2", "an empty key with has_key keeps the saved one");
        assert!(titles.target().is_none(), "disabled means no title model");

        let drop =
            json!({"enabled": true, "url": url, "model": "tiny", "key": "", "has_key": false});
        call(&app, "PUT", "/api/settings/title", Some(drop), T).await;
        assert_eq!(titles.config().key, "");
    }

    #[tokio::test]
    async fn the_agentbench_model_is_set_live_and_its_key_never_read_back() {
        let f = fixture();
        let shared = crate::agent::native::Shared::new(crate::agent::native::Model::default());
        let api = Api { model: Some(shared.clone()), ..f.api.clone() };
        let app = router(api);
        let (s, m) = call(&app, "GET", "/api/settings/model", None, T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(m["has_key"], false);
        let (s, m) = call(
            &app,
            "PUT",
            "/api/settings/model",
            Some(json!({"url": "http://10.0.0.5:8001/v1", "model": "qwen", "key": "sk-1", "has_key": false})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{m}");
        assert_eq!(m["key"], "");
        assert_eq!(m["has_key"], true);
        assert_eq!(shared.get().key, "sk-1");
        assert_eq!(shared.get().url, "http://10.0.0.5:8001/v1");
        call(
            &app,
            "PUT",
            "/api/settings/model",
            Some(json!({"url": "http://10.0.0.5:8001/v1", "model": "other", "key": "", "has_key": true})),
            T,
        )
        .await;
        assert_eq!(shared.get().key, "sk-1", "an empty key keeps the saved one");
        assert_eq!(shared.get().model, "other");
        let saved = f.api.runner.store().setting("model").unwrap().unwrap();
        assert!(saved.contains("\"other\""));
    }

    #[tokio::test]
    async fn the_supervisor_model_is_a_setting_that_empty_clears() {
        let f = fixture();
        let app = router(f.api.clone());
        let (s, got) = call(&app, "GET", "/api/settings/supervisor-model", None, T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(got, json!({"model": "", "default": "high"}));
        let (s, got) =
            call(&app, "PUT", "/api/settings/supervisor-model", Some(json!({"model": " medium "})), T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(got["model"], "medium");
        let store = f.api.runner.store();
        assert_eq!(crate::providers::supervisor_model(store, "claude").as_deref(), Some("medium"));
        call(&app, "PUT", "/api/settings/supervisor-model", Some(json!({"model": ""})), T).await;
        assert_eq!(crate::providers::supervisor_model(store, "claude").as_deref(), Some("high"));
    }

    #[tokio::test]
    async fn always_allow_for_other_projects_can_be_read_and_taken_back() {
        let f = fixture();
        let app = router(f.api.clone());
        let store = f.api.runner.store();
        store.set_setting("start_session_projects", "[3]").unwrap();
        store.set_setting("start_session_any_project", "1").unwrap();
        let (s, got) = call(&app, "GET", "/api/settings/cross-project", None, T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(got, json!({"any": true, "projects": [3]}));
        let (s, _) = call(&app, "DELETE", "/api/settings/cross-project", None, T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, got) = call(&app, "GET", "/api/settings/cross-project", None, T).await;
        assert_eq!(got, json!({"any": false, "projects": []}));
    }

    #[tokio::test]
    async fn the_model_levels_are_saved_and_a_level_key_is_never_read_back_or_borrowed() {
        let f = fixture();
        let shared = crate::agent::native::Shared::new(crate::agent::native::Model::default());
        let api = Api { model: Some(shared.clone()), ..f.api.clone() };
        let app = router(api);
        let put = |body: serde_json::Value| {
            let app = app.clone();
            async move { call(&app, "PUT", "/api/settings/model", Some(body), T).await }
        };
        let base =
            json!({"url": "http://main/v1", "model": "mid", "key": "main-key", "has_key": false});
        let mut body = base.clone();
        body["low"] = json!({"model": "tiny"});
        body["high"] =
            json!({"url": "http://big/v1", "model": "huge", "key": "big-key", "has_key": false});
        let (s, m) = put(body).await;
        assert_eq!(s, StatusCode::OK, "{m}");
        assert_eq!(m["low"]["model"], "tiny");
        assert_eq!(m["high"]["key"], "");
        assert_eq!(m["high"]["has_key"], true);
        assert_eq!(m["medium"]["model"], "");
        let saved = shared.get();
        assert_eq!(saved.level("low").unwrap().key, "main-key");
        assert_eq!(saved.level("high").unwrap().key, "big-key");
        // Saving again with a blank key keeps the level's key.
        let mut again = base.clone();
        again["high"] =
            json!({"url": "http://big/v1", "model": "huger", "key": "", "has_key": true});
        put(again).await;
        assert_eq!(shared.get().high.key, "big-key");
        assert_eq!(shared.get().high.model, "huger");
        assert_eq!(shared.get().low.model, "", "a level left out is cleared");
        // A level that lost its own server must not keep that server's key.
        let mut bare = base.clone();
        bare["high"] = json!({"model": "huger", "key": "", "has_key": true});
        put(bare).await;
        assert_eq!(shared.get().high.key, "");
        let saved = f.api.runner.store().setting("model").unwrap().unwrap();
        assert!(saved.contains("huger"));
        let mut efforts = base.clone();
        efforts["effort"] = json!("Low");
        efforts["high"] = json!({"model": "huger", "effort": "medium"});
        efforts["low"] = json!({"model": "tiny", "effort": "turbo"});
        let (s, m) = put(efforts).await;
        assert_eq!(s, StatusCode::OK, "{m}");
        assert_eq!(m["effort"], "low");
        assert_eq!(m["high"]["effort"], "medium");
        assert_eq!(m["low"]["effort"], "", "an unknown effort is dropped");
        assert_eq!(shared.get().level("high").unwrap().effort, "medium");
    }

    #[tokio::test]
    async fn levels_and_toggles_are_set_over_the_api_and_shown_in_the_overview() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(o["autopilot"]["default_level"], "delegate");
        assert!(o["projects"][0]["automation"].is_null());
        let uri = format!("/api/projects/{pid}");
        let (s, p) = call(&f.app, "PATCH", &uri, Some(json!({"automation": "full_auto", "risky": ["deploy"]})), T).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        assert_eq!((p["automation"].clone(), p["risky"].clone()), (json!("full_auto"), json!(["deploy"])));
        let (_, p) = call(&f.app, "PATCH", &uri, Some(json!({"automation": null})), T).await;
        assert!(p["automation"].is_null(), "null goes back to the default");
        assert_eq!(p["risky"], json!(["deploy"]));
        let (s, _) = call(&f.app, "PATCH", &uri, Some(json!({"automation": "turbo"})), T).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, a) = call(&f.app, "PATCH", "/api/autopilot", Some(json!({"default_level": "ship"})), T).await;
        assert_eq!(a["default_level"], "ship");
        assert!(a["activity"].as_array().unwrap().iter().any(|x| x["text"].as_str().unwrap().contains("default automation level set to ship")));
    }

    #[tokio::test]
    async fn the_intentional_load_list_round_trips_over_the_api() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/autopilot", None, T).await;
        assert_eq!(a["pressure_intentional"], json!([]));
        let (s, a) = call(&f.app, "PATCH", "/api/autopilot", Some(json!({"pressure_intentional": [" scruple ", ""]})), T).await;
        assert_eq!(s, StatusCode::OK, "{a}");
        assert_eq!(a["pressure_intentional"], json!(["scruple"]));
        let (_, a) = call(&f.app, "GET", "/api/autopilot", None, T).await;
        assert_eq!(a["pressure_intentional"], json!(["scruple"]));
        assert!(a["activity"].as_array().unwrap().iter().any(|x| x["text"] == "intentional load processes: scruple"), "{a}");
        let (_, a) = call(&f.app, "PATCH", "/api/autopilot", Some(json!({"pressure_intentional": []})), T).await;
        assert_eq!(a["pressure_intentional"], json!([]));
    }

    #[tokio::test]
    async fn a_copy_of_the_store_says_so_in_the_overview() {
        let f = fixture();
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert!(o["agents_disabled"].is_null());
        f.api.runner.disable_agents("copy of the store, agents disabled");
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(o["agents_disabled"], "copy of the store, agents disabled");
    }

    #[tokio::test]
    async fn a_project_is_paused_and_resumed_over_the_api() {
        let f = fixture();
        let pid = project(&f).await;
        let (s, p) = call(&f.app, "POST", &format!("/api/projects/{pid}/pause"), Some(json!({"reason": "nothing to do"})), T).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        assert_eq!((p["paused"]["reason"].clone(), p["paused"]["by"].clone()), (json!("nothing to do"), json!("user")));
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(o["projects"][0]["paused"]["reason"], "nothing to do");
        assert_eq!(o["autopilot"]["paused_projects"][0]["project"], "demo");
        let (s, p) = call(&f.app, "POST", &format!("/api/projects/{pid}/resume"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        assert!(p["paused"].is_null());
        let (_, a) = call(&f.app, "GET", "/api/autopilot", None, T).await;
        assert!(a["activity"].as_array().unwrap().iter().any(|x| x["text"] == "resumed demo: the user resumed it"), "{a}");
        let (s, _) = call(&f.app, "POST", "/api/projects/9999/pause", None, T).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_supervisor_chat_is_one_session_and_its_project_is_never_listed() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        crate::projects::ensure_supervisor(f.api.runner.store(), dir.path()).unwrap();
        project(&f).await;

        let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert!(overview["supervisor"].is_null());
        let names: Vec<_> =
            overview["projects"].as_array().unwrap().iter().map(|p| p["name"].clone()).collect();
        assert_eq!(names, [json!("demo")], "the supervisor has no project in the list");
        let (_, listed) = call(&f.app, "GET", "/api/projects", None, T).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(overview["worktrees"].as_array().unwrap().len(), 1, "nor its folder");

        let open = || call(&f.app, "POST", "/api/supervisor", Some(json!({"agent": "echo"})), T);
        let (s, first) = open().await;
        assert_eq!(s, StatusCode::OK, "{first}");
        let (_, again) = open().await;
        assert_eq!(first["id"], again["id"], "one standing chat");
        assert_eq!(first["title"], "Supervisor");
        assert_eq!(f.api.runner.store().sessions().unwrap().len(), 1);

        let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(overview["supervisor"], first["id"]);
    }

    #[tokio::test]
    async fn release_and_adopt_move_a_session_between_the_user_and_the_supervisor() {
        let f = fixture();
        let store = f.api.runner.store().clone();
        let dir = tempfile::tempdir().unwrap();
        let (_, main) = crate::store::testing::project(&store, "/a");
        let child = store.add_session(main.id, "echo", "child", None, None).unwrap();
        let uri = |verb: &str| format!("/api/sessions/{}/{verb}", child.id);

        assert_eq!(call(&f.app, "POST", &uri("release"), None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&f.app, "POST", &uri("adopt"), None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&f.app, "POST", &uri("adopt"), None, T).await.0, StatusCode::BAD_REQUEST, "no supervisor");

        let sup = crate::projects::ensure_supervisor(&store, dir.path()).unwrap();
        let sup_main = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(sup_main.id, "echo", "boss", None, None).unwrap();
        store.set_parent(child.id, Some(boss.id)).unwrap();

        let (s, body) = call(&f.app, "POST", &uri("release"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["released"], true);
        assert!(body["parent"].is_null());

        let (s, body) = call(&f.app, "POST", &uri("adopt"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["parent"], json!(boss.id));
        assert!(body["released"].is_null());
    }

    #[tokio::test]
    async fn every_api_route_needs_the_token() {
        let f = fixture();
        assert_eq!(call(&f.app, "GET", "/health", None, None).await.0, StatusCode::OK);
        assert_eq!(
            call(&f.app, "GET", "/api/issues", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&f.app, "GET", "/api/issues", None, Some("wrong")).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(call(&f.app, "GET", "/api/issues", None, T).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_project_is_its_repo_and_worktrees() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(overview["projects"][0]["name"], "demo");
        assert_eq!(overview["worktrees"].as_array().unwrap().len(), 1);
        assert_eq!(overview["worktrees"][0]["main"], true);

        let (s, w) = call(
            &f.app,
            "POST",
            &format!("/api/projects/{pid}/worktrees"),
            Some(json!({"branch": "side"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{w}");
        assert_eq!(w["branch"], "side");
        let wid = w["id"].as_i64().unwrap();
        let (_, trees) =
            call(&f.app, "GET", &format!("/api/projects/{pid}/worktrees"), None, T).await;
        assert_eq!(trees.as_array().unwrap().len(), 2);
        assert_eq!(
            call(&f.app, "DELETE", &format!("/api/worktrees/{wid}"), None, T).await.0,
            StatusCode::NO_CONTENT
        );
        let (s, _) = call(&f.app, "POST", "/api/projects", Some(json!({"path": "/tmp"})), T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "not a repo");
    }

    #[tokio::test]
    async fn accepting_a_proposal_applies_it_and_rejecting_keeps_it_out() {
        use agentbench_core::{Change, IssuePatch, Proposal, ProposalKind, ProposalState};
        let f = fixture();
        let store = f.api.runner.store();
        let p = store.add_project("other", "/tmp/other", Some("main"), None).unwrap();
        let mk = |project_id| {
            store
                .add_issue(&agentbench_core::NewIssue {
                    project_id,
                    title: "dup".into(),
                    ..Default::default()
                })
                .unwrap()
                .id
        };
        let (a, b) = (mk(p.id), mk(p.id));
        let proposal = |change| Proposal {
            id: 0,
            kind: ProposalKind::Labels,
            summary: "s".into(),
            issues: vec![a],
            sessions: vec![],
            projects: vec![p.id],
            changes: vec![change],
            state: ProposalState::Pending,
            created_at: 0,
        };
        let patch = IssuePatch { priority: Some(7), labels: Some(vec!["bug".into()]), ..Default::default() };
        let yes = store.add_proposal("x:1", &proposal(Change::Update { issue_id: a, patch })).unwrap();
        let no = store
            .add_proposal("x:2", &proposal(Change::Comment { issue_id: b, body: "nope".into() }))
            .unwrap();
        assert_eq!(store.proposals(ProposalState::Pending).unwrap().len(), 2);

        let (st, _) = call(&f.app, "POST", &format!("/api/triage/{yes}/accept"), None, T).await;
        assert_eq!(st, StatusCode::OK);
        let issue = store.issue(a).unwrap();
        assert_eq!((issue.priority, issue.labels), (7, vec!["bug".to_string()]));
        let (st, _) = call(&f.app, "POST", &format!("/api/triage/{yes}/accept"), None, T).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "decided once");

        let (st, _) = call(&f.app, "POST", &format!("/api/triage/{no}/reject"), None, T).await;
        assert_eq!(st, StatusCode::OK);
        assert!(store.comments(b).unwrap().is_empty(), "a rejected proposal changes nothing");
        assert!(store.proposal_known("x:2").unwrap(), "and is remembered");
        assert!(store.proposals(ProposalState::Pending).unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_triage_review_routes_are_gone_and_the_overview_carries_only_the_cards() {
        let f = fixture();
        assert_eq!(call(&f.app, "GET", "/api/triage", None, T).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&f.app, "POST", "/api/triage/run", None, T).await.0, StatusCode::NOT_FOUND);
        let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert!(overview["triage"]["proposals"].as_array().unwrap().is_empty());
        assert_eq!(overview["triage"]["running"], false);
    }

    #[tokio::test]
    async fn accepting_a_global_note_proposal_writes_it_and_rejecting_drops_it() {
        use agentbench_core::{Change, Proposal, ProposalKind, ProposalState};
        let f = fixture();
        let store = f.api.runner.store();
        let mk = |topic: &str| Proposal {
            id: 0,
            kind: ProposalKind::GlobalNote,
            summary: topic.into(),
            issues: vec![],
            sessions: vec![],
            projects: vec![],
            changes: vec![Change::GlobalNote { topic: topic.into(), note: "plain words".into() }],
            state: ProposalState::Pending,
            created_at: 0,
        };
        let yes = store.add_proposal("g:1", &mk("style")).unwrap();
        let no = store.add_proposal("g:2", &mk("other")).unwrap();
        let (st, _) = call(&f.app, "POST", &format!("/api/triage/{no}/reject"), None, T).await;
        assert_eq!(st, StatusCode::OK);
        assert!(store.global_notes().unwrap().is_empty());
        let (st, _) = call(&f.app, "POST", &format!("/api/triage/{yes}/accept"), None, T).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(store.global_notes().unwrap(), [("style".to_string(), "plain words".to_string())]);
    }

    #[tokio::test]
    async fn the_vision_is_read_written_and_restored_over_http() {
        let f = fixture();
        let pid = project(&f).await;
        let path = format!("/api/projects/{pid}/vision");
        let (s, none) = call(&f.app, "GET", &path, None, T).await;
        assert_eq!((s, none), (StatusCode::OK, serde_json::Value::Null));
        let first = json!({"summary": "One", "goals": [{"id": "", "text": "ship"}], "non_goals": ["cloud"]});
        let (s, v) = call(&f.app, "PUT", &path, Some(first), T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!((v["summary"].as_str(), v["author"].as_str()), (Some("One"), Some("user")));
        assert_eq!(v["goals"][0]["id"], "g1");
        assert_eq!(v["goals"][0]["status"], "active");
        let (s, v2) = call(&f.app, "PUT", &path, Some(json!({"summary": "Two"})), T).await;
        assert_eq!(s, StatusCode::OK);
        let (_, now) = call(&f.app, "GET", &path, None, T).await;
        assert_eq!(now["summary"], "Two");
        let (_, versions) = call(&f.app, "GET", &format!("{path}/versions"), None, T).await;
        assert_eq!(versions.as_array().unwrap().len(), 2);
        let first_id = versions[1]["id"].clone();
        assert_ne!(first_id, v2["id"]);
        let (s, back) = call(&f.app, "POST", &format!("{path}/restore"), Some(json!({"version": first_id})), T).await;
        assert_eq!((s, back["summary"].as_str()), (StatusCode::OK, Some("One")));
        let (_, versions) = call(&f.app, "GET", &format!("{path}/versions"), None, T).await;
        assert_eq!(versions.as_array().unwrap().len(), 3, "a restore is a new version");
        let (s, _) = call(&f.app, "POST", &format!("{path}/restore"), Some(json!({"version": 9999})), T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = call(&f.app, "GET", "/api/projects/9999/vision", None, T).await;
        assert_ne!(s, StatusCode::OK);
        let (_, issue) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "t", "goal": "g1"})), T).await;
        assert_eq!(issue["goal"], "g1");
        assert_eq!(issue["off_vision"], false);
    }

    #[tokio::test]
    async fn an_issue_posted_without_a_state_over_rest_stays_todo() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, issue) =
            call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "Plain"})), T).await;
        assert_eq!(issue["state"], "todo");
    }

    #[tokio::test]
    async fn issues_filter_by_label_over_http_and_waiting_gpu_is_accepted() {
        let f = fixture();
        let pid = project(&f).await;
        for (title, labels) in [("a", json!(["waiting-gpu"])), ("b", json!(["bug"])), ("c", json!([]))] {
            let (s, _) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": title, "labels": labels})), T).await;
            assert_eq!(s, StatusCode::OK);
        }
        let (_, all) = call(&f.app, "GET", "/api/issues", None, T).await;
        assert_eq!(all.as_array().unwrap().len(), 3);
        let (_, some) = call(&f.app, "GET", "/api/issues?label=WAITING-GPU", None, T).await;
        let titles: Vec<&str> = some.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["a"]);
    }

    #[tokio::test]
    async fn rest_refuses_every_parking_label_on_file_and_on_update() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, plain) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "plain"})), T).await;
        let plain = plain["id"].as_i64().unwrap();
        for label in crate::parking::LABELS {
            let shouted = label.to_uppercase();
            let (s, out) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "t", "labels": ["bug", shouted]})), T).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{label}: {out}");
            assert!(out["error"].as_str().unwrap().contains(crate::parking::REFUSAL), "{out}");
            let (s, out) = call(&f.app, "PATCH", &format!("/api/issues/{plain}"), Some(json!({"labels": [label]})), T).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{label}: {out}");
            assert!(out["error"].as_str().unwrap().contains(crate::parking::REFUSAL), "{out}");
        }
        assert!(f.api.runner.store().issue(plain).unwrap().labels.is_empty());
        assert_eq!(f.api.runner.store().issues().unwrap().len(), 1, "nothing filed");
        let (s, _) = call(&f.app, "PATCH", &format!("/api/issues/{plain}"), Some(json!({"labels": ["bug"]})), T).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn issues_and_comments_over_http() {
        let f = fixture();
        let pid = project(&f).await;
        let (s, issue) = call(
            &f.app,
            "POST",
            "/api/issues",
            Some(json!({"project_id": pid, "title": "Fix it"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let id = issue["id"].as_i64().unwrap();
        let (_, patched) = call(
            &f.app,
            "PATCH",
            &format!("/api/issues/{id}"),
            Some(json!({"state": "review"})),
            T,
        )
        .await;
        assert_eq!(patched["state"], "review");
        call(
            &f.app,
            "POST",
            &format!("/api/issues/{id}/comments"),
            Some(json!({"body": "looks good"})),
            T,
        )
        .await;
        let (_, comments) =
            call(&f.app, "GET", &format!("/api/issues/{id}/comments"), None, T).await;
        assert_eq!(comments[0]["body"], "looks good");
        assert_eq!(call(&f.app, "GET", "/api/issues/999", None, T).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn issue_dependencies_are_read_and_replaced_over_rest() {
        let f = fixture();
        let pid = project(&f).await;
        let mut ids = Vec::new();
        for t in ["a", "b"] {
            let (_, i) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": t})), T).await;
            ids.push(i["id"].as_i64().unwrap());
        }
        let url = format!("/api/issues/{}/deps", ids[1]);
        let (code, put) = call(&f.app, "PUT", &url, Some(json!([ids[0]])), T).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(put["waiting_on"], json!([ids[0]]));
        assert_eq!(put["depends_on"], json!([ids[0]]));
        assert_eq!(put["blocks"], json!([]));
        let got = call(&f.app, "GET", &url, None, T).await.1;
        assert_eq!(got["depends_on"], json!([ids[0]]));
        let first = call(&f.app, "GET", &format!("/api/issues/{}/deps", ids[0]), None, T).await.1;
        assert_eq!(first["blocks"], json!([ids[1]]));
        let back = format!("/api/issues/{}/deps", ids[0]);
        assert!(!call(&f.app, "PUT", &back, Some(json!([ids[1]])), T).await.0.is_success());
        call(&f.app, "PUT", &url, Some(json!([])), T).await;
        assert_eq!(call(&f.app, "GET", &url, None, T).await.1["depends_on"], json!([]));
    }

    #[tokio::test]
    async fn finishing_a_dependency_over_rest_releases_its_dependent() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, a) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "a"})), T).await;
        let a = a["id"].as_i64().unwrap();
        let (_, b) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "b", "state": "backlog", "depends_on": [a]})), T).await;
        let b = b["id"].as_i64().unwrap();
        call(&f.app, "PATCH", &format!("/api/issues/{a}"), Some(json!({"state": "done"})), T).await;
        let (_, comments) = call(&f.app, "GET", &format!("/api/issues/{b}/comments"), None, T).await;
        assert!(comments[0]["body"].as_str().unwrap().starts_with(&format!("unblocked by #{a}")));
        let (_, got) = call(&f.app, "GET", &format!("/api/issues/{b}"), None, T).await;
        assert_eq!(got["waiting_on"], json!([]));
    }

    #[tokio::test]
    async fn moving_an_issue_to_todo_starts_an_agent_when_autorun_is_on() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, issue) = call(
            &f.app,
            "POST",
            "/api/issues",
            Some(json!({"project_id": pid, "title": "Say hi", "state": "backlog"})),
            T,
        )
        .await;
        let id = issue["id"].as_i64().unwrap();
        let todo = || Some(json!({"state": "todo"}));
        let url = format!("/api/issues/{id}");

        let (_, got) = call(&f.app, "PATCH", &url, todo(), T).await;
        assert_eq!(got["state"], "todo", "off by default: nothing starts");
        assert!(f.api.runner.store().sessions().unwrap().is_empty());

        call(
            &f.app,
            "PUT",
            "/api/settings/autorun",
            Some(json!({"enabled": true, "agent": "echo"})),
            T,
        )
        .await;
        call(&f.app, "PATCH", &url, Some(json!({"state": "backlog"})), T).await;
        let (s, got) = call(&f.app, "PATCH", &url, todo(), T).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        assert_eq!(got["state"], "doing");
        let sessions = f.api.runner.store().sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].issue_id, Some(id));
    }

    #[tokio::test]
    async fn starting_an_issue_in_a_new_worktree() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, issue) = call(
            &f.app,
            "POST",
            "/api/issues",
            Some(json!({"project_id": pid, "title": "Say hi"})),
            T,
        )
        .await;
        let id = issue["id"].as_i64().unwrap();
        let (s, session) = call(
            &f.app,
            "POST",
            &format!("/api/issues/{id}/start"),
            Some(json!({"project_id": 0, "agent": "echo", "place": {"kind": "new", "branch": ""}})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{session}");
        assert_eq!(session["title"], format!("#{id} Say hi"));
        assert!(session["cwd"].as_str().unwrap().ends_with(&format!("demo-issue-{id}-say-hi")));
        let sid = sid(&session);
        settle(&f.api, sid).await;
        let (_, msgs) =
            call(&f.app, "GET", &format!("/api/sessions/{sid}/messages"), None, T).await;
        assert_eq!(
            msgs[1]["entry"]["text"],
            format!("echo: Work on issue #{id}: Say hi in demo-issue-{id}-say-hi")
        );
        let (_, issue) = call(&f.app, "GET", &format!("/api/issues/{id}"), None, T).await;
        assert_eq!(issue["state"], "doing");
        let (_, trees) =
            call(&f.app, "GET", &format!("/api/projects/{pid}/worktrees"), None, T).await;
        assert_eq!(trees[1]["owned"], true);
    }

    #[tokio::test]
    async fn two_sessions_share_the_main_worktree() {
        let f = fixture();
        let pid = project(&f).await;
        for _ in 0..2 {
            let (s, sess) = call(
                &f.app,
                "POST",
                "/api/sessions",
                Some(json!({"project_id": pid, "agent": "echo", "prompt": "hi"})),
                T,
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{sess}");
            assert_eq!(sess["cwd"], f.repo.canonicalize().unwrap().to_string_lossy().as_ref());
        }
    }

    #[tokio::test]
    async fn the_transcript_can_be_read_latest_first_in_pages() {
        use agentbench_core::Entry;
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "prompt": "hi"})),
            T,
        )
        .await;
        let id = sid(&sess);
        settle(&f.api, id).await;
        let store = f.api.runner.store();
        for n in 0..10 {
            store.add_message(id, &Entry::Notice { text: format!("note {n}") }).unwrap();
        }
        let all = store.messages(id, 0).unwrap();
        let ids: Vec<i64> = all.iter().map(|m| m.id).collect();
        let get = |q: String| {
            let app = f.app.clone();
            async move {
                let (s, v) =
                    call(&app, "GET", &format!("/api/sessions/{id}/messages{q}"), None, T).await;
                assert_eq!(s, StatusCode::OK);
                v.as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect::<Vec<_>>()
            }
        };
        assert_eq!(get(String::new()).await, ids, "no limit still returns everything");
        let n = ids.len();
        assert_eq!(get("?limit=3".into()).await, ids[n - 3..], "the latest rows, oldest first");
        let first_shown = ids[n - 3];
        assert_eq!(
            get(format!("?before={first_shown}&limit=4")).await,
            ids[n - 7..n - 3],
            "the page just before"
        );
        assert_eq!(get(format!("?before={}&limit=50", ids[0])).await, Vec::<i64>::new());
        assert_eq!(get(format!("?after={}&limit=2", ids[n - 6])).await, ids[n - 2..]);
    }

    #[tokio::test]
    async fn the_transcript_leaves_out_inline_image_data() {
        use agentbench_core::{Entry, Said, Sent};
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "prompt": "hi"})),
            T,
        )
        .await;
        let id = sid(&sess);
        settle(&f.api, id).await;
        let blob = "A".repeat(200_000);
        let wire = Entry::Wire {
            messages: vec![Sent {
                message: json!({"role": "user", "content": [
                    {"type": "text", "text": "the screenshot"},
                    {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{blob}")}},
                ]}),
                said: Said::Plain,
            }],
        };
        f.api.runner.store().add_message(id, &wire).unwrap();
        let (_, msgs) = call(&f.app, "GET", &format!("/api/sessions/{id}/messages"), None, T).await;
        let body = msgs.to_string();
        assert!(!body.contains("AAAAAAAA"), "{} bytes came back", body.len());
        assert!(body.contains("the screenshot"));
        assert!(body.contains("image_url"), "the part stays, so the shape is kept");
    }

    #[tokio::test]
    async fn a_big_transcript_is_sent_gzipped_to_a_client_that_accepts_it() {
        use agentbench_core::{Entry, Said, Sent};
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "prompt": "hi"})),
            T,
        )
        .await;
        let id = sid(&sess);
        settle(&f.api, id).await;
        let text = "the same line of output\n".repeat(20_000);
        let wire = Entry::Wire {
            messages: vec![Sent {
                message: json!({"role": "user", "content": text}),
                said: Said::Plain,
            }],
        };
        f.api.runner.store().add_message(id, &wire).unwrap();
        let req = axum::http::Request::builder()
            .uri(format!("/api/sessions/{id}/messages"))
            .header("authorization", "Bearer secret")
            .header("accept-encoding", "gzip")
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers().get("content-encoding").map(|v| v.as_bytes()), Some(&b"gzip"[..]));
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.len() < 20_000, "{} bytes on the wire", bytes.len());
    }

    #[tokio::test]
    async fn a_chat_is_renamed_and_keeps_the_name() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "prompt": "hi"})),
            T,
        )
        .await;
        let id = sess["id"].as_str().unwrap().to_string();
        let path = format!("/api/sessions/{id}");
        let (s, renamed) =
            call(&f.app, "PATCH", &path, Some(json!({"title": "  Billing work "})), T).await;
        assert_eq!(s, StatusCode::OK, "{renamed}");
        assert_eq!(renamed["title"], "Billing work");
        let (s, _) = call(&f.app, "PATCH", &path, Some(json!({"title": "  "})), T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (_, again) = call(&f.app, "GET", &path, None, T).await;
        assert_eq!(again["title"], "Billing work");
    }

    #[tokio::test]
    async fn a_busy_worktree_cannot_be_removed() {
        let f = fixture();
        let pid = project(&f).await;
        let mut slow = JsonCommand {
            name: "slow".into(),
            label: None,
            program: "sh".into(),
            args: vec!["-c".into(), "sleep 5".into()],
            resume_args: vec![],
            model_args: vec![],
            prompt_on_stdin: false,
            session: None,
            text: None,
            error: None,
            input_tokens: None,
            output_tokens: None,
            plain: true,
        };
        slow.plain = true;
        let api = Api {
            overview: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
            runner: Runner::new(f.api.runner.store().clone(), vec![Box::new(slow)]),
            token: "secret".into(),
            model: None,
            engines: test_engines(),
        };
        let app = router(api.clone());
        let (_, sess) = call(
            &app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "slow", "place": {"kind": "new", "branch": "busy"}, "prompt": "go"})),
            T,
        )
        .await;
        let wid = sess["worktree_id"].as_i64().unwrap();
        assert_eq!(
            call(&app, "DELETE", &format!("/api/worktrees/{wid}"), None, T).await.0,
            StatusCode::CONFLICT
        );
        call(&app, "POST", &format!("/api/sessions/{}/interrupt", sid(&sess)), None, T).await;
        settle(&api, sid(&sess)).await;
        assert_eq!(
            call(&app, "DELETE", &format!("/api/worktrees/{wid}?force=true"), None, T).await.0,
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn deleting_the_last_chat_of_a_clean_merged_worktree_removes_it_and_its_branch() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "new", "branch": "gone"}})),
            T,
        )
        .await;
        let path = std::path::PathBuf::from(sess["cwd"].as_str().unwrap());
        settle(&f.api, sid(&sess)).await;
        assert!(path.exists());
        let (s, _) = call(&f.app, "DELETE", &format!("/api/sessions/{}", sid(&sess)), None, T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(!path.exists());
        assert!(!crate::git::branch_exists(&f.repo, "gone"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_chat_has_a_terminal_that_takes_input_and_shows_a_screen() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, sess) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "new", "branch": "tty"}, "prompt": "hi"})),
            T,
        )
        .await;
        let id = sid(&sess);
        let uri = format!("/api/sessions/{id}/terminal");
        let (s, screen) = call(&f.app, "GET", &uri, None, T).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(screen["alive"], true);
        let (s, _) =
            call(&f.app, "POST", &uri, Some(json!({"data": "echo $((20+22))ok\r"})), T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let mut seen = false;
        for _ in 0..60 {
            let (_, screen) = call(&f.app, "GET", &uri, None, T).await;
            if screen["rows"].to_string().contains("42ok") {
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(seen);
        let (s, _) = call(&f.app, "DELETE", &uri, None, T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_chats_background_commands_can_be_read_and_stopped() {
        use crate::agent::native::{Model, Native};
        let f = fixture();
        let native = Native::new(Model { model: "m".into(), ..Model::default() });
        let jobs = native.jobs.clone();
        let api = Api {
            runner: Runner::new(f.api.runner.store().clone(), vec![Box::new(native)]),
            ..f.api.clone()
        };
        let app = router(api);
        let pid = project(&f).await;
        let (_, sess) = call(
            &app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "native", "place": {"kind": "new", "branch": "dev"}, "prompt": null})),
            T,
        )
        .await;
        let id = sid(&sess).to_string();
        let (s, none) = call(&app, "GET", &format!("/api/sessions/{id}/jobs"), None, T).await;
        assert_eq!((s, none), (StatusCode::OK, json!([])));
        jobs.start(
            &id,
            &f.repo,
            "echo serving; sleep 60",
            &agent_core::spawn::Confine::Open { env: Vec::new() },
        )
        .unwrap();
        let mut text = String::new();
        for _ in 0..50 {
            let (_, list) = call(&app, "GET", &format!("/api/sessions/{id}/jobs"), None, T).await;
            text = list[0]["text"].as_str().unwrap_or_default().to_string();
            if text.contains("serving") {
                assert_eq!(list[0]["running"], true);
                assert_eq!(list[0]["handle"], "job-1");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(text.contains("serving"), "{text}");
        let (s, _) =
            call(&app, "POST", &format!("/api/sessions/{id}/jobs/job-1/kill"), None, T).await;
        assert_eq!(s, StatusCode::OK);
        let (_, list) = call(&app, "GET", &format!("/api/sessions/{id}/jobs"), None, T).await;
        assert_eq!(list[0]["running"], false);
        let (s, _) =
            call(&app, "POST", &format!("/api/sessions/{id}/jobs/job-9/kill"), None, T).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn spawning_checks_the_agent_and_place() {
        let f = fixture();
        let pid = project(&f).await;
        let (s, e) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "nope"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(e["error"], "no agent named nope");
        let (s, _) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(
                json!({"project_id": pid, "agent": "echo", "place": {"kind": "new", "branch": ""}}),
            ),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "a new worktree needs a branch name");
        let (s, _) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": 99, "agent": "echo"})),
            T,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn changes_long_poll_wakes_on_a_write() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, first) = call(&f.app, "GET", "/api/changes", None, T).await;
        let cursor = first["cursor"].as_i64().unwrap();
        let app2 = f.app.clone();
        let waiter = tokio::spawn(async move {
            call(&app2, "GET", &format!("/api/changes?since={cursor}&wait=10"), None, T).await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "x"})), T)
            .await;
        let (_, woke) =
            tokio::time::timeout(Duration::from_secs(3), waiter).await.unwrap().unwrap();
        assert!(woke["cursor"].as_i64().unwrap() > cursor);
        let kinds: Vec<String> = woke["entries"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap().to_string()).collect();
        assert!(kinds.iter().any(|k| k == "issue" || k == "project"), "{kinds:?}");
    }

    #[tokio::test]
    async fn the_attention_poll_ignores_messages_and_wakes_on_waiting() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        let wt = store.worktrees(Some(pid)).unwrap()[0].id;
        let s = store.add_session(wt, "echo", "chat", None, None).unwrap();
        let (_, first) = call(&f.app, "GET", "/api/changes?kinds=attention", None, T).await;
        assert_eq!(first["reset"], true);
        assert_eq!(first["changes"].as_array().unwrap().len(), 1);
        assert_eq!(first["changes"][0]["title"], "chat");
        assert_eq!(first["changes"][0]["managed"], false);
        let (cursor, epoch) = (first["cursor"].as_i64().unwrap(), first["epoch"].as_u64().unwrap());
        let uri = format!("/api/changes?kinds=attention&since={cursor}&epoch={epoch}&wait=1");
        let app2 = f.app.clone();
        let u2 = uri.clone();
        let waiter = tokio::spawn(async move { call(&app2, "GET", &u2, None, T).await });
        for i in 0..5 {
            store.add_message(s.id, &agentbench_core::Entry::Notice { text: format!("m{i}") }).unwrap();
            f.api.runner.changed.notify_waiters();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (_, quiet) = waiter.await.unwrap();
        assert_eq!(quiet["changes"].as_array().unwrap().len(), 0, "{quiet}");
        assert_eq!(quiet["reset"], false);

        let uri = format!("/api/changes?kinds=attention&since={cursor}&epoch={epoch}&wait=10");
        let app2 = f.app.clone();
        let waiter = tokio::spawn(async move { call(&app2, "GET", &uri, None, T).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        store.set_status(s.id, agentbench_core::SessionStatus::Waiting).unwrap();
        f.api.runner.changed.notify_waiters();
        let (_, woke) = tokio::time::timeout(Duration::from_secs(3), waiter).await.unwrap().unwrap();
        assert_eq!(
            woke["changes"],
            json!([{"kind": "attention", "id": s.id.to_string(), "status": "waiting"}])
        );
        assert!(woke.to_string().len() < 300, "{woke}");
    }

    #[tokio::test]
    async fn a_quota_reading_after_the_overview_moves_the_changes_cursor() {
        let f = fixture();
        let (_, first) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert!(first["usage"]["quotas"].as_array().unwrap().is_empty());
        let cursor = first["cursor"].as_i64().unwrap();
        let app2 = f.app.clone();
        let waiter = tokio::spawn(async move {
            call(&app2, "GET", &format!("/api/changes?since={cursor}&wait=10"), None, T).await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        f.api.runner.observe_quota(agentbench_core::Quota {
            host: "h".into(),
            window: "5h".into(),
            used_pct: 83.0,
            resets_at: crate::quota::now() + 3_600_000,
            ..Default::default()
        });
        let (_, woke) = tokio::time::timeout(Duration::from_secs(3), waiter).await.unwrap().unwrap();
        assert!(woke["cursor"].as_i64().unwrap() > cursor, "{woke}");
        let (_, after) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(after["usage"]["quotas"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_attention_feed_for_50_sessions_stays_small() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        let wt = store.worktrees(Some(pid)).unwrap()[0].id;
        for i in 0..50 {
            let s = store.add_session(wt, "echo", &format!("chat number {i}"), None, None).unwrap();
            store.set_status(s.id, agentbench_core::SessionStatus::Running).unwrap();
        }
        let (_, snapshot) = call(&f.app, "GET", "/api/changes?kinds=attention", None, T).await;
        assert_eq!(snapshot["changes"].as_array().unwrap().len(), 50);
        assert!(snapshot.to_string().len() < 8_000, "{}", snapshot.to_string().len());
        let text = snapshot.to_string();
        assert!(!text.contains("question") && !text.contains("entry"));
    }

    #[tokio::test]
    async fn the_webhook_route_needs_a_signature_not_a_token() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store().clone();
        store.update_project(pid, &ProjectPatch { tracker: Some(agentbench_core::Tracker::Github { repo: "o/r".into() }), ..Default::default() }).unwrap();
        let (s, made) = call(&f.app, "POST", &format!("/api/projects/{pid}/github/webhook"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{made}");
        let secret = made["secret"].as_str().unwrap().to_string();
        let (_, st) = call(&f.app, "GET", &format!("/api/projects/{pid}/github"), None, T).await;
        assert_eq!(st["webhook_secret_set"], true);
        assert!(!st.to_string().contains(&secret), "the status never shows the secret");
        let body = json!({"zen": "hi", "repository": {"full_name": "o/r"}}).to_string();
        let send = |sig: String, id: &str| {
            axum::http::Request::builder()
                .method("POST")
                .uri(format!("/api/github/webhook/{pid}"))
                .header("x-github-event", "ping")
                .header("x-github-delivery", id)
                .header("x-hub-signature-256", sig)
                .body(Body::from(body.clone()))
                .unwrap()
        };
        let bad = f.app.clone().oneshot(send("sha256=00".into(), "a")).await.unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
        assert!(bad.into_body().collect().await.unwrap().to_bytes().is_empty(), "a refusal has no body");
        let sig = crate::github::webhook::signature(&secret, body.as_bytes());
        let ok = f.app.clone().oneshot(send(sig.clone(), "b")).await.unwrap();
        assert_eq!(ok.status(), StatusCode::NO_CONTENT);
        let again = f.app.clone().oneshot(send(sig, "b")).await.unwrap();
        assert_eq!(again.status(), StatusCode::ACCEPTED);
        let big = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/github/webhook/{pid}"))
            .body(Body::from(vec![b'x'; crate::github::webhook::BODY_MAX + 10]))
            .unwrap();
        assert_eq!(f.app.clone().oneshot(big).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn github_settings_and_the_project_outbox_round_trip() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, s) = call(&f.app, "GET", "/api/settings/github", None, T).await;
        assert_eq!(s["poll_secs"], 60);
        let (code, s) = call(&f.app, "PUT", "/api/settings/github", Some(json!({"poll_secs": 120, "webhook_base": "https://b.example/"})), T).await;
        assert_eq!(code, StatusCode::OK, "{s}");
        assert_eq!((s["poll_secs"].as_i64(), s["webhook_base"].as_str()), (Some(120), Some("https://b.example")));
        let (code, _) = call(&f.app, "PUT", "/api/settings/github", Some(json!({"poll_secs": 1})), T).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let store = f.api.runner.store().clone();
        store.update_project(pid, &ProjectPatch { tracker: Some(agentbench_core::Tracker::Github { repo: "o/r".into() }), ..Default::default() }).unwrap();
        let ask = |text: &str| crate::github::outbox::Ask { project: pid, kind: "comment".into(), number: 3, text: text.into(), params: json!({}), asked_by: "supervisor".into(), trusted: true };
        crate::github::outbox::propose(&store, ask("one")).unwrap();
        crate::github::outbox::propose(&store, ask("two")).unwrap();
        let (_, list) = call(&f.app, "GET", &format!("/api/outbox?project={pid}"), None, T).await;
        assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let (_, none) = call(&f.app, "GET", &format!("/api/outbox?project={}", pid + 100), None, T).await;
        assert!(none["items"].as_array().unwrap().is_empty());
        let (code, done) = call(&f.app, "POST", &format!("/api/projects/{pid}/outbox/approve-all"), None, T).await;
        assert_eq!(code, StatusCode::OK, "{done}");
        assert_eq!(done["approved"].as_array().unwrap().len(), 2);
        let (_, paused) = call(&f.app, "POST", "/api/github/pause", Some(json!({"paused": true})), T).await;
        assert_eq!(paused["paused"], true);
        let (_, list) = call(&f.app, "GET", "/api/outbox", None, T).await;
        assert_eq!(list["paused"], true);
        assert!(list["items"].as_array().unwrap().iter().all(|i| i["status"] == "approved"));
    }

    #[tokio::test]
    async fn project_tracker_settings_round_trip_through_the_api() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, p) = call(&f.app, "GET", "/api/projects", None, T).await;
        assert_eq!(p[0]["post_mode"], "draft");
        assert_eq!(p[0]["tracker"]["kind"], "internal");
        let patch = json!({"tracker": {"kind": "github", "repo": "o/r"}, "post_mode": "off"});
        let (s, p) = call(&f.app, "PATCH", &format!("/api/projects/{pid}"), Some(patch), T).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        assert_eq!(p["tracker"], json!({"kind": "github", "repo": "o/r"}));
        assert_eq!(p["post_mode"], "off");
        let (_, p) = call(&f.app, "GET", "/api/projects", None, T).await;
        assert_eq!(p[0]["tracker"]["repo"], "o/r");
        let (_, back) = call(&f.app, "PATCH", &format!("/api/projects/{pid}"), Some(json!({"tracker": {"kind": "internal"}})), T).await;
        assert_eq!(back["tracker"]["kind"], "internal");
        assert_eq!(back["post_mode"], "off");
    }

    #[cfg(unix)]
    fn stub(dir: &std::path::Path, name: &str, script: &str) -> String {
        let path = dir.join(name);
        crate::testing_stub::write_script(&path, &format!("#!/bin/sh\n{script}\n"));
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_github_status_names_a_missing_or_unauthenticated_gh() {
        let f = fixture();
        let pid = project(&f).await;
        let patch = json!({"tracker": {"kind": "github", "repo": "o/r"}});
        call(&f.app, "PATCH", &format!("/api/projects/{pid}"), Some(patch), T).await;
        let uri = format!("/api/projects/{pid}/github");
        let dir = f._dir.path();
        let ok = stub(dir, "gh-ok", "case \"$*\" in *rate_limit*) echo 4999;; *repos/*) echo true;; esac");
        let denied = stub(dir, "gh-denied", "exit 1");
        let _guard = crate::github::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("AGENTBENCH_GH", dir.join("absent")) };
        let (s, st) = call(&f.app, "GET", &uri, None, T).await;
        assert_eq!(s, StatusCode::OK, "{st}");
        assert_eq!((st["installed"].as_bool(), st["problem"].as_str()), (Some(false), Some("gh missing")));
        unsafe { std::env::set_var("AGENTBENCH_GH", &denied) };
        let (_, st) = call(&f.app, "GET", &uri, None, T).await;
        assert_eq!((st["installed"].as_bool(), st["authenticated"].as_bool()), (Some(true), Some(false)));
        assert_eq!(st["problem"], "not authenticated");
        unsafe { std::env::set_var("AGENTBENCH_GH", &ok) };
        let (_, st) = call(&f.app, "GET", &uri, None, T).await;
        unsafe { std::env::remove_var("AGENTBENCH_GH") };
        assert_eq!(st["authenticated"], true, "{st}");
        assert_eq!(st["repo"], "o/r");
        assert_eq!(st["write_access"], true);
        assert_eq!(st["rate_limit_remaining"], 4999);
        assert!(st["problem"].is_null());
    }

    #[tokio::test]
    async fn every_response_names_the_api_version_and_the_overview_says_what_it_needs() {
        let f = fixture();
        for (uri, token) in [("/health", None), ("/api/overview", Some("secret")), ("/api/overview", Some("wrong"))] {
            let mut req = axum::http::Request::builder().uri(uri);
            if let Some(t) = token {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let res = f.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(
                res.headers()["x-agentbench-api"],
                agentbench_core::API_VERSION.to_string().as_str(),
                "{uri} {token:?}"
            );
        }
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(o["api_version"], agentbench_core::API_VERSION);
        assert_eq!(o["min_client_api"], agentbench_core::MIN_CLIENT_API);
    }

    #[tokio::test]
    async fn the_autopilot_reports_host_pressure_and_the_scaled_cap() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/autopilot", None, T).await;
        assert_eq!(a["pressure"]["state"], "ok");
        let ap = crate::autopilot::Autopilot::new(f.api.runner.clone());
        f.api.runner.store().set_setting("autopilot_cap", "8").unwrap();
        let busy = agentbench_core::PressureReadings {
            known: true,
            io_devices: vec![agentbench_core::IoDevice { device: "nvme0n1".into(), paths: vec!["/".into()], busy10: 90.0, busy60: 90.0, ignored: false }],
            ..Default::default()
        };
        for t in 0..=6 {
            ap.observe_pressure(busy.clone(), t * 10_000);
        }
        let (_, a) = call(&f.app, "GET", "/api/autopilot", None, T).await;
        let p = &a["pressure"];
        assert_eq!((p["state"].as_str(), p["effective_cap"].as_u64(), p["configured_cap"].as_u64()), (Some("pressure"), Some(7), Some(8)), "{a}");
        assert!(p["reason"].as_str().unwrap().starts_with("disk nvme0n1 (/) busy 90 percent"), "{a}");
        assert_eq!(p["since"], 60_000);
        assert_eq!(p["lines"]["disk"], 80.0);
        assert_eq!(p["measures"][0]["ten"], 90.0);
        assert!(a["activity"].as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap().contains("host pressure ok to pressure on the primary: disk nvme0n1")), "{a}");
        let (_, o) = call(&f.app, "GET", "/api/overview", None, T).await;
        assert_eq!(o["autopilot"]["pressure"]["effective_cap"], 7);
    }

    #[tokio::test]
    async fn a_question_and_a_judge_request_reach_the_supervisor_log_only_for_its_own_sessions() {
        let f = fixture();
        let store = f.api.runner.store();
        let sup = crate::projects::ensure_supervisor(store, &f._dir.path().join("sup")).unwrap();
        let boss = store.add_session(store.main_worktree(sup.id).unwrap().id, "echo", "boss", None, None).unwrap();
        let project = store.project(project(&f).await).unwrap();
        let tree = store.main_worktree(project.id).unwrap();
        let child = store.add_session(tree.id, "echo", "child", None, None).unwrap();
        store.set_parent(child.id, Some(boss.id)).unwrap();
        let driven = store.add_session(tree.id, "echo", "driven", None, None).unwrap();
        let typed = store.add_session(tree.id, "echo", "typed", None, None).unwrap();
        store.set_parent(typed.id, Some(boss.id)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        crate::test_support::wire_user(store, typed.id, "also do this");
        crate::autopilot::mark_human(store, &store.session(typed.id).unwrap());
        crate::ledger::delivered(store, boss.id, "question", Some(driven.id), "user driven question");
        crate::ledger::delivered(store, boss.id, "question", Some(child.id), "child question");
        crate::ledger::delivered(store, boss.id, "judge", Some(typed.id), "judge the typed one");
        let (s, open) = call(&f.app, "GET", "/api/supervisor/log?state=open", None, T).await;
        assert_eq!(s, StatusCode::OK, "{open}");
        let rows: Vec<String> = open["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| format!("{} {}", i["kind"], i["question"]))
            .collect();
        println!("open items: {rows:?}");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("child question"), "{rows:?}");
    }

    #[tokio::test]
    async fn the_supervisor_log_lists_filters_pages_reads_one_and_exports_markdown() {
        let f = fixture();
        let store = f.api.runner.store();
        let sup = crate::projects::ensure_supervisor(store, &f._dir.path().join("sup")).unwrap();
        let tree = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(tree.id, "echo", "boss", None, None).unwrap();
        crate::ledger::delivered(store, boss.id, "user", None, &format!("where is the release {}", "x".repeat(700)));
        crate::ledger::delivered(store, boss.id, "judge", None, "judge the worker");
        crate::ledger::closed_by(store, "file_issue", &json!({"title": "Ship it"}), boss.id, &json!({"filed": 9}));
        let (s, log) = call(&f.app, "GET", "/api/supervisor/log", None, T).await;
        assert_eq!(s, StatusCode::OK, "{log}");
        let items = log["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(log["open"], 1);
        assert_eq!(items[0]["kind"], "judge");
        assert_eq!(items[1]["detail"], "#9");
        assert_eq!(items[1]["clipped"], true);
        let _: agentbench_core::SupervisorLog = serde_json::from_value(log.clone()).unwrap();
        let (_, open) = call(&f.app, "GET", "/api/supervisor/log?state=open&kind=judge", None, T).await;
        assert_eq!(open["items"].as_array().unwrap().len(), 1);
        let (_, found) = call(&f.app, "GET", "/api/supervisor/log?q=release&since=1d", None, T).await;
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
        let (_, page) = call(&f.app, "GET", "/api/supervisor/log?limit=1", None, T).await;
        let before = page["next_before"].as_i64().unwrap();
        let (_, rest) = call(&f.app, "GET", &format!("/api/supervisor/log?limit=1&before={before}"), None, T).await;
        assert_eq!(rest["items"][0]["action"], "file_issue");
        assert!(rest["next_before"].is_null());
        let (s, bad) = call(&f.app, "GET", "/api/supervisor/log?state=maybe", None, T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        let id = items[1]["id"].as_i64().unwrap();
        let (_, one) = call(&f.app, "GET", &format!("/api/supervisor/log/{id}"), None, T).await;
        assert!(one["question"].as_str().unwrap().len() > 700, "the full question");
        let (s, _) = call(&f.app, "GET", "/api/supervisor/log/99999", None, T).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let req = axum::http::Request::builder()
            .uri("/api/supervisor/log/export?since=1d")
            .header("authorization", "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers()["content-type"], "text/markdown; charset=utf-8");
        let md = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(md.starts_with("# Supervisor questions log") && md.contains("filed #9. Ship it"), "{md}");
        let (_, days) = call(&f.app, "GET", "/api/settings/supervisor-log", None, T).await;
        assert_eq!(days["days"], 90);
        let (_, days) = call(&f.app, "PUT", "/api/settings/supervisor-log", Some(json!({"days": 30})), T).await;
        assert_eq!(days["days"], 30);
    }

    #[tokio::test]
    async fn the_same_client_id_sent_twice_gives_one_message_and_the_row_carries_it() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello"})),
            T,
        )
        .await;
        let id = sid(&session);
        settle(&f.api, id).await;
        let count = |rows: &serde_json::Value| {
            rows.as_array().unwrap().iter().filter(|m| m["entry"]["kind"] == "user" && m["entry"].to_string().contains("squash lumina")).count()
        };
        let path = format!("/api/sessions/{id}/messages");
        let body = json!({"text": "squash lumina", "client_id": "abc-1"});
        let (s, first) = call(&f.app, "POST", &path, Some(body.clone()), T).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{first}");
        assert_eq!(first, json!({"duplicate": false}));
        settle(&f.api, id).await;
        let (s, again) = call(&f.app, "POST", &path, Some(body), T).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        assert_eq!(again, json!({"duplicate": true}));
        settle(&f.api, id).await;
        let (_, rows) = call(&f.app, "GET", &path, None, T).await;
        assert_eq!(count(&rows), 1, "{rows}");
        let carried: Vec<&serde_json::Value> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["client_ids"] == json!(["abc-1"]))
            .collect();
        assert_eq!(carried.len(), 1, "the stored row names the client id: {rows}");
        let (_, other) = call(&f.app, "POST", &path, Some(json!({"text": "squash lumina", "client_id": "abc-2"})), T).await;
        assert_eq!(other, json!({"duplicate": false}));
        settle(&f.api, id).await;
        let (_, rows) = call(&f.app, "GET", &path, None, T).await;
        assert_eq!(count(&rows), 2, "a new client id is a new message");
    }

    #[tokio::test]
    async fn a_send_that_fails_can_be_retried_with_the_same_client_id() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello"})),
            T,
        )
        .await;
        let id = sid(&session);
        settle(&f.api, id).await;
        let path = format!("/api/sessions/{id}/messages");
        let (s, _) = call(&f.app, "POST", &path, Some(json!({"text": "  ", "client_id": "retry-1"})), T).await;
        assert_ne!(s, StatusCode::ACCEPTED);
        let (s, ack) = call(&f.app, "POST", &path, Some(json!({"text": "now with words", "client_id": "retry-1"})), T).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        assert_eq!(ack, json!({"duplicate": false}), "the failed try did not use up the id");
    }

    #[tokio::test]
    async fn every_slash_command_the_server_runs_is_stored_with_its_client_id_or_refused_and_retryable() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello"})),
            T,
        )
        .await;
        let id = sid(&session);
        settle(&f.api, id).await;
        let path = format!("/api/sessions/{id}/messages");
        for (n, c) in agentbench_core::SLASH.iter().enumerate() {
            let text = match c.name {
                "model" => "/model high".to_string(),
                "thinking" => "/thinking low".to_string(),
                "title" => "/title a name".to_string(),
                other => format!("/{other}"),
            };
            let client = format!("slash-{n}");
            let (s, body) = call(&f.app, "POST", &path, Some(json!({"text": text, "client_id": client})), T).await;
            settle(&f.api, id).await;
            let (_, rows) = call(&f.app, "GET", &path, None, T).await;
            let carried = rows.as_array().unwrap().iter().filter(|m| m["client_ids"] == json!([client])).count();
            if s == StatusCode::ACCEPTED {
                assert_eq!(carried, 1, "{text} was accepted so one stored row carries its client id: {rows}");
            } else {
                assert_eq!(carried, 0, "{text} was refused ({body}) so no row carries its client id");
                assert!(body.to_string().len() > 4, "{text} refused with a reason");
                let (again, _) = call(&f.app, "POST", &path, Some(json!({"text": text, "client_id": client})), T).await;
                assert_eq!(again, s, "{text} retried is refused again, not swallowed as a duplicate");
            }
        }
        let (s, body) = call(&f.app, "POST", &path, Some(json!({"text": "/thinking nope", "client_id": "bad-1"})), T).await;
        assert_ne!(s, StatusCode::ACCEPTED, "{body}");
        assert!(body.to_string().contains("thinking is one of"), "{body}");
        let (s, _) = call(&f.app, "POST", &path, Some(json!({"text": "/thinking high", "client_id": "bad-1"})), T).await;
        assert_eq!(s, StatusCode::ACCEPTED, "the refused id is free again");
    }

    #[tokio::test]
    async fn the_messages_page_by_limit_and_before() {
        let f = fixture();
        let pid = project(&f).await;
        let (_, session) = call(
            &f.app,
            "POST",
            "/api/sessions",
            Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello"})),
            T,
        )
        .await;
        let id = sid(&session);
        settle(&f.api, id).await;
        for i in 0..30 {
            f.api.runner.store().add_message(id, &agentbench_core::Entry::user(format!("row {i}"))).unwrap();
        }
        let path = format!("/api/sessions/{id}/messages");
        let (_, last) = call(&f.app, "GET", &format!("{path}?limit=10"), None, T).await;
        let last = last.as_array().unwrap();
        assert_eq!(last.len(), 10);
        assert!(last[9]["entry"].to_string().contains("row 29"), "the page is the latest rows");
        let before = last[0]["id"].as_i64().unwrap();
        let (_, older) = call(&f.app, "GET", &format!("{path}?limit=10&before={before}"), None, T).await;
        let older = older.as_array().unwrap();
        assert_eq!(older.len(), 10);
        assert!(older[9]["id"].as_i64().unwrap() < before);
    }

    #[tokio::test]
    async fn the_recorded_api_fixtures_match_this_server() {
        let f = fixture();
        let pid = project(&f).await;
        let record = std::env::var("RECORD_API_FIXTURES").is_ok();
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/api")
            .join(format!("v{}", agentbench_core::API_VERSION));
        let keep = |name: &str, v: &serde_json::Value| {
            if record {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(format!("{name}.json")), serde_json::to_string_pretty(v).unwrap() + "\n")
                    .unwrap();
            }
        };
        let new_issue = json!({"project_id": pid, "title": "Fix the thing", "body": "details", "state": "todo", "priority": 3, "labels": ["bug"], "model_level": "high"});
        keep("request_new_issue", &new_issue);
        let (s, issue) = call(&f.app, "POST", "/api/issues", Some(new_issue), T).await;
        assert_eq!(s, StatusCode::OK, "{issue}");
        let patch = json!({"state": "doing", "title": "Fix it", "model_level": "med"});
        keep("request_issue_patch", &patch);
        call(&f.app, "PATCH", &format!("/api/issues/{}", issue["id"]), Some(patch), T).await;
        keep("request_new_project", &json!({"path": f.repo.to_str().unwrap(), "name": "demo"}));
        let new_session = json!({
            "project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello",
        });
        keep("request_new_session", &new_session);
        let (s, session) = call(&f.app, "POST", "/api/sessions", Some(new_session), T).await;
        assert_eq!(s, StatusCode::OK, "{session}");
        let id = sid(&session);
        settle(&f.api, id).await;
        let send = json!({"text": "again", "reply_to": 1, "client_id": "1-a-1"});
        keep("request_send_message", &send);
        let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
        keep("overview", &overview);
        let (_, slim) = call(&f.app, "GET", agentbench_core::OVERVIEW_PATH, None, T).await;
        assert!(slim["issue_tally"].as_array().is_some_and(|t| !t.is_empty()), "{slim}");
        keep("overview_open", &slim);
        let (_, listed) = call(&f.app, "GET", &agentbench_core::overview_list_path(), None, T).await;
        let rows = listed["list_issues"].as_array().cloned().unwrap_or_default();
        assert!(!rows.is_empty(), "{listed}");
        assert!(rows.iter().all(|r| r.get("body").is_none() && r["body_length"].is_number()), "{rows:?}");
        keep("overview_list", &listed);
        let (_, page) = call(&f.app, "GET", &agentbench_core::issue_page_path(Some(pid), agentbench_core::IssueState::Doing, None, 10), None, T).await;
        keep("issue_page", &page);
        let (_, sessions) = call(&f.app, "GET", "/api/sessions", None, T).await;
        keep("sessions", &sessions);
        let (_, issues) = call(&f.app, "GET", "/api/issues", None, T).await;
        keep("issues", &issues);
        let (_, messages) = call(&f.app, "GET", &format!("/api/sessions/{id}/messages"), None, T).await;
        let ids: Vec<i64> = messages.as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect();
        for row in ids {
            f.api.runner.store().set_reply(row, &agentbench_core::Reply { to: row, status: agentbench_core::ReplyStatus::Logged, issue: Some(7), due: Some(1) }).unwrap();
        }
        let (_, messages) = call(&f.app, "GET", &format!("/api/sessions/{id}/messages"), None, T).await;
        assert!(messages.to_string().contains("\"reply\""), "{messages}");
        keep("messages", &messages);
        let (_, found) = call(&f.app, "GET", "/api/search?q=hello", None, T).await;
        keep("search", &found);
        let store = f.api.runner.store().clone();
        store.set_setting(crate::replies::CUTOFF_SETTING, "0").unwrap();
        let asked = store.add_message(id, &agentbench_core::Entry::user("is the fixture recorded?")).unwrap();
        let later = agentbench_core::Reply { to: asked.id * agentbench_core::SHOWN_PER_ROW, status: agentbench_core::ReplyStatus::Later, issue: None, due: Some(5) };
        store.add_reply(id, &agentbench_core::Entry::Assistant { text: "checking".into() }, &later).unwrap();
        let unreplied = store.add_message(id, &agentbench_core::Entry::user("and the open list?")).unwrap();
        let (_, open) = call(&f.app, "GET", &format!("/api/sessions/{id}/open-messages"), None, T).await;
        assert!(open.as_array().is_some_and(|a| a.len() == 2), "{open}");
        keep("open_messages", &open);
        let (_, closed) = call(&f.app, "POST", &format!("/api/sessions/{id}/messages/{}/close", unreplied.id * agentbench_core::SHOWN_PER_ROW), None, T).await;
        keep("message_closed", &closed);
        let _: agentbench_core::SearchResults = serde_json::from_value(found).unwrap();
        let (_, changes) = call(&f.app, "GET", "/api/changes", None, T).await;
        keep("changes", &changes);
        let pid_num = pid;
        f.api.runner.store().update_project(pid_num, &agentbench_core::ProjectPatch { tracker: Some(agentbench_core::Tracker::Github { repo: "o/r".into() }), ..Default::default() }).unwrap();
        f.api
            .runner
            .store()
            .mirror_pr(
                pid_num,
                &crate::store::MirrorPr {
                    number: 9,
                    title: "Fix".into(),
                    body: "Closes #4".into(),
                    author: "agentbench".into(),
                    association: String::new(),
                    head_ref: "issue-4".into(),
                    base_ref: "main".into(),
                    head_sha: "abc".into(),
                    state: "open".into(),
                    draft: false,
                    url: "https://github.com/o/r/pull/9".into(),
                    created_at: 1,
                    updated_at: 2,
                    trust: agentbench_core::Trust::Trusted,
                },
            )
            .unwrap();
        let check = agentbench_core::PrCheck { name: "test".into(), status: "completed".into(), conclusion: Some("success".into()), run_id: Some(5), url: "u".into() };
        f.api.runner.store().set_pr_checks(pid_num, 9, "abc", &[check]).unwrap();
        f.api.runner.store().set_pr_review(pid_num, 9, "abc", "approve", 1, 0).unwrap();
        let (s, pulls) = call(&f.app, "GET", &format!("/api/projects/{pid}/pulls"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{pulls}");
        keep("pulls", &pulls);
        let ask = crate::github::outbox::Ask { project: pid, kind: "label_add".into(), number: 4, text: String::new(), params: json!({"label": "bug"}), asked_by: "supervisor".into(), trusted: true };
        crate::github::outbox::propose(f.api.runner.store(), ask).unwrap();
        let (s, outbox) = call(&f.app, "GET", &format!("/api/outbox?project={pid}"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{outbox}");
        keep("outbox", &outbox);
        let _: agentbench_core::OutboxList = serde_json::from_value(outbox).unwrap();
        let (_, settings) = call(&f.app, "GET", "/api/settings/github", None, T).await;
        keep("github_settings", &settings);
        let _: agentbench_core::GithubSettings = serde_json::from_value(settings).unwrap();
        let (s, restart) = call(&f.app, "PUT", "/api/settings/restart", Some(json!({"drain_secs": 90})), T).await;
        assert_eq!(s, StatusCode::OK, "{restart}");
        assert_eq!(restart, json!({"drain_secs": 90, "supervisor_may_restart": false}));
        keep("restart_settings", &restart);
        let _: agentbench_core::RestartSettings = serde_json::from_value(restart).unwrap();
        keep("request_restart", &json!({"drain_secs": 0}));
        keep("restarted", &json!(agentbench_core::Restarted { waited: 2, finished: 1, interrupted: 1, restarting: true, ..Default::default() }));
        let _: Vec<agentbench_core::PullRequest> = serde_json::from_value(pulls).unwrap();
        let (s, web) = call(&f.app, "GET", "/api/web-search", None, T).await;
        assert_eq!(s, StatusCode::OK, "{web}");
        let mut web: agentbench_core::WebSearchStatus = serde_json::from_value(web).unwrap();
        web.providers.retain(|p| p.name == "Brave API" || p.name == "DuckDuckGo");
        for p in web.providers.iter_mut() {
            p.problem = if p.name == "Brave API" { "Brave API needs a key: set BRAVE_SEARCH_API_KEY".into() } else { String::new() };
            p.ok = 3;
            p.junk = 1;
            p.avg_ms = 420;
        }
        keep("web_search", &json!(web));
        keep("request_web_search_test", &json!({"queries": ["XTOOL A30M VCI"]}));
        keep(
            "web_search_test",
            &json!(agentbench_core::WebSearchTestResult {
                rows: vec![agentbench_core::WebSearchTestRow {
                    provider: "DuckDuckGo".into(),
                    query: "XTOOL A30M VCI".into(),
                    results: 10,
                    relevant: 7,
                    best: 1.0,
                    ms: 640,
                    error: String::new(),
                }]
            }),
        );
        let overview: agentbench_core::Overview = serde_json::from_value(overview).unwrap();
        assert_eq!(overview.api_version, agentbench_core::API_VERSION);
        let _: agentbench_core::ChangesFeed = serde_json::from_value(changes).unwrap();
        let _: Vec<agentbench_core::Message> = serde_json::from_value(messages).unwrap();
        let _: agentbench_core::SendMessage = serde_json::from_value(send).unwrap();
        let store = f.api.runner.store();
        let sup = crate::projects::ensure_supervisor(store, &f._dir.path().join("sup")).unwrap();
        let tree = store.main_worktree(sup.id).unwrap();
        let boss = store.add_session(tree.id, "echo", "boss", None, None).unwrap();
        crate::ledger::delivered(store, boss.id, "question", Some(id), "which database");
        crate::ledger::closed_by(store, "answer_session", &json!({"id": id.to_string(), "answer": "sqlite"}), boss.id, &serde_json::Value::Null);
        crate::ledger::delivered(store, boss.id, "judge", Some(id), "judge it");
        crate::ledger::closed_by(store, "judge_session", &json!({"id": id.to_string(), "verdict": "concluded_pass", "reason": "tests pass"}), boss.id, &serde_json::Value::Null);
        let (s, log) = call(&f.app, "GET", "/api/supervisor/log", None, T).await;
        assert_eq!(s, StatusCode::OK, "{log}");
        let mut log = log;
        for i in log["items"].as_array_mut().unwrap() {
            i["arrived_at"] = json!(1_764_158_400_000i64);
            if !i["closed_at"].is_null() {
                i["closed_at"] = json!(1_764_158_460_000i64);
            }
        }
        keep("supervisor_log", &log);
        let _: agentbench_core::SupervisorLog = serde_json::from_value(log).unwrap();
        keep("supervisor_log_settings", &json!(agentbench_core::LogSettings { days: 90 }));
        keep("request_new_node_link", &json!(agentbench_core::nodes::NewNodeLink { name: Some("builder".into()), url: None }));
        keep("node_link", &json!(agentbench_core::nodes::NodeLinkMade { link: "agentbench://pair?url=https%3A%2F%2Fa&token=t".into(), name: "builder".into(), expires_at: 1_764_158_400_000, url: "https://a".into(), source: "the --url you gave".into() }));
        keep("node_forgotten", &json!(agentbench_core::nodes::NodeForgotten { id: 1, name: "builder".into(), placements_removed: 2, orphans_removed: 2 }));
        let session_top = agentbench_core::Contributor { kind: agentbench_core::ContributorKind::Session, session_id: Some(agentbench_core::SessionId(uuid::Uuid::from_u128(7))), title: "Basalt comparison".into(), project: "demo".into(), issue: Some(2043), name: "00000000".into(), pid: Some(1), share: 0.34, value_text: "14G".into(), detail: "peak 20G".into(), ..Default::default() };
        let outside = agentbench_core::Contributor { kind: agentbench_core::ContributorKind::Process, session_id: Some(agentbench_core::SessionId(uuid::Uuid::from_u128(8))), issue: Some(1), title: "glm".into(), project: "demo".into(), name: "glm-server".into(), pid: Some(4242), owner: "kieran".into(), share: 0.5, value_text: "25G".into(), ..Default::default() };
        let area = |area, level, state, top| agentbench_core::AreaReading { area, level, state, text: "3 GB free".into(), of: "41G used".into(), ours: 0.34, top };
        let pressure = agentbench_core::HostPressure {
            enabled: true,
            state: agentbench_core::PressureState::Pressure,
            reason: "memory: session #2043 Basalt comparison 14G of 41G used".into(),
            reason_detail: "memory stall 30 percent".into(),
            effective_cap: 2,
            configured_cap: 4,
            areas: vec![area(agentbench_core::PressureArea::Memory, 0.3, agentbench_core::PressureState::Pressure, vec![session_top, outside]), area(agentbench_core::PressureArea::Cpu, 0.02, agentbench_core::PressureState::Ok, vec![])],
            ..Default::default()
        };
        keep("autopilot", &json!(agentbench_core::AutopilotState { enabled: true, cap: 4, workers: 2, pressure: Some(pressure), host_caps: vec![agentbench_core::slots::HostCap { name: "primary".into(), state: agentbench_core::PressureState::Pressure, status: "pressure".into(), online: true, cap: 1, configured: 2, running: 1, held_back: 1, held_why: "memory 6 GB over its line (pressure_ram_pct 80)".into(), ..Default::default() }], combined_cap: 3, ..Default::default() }));
        keep("nodes", &json!([agentbench_core::nodes::Node { id: 1, name: "builder".into(), running: 1, cap: 4, last_placed: true, created_at: 1, last_seen: 2, version: "0.1.0".into(), api_version: 24, os: "linux".into(), arch: "x86_64".into(), ..Default::default() }]));
    }

    #[tokio::test]
    async fn forgetting_a_node_removes_it_while_the_old_revoke_call_still_only_revokes() {
        let f = fixture();
        let store = f.api.runner.store().clone();
        let pair = |name: &str| {
            let (token, _) = store.new_node_link(name).unwrap();
            match store.pair_node(&token, name, &crate::nodes::Seen { version: "1".into(), api_version: 27, os: "linux".into(), arch: "x86_64".into() }).unwrap() {
                crate::nodes::Pair::Paired { id, .. } => id,
                other => panic!("{other:?}"),
            }
        };
        let id = pair("mac");
        store.place_worktree("/Users/k/orphan", Some(id)).unwrap();
        let (s, body) = call(&f.app, "POST", &format!("/api/nodes/{id}/forget"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["name"], "mac");
        assert_eq!(body["orphans_removed"], 1);
        assert!(store.nodes().unwrap().is_empty());
        assert_eq!(store.node_of_path("/Users/k/orphan").unwrap(), None);
        let (s, body) = call(&f.app, "POST", "/api/nodes/99/forget", None, T).await;
        assert_ne!(s, StatusCode::OK);
        assert!(body.to_string().contains("node 99 is not known"), "{body}");

        let old = pair("old");
        let (s, _) = call(&f.app, "DELETE", &format!("/api/nodes/{old}"), None, T).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(store.node(old).unwrap().revoked);
    }

    #[tokio::test]
    async fn a_session_token_files_in_its_own_project_and_nothing_else() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        let tree = store.main_worktree(pid).unwrap();
        let me = store.add_session(tree.id, "echo", "w", None, None).unwrap();
        let other_dir = f._dir.path().join("other");
        repo(&other_dir);
        let (_, o) = call(&f.app, "POST", "/api/projects", Some(json!({"path": other_dir.to_string_lossy()})), T).await;
        let other = o["id"].as_i64().unwrap();
        let (_, foreign) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": other, "title": "theirs"})), T).await;
        let t = crate::scope::mint("secret", me.id);
        let tok = Some(t.as_str());
        let (s, i) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "mine"})), tok).await;
        assert_eq!(s, StatusCode::OK, "{i}");
        assert_eq!(call(&f.app, "POST", "/api/issues", Some(json!({"project_id": other, "title": "x"})), tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "PATCH", &format!("/api/issues/{}", foreign["id"]), Some(json!({"title": "x"})), tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "PATCH", "/api/autopilot", Some(json!({})), tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "PUT", "/api/settings/autorun", Some(json!({})), tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "GET", "/api/nodes", None, tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "GET", "/api/issues", None, Some("abs.junk")).await.0, StatusCode::UNAUTHORIZED);
        store.delete_session(me.id).unwrap();
        assert_eq!(call(&f.app, "GET", "/api/issues", None, tok).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_session_token_lists_only_its_own_projects_rows() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        let tree = store.main_worktree(pid).unwrap();
        let me = store.add_session(tree.id, "echo", "w", None, None).unwrap();
        let other_dir = f._dir.path().join("other");
        repo(&other_dir);
        let (_, o) = call(&f.app, "POST", "/api/projects", Some(json!({"path": other_dir.to_string_lossy()})), T).await;
        let other = o["id"].as_i64().unwrap();
        let other_tree = store.main_worktree(other).unwrap();
        store.add_session(other_tree.id, "echo", "theirs", None, None).unwrap();
        let (_, mine) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "mine"})), T).await;
        let (_, theirs) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": other, "title": "theirs", "depends_on": [mine["id"]]})), T).await;
        let t = crate::scope::mint("secret", me.id);
        let tok = Some(t.as_str());

        let (s, issues) = call(&f.app, "GET", "/api/issues", None, tok).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!issues.as_array().unwrap().is_empty());
        assert!(issues.as_array().unwrap().iter().all(|i| i["project_id"] == pid));
        let (_, all) = call(&f.app, "GET", "/api/issues", None, T).await;
        assert!(all.as_array().unwrap().iter().any(|i| i["project_id"] == other));

        assert_eq!(call(&f.app, "GET", &format!("/api/issues?project={other}"), None, tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "GET", &format!("/api/issues?project={pid}"), None, tok).await.0, StatusCode::OK);

        let (s, sessions) = call(&f.app, "GET", "/api/sessions", None, tok).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!sessions.as_array().unwrap().is_empty());
        assert!(sessions.as_array().unwrap().iter().all(|x| x["project_id"] == pid));

        let (s, projects) = call(&f.app, "GET", "/api/projects", None, tok).await;
        assert_eq!(s, StatusCode::OK);
        let ids: Vec<_> = projects.as_array().unwrap().iter().map(|p| p["id"].clone()).collect();
        assert_eq!(ids, vec![json!(pid)]);
        let (_, all) = call(&f.app, "GET", "/api/projects", None, T).await;
        assert!(all.as_array().unwrap().len() >= 2);

        let foreign_session = store.sessions().unwrap().into_iter().find(|x| x.project_id == other).unwrap();
        assert_eq!(call(&f.app, "GET", &format!("/api/sessions/{}", foreign_session.id), None, tok).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&f.app, "GET", &format!("/api/sessions/{}", me.id), None, tok).await.0, StatusCode::OK);

        let (s, deps) = call(&f.app, "GET", &format!("/api/issues/{}/deps", theirs["id"]), None, tok).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{deps}");
        let (s, deps) = call(&f.app, "GET", &format!("/api/issues/{}/deps", mine["id"]), None, tok).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(deps["blocks"], json!([theirs["id"]]));
        assert!(!deps.to_string().contains("theirs"));
        assert_eq!(call(&f.app, "GET", &format!("/api/issues/{}/comments", theirs["id"]), None, tok).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_issues_api_pages_past_500_with_offset_and_a_big_limit() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        for k in 0..650 {
            store.add_issue(&agentbench_core::NewIssue { project_id: pid, title: format!("n{k}"), ..Default::default() }).unwrap();
        }
        let (_, all) = call(&f.app, "GET", "/api/issues?limit=100000", None, T).await;
        assert_eq!(all.as_array().unwrap().len(), 650);
        let (_, first) = call(&f.app, "GET", "/api/issues?limit=500", None, T).await;
        assert_eq!(first.as_array().unwrap().len(), 500);
        let (_, rest) = call(&f.app, "GET", "/api/issues?limit=500&offset=500", None, T).await;
        assert_eq!(rest.as_array().unwrap().len(), 150);
        let (_, tail) = call(&f.app, "GET", "/api/issues?offset=600", None, T).await;
        assert_eq!(tail.as_array().unwrap().len(), 50);
        let last = rest.as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
        let smallest = all.as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).min().unwrap();
        assert_eq!(last, smallest);
    }

    #[tokio::test]
    async fn the_work_endpoints_report_an_issue_and_summarise_completed_ones_as_json_and_csv() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store();
        let tree = store.main_worktree(pid).unwrap();
        let mut ids = Vec::new();
        for k in 0..3u64 {
            let (_, i) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": format!("Done {k}"), "labels": ["bug"]})), T).await;
            let id = i["id"].as_i64().unwrap();
            let w = store.add_session(tree.id, "echo", "w", Some("code"), Some(id)).unwrap();
            store.add_usage(w.id, &agentbench_core::Usage { input_tokens: 1000 * (k + 1), output_tokens: 10, cost_usd: 1.0 + k as f64, turns: 1, ..Default::default() }).unwrap();
            call(&f.app, "PATCH", &format!("/api/issues/{id}"), Some(json!({"state": "done"})), T).await;
            ids.push(id);
        }
        let (s, work) = call(&f.app, "GET", &format!("/api/issues/{}/work", ids[0]), None, T).await;
        assert_eq!(s, StatusCode::OK, "{work}");
        let parsed: agentbench_core::work::IssueWork = serde_json::from_value(work.clone()).unwrap();
        assert_eq!((parsed.totals.sessions, parsed.totals.input_tokens, parsed.times.finished), (1, 1000, true));
        assert_eq!(parsed.estimate.unwrap().status, "none");
        let (s, _) = call(&f.app, "GET", "/api/issues/99999/work", None, T).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, sum) = call(&f.app, "GET", &format!("/api/work/summary?project={pid}&label=bug&by=label"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{sum}");
        assert_eq!(sum["groups"][0]["count"], 3);
        assert_eq!(sum["groups"][0]["cost_usd"]["median"], 2.0);
        let (s, bad) = call(&f.app, "GET", "/api/work/summary?since=soon", None, T).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        let req = axum::http::Request::builder()
            .uri("/api/work/summary?format=csv&by=all")
            .header("authorization", "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers()["content-type"], "text/csv; charset=utf-8");
        let csv = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(csv.starts_with(agentbench_core::work::CSV_HEADER) && csv.contains("\nall,3,"), "{csv}");
        let (s, est) = call(&f.app, "POST", "/api/work/estimate", Some(json!({"project_id": pid, "labels": ["bug"]})), T).await;
        assert_eq!(s, StatusCode::OK, "{est}");
        assert_eq!((est["status"].as_str(), est["sample"].as_u64()), (Some("too_few"), Some(3)));
    }

    #[tokio::test]
    async fn the_work_shapes_are_recorded_for_the_compat_test() {
        let f = fixture();
        let pid = project(&f).await;
        let record = std::env::var("RECORD_API_FIXTURES").is_ok();
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/api")
            .join(format!("v{}", agentbench_core::API_VERSION));
        let store = f.api.runner.store();
        let tree = store.main_worktree(pid).unwrap();
        let (_, i) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "Fix the thing", "labels": ["bug"], "body": "1. one"})), T).await;
        let id = i["id"].as_i64().unwrap();
        let w = store.add_session(tree.id, "echo", "w", Some("code"), Some(id)).unwrap();
        store.add_usage(w.id, &agentbench_core::Usage { input_tokens: 4000, output_tokens: 300, cache_read_tokens: 9000, cache_write_tokens: 100, cost_usd: 1.25, turns: 3, ..Default::default() }).unwrap();
        call(&f.app, "PATCH", &format!("/api/issues/{id}"), Some(json!({"state": "done"})), T).await;
        let t0 = 1_764_158_400_000i64;
        {
            let db = store.db_for_test();
            db.execute("UPDATE issue_work SET started_at = ?1, ended_at = ?2, active_ms = 600000", rusqlite::params![t0, t0 + 3_600_000]).unwrap();
            db.execute("UPDATE issue_record SET completed_at = ?1", [t0 + 3_600_000]).unwrap();
        }
        let (s, mut work) = call(&f.app, "GET", &format!("/api/issues/{id}/work"), None, T).await;
        assert_eq!(s, StatusCode::OK, "{work}");
        work["rows"][0]["session_id"] = json!("00000000-0000-0000-0000-000000000001");
        let _: agentbench_core::work::IssueWork = serde_json::from_value(work.clone()).unwrap();
        let (_, summary) = call(&f.app, "GET", "/api/work/summary?by=label", None, T).await;
        let _: agentbench_core::work::WorkSummary = serde_json::from_value(summary.clone()).unwrap();
        if record {
            std::fs::create_dir_all(&dir).unwrap();
            for (name, v) in [("issue_work", &work), ("work_summary", &summary)] {
                std::fs::write(dir.join(format!("{name}.json")), serde_json::to_string_pretty(v).unwrap() + "\n").unwrap();
            }
        }
    }

    #[tokio::test]
    async fn rewinding_truncates_the_conversation_and_keeps_the_later_rows() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store().clone();
        let tree = store.main_worktree(pid).unwrap();
        let s = store.add_session(tree.id, "native", "t", None, None).unwrap();
        let first = store.add_message(s.id, &Entry::user("one")).unwrap();
        store.add_message(s.id, &Entry::user("two")).unwrap();
        store.add_message(s.id, &Entry::Assistant { text: "done".into() }).unwrap();

        let (st, body) = call(
            &f.app,
            "POST",
            &format!("/api/sessions/{}/rewind", s.id),
            Some(json!({ "message_id": first.id })),
            T,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["rewound"], 2);
        assert!(
            crate::autopilot::user_driven(&store, &store.session(s.id).unwrap()),
            "a rewind is a user driven turn, so no judge request goes out"
        );
        let rows = store.messages(s.id, 0).unwrap();
        assert_eq!(rows.len(), 4, "nothing deleted: three plus the notice");
        let shown = agentbench_core::shown(&rows);
        let texts: Vec<String> = shown.iter().map(|m| m.entry.text().to_string()).collect();
        assert_eq!(
            texts,
            ["one", "two", "done", "Rewound 2 messages to this point. Edits and commands after this point were not undone."],
            "every row stays visible, the app collapses the rewound ones"
        );
        let live: Vec<String> = store
            .messages_since_summary(s.id)
            .unwrap()
            .into_iter()
            .map(|m| m.entry.text().to_string())
            .collect();
        assert_eq!(live, ["one", "Rewound 2 messages to this point. Edits and commands after this point were not undone."]);
    }

    #[tokio::test]
    async fn rewinding_refuses_a_running_turn_a_foreign_message_and_another_agents_chat() {
        let f = fixture();
        let pid = project(&f).await;
        let store = f.api.runner.store().clone();
        let tree = store.main_worktree(pid).unwrap();
        let s = store.add_session(tree.id, "native", "t", None, None).unwrap();
        let first = store.add_message(s.id, &Entry::user("one")).unwrap();
        store.add_message(s.id, &Entry::Assistant { text: "done".into() }).unwrap();
        let other = store.add_session(tree.id, "echo", "o", None, None).unwrap();
        let other_row = store.add_message(other.id, &Entry::user("mine")).unwrap();
        let said = Entry::Wire {
            messages: vec![agentbench_core::Sent {
                message: json!({"role": "assistant", "content": "work"}),
                said: agentbench_core::Said::Plain,
            }],
        };
        let tool = store.add_message(s.id, &said).unwrap();

        let uri = |id: SessionId| format!("/api/sessions/{id}/rewind");
        let ask = |at: Id| json!({ "message_id": at });
        let (st, body) = call(&f.app, "POST", &uri(other.id), Some(ask(other_row.id)), T).await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("cannot rewind"), "{body}");
        let (st, body) = call(&f.app, "POST", &uri(s.id), Some(ask(other_row.id)), T).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
        store.set_status(s.id, agentbench_core::SessionStatus::Running).unwrap();
        f.api.runner.test_live().insert(s.id, crate::runner::live_of(agent_native::CancellationToken::new()));
        let (st, body) = call(&f.app, "POST", &uri(s.id), Some(ask(first.id)), T).await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("running turn"), "{body}");
        f.api.runner.test_live().remove(&s.id);
        store.set_status(s.id, agentbench_core::SessionStatus::Idle).unwrap();
        let (st, body) = call(&f.app, "POST", &uri(s.id), Some(ask(tool.id)), T).await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("only a user message"), "{body}");
        let (st, body) = call(&f.app, "POST", &uri(s.id), Some(ask(999_999)), T).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(store.messages(s.id, 0).unwrap().len(), 3, "a refusal changes nothing");
    }

    #[tokio::test]
    async fn edit_and_resend_replaces_the_message_text_and_the_next_request_keeps_the_prefix() {
        use crate::agent::native::{Model, Native};
        use crate::titles::fake::{server, streamed};
        use agentbench_core::{Said, Sent};
        let f = fixture();
        let pid = project(&f).await;
        let (url, seen) = server(vec![(200, streamed(json!({"content": "redone"})))]) ;
        let store = f.api.runner.store().clone();
        let tree = store.main_worktree(pid).unwrap();
        let native = Native::new(Model { url: url.clone(), model: "m".into(), ..Model::default() });
        let runner = Runner::new(store.clone(), vec![Box::new(native)]);
        let s = store.add_session(tree.id, "native", "t", None, None).unwrap();
        let wire = |message: serde_json::Value, said: Said| Entry::Wire {
            messages: vec![Sent { message, said }],
        };
        let first = store
            .add_message(
                s.id,
                &wire(
                    json!({"role": "user", "content": "orig-ask"}),
                    Said::Typed { attachments: vec![], from: vec![] },
                ),
            )
            .unwrap();
        store
            .add_message(s.id, &wire(json!({"role": "assistant", "content": "reply-to-drop"}), Said::Plain))
            .unwrap();
        runner
            .rewind(s.id, first.id, Some("changed-ask"), &[])
            .unwrap();
        let rows = store.messages(s.id, 0).unwrap();
        assert_eq!(rows[0].entry.text(), "changed-ask");
        assert_eq!(rows[0].rewound.as_deref(), Some(agentbench_core::REWOUND_HEAD));
        for _ in 0..200 {
            if !runner.is_running(s.id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let asked = seen.lock().unwrap().clone();
        assert!(!asked.is_empty(), "the agent was sent again");
        let turn = asked
            .iter()
            .find(|r| {
                r["messages"].as_array().is_some_and(|m| {
                    m.iter().any(|x| x["content"].as_str().is_some_and(|c| c.contains("changed-ask")))
                })
            })
            .unwrap_or_else(|| {
                let shown: Vec<serde_json::Value> = asked
                    .iter()
                    .map(|r| r["messages"].clone())
                    .collect();
                panic!("{} requests, messages per request: {shown:?}", asked.len());
            });
        let messages = turn["messages"].as_array().unwrap();
        let texts: Vec<&str> = messages
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(
            texts.iter().all(|t| !t.contains("reply-to-drop")),
            "the rewound reply is not in the request: {texts:?}"
        );
        assert!(messages.iter().any(|m| m["role"] == "system"), "the system prompt leads");
        let user = messages.iter().find(|m| m["content"].as_str().is_some_and(|c| c.contains("changed-ask"))).unwrap();
        assert_eq!(user["role"], "user");
        let at = messages.iter().position(|m| m == user).unwrap();
        assert_eq!(messages[..at].iter().filter(|m| m["role"] == "system").count(), 1, "the prefix up to the point is the system prompt only");
    }
}
