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
            let s = store.add_session(w.id, "echo", &format!("worker {n}"), None, None).unwrap();
            store.set_status(s.id, agentbench_core::SessionStatus::Running).unwrap();
            n += 1;
        }
    }
    let runner = Runner::new(store, vec![]);
    let api = Api {
        overview: Default::default(),
        home: Default::default(),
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
fn a_steady_minute_over_forty_worktrees_spawns_no_git_and_one_touch_costs_one_respawn() {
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
    let sweep_gap = crate::worktree_sweep::SWEEP_EVERY_MS + 60_000;
    let trees = store.worktrees(None).unwrap().iter().filter(|w| !w.main).count() as u64;
    let before = spawn_map(&f.root);
    f.ap.tick_at(start);
    crate::projects::sync_all(&store).unwrap();
    let cold = spawned_since(&f.root, &before);
    assert!(
        cold.values().sum::<u64>() <= trees + PROJECTS as u64 * 2,
        "a cold pass spawned more than once per worktree plus two per repo: {cold:?}"
    );

    let before = spawn_map(&f.root);
    for step in 1..=4 {
        crate::projects::sync_all(&store).unwrap();
        f.ap.tick_at(start + step * sweep_gap);
    }
    let steady = spawned_since(&f.root, &before);
    assert_eq!(steady.values().sum::<u64>(), 0, "nothing changed but git ran: {steady:?}");

    let one = store.worktrees(None).unwrap().into_iter().find(|w| !w.main).unwrap();
    let index = crate::gitfs::git_dir(Path::new(&one.path)).unwrap().join("index");
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&index, std::fs::read(&index).unwrap()).unwrap();
    let before = spawn_map(&f.root);
    f.ap.tick_at(start + 5 * sweep_gap);
    let touched = spawned_since(&f.root, &before);
    assert_eq!(
        touched.values().sum::<u64>(),
        1,
        "touching one index must cost one respawn: {touched:?}"
    );
    assert!(touched.keys().all(|k| k.starts_with("status ")), "{touched:?}");
}

#[test]
fn a_second_sync_spawns_no_probe_and_touching_one_worktree_reruns_only_its_project() {
    let f = forty();
    let store = f.api.runner.store().clone();
    crate::projects::sync_all(&store).unwrap();
    let before = spawn_map(&f.root);
    crate::projects::sync_all(&store).unwrap();
    let second = spawned_since(&f.root, &before);
    for sub in ["worktree", "rev-parse", "merge-base", "rev-list"] {
        assert!(
            !second.keys().any(|k| k.starts_with(&format!("{sub} "))),
            "the second sync ran git {sub}: {second:?}"
        );
    }
    assert!(second.is_empty(), "the second sync spawned: {second:?}");

    let repo = f.root.join("repo2");
    let admin = crate::gitfs::git_dir(&repo).unwrap().join("worktrees");
    let head = std::fs::read_dir(&admin).unwrap().flatten().next().unwrap().path().join("HEAD");
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&head, std::fs::read(&head).unwrap()).unwrap();
    let before = spawn_map(&f.root);
    crate::projects::sync_all(&store).unwrap();
    let touched = spawned_since(&f.root, &before);
    assert_eq!(touched.len(), 1, "{touched:?}");
    let (call, n) = touched.iter().next().unwrap();
    assert_eq!(*n, 1);
    assert_eq!(call, &format!("worktree {}", repo.display()), "{touched:?}");
}

fn spawned_since(
    root: &Path,
    before: &std::collections::HashMap<String, u64>,
) -> std::collections::BTreeMap<String, u64> {
    spawn_map(root)
        .into_iter()
        .map(|(k, n)| {
            let d = n - before.get(&k).copied().unwrap_or(0);
            (k, d)
        })
        .filter(|(_, d)| *d > 0)
        .collect()
}

fn spawn_map(root: &Path) -> std::collections::HashMap<String, u64> {
    let root = root.to_string_lossy().into_owned();
    crate::git::spawn_counts().into_iter().filter(|(k, _)| k.contains(&root)).collect()
}
