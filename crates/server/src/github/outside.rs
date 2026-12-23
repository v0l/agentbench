use super::{ship::{ships, since}, ready};
use crate::store::Store;
use agentbench_core::{Entry, GithubIssueRow, Id, Issue, IssueSource, IssueState, NewComment};

const ASKED: &str = "asked";
const WORK: &str = "work";
const IGNORED: &str = "ignored";
const OLD: &str = "old";
const LINE_CHARS: usize = 160;

fn key(issue: Id) -> String {
    format!("gh_outside_{issue}")
}

fn answer(store: &Store, issue: Id) -> Option<String> {
    store.setting(&key(issue)).ok().flatten().filter(|v| !v.is_empty())
}

fn open(state: IssueState) -> bool {
    matches!(state, IssueState::Backlog | IssueState::Todo)
}

fn asks_for(i: &Issue) -> String {
    let line = i
        .body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("<!--") && !l.starts_with("```"))
        .unwrap_or(i.title.trim());
    let mut out: String = line.chars().take(LINE_CHARS).collect();
    if line.chars().count() > LINE_CHARS {
        out.push_str("...");
    }
    out
}

fn waiting(store: &Store, i: &Issue) -> bool {
    i.source == IssueSource::Github
        && i.trust.is_untrusted()
        && open(i.state)
        && i.ready_by.is_none()
        && answer(store, i.id).as_deref() == Some(ASKED)
}

pub fn opened(store: &Store, project: Id, issue: Id, at: i64) {
    if since(store, project).is_some_and(|since| at > 0 && at < since) {
        let _ = store.set_setting(&key(issue), OLD);
    }
}

pub fn raise(store: &Store, project: Id) {
    let Some(since) = since(store, project) else { return };
    let chat = crate::ledger::supervisor_of(store);
    for i in store.mirrored_issues(project).unwrap_or_default() {
        if !i.trust.is_untrusted() || !open(i.state) || i.ready_by.is_some() || i.held.is_some() || answer(store, i.id).is_some() || i.created_at < since {
            continue;
        }
        let _ = store.set_setting(&key(i.id), ASKED);
        let text = format!(
            "An outside author (@{}) opened a GitHub issue: {} {}\nIt asks: {}\nAnswer with Work on it or Ignore.",
            i.external_author.as_deref().unwrap_or("unknown"),
            i.title.trim(),
            i.external_url.as_deref().unwrap_or_default(),
            asks_for(&i),
        );
        if let Some(chat) = chat {
            let _ = store.add_message(chat, &Entry::Notice { text });
        }
        let _ = store.log_autopilot(Some(project), Some(i.id), &format!("asked you about #{} from an outside author", i.id));
        crate::tools::desktop_notice("GitHub issue from an outside author", "choose Work on it or Ignore");
    }
}

pub fn decide(store: &Store, issue: Id, work: bool) -> Result<(), String> {
    let i = store.issue(issue).map_err(|e| e.0)?;
    if i.source != IssueSource::Github {
        return Err(format!("#{issue} is not a GitHub issue"));
    }
    if i.state == IssueState::Done {
        return Err(format!("#{issue} is already done"));
    }
    let said = if work {
        store.set_held(issue, None).map_err(|e| e.0)?;
        store.update_issue(issue, &agentbench_core::IssuePatch { off_vision: Some(false), ..Default::default() }).map_err(|e| e.0)?;
        ready::approve(store, issue, "user").map_err(|e| e.0)?;
        "work on it"
    } else {
        store.update_issue(issue, &agentbench_core::IssuePatch { off_vision: Some(true), ..Default::default() }).map_err(|e| e.0)?;
        store.set_ready(issue, None, None, None, crate::store::now()).map_err(|e| e.0)?;
        store.set_mirror_state(issue, IssueState::Backlog).map_err(|e| e.0)?;
        "ignore it"
    };
    store.set_setting(&key(issue), if work { WORK } else { IGNORED }).map_err(|e| e.0)?;
    store
        .add_comment_local(issue, &NewComment { author: Some("agentbench".into()), body: format!("The user chose: {said}.") })
        .map_err(|e| e.0)?;
    Ok(())
}

fn here(store: &Store, i: &Issue) -> String {
    if waiting(store, i) {
        return "waiting for you: work on it or ignore".into();
    }
    if answer(store, i.id).as_deref() == Some(IGNORED) {
        return "ignored by you".into();
    }
    if let Some(why) = &i.held {
        return format!("held: {why}");
    }
    match i.state {
        IssueState::Done => "done".into(),
        IssueState::Review => "in review".into(),
        IssueState::Doing => "being worked on".into(),
        IssueState::Todo => "queued to start".into(),
        IssueState::Unknown => "in a state this build does not know".into(),
        IssueState::Backlog if i.off_vision => "off vision".into(),
        IssueState::Backlog if i.goal.is_some() => "judged, in backlog".into(),
        IssueState::Backlog if !ships(store, i.project_id) => "in backlog, the project is below ship level".into(),
        IssueState::Backlog if i.trust.is_untrusted() => "in backlog".into(),
        IssueState::Backlog => "waiting to be judged against the vision".into(),
    }
}

