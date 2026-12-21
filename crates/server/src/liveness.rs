use crate::api::{Api, router};
use crate::autopilot::Autopilot;
use crate::runner::Runner;
use crate::store::Store;
use agentbench_core::{Automation, IssueState, NewIssue, ProjectPatch, SessionStatus};
use axum::body::Body;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const DEADLINE: Duration = Duration::from_secs(10);
const TOKEN: &str = "liveness";

struct World {
    ap: Autopilot,
    api: Api,
    project_ids: Vec<i64>,
    _dir: tempfile::TempDir,
    _links: Vec<tokio::sync::mpsc::UnboundedReceiver<agentbench_core::nodes::Frame>>,
}

fn engines(dir: &std::path::Path) -> crate::engine::Engines {
    crate::engine::Engines::new(
        crate::engine::Settings {
            program: "/no/engine/in/these/tests".into(),
            cpu: true,
            ..Default::default()
        },
        dir.join("models"),
        "whisper-base.en",
        dir.join("engine"),
    )
}

fn issue(
    store: &Store,
    project: i64,
    title: &str,
    state: IssueState,
    goal: Option<&str>,
    deps: Vec<i64>,
) -> i64 {
    store
        .add_issue(&NewIssue {
            project_id: project,
            title: title.into(),
            state: Some(state),
            priority: Some(3),
            goal: goal.map(str::to_string),
            depends_on: deps,
            ..Default::default()
        })
        .unwrap()
        .id
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::memory().unwrap();
    let levels = Automation::ALL;
    let mut project_ids = Vec::new();
    for (i, level) in levels.iter().enumerate() {
        let repo = dir.path().join(format!("repo{i}"));
        crate::git::testing::repo(&repo);
        let p = crate::projects::add(&store, &repo, None, false).unwrap();
        crate::autopilot::set_project(
            &store,
            p.id,
            &ProjectPatch { automation: Some(Some(*level)), ..Default::default() },
        )
        .unwrap();
        project_ids.push(p.id);
    }
    let sup = crate::projects::ensure_supervisor(&store, &dir.path().join("sup")).unwrap();
    store
        .set_vision(
            project_ids[0],
            agentbench_core::VisionBody {
                summary: "ship".into(),
                goals: vec![agentbench_core::Goal {
                    id: "g1".into(),
                    text: "ship".into(),
                    status: Default::default(),
                }],
                non_goals: vec![],
            },
            "user",
        )
        .unwrap();
    store.set_setting(crate::target_dirs::ROOT_SETTING, "/nonexistent/liveness-targets").unwrap();
    let p = project_ids[0];
    let first = issue(&store, p, "plain backlog", IssueState::Backlog, None, vec![]);
    issue(&store, p, "goal linked todo", IssueState::Todo, Some("g1"), vec![]);
    issue(&store, p, "profile with nvidia-smi", IssueState::Todo, Some("g1"), vec![]);
    issue(&store, p, "build the apk on the android emulator", IssueState::Todo, Some("g1"), vec![]);
    issue(&store, p, "render with the right fonts", IssueState::Todo, None, vec![]);
    issue(&store, p, "waits for another", IssueState::Todo, Some("g1"), vec![first]);
    let doing = issue(&store, p, "in progress", IssueState::Doing, Some("g1"), vec![]);
    issue(&store, p, "in review", IssueState::Review, Some("g1"), vec![]);
    issue(&store, p, "finished", IssueState::Done, Some("g1"), vec![]);
    let statuses = [
        SessionStatus::Running,
        SessionStatus::Idle,
        SessionStatus::Stopped,
        SessionStatus::Waiting,
        SessionStatus::Failed,
        SessionStatus::Unavailable,
    ];
    for (i, status) in statuses.iter().enumerate() {
        let tree = store.main_worktree(project_ids[i % project_ids.len()]).unwrap();
        let s = store
            .add_session(tree.id, "echo", &format!("session {i}"), None, (i == 0).then_some(doing))
            .unwrap();
        store.set_status(s.id, *status).unwrap();
    }
    let tree = store.main_worktree(sup.id).unwrap();
    store.add_session(tree.id, "echo", "boss", None, None).unwrap();

    let runner = Runner::new(store.clone(), vec![]);
    let mut links = Vec::new();
    let seen = crate::nodes::Seen {
        version: "1".into(),
        api_version: agentbench_core::API_VERSION,
        os: "linux".into(),
        arch: "x86_64".into(),
    };
    let mut ids = Vec::new();
    for name in ["online", "offline", "revoked"] {
        let (token, _) = store.new_node_link(name).unwrap();
        match store.pair_node(&token, name, &seen).unwrap() {
            crate::nodes::Pair::Paired { id, .. } => ids.push(id),
            crate::nodes::Pair::Refused(why) => panic!("{why}"),
        }
    }
    let (_, rx) = runner.links.begin(
        ids[0],
        "online",
        "linux",
        vec!["nvidia".into()],
        Default::default(),
        1 << 30,
    );
    links.push(rx);
    store.revoke_node(ids[2]).unwrap();

    let api = Api {
        overview: Default::default(),
        home: Default::default(),
        runner: runner.clone(),
        token: TOKEN.into(),
        model: None,
        engines: engines(dir.path()),
    };
    World { ap: Autopilot::new(runner), api, project_ids, _dir: dir, _links: links }
}

