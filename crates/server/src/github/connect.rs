use super::{ship::since, webhook};
use crate::store::Store;
use agentbench_core::{MergeMode, Project, ProjectPatch, Tracker, repo_from_remote};

const HOOK_RETRY_MS: i64 = 24 * 3_600_000;

fn auto_key(project: i64) -> String {
    format!("gh_auto_{project}")
}

fn hook_key(project: i64) -> String {
    format!("gh_hook_{project}")
}

pub fn auto(store: &Store, project: i64) -> bool {
    store.setting(&auto_key(project)).ok().flatten().is_some()
}

fn hook_state(store: &Store, project: i64) -> Option<(i64, String, String)> {
    let v = store.setting(&hook_key(project)).ok().flatten()?;
    let mut parts = v.splitn(3, '|');
    let at = parts.next()?.parse().ok()?;
    Some((at, parts.next()?.to_string(), parts.next()?.to_string()))
}

fn hook(store: &Store, gh: &str, project: i64, now: i64) {
    if webhook::base(store).is_none() || webhook::healthy(store, project, now) {
        return;
    }
    let url = webhook::url(store, project).unwrap_or_default();
    if let Some((at, tried, refused)) = hook_state(store, project)
        && tried == url
        && (refused.is_empty() || now - at < HOOK_RETRY_MS)
    {
        return;
    }
    if webhook::secret(store, project).is_none() && webhook::rotate(store, project).is_err() {
        return;
    }
    let refused = webhook::create(store, gh, project).err().unwrap_or_default();
    let _ = store.set_setting(&hook_key(project), &format!("{now}|{url}|{refused}"));
}

fn attach(store: &Store, project: &Project) {
    let patch = ProjectPatch {
        tracker: Some(Tracker::Github { repo: String::new() }),
        merge_mode: Some(MergeMode::Direct),
        ..Default::default()
    };
    if store.update_project(project.id, &patch).is_ok() {
        let _ = store.set_setting(&auto_key(project.id), "1");
        let _ = store.log_autopilot(Some(project.id), None, &format!("connected {} to GitHub", project.name));
    }
}

const SIGNED_OUT: &str = "gh_signed_out_at";

fn may_write(store: &Store, gh: &str, project: &Project, now: i64) -> bool {
    let Some(repo) = repo_from_remote(project.remote.as_deref(), None) else { return false };
    let key = format!("gh_no_rights_{}", project.id);
    let last = store.setting(&key).ok().flatten().and_then(|v| v.parse::<i64>().ok());
    if last.is_some_and(|t| now - t < HOOK_RETRY_MS) {
        return false;
    }
    let push = matches!(super::run(gh, &["api", &format!("repos/{repo}"), "--jq", ".permissions.push"]), Ok((true, out)) if out == "true");
    if !push {
        let _ = store.set_setting(&key, &now.to_string());
    }
    push
}

fn may_attach(store: &Store, gh: &str, now: i64) -> bool {
    let last = store.setting(SIGNED_OUT).ok().flatten().and_then(|v| v.parse::<i64>().ok());
    if last.is_some_and(|t| now - t < super::poll_secs(store) * 1000) {
        return false;
    }
    let signed_in = matches!(super::run(gh, &["auth", "status"]), Ok((true, _)));
    if !signed_in {
        let _ = store.set_setting(SIGNED_OUT, &now.to_string());
    }
    signed_in
}

pub fn run(store: &Store, gh: &str, now: i64) {
    let mut checked = None;
    for p in store.projects().unwrap_or_default() {
        if since(store, p.id).is_none() || p.builtin() || repo_from_remote(p.remote.as_deref(), None).is_none() {
            continue;
        }
        if !p.tracker.is_github() {
            if auto(store, p.id) || !*checked.get_or_insert_with(|| may_attach(store, gh, now)) || !may_write(store, gh, &p, now) {
                continue;
            }
            attach(store, &p);
        }
        if store.project(p.id).is_ok_and(|p| p.tracker.is_github()) {
            super::outside::raise(store, p.id);
            hook(store, gh, p.id, now);
        }
    }
}

