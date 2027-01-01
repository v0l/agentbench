use super::*;
use super::audio::INPUT_MAX;
use crate::agent::JsonCommand;
use crate::git::testing::repo;
use crate::store::Store;
use crate::store::{connection_settings, pragmas};
use agentbench_core::Entry;
use axum::body::Body;
use http_body_util::BodyExt;
use tower::ServiceExt;

mod golden;
mod host_reads;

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

#[tokio::test]
async fn the_overview_reads_each_issue_once_however_many_projects_there_are() {
    const PROJECTS: usize = 12;
    const ISSUES_EACH: usize = 10;
    let f = fixture();
    let store = f.api.runner.store();
    for p in 0..PROJECTS {
        let (project, _) = crate::store::testing::project(store, &format!("/p{p}"));
        for i in 0..ISSUES_EACH {
            let new = agentbench_core::NewIssue { project_id: project.id, title: format!("{i}"), state: Some(agentbench_core::IssueState::Backlog), ..Default::default() };
            let issue = store.add_issue(&new).unwrap();
            if i == 0 {
                store.db_for_test().execute("UPDATE issues SET source = 'github', external_number = 1 WHERE id = ?1", [issue.id]).unwrap();
            }
        }
    }
    crate::store::ISSUE_ROWS.with(|n| n.set(0));
    let (status, body) = call(&f.app, "GET", "/api/overview", None, T).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["issues"].as_array().map(Vec::len), Some(PROJECTS * ISSUES_EACH));
    let read = crate::store::ISSUE_ROWS.with(|n| n.get());
    assert!(read <= PROJECTS * ISSUES_EACH + PROJECTS, "{read} issue rows read for {} issues", PROJECTS * ISSUES_EACH);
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
    let kept = store.messages_since_summary(chat.id).unwrap();
    assert_eq!(kept.len(), LIVE_ROWS_AFTER_LAST_SUMMARY);
    let (held, holding) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let writer = store.clone();
    let holder = std::thread::spawn(move || {
        let guard = writer.db_for_test();
        held.send(()).unwrap();
        let asked_to = released.recv_timeout(agent_core::testing::LOADED_CEILING * 2);
        drop(guard);
        asked_to
    });
    holding.recv().unwrap();
    let (status, _) = call(&f.app, "GET", "/api/overview", None, T).await;
    release.send(()).unwrap();
    assert_eq!(holder.join().unwrap(), Ok(()), "the writer was let go before the overview answered");
    assert_eq!(status, StatusCode::OK);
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
        overview: Default::default(),
        home: dir.path().join("home"),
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

async fn etag_get(f: &Fixture, uri: &str, if_none_match: Option<&str>) -> (StatusCode, Option<String>, usize) {
    let mut req = axum::http::Request::builder().uri(uri).header("authorization", "Bearer secret");
    if let Some(tag) = if_none_match {
        req = req.header("if-none-match", tag);
    }
    let res = f.app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let tag = res.headers().get("etag").map(|v| v.to_str().unwrap().to_string());
    (status, tag, res.into_body().collect().await.unwrap().to_bytes().len())
}

#[tokio::test]
async fn overview_and_issues_answer_304_on_the_same_cursor_and_200_after_a_change() {
    let f = fixture();
    let pid = project(&f).await;
    file_issues(&f, pid, 2, agentbench_core::IssueState::Todo);
    for uri in ["/api/overview", "/api/issues"] {
        let (s, tag, len) = etag_get(&f, uri, None).await;
        let tag = tag.expect("etag");
        assert_eq!((s, len > 0), (StatusCode::OK, true), "{uri}");
        let builds = super::overview::BUILDS.with(|b| b.get());
        let (s, again, len) = etag_get(&f, uri, Some(&tag)).await;
        assert_eq!((s, len, again.as_deref()), (StatusCode::NOT_MODIFIED, 0, Some(tag.as_str())), "{uri}");
        assert_eq!(super::overview::BUILDS.with(|b| b.get()), builds, "a 304 built the overview");
        call(&f.app, "POST", "/api/issues", Some(json!({"project_id": pid, "title": format!("more {uri}")})), T).await;
        let (s, fresh, _) = etag_get(&f, uri, Some(&tag)).await;
        assert_eq!(s, StatusCode::OK, "{uri}");
        assert_ne!(fresh.unwrap(), tag);
    }
}