fn settle_pressure(w: &World, readings: &agentbench_core::PressureReadings, now: &mut i64) {
    for _ in 0..30 {
        w.ap.observe_pressure(readings.clone(), *now);
        *now += 10_000;
    }
}

type Call = (String, Arc<dyn Fn() + Send + Sync>);

fn http_get(api: &Api, path: &str) {
    let app = router(api.clone());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let req = axum::http::Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let res = rt.block_on(app.oneshot(req)).unwrap();
    assert!(res.status().is_success(), "{path} answered {}", res.status());
}

fn calls(w: &World) -> Vec<Call> {
    let runner = w.api.runner.clone();
    let store = runner.store().clone();
    let mut out: Vec<Call> = Vec::new();
    let mut add = |name: &str, f: Arc<dyn Fn() + Send + Sync>| out.push((name.to_string(), f));
    let r = runner.clone();
    add("autopilot::state_for", Arc::new(move || drop(crate::autopilot::state_for(&r))));
    let r = runner.clone();
    add("placing::node_hosts", Arc::new(move || drop(crate::placing::node_hosts(&r))));
    let r = runner.clone();
    add("placing::node_list", Arc::new(move || drop(crate::placing::node_list(&r))));
    let r = runner.clone();
    add("placing::waiting_for_host", Arc::new(move || drop(crate::placing::waiting_for_host(&r))));
    let r = runner.clone();
    add("placing::candidates", Arc::new(move || drop(crate::placing::candidates(&r, 1, 2))));
    let ap = w.ap.clone();
    add("autopilot::pressure_areas", Arc::new(move || drop(ap.pressure_areas())));
    let s = store.clone();
    add("autopilot::state", Arc::new(move || drop(crate::autopilot::state(&s))));
    let s = store.clone();
    add("autopilot::visions", Arc::new(move || drop(crate::autopilot::visions(&s))));
    let s = store.clone();
    add("process::digest", Arc::new(move || drop(crate::process::digest(&s, crate::store::now()))));
    let s = store.clone();
    add("caps::usage", Arc::new(move || drop(crate::caps::usage(&s))));
    add("host::sample", Arc::new(|| drop(crate::host::sample())));
    let s = store.clone();
    add(
        "store reads",
        Arc::new(move || {
            s.projects().unwrap();
            s.issues().unwrap();
            s.sessions().unwrap();
            s.nodes().unwrap();
            s.visions().unwrap();
            s.workers().unwrap();
        }),
    );
    let first = w.project_ids[0];
    let paths = [
        "/health".to_string(),
        "/api/overview".to_string(),
        "/api/autopilot".to_string(),
        "/api/sessions".to_string(),
        "/api/projects".to_string(),
        "/api/issues".to_string(),
        "/api/nodes".to_string(),
        "/api/usage".to_string(),
        "/api/changes".to_string(),
        "/api/agents".to_string(),
        "/api/caps".to_string(),
        "/api/approvals".to_string(),
        "/api/global-notes".to_string(),
        "/api/supervisor/log".to_string(),
        format!("/api/projects/{first}/vision"),
        format!("/api/projects/{first}/worktrees"),
    ];
    for path in paths {
        let api = w.api.clone();
        let p = path.clone();
        add(&format!("GET {path}"), Arc::new(move || http_get(&api, &p)));
    }
    out
}

