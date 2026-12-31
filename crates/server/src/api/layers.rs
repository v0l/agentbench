use super::*;

pub(super) fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    // Fold the length difference in so the comparison time does not depend on
    // the token length either.
    let mut acc = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b) {
        acc |= (x ^ y) as usize;
    }
    acc == 0
}

pub(super) async fn nosniff(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    res
}

pub(super) async fn auth(State(api): State<Api>, headers: HeaderMap, mut req: Request, next: Next) -> Response {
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
pub(super) struct SessionScope(pub(super) Id);

pub(super) fn scoped(api: &Api, session: SessionId, method: &str, path: &str, query: Option<&str>) -> Result<Id, String> {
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

pub(super) async fn scoped_body(State(api): State<Api>, req: Request, next: Next) -> Response {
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
    let device = agentbench_core::nodes::route_matches("/api/devices/{id}", &path);
    if method != axum::http::Method::POST || (path != "/api/issues" && !device) {
        return next.run(Request::from_parts(parts, body)).await;
    }
    let Ok(me) = api.runner.store().session(session) else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let Ok(bytes) = axum::body::to_bytes(body, BODY_MAX).await else {
        return Failure(StatusCode::PAYLOAD_TOO_LARGE, "body too large".into()).into_response();
    };
    let sent = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
    let refused = if device {
        (sent["session"].as_str().and_then(|s| s.parse().ok()) != Some(session))
            .then_some("a session token can only lease a device for its own session")
    } else {
        (sent["project_id"].as_i64() != Some(me.project_id)).then_some("a session token can only file issues in its own project")
    };
    if let Some(why) = refused {
        return Failure(StatusCode::FORBIDDEN, why.into()).into_response();
    }
    next.run(Request::from_parts(parts, axum::body::Body::from(bytes))).await
}

pub(super) fn note_client(headers: &HeaderMap) {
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

pub(super) static REQUEST_TIMES: std::sync::Mutex<Option<RequestTimes>> = std::sync::Mutex::new(None);

static CONDITIONAL_REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NOT_MODIFIED_REPLIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn strong_etag(parts: &[&dyn std::fmt::Display]) -> String {
    let joined: Vec<String> = parts.iter().map(|p| p.to_string()).collect();
    format!("\"{}\"", joined.join("-"))
}

pub(super) fn if_none_match_hits(headers: &header::HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate == etag
        })
}

pub(super) fn not_modified(headers: &header::HeaderMap, etag: &str) -> Option<Response> {
    if !if_none_match_hits(headers, etag) {
        return None;
    }
    let mut res = Response::new(axum::body::Body::empty());
    *res.status_mut() = StatusCode::NOT_MODIFIED;
    Some(tagged(res, etag))
}

pub(super) fn tagged(mut res: Response, etag: &str) -> Response {
    if let Ok(value) = header::HeaderValue::from_str(etag) {
        res.headers_mut().insert(header::ETAG, value);
    }
    res
}

pub fn log_if_slow(method: &str, path: &str, took: Duration, rows_loaded: u64) -> bool {
    let mut guard = REQUEST_TIMES.lock().unwrap_or_else(|e| e.into_inner());
    let limit = guard.get_or_insert_with(RequestTimes::default).record(std::time::Instant::now(), took);
    drop(guard);
    if let Some(limit) = limit {
        let conditional = CONDITIONAL_REQUESTS.load(std::sync::atomic::Ordering::Relaxed);
        let not_modified = NOT_MODIFIED_REPLIES.load(std::sync::atomic::Ordering::Relaxed);
        tracing::warn!(method, path, rows_loaded, took_ms = took.as_millis() as u64, p99_ms = limit.as_millis() as u64, conditional, not_modified, "request ran slow");
    }
    limit.is_some()
}

pub(super) async fn slow_requests(req: Request, next: Next) -> Response {
    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    let conditional = req.headers().contains_key(header::IF_NONE_MATCH);
    let started = std::time::Instant::now();
    let res = crate::store::REQUEST_ROWS
        .scope(std::cell::Cell::new(0), async {
            let res = next.run(req).await;
            (res, crate::store::REQUEST_ROWS.with(|c| c.get()))
        })
        .await;
    let (res, rows) = res;
    if conditional {
        CONDITIONAL_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if res.status() == StatusCode::NOT_MODIFIED {
            NOT_MODIFIED_REPLIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    log_if_slow(&method, &path, started.elapsed(), rows);
    res
}

pub(super) async fn api_header(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        agentbench_core::API_HEADER,
        header::HeaderValue::from(agentbench_core::API_VERSION),
    );
    res
}

/// Room for a message with every attachment it may carry, base64 encoded.
pub(super) const BODY_MAX: usize =
    agentbench_core::ATTACHMENTS_MAX * agentbench_core::ATTACHMENT_MAX * 4 / 3 + (1 << 20);

pub(super) fn compression() -> tower_http::compression::CompressionLayer<
    impl tower_http::compression::Predicate,
> {
    use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
    tower_http::compression::CompressionLayer::new()
        .gzip(true)
        .compress_when(DefaultPredicate::new().and(NotForContentType::const_new("audio/")))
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
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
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