pub fn rows(store: &Store, project: Option<Id>) -> crate::store::Result<Vec<GithubIssueRow>> {
    let mut out = Vec::new();
    for p in store.projects()?.into_iter().filter(|p| project.is_none_or(|id| id == p.id)) {
        for i in store.mirrored_issues(p.id)? {
            out.push(GithubIssueRow {
                issue: i.id,
                project: p.id,
                project_name: p.name.clone(),
                number: i.external_number.unwrap_or_default(),
                title: i.title.clone(),
                url: i.external_url.clone().unwrap_or_default(),
                author: i.external_author.clone().unwrap_or_default(),
                outside: i.trust.is_untrusted(),
                state: i.state,
                here: here(store, &i),
                asks: asks_for(&i),
                waiting: waiting(store, &i),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MirrorIssue;
    use agentbench_core::{Automation, ProjectPatch, Tracker, Trust};

    fn setup() -> (Store, Id) {
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/tmp/gh-outside");
        let patch = ProjectPatch { tracker: Some(Tracker::Github { repo: "o/r".into() }), automation: Some(Some(Automation::Ship)), ..Default::default() };
        store.update_project(p.id, &patch).unwrap();
        since(&store, p.id);
        (store, p.id)
    }

    fn mirror(store: &Store, p: Id, n: i64, trust: Trust, updated: i64) -> Id {
        store
            .mirror_issue(
                p,
                &MirrorIssue {
                    number: n,
                    title: "Crash on start".into(),
                    body: "## Steps\nIt crashes when the config is empty.".into(),
                    state: IssueState::Backlog,
                    priority: 0,
                    labels: Vec::new(),
                    url: format!("https://github.com/o/r/issues/{n}"),
                    author: "stranger".into(),
                    updated_at: updated,
                    trust,
                },
            )
            .unwrap()
    }

    #[test]
    fn an_outside_issue_is_asked_about_once_and_work_on_it_queues_it_untrusted() {
        let (store, p) = setup();
        let a = mirror(&store, p, 1, Trust::Untrusted, 1);
        let b = mirror(&store, p, 2, Trust::Trusted, 1);
        raise(&store, p);
        raise(&store, p);
        let asked: Vec<_> = rows(&store, None).unwrap().into_iter().filter(|r| r.waiting).collect();
        assert_eq!(asked.iter().map(|r| r.issue).collect::<Vec<_>>(), vec![a], "{b} is trusted");
        assert_eq!(asked[0].asks, "It crashes when the config is empty.");
        decide(&store, a, true).unwrap();
        let after = store.issue(a).unwrap();
        assert_eq!((after.state, after.trust), (IssueState::Todo, Trust::Untrusted));
        mirror(&store, p, 1, Trust::Untrusted, 2);
        assert_eq!(store.issue(a).unwrap().state, IssueState::Todo, "a later sync keeps the approval");
        assert!(rows(&store, None).unwrap().iter().all(|r| !r.waiting));
    }

    #[test]
    fn a_landed_issue_stays_done_until_github_closes_and_reopens_it() {
        let (store, p) = setup();
        let a = mirror(&store, p, 1, Trust::Trusted, 1);
        store.mark_landed(a).unwrap();
        store.set_mirror_state(a, IssueState::Done).unwrap();
        mirror(&store, p, 1, Trust::Trusted, 2);
        assert_eq!(store.issue(a).unwrap().state, IssueState::Done, "our own comment must not reopen it");
        for (state, updated) in [(IssueState::Done, 3), (IssueState::Backlog, 4)] {
            store.mirror_issue(p, &MirrorIssue { number: 1, title: "t".into(), body: String::new(), state, priority: 0, labels: Vec::new(), url: String::new(), author: "kieran".into(), updated_at: updated, trust: Trust::Trusted }).unwrap();
        }
        assert_eq!(store.issue(a).unwrap().state, IssueState::Backlog);
    }

    #[test]
    fn ignore_keeps_it_out_and_below_ship_nothing_is_asked() {
        let (store, p) = setup();
        mirror(&store, p, 1, Trust::Untrusted, 1);
        store.update_project(p, &ProjectPatch { automation: Some(Some(Automation::Autowork)), ..Default::default() }).unwrap();
        raise(&store, p);
        assert!(!rows(&store, Some(p)).unwrap()[0].waiting);
        std::thread::sleep(std::time::Duration::from_millis(5));
        store.update_project(p, &ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() }).unwrap();
        raise(&store, p);
        assert!(!rows(&store, Some(p)).unwrap()[0].waiting, "an issue from before ship level is not asked about");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let a = mirror(&store, p, 2, Trust::Untrusted, 1);
        raise(&store, p);
        decide(&store, a, false).unwrap();
        raise(&store, p);
        let row = rows(&store, Some(p)).unwrap().into_iter().find(|r| r.issue == a).unwrap();
        assert_eq!((row.waiting, row.here.as_str(), row.state), (false, "ignored by you", IssueState::Backlog));
    }
}
