use super::*;
use crate::api::routes::{Ids, fill};
use axum::body::Body;

pub const RUNS: usize = 5;

const SKIPPED: &[(&str, &str)] = &[
    ("/api/server/restart", "shuts the runner down"),
    ("/v1/audio/status", "asks the speech engine child"),
    ("/v1/audio/voices", "asks the speech engine child"),
    ("/api/onboarding/health", "probes provider hosts"),
];

const EXTRA: &[&str] = &["/api/overview?issues=open&list=1", "/api/overview?issues=open", "/api/changes?since=0&kinds=attention", "/api/search?q=approval", "/api/search?q=zzzznotthere"];

pub struct Timing {
    pub path: String,
    pub module: &'static str,
    pub status: u16,
    pub median_ms: f64,
    pub slowest_ms: f64,
    pub bytes: usize,
}

pub fn routes_text() -> String {
    let rows = route_modules();
    let width = rows.iter().map(|r| r.1.len()).max().unwrap_or(0);
    rows.iter().map(|(method, path, module)| format!("{method:<7} {path:<width$}  {module}")).collect::<Vec<_>>().join("\n")
}

pub fn routes_json() -> serde_json::Value {
    route_modules().into_iter().map(|(method, path, module)| json!({"method": method, "path": path, "module": module})).collect()
}

pub fn refuse_live_store(store: &std::path::Path, live_home: &std::path::Path) -> Result<(), String> {
    let asked = store.canonicalize().map_err(|e| format!("{}: {e}", store.display()))?;
    let live = live_home.join("agentbench.db");
    if live.canonicalize().is_ok_and(|l| l == asked) {
        return Err(format!("{} is the live store: copy it first with sqlite3 .backup and pass the copy", asked.display()));
    }
    Ok(())
}

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    samples[samples.len() / 2]
}

pub async fn measure(store_path: &std::path::Path, runs: usize, parallel: usize, only: &[String]) -> Result<Vec<Timing>, String> {
    let store = crate::store::Store::open(store_path).map_err(|e| e.0)?;
    let first_project = store.projects().map_err(|e| e.0)?.into_iter().find(|p| !p.supervisor).ok_or("the copy has no project")?;
    let issue = store.issues().map_err(|e| e.0)?.into_iter().find(|i| i.project_id == first_project.id).ok_or("the copy has no issue")?;
    let session = store.sessions().map_err(|e| e.0)?.into_iter().find(|s| s.project_id == first_project.id).ok_or("the copy has no session")?;
    let worktree = store.main_worktree(first_project.id).map_err(|e| e.0)?.id;
    let ids = Ids { project: first_project.id, issue: issue.id, session: session.id, worktree };
    let token = crate::token(&store).map_err(|e| e.0)?;
    let scratch = std::env::temp_dir().join(format!("agentbench-api-timing-{}", std::process::id()));
    let engines = crate::engine::Engines::new(Default::default(), scratch.join("models"), "whisper-base.en", scratch.join("engine"));
    let runner = Runner::new(store, Vec::new());
    runner.disable_agents("api-timing reads a copy of the store and runs no agents");
    let app = router(Api { runner, token: token.clone(), model: None, engines, overview: Default::default(), home: Default::default() });
    let modules: std::collections::HashMap<String, &'static str> =
        route_modules().into_iter().filter(|(m, _, _)| m == "GET").map(|(_, p, module)| (p, module)).collect();
    let mut paths: Vec<(String, &'static str)> = modules
        .iter()
        .filter(|(path, _)| !SKIPPED.iter().any(|(s, _)| s == path))
        .map(|(path, module)| (fill(path, &ids), *module))
        .collect();
    paths.extend(EXTRA.iter().map(|p| (p.to_string(), "overview")));
    paths.sort();
    if !only.is_empty() {
        paths.retain(|(path, _)| only.contains(path));
    }
    let mut out = Vec::new();
    for (path, module) in paths {
        let mut samples = Vec::new();
        let mut slowest = 0f64;
        let (mut status, mut bytes) = (0, 0);
        for _ in 0..runs {
            let started = std::time::Instant::now();
            let calls = (0..parallel.max(1)).map(|_| {
                let mut service = app.clone();
                let path = path.clone();
                let token = token.clone();
                tokio::spawn(async move {
                    let req = axum::http::Request::builder().uri(&path).header("authorization", format!("Bearer {token}")).body(Body::empty()).map_err(|e| e.to_string())?;
                    let call_started = std::time::Instant::now();
                    let Ok(res) = tower_service::Service::call(&mut service, req).await;
                    let status = res.status().as_u16();
                    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.map_err(|e| e.to_string())?.len();
                    Ok::<_, String>((status, bytes, call_started.elapsed().as_secs_f64() * 1000.0))
                })
            });
            for reply in futures_util::future::join_all(calls).await {
                let (s, b, took) = reply.map_err(|e| e.to_string())??;
                (status, bytes) = (s, b);
                slowest = slowest.max(took);
            }
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        tracing::info!(path = %path, status, bytes, parallel, median_ms = median(samples.clone()), slowest_ms = slowest, "api timing");
        out.push(Timing { path, module, status, median_ms: median(samples), slowest_ms: slowest, bytes });
    }
    Ok(out)
}

pub fn timing_text(rows: &[Timing]) -> String {
    let width = rows.iter().map(|r| r.path.len()).max().unwrap_or(0);
    let mut lines = vec![format!("{:<width$}  {:>6}  {:>10}  {:>10}  {:>10}  module", "path", "status", "median ms", "slowest ms", "bytes")];
    lines.extend(rows.iter().map(|r| format!("{:<width$}  {:>6}  {:>10.1}  {:>10.1}  {:>10}  {}", r.path, r.status, r.median_ms, r.slowest_ms, r.bytes, r.module)));
    lines.join("\n")
}

pub fn timing_json(rows: &[Timing]) -> serde_json::Value {
    rows.iter().map(|r| json!({"path": r.path, "module": r.module, "status": r.status, "median_ms": r.median_ms, "slowest_ms": r.slowest_ms, "bytes": r.bytes})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_store_is_refused_and_a_copy_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("home");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("agentbench.db"), b"x").unwrap();
        let copy = dir.path().join("copy.db");
        std::fs::write(&copy, b"x").unwrap();
        let err = refuse_live_store(&live.join("agentbench.db"), &live).unwrap_err();
        assert!(err.contains("live store"), "{err}");
        assert!(refuse_live_store(&copy, &live).is_ok());
    }

    #[test]
    fn the_median_is_the_middle_sample() {
        assert_eq!(median(vec![9.0, 1.0, 5.0, 3.0, 7.0]), 5.0);
    }

    #[test]
    fn every_route_names_the_module_that_serves_it() {
        let rows = route_modules();
        assert!(rows.len() >= 100, "{}", rows.len());
        assert!(rows.contains(&("GET".into(), "/api/overview".into(), "overview")));
        assert!(rows.contains(&("GET".into(), "/health".into(), "mod")));
        assert!(rows.iter().all(|(_, _, module)| !module.is_empty()));
    }
}
