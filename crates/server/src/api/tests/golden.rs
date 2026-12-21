use super::*;
use crate::api::routes::{Ids, RouteRow, fill, table};
use std::collections::BTreeMap;

const SKIPPED: &[(&str, &str, &str)] = &[
    ("POST", "/api/server/restart", "shuts the runner down"),
    ("POST", "/api/disk/sweep", "deletes directories on the host"),
    ("GET", "/api/disk", "sizes the host's build directories"),
    ("GET", "/api/debug/connection", "reads the host network"),
    ("GET", "/api/onboarding/health", "probes provider hosts"),
    ("POST", "/api/onboarding/login", "starts a login program"),
    ("GET", "/v1/audio/status", "asks the speech engine child"),
    ("GET", "/v1/audio/voices", "asks the speech engine child"),
    ("POST", "/v1/audio/speech", "runs the speech engine child"),
    ("POST", "/v1/audio/transcriptions", "runs the speech engine child"),
];

const PUBLIC: &[(&str, &str)] =
    &[("GET", "/health"), ("GET", "/api/nodes/link"), ("POST", "/api/github/webhook/{id}")];

fn golden_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/route_golden.json")
}

fn shape(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Null => json!("null"),
        serde_json::Value::Bool(_) => json!("bool"),
        serde_json::Value::Number(_) => json!("number"),
        serde_json::Value::String(_) => json!("string"),
        serde_json::Value::Array(items) => {
            let mut seen: Vec<serde_json::Value> = Vec::new();
            for s in items.iter().map(shape) {
                if !seen.contains(&s) {
                    seen.push(s);
                }
            }
            seen.sort_by_key(|s| s.to_string());
            json!(seen)
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&String, serde_json::Value> = map.iter().map(|(k, v)| (k, shape(v))).collect();
            json!(sorted)
        }
    }
}

async fn exercise(app: &Router, row: &RouteRow, ids: &Ids, token: Option<&str>) -> (StatusCode, String, serde_json::Value) {
    let uri = fill(&row.path, ids);
    let mut req = axum::http::Request::builder().method(row.method.as_str()).uri(&uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = if row.method == "GET" || row.method == "HEAD" {
        req.body(Body::empty())
    } else {
        req.header("content-type", "application/json").body(Body::from("{}"))
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let kind = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").split(';').next().unwrap_or("").to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(v) => shape(&v),
        Err(_) => json!(format!("{} bytes of {kind}", if bytes.is_empty() { "no" } else { "some" })),
    };
    (status, kind, body)
}

fn skipped(row: &RouteRow) -> Option<&'static str> {
    SKIPPED.iter().find(|(m, p, _)| *m == row.method && *p == row.path).map(|(_, _, why)| *why)
}

fn public(row: &RouteRow) -> bool {
    PUBLIC.iter().any(|(m, p)| *m == row.method && *p == row.path)
}

#[tokio::test]
async fn every_route_of_the_router_answers_as_recorded() {
    let f = fixture();
    let rows = table(&f.app);
    assert!(rows.len() >= 100, "found only {} routes", rows.len());
    let pid = project(&f).await;
    let prompts = f.api.home.join(".agents/prompts");
    std::fs::create_dir_all(&prompts).unwrap();
    std::fs::write(prompts.join("golden.md"), "say hi\n").unwrap();
    let (_, issue) = call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": "golden", "body": "b", "state": "todo"})), T).await;
    let (_, session) = call(
        &f.app,
        "POST",
        "/api/sessions",
        Some(json!({"project_id": pid, "agent": "echo", "place": {"kind": "main"}, "prompt": "hello"})),
        T,
    )
    .await;
    let session = sid(&session);
    settle(&f.api, session).await;
    let worktree = f.api.runner.store().main_worktree(pid).unwrap().id;
    let ids = Ids { project: pid, issue: issue["id"].as_i64().unwrap(), session, worktree };

    let mut found: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut ordered: Vec<&RouteRow> = rows.iter().collect();
    ordered.sort_by_key(|r| (r.method != "GET", r.method.clone(), r.path.clone()));
    for row in ordered {
        let key = format!("{} {}", row.method, row.path);
        if let Some(why) = skipped(row) {
            let (status, _, _) = exercise(&f.app, row, &ids, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{key} is skipped ({why}) but must still need a token");
            found.insert(key, json!({"skipped": why}));
            continue;
        }
        if !public(row) {
            let (status, _, _) = exercise(&f.app, row, &ids, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{key} answered without a token");
        }
        let (status, kind, body) = exercise(&f.app, row, &ids, T).await;
        found.insert(key, json!({"status": status.as_u16(), "content_type": kind, "shape": body}));
    }

    if std::env::var("RECORD_ROUTE_GOLDEN").is_ok() {
        std::fs::write(golden_path(), serde_json::to_string_pretty(&found).unwrap() + "\n").unwrap();
    }
    let recorded: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(golden_path()).expect("record with RECORD_ROUTE_GOLDEN=1")).unwrap();
    let new: Vec<_> = found.keys().filter(|k| !recorded.contains_key(*k)).collect();
    let gone: Vec<_> = recorded.keys().filter(|k| !found.contains_key(*k)).collect();
    assert!(new.is_empty(), "routes with no recorded answer, record with RECORD_ROUTE_GOLDEN=1: {new:?}");
    assert!(gone.is_empty(), "recorded routes the router no longer has: {gone:?}");
    for (key, now) in &found {
        assert_eq!(&recorded[key], now, "{key} answers differently from the recorded golden");
    }
}
