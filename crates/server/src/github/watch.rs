use super::sync::{call, check_runs};
use crate::store::Store;
use agentbench_core::{Id, IssuePatch, IssueState, NewComment, NewIssue, PrCheck, Project};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

pub const FIX_LABEL: &str = "ci-red";
const PRIORITY: i64 = 90;
const GITHUB_QUEUE_LIMIT_MS: i64 = 24 * 3_600_000;

static STATE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Push {
    sha: String,
    issue: Option<Id>,
    at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Red {
    sha: String,
    jobs: Vec<String>,
    issue: Id,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Watch {
    repo: String,
    branch: String,
    pending: Vec<Push>,
    red: Option<Red>,
    polled: i64,
    unsaid: Vec<String>,
}

fn lock() -> MutexGuard<'static, ()> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(project: Id) -> String {
    format!("ci_watch/{project}")
}

fn load(store: &Store, project: Id) -> Watch {
    store.setting(&key(project)).ok().flatten().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

fn save(store: &Store, project: Id, watch: &Watch) {
    let saved = serde_json::to_string(watch).map_err(|e| e.to_string());
    if let Err(e) = saved.and_then(|v| store.set_setting(&key(project), &v).map_err(|e| e.0)) {
        tracing::error!("ci watch of project {project} could not be saved: {e}");
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(9)]
}

pub fn pushed(store: &Store, project: &Project, main: &Path, remote: &str, branch: &str, issue: Option<Id>, now: i64) {
    let url = crate::git::url_of(main, remote);
    let Some(repo) = agentbench_core::repo_from_remote(url.as_deref(), None).or_else(|| project.github_repo()) else { return };
    let Some(sha) = crate::git::remote_branch_tip(main, remote, branch) else { return };
    let workflows = crate::git::log_one(main, &["ls-tree", "--name-only", &sha, ".github/workflows/"]);
    if workflows.is_none_or(|w| w.is_empty()) {
        return;
    }
    watch(store, project.id, &repo, branch, &sha, issue, now);
}

pub fn watch(store: &Store, project: Id, repo: &str, branch: &str, sha: &str, issue: Option<Id>, now: i64) {
    let _held = lock();
    let mut w = load(store, project);
    w.repo = repo.to_string();
    w.branch = branch.to_string();
    w.pending.retain(|p| p.sha != sha);
    w.pending.push(Push { sha: sha.to_string(), issue, at: now });
    w.polled = w.polled.max(now);
    save(store, project, &w);
    tracing::info!("ci watch: {repo} {branch} at {}", short(sha));
}

pub fn held(store: &Store, project: Id, issue: Option<Id>) -> Option<String> {
    let w = load(store, project);
    let red = w.red?;
    let fix = issue.and_then(|i| store.issue(i).ok()).is_some_and(|i| i.labels.iter().any(|l| l == FIX_LABEL));
    if fix || store.issue(red.issue).is_err() {
        return None;
    }
    Some(format!(
        "held: CI on {} is red at {} ({}); only a fix ships until it is green (#{}, or an issue labelled {FIX_LABEL})",
        w.branch,
        short(&red.sha),
        red.jobs.join(", "),
        red.issue
    ))
}

enum Outcome {
    Running,
    Green,
    Unclear,
    Red(Vec<PrCheck>),
}

fn outcome(gh: &str, repo: &str, rev: &str) -> Outcome {
    let r = call(gh, &["api", &format!("repos/{repo}/commits/{rev}/check-runs?per_page=100")]);
    let Some(v) = r.ok.then(|| serde_json::from_str::<serde_json::Value>(&r.stdout).ok()).flatten() else {
        tracing::warn!("ci watch: no check runs of {repo} {rev}: {}", r.stderr.trim());
        return Outcome::Running;
    };
    let checks = check_runs(&v);
    if checks.is_empty() || !checks.iter().all(PrCheck::done) {
        return Outcome::Running;
    }
    let cancelled = |c: &PrCheck| c.conclusion.as_deref() == Some("cancelled");
    let red: Vec<PrCheck> = checks.iter().filter(|c| c.failed() && !cancelled(c)).cloned().collect();
    if !red.is_empty() {
        Outcome::Red(red)
    } else if checks.iter().any(cancelled) {
        Outcome::Unclear
    } else {
        Outcome::Green
    }
}

pub fn poll(store: &Store, gh: &str, now: i64, tell: &dyn Fn(&str) -> bool) {
    for p in store.projects().unwrap_or_default() {
        let seen = load(store, p.id);
        if !seen.unsaid.is_empty() {
            let said: Vec<String> = seen.unsaid.iter().filter(|text| tell(text)).cloned().collect();
            let _held = lock();
            let mut w = load(store, p.id);
            w.unsaid.retain(|t| !said.contains(t));
            save(store, p.id, &w);
        }
        if (seen.pending.is_empty() && seen.red.is_none()) || now - seen.polled < super::poll_secs(store) * 1000 {
            continue;
        }
        let found = seen.pending.iter().rev().find_map(|push| match outcome(gh, &seen.repo, &push.sha) {
            Outcome::Running => None,
            done => Some((push.clone(), done)),
        });
        let recovered = seen.red.is_some()
            && !matches!(found, Some((_, Outcome::Red(_))))
            && matches!(outcome(gh, &seen.repo, &seen.branch), Outcome::Green);
        let filed = match &found {
            Some((push, Outcome::Red(checks))) => file(store, gh, &p, &seen, push, checks),
            _ => None,
        };
        let _held = lock();
        let mut w = load(store, p.id);
        w.polled = now;
        w.pending.retain(|push| now - push.at < GITHUB_QUEUE_LIMIT_MS);
        let mut green = recovered;
        if let Some((push, done)) = found {
            match done {
                Outcome::Red(_) => {
                    let Some((red, news)) = filed else {
                        save(store, p.id, &w);
                        continue;
                    };
                    let _ = store.log_autopilot(Some(p.id), Some(red.issue), &news);
                    w.unsaid.push(news);
                    w.red = Some(red);
                }
                Outcome::Green => green = true,
                Outcome::Unclear | Outcome::Running => {}
            }
            if let Some(at) = w.pending.iter().position(|x| x.sha == push.sha) {
                w.pending.drain(..=at);
            }
        }
        if green && w.red.take().is_some() {
            let _ = store.log_autopilot(Some(p.id), None, &format!("CI on {} is green again, ships are no longer held", w.branch));
        }
        save(store, p.id, &w);
    }
}

fn file(store: &Store, gh: &str, project: &Project, w: &Watch, push: &Push, checks: &[PrCheck]) -> Option<(Red, String)> {
    let mut jobs: Vec<String> = checks.iter().map(|c| c.name.clone()).collect();
    jobs.sort();
    jobs.dedup();
    let list = jobs.join(", ");
    let log = super::ci::failed_log(gh, &w.repo, checks);
    let found = format!("CI is red on {} at {} after a ship. Failed jobs: {list}.\n\n```\n{log}\n```", w.branch, push.sha);
    let filed_key = format!("ci_issue/{}/{list}", project.id);
    let known = store.setting(&filed_key).ok().flatten().and_then(|v| v.parse::<Id>().ok()).and_then(|i| store.issue(i).ok());
    let issue = match known {
        Some(i) => {
            if !matches!(i.state, IssueState::Todo | IssueState::Doing) {
                store.update_issue(i.id, &IssuePatch { state: Some(IssueState::Todo), ..Default::default() }).ok()?;
            }
            let comment = NewComment { author: Some("autopilot".into()), body: found };
            store.add_comment(i.id, &comment).ok()?;
            i.id
        }
        None => {
            let goal = push.issue.and_then(|i| store.issue(i).ok()).and_then(|i| i.goal);
            let new = NewIssue {
                project_id: project.id,
                title: format!("CI red on {}: {list}", w.branch),
                body: format!("{found}\n\nFix it on a branch; an issue labelled {FIX_LABEL} is the only kind that ships while CI is red."),
                state: Some(IssueState::Todo),
                priority: Some(PRIORITY),
                labels: vec!["bug".into(), FIX_LABEL.into()],
                goal,
                ..Default::default()
            };
            let id = store.add_issue(&new).inspect_err(|e| tracing::error!("ci watch: no issue could be filed: {}", e.0)).ok()?.id;
            store.set_setting(&filed_key, &id.to_string()).ok()?;
            id
        }
    };
    let news = format!(
        "CI is red on {} of {} at {} (failed: {list}). Filed as #{issue}; other ships of this project are held until it is green.",
        w.branch,
        project.name,
        short(&push.sha)
    );
    Some((Red { sha: push.sha.clone(), jobs, issue }, news))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::github::testing::Rig;
    use agentbench_core::PostMode;
    use std::cell::RefCell;

    const HOUR: i64 = 3_600_000;

    fn runs(jobs: &[(&str, &str)]) -> String {
        let runs: Vec<String> = jobs
            .iter()
            .map(|(name, c)| {
                let status = if c.is_empty() { "in_progress" } else { "completed" };
                format!(r#"{{"name":"{name}","status":"{status}","conclusion":"{c}","details_url":"https://github.com/o/r/actions/runs/7/job/1"}}"#)
            })
            .collect();
        format!(r#"{{"check_runs":[{}]}}"#, runs.join(","))
    }

    fn poll_at(rig: &Rig, now: i64, told: &RefCell<Vec<String>>) {
        poll(&rig.store, &rig.gh, now, &|t| {
            told.borrow_mut().push(t.to_string());
            true
        });
    }

    fn ci_issues(rig: &Rig) -> Vec<agentbench_core::Issue> {
        rig.store.issues().unwrap().into_iter().filter(|i| i.labels.iter().any(|l| l == FIX_LABEL)).collect()
    }

    #[test]
    fn a_red_run_after_a_ship_is_filed_once_reopened_and_holds_other_ships_until_green() {
        let rig = Rig::new(PostMode::Draft, "name: CI\n");
        let told = RefCell::new(Vec::new());
        watch(&rig.store, rig.project, "o/r", "main", "aaaaaaaaaaaa", None, 0);
        rig.put("checks.json", &runs(&[("lint", "failure"), ("test", "")]));
        poll_at(&rig, HOUR, &told);
        assert!(ci_issues(&rig).is_empty(), "waits for every job");
        rig.put("checks.json", &runs(&[("lint", "failure"), ("test", "success")]));
        poll_at(&rig, 2 * HOUR, &told);
        poll_at(&rig, 3 * HOUR, &told);
        let filed = ci_issues(&rig);
        assert_eq!(filed.len(), 1);
        assert_eq!((filed[0].state, filed[0].priority), (IssueState::Todo, PRIORITY));
        assert!(filed[0].body.contains("lint") && filed[0].body.contains("E0308"), "{}", filed[0].body);
        assert_eq!(told.borrow().len(), 1);
        let why = held(&rig.store, rig.project, None).unwrap();
        assert!(why.contains("lint"), "{why}");
        assert_eq!(held(&rig.store, rig.project, Some(filed[0].id)), None, "the fix ships");

        rig.store.update_issue(filed[0].id, &IssuePatch { state: Some(IssueState::Done), ..Default::default() }).unwrap();
        watch(&rig.store, rig.project, "o/r", "main", "bbbbbbbbbbbb", Some(filed[0].id), 4 * HOUR);
        poll_at(&rig, 5 * HOUR, &told);
        let again = ci_issues(&rig);
        assert_eq!(again.len(), 1, "reopened, not duplicated");
        assert_eq!(again[0].state, IssueState::Todo);
        assert!(rig.store.comments(again[0].id).unwrap().iter().any(|c| c.body.contains("bbbbbbbbbbbb")));

        rig.put("checks.json", &runs(&[("lint", "success"), ("test", "success")]));
        poll_at(&rig, 6 * HOUR, &told);
        assert_eq!(held(&rig.store, rig.project, None), None);
        assert!(rig.store.autopilot_log(50).unwrap().iter().any(|a| a.text.contains("green again")));
    }

    #[test]
    fn only_a_push_of_a_branch_with_workflows_is_watched() {
        let rig = Rig::new(PostMode::Draft, "name: CI\n");
        let bare = rig.path("bare.git");
        for args in [
            vec!["init", "-q", "--bare", bare.to_str().unwrap()],
            vec!["remote", "add", "mine", bare.to_str().unwrap()],
            vec!["push", "-q", "mine", "main", "pr-head"],
        ] {
            assert!(std::process::Command::new("git").arg("-C").arg(&rig.repo).args(args).status().unwrap().success());
        }
        let project = rig.store.project(rig.project).unwrap();
        pushed(&rig.store, &project, &rig.repo, "mine", "main", None, 0);
        assert!(load(&rig.store, rig.project).pending.is_empty(), "no workflow on main");
        pushed(&rig.store, &project, &rig.repo, "mine", "pr-head", None, 0);
        let w = load(&rig.store, rig.project);
        assert_eq!((w.repo.as_str(), w.pending[0].sha.as_str()), ("o/r", rig.head.as_str()));
    }

    #[test]
    fn a_cancelled_run_is_not_a_failure() {
        let rig = Rig::new(PostMode::Draft, "name: CI\n");
        let told = RefCell::new(Vec::new());
        watch(&rig.store, rig.project, "o/r", "main", "aaaaaaaaaaaa", None, 0);
        rig.put("checks.json", &runs(&[("test", "cancelled")]));
        poll_at(&rig, HOUR, &told);
        assert!(ci_issues(&rig).is_empty());
        assert_eq!(held(&rig.store, rig.project, None), None);
    }
}
