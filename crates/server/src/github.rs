use agentbench_core::{GithubStatus, Project, Tracker};
use std::process::{Command, Stdio};

pub mod caps;
pub mod ci;
pub mod connect;
pub mod flow;
pub mod landed;
pub mod map;
pub mod merge;
pub mod outbox;
pub mod outside;
pub mod ready;
pub mod review;
pub mod safety;
pub mod sandbox;
pub mod ship;
pub mod sync;
#[cfg(all(test, unix))]
pub mod testing;
pub mod trust;
pub mod watch;
pub mod webhook;

pub use sync::{Outcome, SyncState, load_state, sync_project};

pub const POLL_SETTING: &str = "github_poll_secs";
pub const MODEL_SETTING: &str = "github_model";
pub const DEFAULT_MODEL: &str = "code";

pub fn model_name(store: &crate::store::Store) -> String {
    store
        .setting(MODEL_SETTING)
        .ok()
        .flatten()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}

pub fn model_target(store: &crate::store::Store, main: &crate::agent::native::Model) -> Option<crate::titles::Target> {
    let m = main.choose(&model_name(store));
    (!m.url.trim().is_empty() && !m.model.trim().is_empty()).then_some(crate::titles::Target { url: m.url, model: m.model, key: m.key })
}

pub fn target(runner: &crate::runner::Runner) -> Option<crate::titles::Target> {
    model_target(runner.store(), &runner.titles()?.main())
}

pub fn poll_secs(store: &crate::store::Store) -> i64 {
    store
        .setting(POLL_SETTING)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|s| *s >= 5)
        .unwrap_or(sync::POLL_SECS)
}

pub fn sync_due(store: &crate::store::Store, gh: &str, now: i64) -> Vec<(agentbench_core::Id, Outcome)> {
    let base = poll_secs(store);
    let mut done = Vec::new();
    for p in store.projects().unwrap_or_default() {
        if !matches!(p.tracker, Tracker::Github { .. }) {
            continue;
        }
        let every = if webhook::healthy(store, p.id, now) { base.max(webhook::SLOW_POLL_SECS) } else { base } * 1000;
        let state = load_state(store, p.id);
        if state.last_attempt.is_some_and(|t| now - t < every) {
            continue;
        }
        let out = sync_project(store, gh, p.id, now, false);
        if out != Outcome::Skipped {
            done.push((p.id, out));
        }
    }
    done
}

pub fn spawn(runner: crate::runner::Runner) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let store = runner.store().clone();
            let worker = runner.clone();
            let result = tokio::task::spawn_blocking(move || crate::jobs::timed("github sync", move || {
                let gh = gh_program();
                let now = crate::store::now();
                connect::run(&store, &gh, now);
                outbox::drain(&store, &gh, now);
                let synced = sync_due(&store, &gh, now);
                let tell = |s: &agentbench_core::Session, text: &str| {
                    worker.tell(s, text, crate::runner::Origin::new("autopilot", Some(s.id))).map_err(|e| e.0)
                };
                ci::rework(&store, &gh, &tell);
                watch::poll(&store, &gh, now, &|text| {
                    worker.supervisor_session().is_some_and(|s| {
                        worker
                            .tell(&s, text, crate::runner::Origin::new("autopilot", None))
                            .inspect_err(|e| tracing::warn!("could not tell the supervisor about red CI: {}", e.0))
                            .is_ok()
                    })
                });
                merge::automerge(&store, &gh);
                synced
            }))
            .await;
            match result {
                Ok(done) if done.iter().any(|(_, o)| *o == Outcome::Synced) => {
                    let _ = runner.store().set_setting("github_poll_changed", &crate::store::now().to_string());
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("github sync task failed: {e}"),
            }
        }
    });
}

pub fn gh_program() -> String {
    std::env::var("AGENTBENCH_GH").unwrap_or_else(|_| "gh".into())
}

pub use agentbench_core::repo_from_remote;

pub fn project_repo(project: &Project) -> Option<String> {
    project.github_repo()
}