fn within_deadline(name: &str, f: Arc<dyn Fn() + Send + Sync>) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f()));
        let _ = tx.send(outcome.map_err(|e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default()
        }));
    });
    match rx.recv_timeout(DEADLINE) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(why)) => Err(format!("{name} failed: {why}")),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "{name} did not return within {}s: a lock is held forever",
            DEADLINE.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err(format!("{name} died")),
    }
}

fn check_all(w: &World, label: &str) {
    let mut failures = Vec::new();
    for (name, f) in calls(w) {
        if let Err(e) = within_deadline(&name, f) {
            failures.push(format!("[{label}] {e}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn every_gui_read_returns_in_every_pressure_state() {
    use crate::pressure::tests::{busy, calm, heavy};
    let w = world();
    let mut now = 0;
    check_all(&w, "before any sample");
    settle_pressure(&w, &calm(), &mut now);
    check_all(&w, "ok");
    settle_pressure(&w, &busy(), &mut now);
    check_all(&w, "pressure");
    settle_pressure(&w, &heavy(), &mut now);
    check_all(&w, "critical");
    w.api.runner.store().set_setting(crate::pressure::SETTING, "off").unwrap();
    settle_pressure(&w, &calm(), &mut now);
    check_all(&w, "paused");
}

#[tokio::test]
async fn every_gui_read_returns_while_eight_threads_hammer_them() {
    use crate::pressure::tests::{busy, calm, heavy};
    let w = world();
    let all = calls(&w);
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![String::new(); 9]));
    let (tx, rx) = std::sync::mpsc::channel();
    for t in 0..8 {
        let calls = all.clone();
        let tx = tx.clone();
        let seen = seen.clone();
        std::thread::spawn(move || {
            for _ in 0..50 {
                for (name, f) in &calls {
                    seen.lock().unwrap_or_else(|e| e.into_inner())[t] = name.clone();
                    f();
                }
            }
            seen.lock().unwrap_or_else(|e| e.into_inner())[t] = String::new();
            let _ = tx.send(());
        });
    }
    let ap = w.ap.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut now = 0;
        let rounds = [calm(), busy(), heavy()];
        let mut i = 0;
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            ap.observe_pressure(rounds[i % 3].clone(), now);
            now += 10_000;
            i += 1;
        }
    });
    let mut finished = 0;
    let started = std::time::Instant::now();
    while finished < 8 {
        match rx.recv_timeout(Duration::from_secs(120).saturating_sub(started.elapsed())) {
            Ok(()) => finished += 1,
            Err(_) => {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let stuck: Vec<String> = seen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .filter(|n| !n.is_empty())
                    .cloned()
                    .collect();
                panic!(
                    "{} of 8 threads did not finish in 120s; they were inside: {stuck:?}",
                    8 - finished
                );
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
}

#[test]
fn the_deadline_names_a_call_that_never_returns() {
    let held = Arc::new(Mutex::new(()));
    let guard = held.lock().unwrap();
    let again = held.clone();
    let stuck: Arc<dyn Fn() + Send + Sync> = Arc::new(move || drop(again.lock().unwrap()));
    let started = std::time::Instant::now();
    let err = within_deadline("test::stuck_call", stuck).unwrap_err();
    assert!(err.contains("test::stuck_call did not return"), "{err}");
    assert!(started.elapsed() < DEADLINE + Duration::from_secs(5));
    drop(guard);
}