#[tokio::test]
async fn the_etag_differs_per_query_key() {
    let f = fixture();
    let pid = project(&f).await;
    file_issues(&f, pid, 1, agentbench_core::IssueState::Todo);
    let mut tags = std::collections::HashSet::new();
    for uri in ["/api/overview", "/api/overview?list=1", "/api/overview?issues=open", "/api/overview?bodies=1", "/api/issues", "/api/issues?state=todo", "/api/issues?summary=true"] {
        tags.insert(etag_get(&f, uri, None).await.1.expect("etag"));
    }
    assert_eq!(tags.len(), 7);
}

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
async fn thirteen_concurrent_overview_calls_build_once() {
    let f = fixture();
    let pid = project(&f).await;
    file_issues(&f, pid, 5, agentbench_core::IssueState::Todo);
    let before = super::overview::BUILDS.with(|b| b.get());
    let calls = (0..13).map(|_| call(&f.app, "GET", "/api/overview", None, T));
    let replies = futures_util::future::join_all(calls).await;
    let built = super::overview::BUILDS.with(|b| b.get()) - before;
    assert_eq!(built, 1, "13 concurrent requests built the overview {built} times");
    assert!(replies.iter().all(|(s, b)| *s == StatusCode::OK && *b == replies[0].1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gui_overview_does_not_wait_for_a_slow_full_overview_build() {
    let f = fixture();
    let pid = project(&f).await;
    file_issues(&f, pid, 5, agentbench_core::IssueState::Todo);
    let (entered, release) = (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Notify::new()));
    f.api.overview.lock().await.hold_full_build = Some((entered.clone(), release.clone()));
    let full = {
        let app = f.app.clone();
        tokio::spawn(async move { call(&app, "GET", "/api/overview?bodies=1", None, T).await.0 })
    };
    entered.notified().await;
    let (status, _) = call(&f.app, "GET", &agentbench_core::overview_list_path(), None, T).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!full.is_finished(), "the full build was not held");
    release.notify_one();
    assert_eq!(full.await.unwrap(), StatusCode::OK);
}

#[tokio::test]
async fn waiting_for_host_rows_match_the_per_issue_needs() {
    let f = fixture();
    let pid = project(&f).await;
    file_issues(&f, pid, 4, agentbench_core::IssueState::Todo);
    file_issues(&f, pid, 3, agentbench_core::IssueState::Done);
    let store = f.api.runner.store();
    let old: Vec<_> = store.issues().unwrap().into_iter().filter(|i| i.state == agentbench_core::IssueState::Todo).collect();
    let todo = store.todo_issues().unwrap();
    assert_eq!(old.iter().map(|i| i.id).collect::<Vec<_>>(), todo.iter().map(|i| i.id).collect::<Vec<_>>());
    let batch = crate::needs::of_issues(store, &todo);
    for (issue, got) in todo.iter().zip(batch) {
        assert_eq!(got, crate::needs::of_issue(store, issue));
    }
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
    for _ in agent_core::testing::polls() {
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
    let shared = f.api.runner.shared_model().clone();
    let app = router(f.api.clone());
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
async fn a_saved_model_setting_reaches_a_session_started_right_after_the_save() {
    let f = fixture();
    let pid = project(&f).await;
    let put = json!({
        "url": "http://10.0.0.5:8001/v1",
        "model": "code",
        "key": "sk-1",
        "has_key": false,
        "low": {"model": "tiny-low", "effort": "low"},
        "medium": {"model": "code-med", "effort": "medium"},
        "high": {"model": "code-high", "effort": "high"}
    });
    let (s, _) = call(&f.app, "PUT", "/api/settings/model", Some(put), T).await;
    assert_eq!(s, StatusCode::OK);
    let (s, sess) = call(
        &f.app,
        "POST",
        "/api/sessions",
        Some(json!({"project_id": pid, "agent": "native", "place": {"kind": "main"}, "model": "low"})),
        T,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{sess}");
    assert_eq!(sess["model"].as_str(), Some("low"));
    assert_eq!(sess["effort"].as_str(), Some("low"));
    let (_, table) = call(&f.app, "GET", &format!("/api/model-table?project={pid}"), None, T).await;
    let low = table["rows"].as_array().unwrap().iter().find(|r| r["level"] == "low").unwrap();
    assert_eq!(low["model"].as_str(), Some("tiny-low"));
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
    let shared = f.api.runner.shared_model().clone();
    let app = router(f.api.clone());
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
async fn the_overview_carries_the_pending_cards() {
    let f = fixture();
    let (_, overview) = call(&f.app, "GET", "/api/overview", None, T).await;
    assert!(overview["triage"]["proposals"].as_array().unwrap().is_empty());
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
            media: Vec::new(),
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
            media: Vec::new(),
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
        overview: Default::default(),
        home: f.api.home.clone(),
        runner: Runner::new(f.api.runner.store().clone(), vec![Box::new(slow)]),
        token: "secret".into(),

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
    for _ in agent_core::testing::polls() {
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
    for _ in agent_core::testing::polls() {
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
    assert_eq!(again, json!({"duplicate": true, "delivered": true}));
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
async fn a_message_the_agent_already_read_cannot_be_discarded_and_an_unknown_one_is_not_found() {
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
    let (s, _) = call(&f.app, "POST", &path, Some(json!({"text": "read me", "client_id": "read-1"})), T).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    settle(&f.api, id).await;
    let (s, body) = call(&f.app, "DELETE", &format!("{path}/read-1"), None, T).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    let (_, rows) = call(&f.app, "GET", &path, None, T).await;
    assert!(rows.to_string().contains("read me"), "a refused discard keeps the row");
    let (s, _) = call(&f.app, "DELETE", &format!("{path}/never-sent"), None, T).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_message_held_for_a_restart_can_be_discarded_and_is_then_not_sent_after_it() {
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
    f.api.runner.drain(std::time::Duration::from_millis(10), None).await;
    let path = format!("/api/sessions/{id}/messages");
    let (s, _) = call(&f.app, "POST", &path, Some(json!({"text": "held text", "client_id": "held-1"})), T).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let (s, queued) = call(&f.app, "GET", &format!("/api/sessions/{id}/queued-messages"), None, T).await;
    assert_eq!((s, queued[0]["client_id"].as_str()), (StatusCode::OK, Some("held-1")), "{queued}");
    let cursor = f.api.runner.store().changes_since(0).unwrap().last().unwrap().0;
    let (s, body) = call(&f.app, "DELETE", &format!("{path}/held-1"), None, T).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"discarded": "held-1"}));
    let changed = f.api.runner.store().changes_since(cursor).unwrap();
    assert!(changed.iter().any(|c| c.1 == "session" && c.2 == id.to_string()), "windows are told the queue changed: {changed:?}");
    let (s, _) = call(&f.app, "DELETE", &format!("{path}/held-1"), None, T).await;
    assert_eq!(s, StatusCode::OK, "a second discard is harmless");
    f.api.runner.resume(&[]);
    settle(&f.api, id).await;
    let (_, rows) = call(&f.app, "GET", &path, None, T).await;
    assert!(!rows.to_string().contains("held text"), "the discarded message never reaches the agent: {rows}");
    let (s, ack) = call(&f.app, "POST", &path, Some(json!({"text": "held text", "client_id": "held-1"})), T).await;
    assert_eq!((s, &ack["duplicate"]), (StatusCode::ACCEPTED, &json!(true)), "a stale window cannot send it again: {ack}");
    assert!(ack["not_sent"].is_string(), "{ack}");
}

#[tokio::test]
async fn a_message_accepted_and_lost_in_a_restart_is_reported_not_sent_and_can_be_discarded() {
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
    assert!(f.api.runner.store().claim_client_send(id, "lost-1").unwrap());
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let after = crate::runner::Runner::new(f.api.runner.store().clone(), Vec::new());
    after.resume(&[]);
    let path = format!("/api/sessions/{id}/messages");
    let (_, rows) = call(&f.app, "GET", &path, None, T).await;
    let row = rows.as_array().unwrap().iter().find(|m| m["client_ids"] == json!(["lost-1"])).expect("a row names the lost message");
    assert_eq!(row["entry"]["text"], "not sent, the server restarted before the agent read it");
    let (s, body) = call(&f.app, "DELETE", &format!("{path}/lost-1"), None, T).await;
    assert_eq!(s, StatusCode::OK, "{body}");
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
    let (s, tool_media) = call(&f.app, "PUT", "/api/settings/tool-media", Some(json!({"max_mb": 64})), T).await;
    assert_eq!(s, StatusCode::OK, "{tool_media}");
    assert_eq!(tool_media, json!({"max_mb": 64}));
    keep("tool_media_settings", &tool_media);
    let _: agentbench_core::ToolMediaSettings = serde_json::from_value(tool_media).unwrap();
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
    keep("request_drop_branch", &json!({"project": "demo", "name": "issue-1-fix", "reason": "not wanted"}));
    keep("branches", &json!(agentbench_core::branches::BranchReport {
        at: 1,
        branches: vec![agentbench_core::branches::BranchRow { project_id: 1, project: "demo".into(), name: "issue-1-fix".into(), state: "open".into(), ahead: 2, owned: true, idle: true, issue_id: Some(1), dirty: vec!["a.txt".into()], ..Default::default() }],
        worktrees: vec![agentbench_core::KeptWorktree { project_id: 1, path: "/w".into(), why: "merged".into(), dirty: vec!["a.txt".into()], since: 1, issue_id: Some(1), ..Default::default() }],
    }));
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
async fn a_session_token_takes_and_frees_a_device_lease_only_as_itself() {
    let f = fixture();
    let pid = project(&f).await;
    let (s, p) = call(&f.app, "PATCH", &format!("/api/projects/{pid}"), Some(json!({"devices": [{"name": "campi"}]})), T).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let store = f.api.runner.store();
    let tree = store.main_worktree(pid).unwrap();
    let me = store.add_session(tree.id, "echo", "w", None, None).unwrap();
    let peer = store.add_session(tree.id, "echo", "peer", None, None).unwrap();
    let t = crate::scope::mint("secret", me.id);
    let tok = Some(t.as_str());
    let act = |action: &str, session: SessionId| Some(json!({"action": action, "session": session, "reason": "test"}));
    let path = "/api/devices/campi";
    for action in ["acquire", "steal", "release"] {
        let (s, v) = call(&f.app, "POST", path, act(action, peer.id), tok).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{action} {v}");
    }
    let (s, v) = call(&f.app, "POST", path, act("acquire", me.id), tok).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    for read in ["/api/devices", path] {
        let (s, v) = call(&f.app, "GET", read, None, tok).await;
        assert_eq!(s, StatusCode::OK, "{read} {v}");
    }
    let (s, v) = call(&f.app, "POST", path, act("release", me.id), tok).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["message"], "released");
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
async fn a_session_token_cannot_tag_an_issue_with_a_level_a_switch_model_rule_bars() {
    let f = fixture();
    let pid = project(&f).await;
    let store = f.api.runner.store();
    let tree = store.main_worktree(pid).unwrap();
    let me = store.add_session(tree.id, "echo", "w", None, None).unwrap();
    let mut rules = crate::guards::load(store).unwrap();
    rules.rules.push(crate::guards::Rule {
        id: "no-high".into(),
        tools: vec!["switch_model".into()],
        fields: vec!["level".into()],
        pattern: "^high$".into(),
        action: "refuse".into(),
        message: "use med".into(),
        ..Default::default()
    });
    crate::guards::save(store, &rules).unwrap();
    let t = crate::scope::mint("secret", me.id);
    let tok = Some(t.as_str());
    let new = |level: &str| Some(json!({"project_id": pid, "title": "mine", "model_level": level}));
    let (s, why) = call(&f.app, "POST", "/api/issues", new("high"), tok).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{why}");
    assert!(why.to_string().contains("no-high"), "{why}");
    let (s, i) = call(&f.app, "POST", "/api/issues", new("med"), tok).await;
    assert_eq!(s, StatusCode::OK, "{i}");
    let path = format!("/api/issues/{}", i["id"]);
    assert_eq!(call(&f.app, "PATCH", &path, Some(json!({"model_level": "high"})), tok).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(store.issue(i["id"].as_i64().unwrap()).unwrap().model_level, Some(agentbench_core::ModelLevel::Med));
    assert_eq!(call(&f.app, "PATCH", &path, Some(json!({"model_level": "high"})), T).await.0, StatusCode::OK, "the user may");
}

#[tokio::test]
async fn a_session_token_cannot_move_a_session_onto_a_level_a_switch_model_rule_bars() {
    let f = fixture();
    f.api.runner.shared_model().set(crate::agent::native::Model {
        model: "code".into(),
        low: crate::agent::native::Level { model: "code-low".into(), ..Default::default() },
        medium: crate::agent::native::Level { model: "code-med".into(), ..Default::default() },
        high: crate::agent::native::Level { model: "code-x-high".into(), ..Default::default() },
        ..Default::default()
    });
    let pid = project(&f).await;
    let store = f.api.runner.store();
    let tree = store.main_worktree(pid).unwrap();
    let me = store.add_session(tree.id, "echo", "w", None, None).unwrap();
    let mut rules = crate::guards::load(store).unwrap();
    rules.rules.push(crate::guards::Rule {
        id: "no-high".into(),
        tools: vec!["switch_model".into()],
        fields: vec!["level".into()],
        pattern: "^high$".into(),
        action: "refuse".into(),
        message: "use med".into(),
        ..Default::default()
    });
    crate::guards::save(store, &rules).unwrap();
    let t = crate::scope::mint("secret", me.id);
    let tok = Some(t.as_str());
    let path = format!("/api/sessions/{}", me.id);
    let (s, why) = call(&f.app, "PATCH", &path, Some(json!({"model": "high"})), tok).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{why}");
    assert!(why.to_string().contains("no-high"), "{why}");
    assert_eq!(store.session(me.id).unwrap().model, None);
    let (s, why) = call(&f.app, "PATCH", &path, Some(json!({"model": "code-x-high"})), tok).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{why}");
    assert_eq!(store.session(me.id).unwrap().model, None);
    let (s, ok) = call(&f.app, "PATCH", &path, Some(json!({"model": "med"})), tok).await;
    assert_eq!(s, StatusCode::OK, "{ok}");
    assert_eq!(store.session(me.id).unwrap().model.as_deref(), Some("code-med"));
    assert_eq!(call(&f.app, "PATCH", &path, Some(json!({"model": "high"})), T).await.0, StatusCode::OK, "the user may");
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
    assert_eq!(body["rewound"], 3);
    assert!(
        crate::autopilot::user_driven(&store, &store.session(s.id).unwrap()),
        "a rewind is a user driven turn, so no judge request goes out"
    );
    assert!(!f.api.runner.is_running(s.id));
    assert_eq!(store.session(s.id).unwrap().history_rev, 1);
    let (_, rows) = call(&f.app, "GET", &format!("/api/sessions/{}/messages", s.id), None, T).await;
    assert_eq!(rows, json!([]));
    assert!(store.messages_since_summary(s.id).unwrap().is_empty());
}

#[tokio::test]
async fn edit_and_resend_of_a_supervisor_chat_row_sends_only_the_new_text_and_its_files() {
    use crate::agent::native::{Model, Native};
    use crate::titles::fake::{server, streamed};
    use base64::Engine;
    let f = fixture();
    let pid = project(&f).await;
    let (url, seen) = server(vec![(200, streamed(json!({"content": "redone"})))]);
    let store = f.api.runner.store().clone();
    let tree = store.main_worktree(pid).unwrap();
    let native = Native::new(Model { url, model: "m".into(), ..Model::default() });
    let runner = Runner::new(store.clone(), vec![Box::new(native)]);
    let s = store.add_session(tree.id, "native", "t", None, None).unwrap();
    let first = store.add_message(s.id, &Entry::user("orig-ask")).unwrap();
    store.add_message(s.id, &Entry::Assistant { text: "reply-to-drop".into() }).unwrap();
    let file = agentbench_core::Upload {
        name: "a.txt".into(),
        mime: "text/plain".into(),
        data: base64::engine::general_purpose::STANDARD.encode(b"kept"),
    };
    runner.rewind(s.id, first.id, Some("changed-ask"), &[file]).unwrap();
    for _ in agent_core::testing::polls() {
        if !runner.is_running(s.id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rows = store.messages(s.id, 0).unwrap();
    assert!(rows.iter().all(|m| m.rewound.is_none() && m.id > first.id), "{rows:?}");
    let shown = agentbench_core::shown(&rows);
    let mine: Vec<&Entry> = shown.iter().map(|m| &m.entry).filter(|e| matches!(e, Entry::User { .. })).collect();
    let Entry::User { text, attachments, .. } = mine[0] else { panic!("{mine:?}") };
    assert_eq!((mine.len(), text.contains("changed-ask"), attachments.len()), (1, true, 1), "{mine:?}");
    let asked = serde_json::to_string(&*seen.lock().unwrap()).unwrap();
    assert!(asked.contains("changed-ask"), "{asked}");
    assert!(!asked.contains("orig-ask") && !asked.contains("reply-to-drop"), "{asked}");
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
            media: Vec::new(),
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
        messages: vec![Sent { message, said, media: Vec::new() }],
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
    assert!(rows.iter().all(|m| m.id > first.id && m.rewound.is_none()), "{rows:?}");
    for _ in agent_core::testing::polls() {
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
        texts.iter().all(|t| !t.contains("reply-to-drop") && !t.contains("orig-ask")),
        "the rewound reply is not in the request: {texts:?}"
    );
    assert!(messages.iter().any(|m| m["role"] == "system"), "the system prompt leads");
    let user = messages.iter().find(|m| m["content"].as_str().is_some_and(|c| c.contains("changed-ask"))).unwrap();
    assert_eq!(user["role"], "user");
    let at = messages.iter().position(|m| m == user).unwrap();
    assert_eq!(messages[..at].iter().filter(|m| m["role"] == "system").count(), 1, "the prefix up to the point is the system prompt only");
}

#[tokio::test]
async fn a_merge_question_is_answered_while_its_chat_is_idle() {
    let f = fixture();
    let store = f.api.runner.store();
    let (project, tree) = crate::store::testing::project(store, "/gh");
    let chat = store.add_session(tree.id, "echo", "supervisor", None, None).unwrap().id;
    let question = format!("{}{}-9-abc", crate::github::ship::ASK_PREFIX, project.id);
    let body = serde_json::json!({"question": question, "answer": crate::github::ship::LEAVE});
    let (status, said) = call(&f.app, "POST", &format!("/api/sessions/{chat}/answer"), Some(body), T).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(said.to_string().contains("no longer waiting"), "{said}");
}