fn run(gh: &str, args: &[&str]) -> std::io::Result<(bool, String)> {
    let out = Command::new(gh).args(args).stdin(Stdio::null()).output()?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

pub fn status(store: &crate::store::Store, gh: &str, project: &Project, last_sync: Option<i64>) -> GithubStatus {
    let mut s = GithubStatus {
        tracker: project.tracker.clone(),
        post_mode: project.post_mode,
        repo: project_repo(project),
        last_sync,
        sync_error: load_state(store, project.id).error,
        poll_secs: Some(poll_secs(store)),
        webhook_url: webhook::url(store, project.id),
        webhook_secret_set: webhook::secret(store, project.id).is_some(),
        webhook_last: webhook::last_delivery(store, project.id),
        paused: outbox::is_paused(store),
        ..Default::default()
    };
    probe(&mut s, gh);
    s.connection = connect::describe(store, project, s.problem.as_deref(), poll_secs(store), crate::store::now());
    s
}

fn probe(s: &mut GithubStatus, gh: &str) {
    match run(gh, &["auth", "status"]) {
        Err(_) => {
            s.problem = Some("gh missing".into());
            return;
        }
        Ok((false, _)) => {
            s.installed = true;
            s.problem = Some("not authenticated".into());
            return;
        }
        Ok((true, _)) => {
            s.installed = true;
            s.authenticated = true;
        }
    }
    let Some(repo) = s.repo.clone() else {
        s.problem = Some("no GitHub repo for this project".into());
        return;
    };
    if let Ok((true, out)) = run(gh, &["api", &format!("repos/{repo}"), "--jq", ".permissions.push"]) {
        s.write_access = Some(out == "true");
    }
    if let Ok((true, out)) = run(gh, &["api", "rate_limit", "--jq", ".rate.remaining"]) {
        s.rate_limit_remaining = out.parse().ok();
    }
}

#[cfg(test)]
pub static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_work_runs_on_the_code_model_unless_the_setting_names_another() {
        let store = crate::store::Store::memory().unwrap();
        let mut main = crate::agent::native::Model { url: "http://m/v1".into(), model: "code-high".into(), key: "k".into(), ..Default::default() };
        main.high.model = "code-x-high".into();
        let asked = |store: &crate::store::Store| model_target(store, &main).map(|t| (t.url, t.model, t.key));
        let on = |model: &str| Some(("http://m/v1".to_string(), model.to_string(), "k".to_string()));
        for (setting, model) in [(None, "code"), (Some(""), "code"), (Some("high"), "code-x-high"), (Some("other"), "other")] {
            if let Some(v) = setting {
                store.set_setting(MODEL_SETTING, v).unwrap();
            }
            assert_eq!(asked(&store), on(model), "{setting:?}");
        }
    }

    #[test]
    fn no_github_handler_picks_a_model_of_its_own() {
        let sources = [
            ("api/github.rs", include_str!("api/github.rs")),
            ("autopilot.rs", include_str!("autopilot.rs")),
            ("tools.rs", include_str!("tools.rs")),
            ("github/review.rs", include_str!("github/review.rs")),
            ("github/webhook.rs", include_str!("github/webhook.rs")),
            ("github/flow.rs", include_str!("github/flow.rs")),
        ];
        for (file, text) in sources {
            for own in ["t.target()", "level(\"high\")"] {
                let found = text.lines().filter(|l| l.contains(own) && !l.contains("level_model")).count();
                assert_eq!(found, 0, "{file} uses {own}: GitHub work asks github::target");
            }
        }
    }

    #[test]
    fn repo_from_remote_reads_github_remotes() {
        let want = Some("o/r".to_string());
        for remote in [
            "https://github.com/o/r",
            "https://github.com/o/r.git",
            "https://github.com/o/r/",
            "https://user@github.com/o/r.git",
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
            "git@github.com:o/r",
        ] {
            assert_eq!(repo_from_remote(Some(remote), None), want, "{remote}");
        }
    }

    #[test]
    fn repo_from_remote_rejects_other_hosts_and_junk() {
        for remote in ["https://gitlab.com/o/r.git", "git@gitlab.com:o/r.git", "/srv/git/r.git", "https://github.com/o", ""] {
            assert_eq!(repo_from_remote(Some(remote), None), None, "{remote}");
        }
        assert_eq!(repo_from_remote(None, None), None);
    }

    #[test]
    fn an_override_wins_over_the_remote() {
        assert_eq!(
            repo_from_remote(Some("git@github.com:o/r.git"), Some("fork/r2")),
            Some("fork/r2".to_string())
        );
        assert_eq!(repo_from_remote(Some("https://gitlab.com/o/r"), Some("a/b")), Some("a/b".to_string()));
        assert_eq!(repo_from_remote(Some("git@github.com:o/r.git"), Some("  ")), Some("o/r".to_string()));
    }
}
