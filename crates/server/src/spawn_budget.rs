use crate::api::{Api, router};
use crate::autopilot::Autopilot;
use crate::runner::Runner;
use crate::store::Store;
use axum::body::Body;
use std::path::Path;
use tower::ServiceExt;

const TOKEN: &str = "spawns";
const PROJECTS: usize = 4;
const TREES_PER_PROJECT: usize = 10;
const WINDOW_SPAWN_BUDGET: u64 = 60;

struct Forty {
    ap: Autopilot,
    api: Api,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn forty() -> Forty {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let store = Store::memory().unwrap();
    let sup = crate::projects::ensure_supervisor(&store, &root.join("sup")).unwrap();
    store.add_session(store.main_worktree(sup.id).unwrap().id, "echo", "boss", None, None).unwrap();
    let mut n = 0;
    for i in 0..PROJECTS {
        let repo = root.join(format!("repo{i}"));
        crate::git::testing::repo(&repo);
        let p = crate::projects::add(&store, &repo, None, false).unwrap();
        for t in 0..TREES_PER_PROJECT {
            let w = crate::projects::add_worktree(&store, p.id, &format!("issue-{i}-{t}"), None)
                .unwrap();
            if t < 3 {
                let s =
                    store.add_session(w.id, "echo", &format!("worker {n}"), None, None).unwrap();
                store.set_status(s.id, agentbench_core::SessionStatus::Running).unwrap();
                n += 1;
            }
        }
    }
    let runner = Runner::new(store, vec![]);
    let api = Api {
        runner: runner.clone(),
        token: TOKEN.into(),
        model: None,
        engines: crate::engine::Engines::new(
            crate::engine::Settings {
                program: "/no/engine".into(),
                cpu: true,
                ..Default::default()
            },
            root.join("models"),
            "whisper-base.en",
            root.join("engine"),
        ),
    };
    Forty { ap: Autopilot::new(runner), api, root, _dir: dir }
}

fn get(api: &Api, path: &str) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let req = axum::http::Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let res = rt.block_on(router(api.clone()).oneshot(req)).unwrap();
    assert!(res.status().is_success(), "{path} answered {}", res.status());
}

fn spawns(root: &Path) -> u64 {
    crate::git::spawns_under(root)
}

#[test]
fn the_gui_reads_spawn_no_git_with_forty_worktrees() {
    let f = forty();
    assert_eq!(
        f.api.runner.store().worktrees(None).unwrap().len(),
        PROJECTS * (TREES_PER_PROJECT + 1) + 1
    );
    let before = spawns(&f.root);
    for path in ["/api/overview", "/api/sessions", "/api/autopilot", "/api/projects", "/api/issues"]
    {
        get(&f.api, path);
    }
    assert_eq!(
        spawns(&f.root) - before,
        0,
        "a request handler ran git: {:?}",
        crate::git::spawn_counts()
    );
}

#[test]
fn every_gui_read_answers_under_a_second_with_forty_worktrees() {
    let f = forty();
    let first =
        f.api.runner.store().projects().unwrap().iter().find(|p| p.has_worktrees()).unwrap().id;
    let paths = [
        "/api/overview".to_string(),
        "/api/sessions".to_string(),
        "/api/autopilot".to_string(),
        "/api/projects".to_string(),
        format!("/api/projects/{first}/worktrees"),
    ];
    for path in paths {
        get(&f.api, &path);
        let started = std::time::Instant::now();
        get(&f.api, &path);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{path} took {:?}",
            started.elapsed()
        );
    }
}

#[test]
fn a_minute_of_idle_timers_over_forty_worktrees_stays_inside_the_spawn_budget() {
    let f = forty();
    let store = f.api.runner.store().clone();
    store.set_setting("autopilot", "1").unwrap();
    for p in store.projects().unwrap().iter().filter(|p| p.has_worktrees()) {
        crate::autopilot::set_project(
            &store,
            p.id,
            &agentbench_core::ProjectPatch {
                automation: Some(Some(agentbench_core::Automation::Ship)),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let start = crate::store::now();
    f.ap.tick_at(start - 1_000);
    crate::projects::sync_all(&store).unwrap();
    let before = spawn_map(&f.root);
    for step in 0..4 {
        crate::projects::sync_all(&store).unwrap();
        f.ap.tick_at(start + step * 15_000);
    }
    let after = spawn_map(&f.root);
    let used: u64 = after.iter().map(|(k, n)| n - before.get(k).copied().unwrap_or(0)).sum();
    let mut by_sub: std::collections::BTreeMap<String, u64> = Default::default();
    for (k, n) in &after {
        let d = n - before.get(k).copied().unwrap_or(0);
        *by_sub.entry(k.split(' ').next().unwrap_or_default().to_string()).or_default() += d;
    }
    assert!(used < WINDOW_SPAWN_BUDGET, "{used} git spawns in a simulated minute: {by_sub:?}");
}

fn spawn_map(root: &Path) -> std::collections::HashMap<String, u64> {
    let root = root.to_string_lossy().into_owned();
    crate::git::spawn_counts().into_iter().filter(|(k, _)| k.contains(&root)).collect()
}