pub fn describe(store: &Store, project: &Project, problem: Option<&str>, poll_secs: i64, now: i64) -> Vec<String> {
    let Some(repo) = project.github_repo().filter(|_| project.tracker.is_github()) else {
        return Vec::new();
    };
    let how = if auto(store, project.id) { " (connected automatically)" } else { "" };
    let mut out = vec![format!("tracker: issues and pull requests of {repo}{how}")];
    if let Some(p) = problem {
        out.push(format!("not working: {p}"));
    }
    if webhook::healthy(store, project.id, now) {
        out.push("webhook: receiving deliveries".into());
    } else if webhook::base(store).is_none() {
        out.push("webhook: none, this server has no public address set".into());
    } else {
        out.push(match hook_state(store, project.id) {
            Some((_, tried, refused)) if refused.is_empty() && Some(&tried) == webhook::url(store, project.id).as_ref() => "webhook: set up, no delivery lately".into(),
            Some((_, _, refused)) if !refused.is_empty() => format!("webhook: none, polling instead ({refused})"),
            _ => "webhook: not set up yet".into(),
        });
    }
    let every = if webhook::healthy(store, project.id, now) { poll_secs.max(webhook::SLOW_POLL_SECS) } else { poll_secs };
    out.push(format!("polling: every {every} s"));
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use agentbench_core::Automation;

    fn stub(dir: &std::path::Path, hooks: &str) -> String {
        let gh = dir.join("gh");
        let script = format!("#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/calls\"\ncase \"$*\" in\n  *permissions.push*) echo true ;;\n  *--method*) {hooks} ;;\n  */hooks) echo '[]' ;;\nesac\n");
        crate::testing_stub::write_script(&gh, &script);
        gh.to_string_lossy().into_owned()
    }

    fn setup(remote: &str, level: Automation) -> (Store, Project, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("demo");
        crate::git::testing::repo(&repo);
        assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(["remote", "add", "origin", remote]).status().unwrap().success());
        let store = Store::memory().unwrap();
        let p = crate::projects::add(&store, &repo, None, false).unwrap();
        let p = store.update_project(p.id, &ProjectPatch { automation: Some(Some(level)), ..Default::default() }).unwrap();
        (store, p, dir)
    }

    fn lines(store: &Store, id: i64) -> String {
        describe(store, &store.project(id).unwrap(), None, 60, 1000).join("\n")
    }

    #[test]
    fn a_ship_level_project_on_github_connects_and_polls_until_there_is_a_public_address() {
        let (store, p, dir) = setup("git@github.com:o/r.git", Automation::Ship);
        let gh = stub(dir.path(), "echo '{\"id\":1}'");
        run(&store, &gh, 1000);
        let after = store.project(p.id).unwrap();
        assert!(after.tracker.is_github() && after.merge_mode == MergeMode::Direct);
        assert!(lines(&store, p.id).contains("no public address"));
        store.set_setting(webhook::BASE_SETTING, "https://bench.example").unwrap();
        run(&store, &gh, 2000);
        assert!(lines(&store, p.id).contains("set up, no delivery"), "{}", lines(&store, p.id));
        store.update_project(p.id, &ProjectPatch { tracker: Some(Tracker::Internal), ..Default::default() }).unwrap();
        run(&store, &gh, 3000);
        assert!(!store.project(p.id).unwrap().tracker.is_github(), "a choice by the user stands");
        assert!(lines(&store, p.id).is_empty());
    }

    #[test]
    fn without_gh_or_write_rights_nothing_changes_and_nothing_is_said() {
        for gh_script in [None, Some("#!/bin/sh\ncase \"$*\" in *permissions.push*) echo false ;; esac\n"), Some("#!/bin/sh\nexit 1\n")] {
            let (store, p, dir) = setup("https://github.com/o/r", Automation::Ship);
            let gh = dir.path().join("gh");
            if let Some(script) = gh_script {
                crate::testing_stub::write_script(&gh, script);
            }
            run(&store, &gh.to_string_lossy(), 1000);
            assert!(!store.project(p.id).unwrap().tracker.is_github(), "{gh_script:?}");
            assert!(lines(&store, p.id).is_empty(), "{gh_script:?}");
            assert!(store.outbox(Some(p.id)).unwrap().is_empty());
        }
    }

    #[test]
    fn a_refused_webhook_says_why_and_other_projects_are_left_alone() {
        let (store, p, dir) = setup("https://github.com/o/r", Automation::Ship);
        let gh = stub(dir.path(), "echo 'HTTP 404' >&2; exit 1");
        store.set_setting(webhook::BASE_SETTING, "https://bench.example").unwrap();
        run(&store, &gh, 1000);
        assert!(lines(&store, p.id).contains("polling instead (gh refused"), "{}", lines(&store, p.id));
        for (remote, level) in [("https://github.com/o/r", Automation::Autowork), ("https://gitlab.com/o/r", Automation::Ship)] {
            let (store, p, _dir) = setup(remote, level);
            run(&store, &gh, 1000);
            assert!(!store.project(p.id).unwrap().tracker.is_github(), "{remote} {level:?}");
        }
    }
}
