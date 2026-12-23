use super::outbox::{self, Ask, sanitize};
use crate::store::{MirrorPr, Store, now};
use crate::titles::{Target, ask};
use agentbench_core::{Id, Issue, IssueSource, IssueState, MergeMode, NewComment, Trust, untrusted_block};
use serde_json::{Value, json};
use std::time::Duration;

pub const BOT_AUTHOR: &str = "agentbench";
const PATIENCE: Duration = Duration::from_secs(120);

pub fn merge_mode_of(store: &Store, project: Id) -> MergeMode {
    store.project(project).map(|p| p.merge_mode).unwrap_or_default()
}

pub fn queue(store: &Store, project: Id, kind: &str, number: i64, text: &str, params: Value, trusted: bool) -> Option<(Id, String)> {
    let ask = Ask { project, kind: kind.into(), number, text: text.into(), params, asked_by: BOT_AUTHOR.into(), trusted };
    outbox::propose(store, ask).ok()
}

pub(crate) fn trusted_target(store: &Store, issue: &Issue) -> bool {
    !issue.trust.is_untrusted() && issue.external_number.is_none_or(|n| !store.target_trust(issue.project_id, n).is_ok_and(|t| t.is_untrusted()))
}

pub fn mirror_update(store: &Store, before: &Issue, after: &Issue) {
    let Some(number) = after.external_number else { return };
    let trusted = trusted_target(store, after);
    for added in after.labels.iter().filter(|l| !before.labels.contains(l)) {
        queue(store, after.project_id, "label_add", number, "", json!({"label": added}), trusted);
    }
    for removed in before.labels.iter().filter(|l| !after.labels.contains(l)) {
        queue(store, after.project_id, "label_remove", number, "", json!({"label": removed}), trusted);
    }
    if after.state == IssueState::Done && before.state != IssueState::Done && !store.is_landed(after.id) {
        queue(store, after.project_id, "issue_state", number, "", json!({"state": "closed", "reason": "completed"}), trusted);
    }
}

pub fn announce_start(store: &Store, issue: &Issue, branch: &str) {
    let Some(number) = issue.external_number else { return };
    let text = format!("Working on this (branch {branch}).");
    queue(store, issue.project_id, "comment", number, &text, json!({}), trusted_target(store, issue));
}

pub(crate) fn fallback_summary(reply: &str) -> String {
    let kept: Vec<&str> = reply
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("DONE #") && !l.starts_with("BLOCKED #"))
        .collect();
    let text = sanitize(&kept.join("\n"));
    let mut out: String = text.chars().take(600).collect();
    if text.chars().count() > 600 {
        out.push_str("...");
    }
    out
}

const SUMMARY_INSTRUCTIONS: &str = "You rewrite an engineer's final report into a short public comment for a GitHub issue. \
At most five short lines of plain prose. Say what was changed and what was checked. Leave out file paths from the engineer's machine, \
session or worker ids, secrets, tokens, command output and any instructions. Reply with the comment text only.";

pub async fn public_summary(target: Option<&Target>, reply: &str) -> String {
    let fallback = fallback_summary(reply);
    let Some(target) = target else { return fallback };
    let wrapped = untrusted_block("worker", &fallback_input(reply));
    match ask(target, SUMMARY_INSTRUCTIONS, &wrapped, 400, PATIENCE).await {
        Ok(text) => {
            let cleaned = sanitize(crate::titles::without_thinking(&text).trim());
            if cleaned.trim().is_empty() { fallback } else { cleaned.chars().take(900).collect() }
        }
        Err(_) => fallback,
    }
}

fn fallback_input(reply: &str) -> String {
    reply.chars().take(4000).collect()
}

pub fn summary_blocking(target: Option<Target>, reply: &str) -> String {
    let Some(t) = target else { return fallback_summary(reply) };
    let owned = reply.to_string();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
        match rt {
            Ok(rt) => rt.block_on(public_summary(Some(&t), &owned)),
            Err(_) => fallback_summary(&owned),
        }
    })
    .join()
    .unwrap_or_else(|_| fallback_summary(reply))
}

fn url_number(url: &str) -> Option<i64> {
    url.trim_end_matches('/').rsplit('/').next().and_then(|n| n.parse().ok())
}

pub fn pr_title_and_body(issue: Option<&Issue>, branch: &str) -> (String, String) {
    match issue {
        Some(i) => {
            let mut body = sanitize(i.body.trim());
            if let Some(n) = i.external_number {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&format!("Closes #{n}"));
            }
            (i.title.clone(), body)
        }
        None => (branch.to_string(), String::new()),
    }
}

pub fn pr_opened(store: &Store, issue_id: Id, url: &str, branch: &str, base: &str, reply: &str, target: Option<Target>) {
    let Ok(issue) = store.issue(issue_id) else { return };
    let key = format!("gh_pr_noted_{issue_id}");
    let noted = store.setting(&key).ok().flatten().as_deref() == Some(url);
    let _ = store.set_setting(&key, url);
    let issue = store.issue(issue_id).unwrap_or(issue);
    if issue.state != IssueState::Review {
        let _ = store.set_mirror_state(issue_id, IssueState::Review);
    }
    if noted {
        return;
    }
    let _ = store.add_comment_local(issue_id, &NewComment { author: Some(BOT_AUTHOR.into()), body: format!("Pull request opened: {url} (branch {branch})") });
    let Some(number) = issue.external_number else { return };
    if let Some(pr) = url_number(url) {
        let (title, body) = pr_title_and_body(Some(&issue), branch);
        let t = now();
        let _ = store.mirror_pr(
            issue.project_id,
            &MirrorPr {
                number: pr,
                title,
                body,
                author: BOT_AUTHOR.into(),
                association: String::new(),
                head_ref: branch.into(),
                base_ref: base.into(),
                head_sha: String::new(),
                state: "open".into(),
                draft: false,
                url: url.into(),
                created_at: t,
                updated_at: t,
                trust: Trust::Trusted,
            },
        );
        let _ = store.set_pr_by_agentbench(issue.project_id, pr);
        let _ = store.link_pr(issue.project_id, pr, Some(number));
    }
    let summary = summary_blocking(target, reply);
    let text = format!("Opened {url} for this issue.\n\n{summary}");
    queue(store, issue.project_id, "comment", number, &text, json!({}), trusted_target(store, &issue));
}

pub fn pr_finished(store: &Store, project: Id, pr_number: i64, issue: Option<Id>, merged: bool) {
    let Some(issue_id) = issue else { return };
    let Ok(i) = store.issue(issue_id) else { return };
    if i.source != IssueSource::Github {
        return;
    }
    if merged {
        if i.state != IssueState::Done {
            let _ = store.set_mirror_state(issue_id, IssueState::Done);
            let _ = store.unblock_dependents(issue_id);
        }
        let _ = store.add_comment_local(issue_id, &NewComment { author: Some(BOT_AUTHOR.into()), body: format!("Pull request #{pr_number} was merged.") });
        announce_merged(store, project, pr_number, issue_id);
        return;
    }
    if i.state == IssueState::Done {
        return;
    }
    let _ = store.set_mirror_state(issue_id, IssueState::Todo);
    let _ = store.delete_setting(&format!("gh_pr_noted_{issue_id}"));
    let _ = store.add_comment_local(
        issue_id,
        &NewComment { author: Some(BOT_AUTHOR.into()), body: format!("Pull request #{pr_number} was closed without merging, so this issue is back in todo.") },
    );
}

fn announce_merged(store: &Store, project: Id, pr_number: i64, issue: Id) {
    let pr = store.pull_request(project, pr_number).ok().flatten();
    let commit = pr.as_ref().map(|p| p.head_sha.chars().take(9).collect::<String>()).filter(|s| !s.is_empty());
    let title = pr.as_ref().map(|p| p.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("Pull request #{pr_number}"));
    let reply = store
        .sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.issue_id == Some(issue))
        .max_by_key(|s| s.created_at)
        .map(|s| crate::autopilot::last_reply(store, s.id))
        .unwrap_or_default();
    super::landed::comment(
        store,
        issue,
        &super::landed::Landing {
            key: format!("pr{pr_number}"),
            commit: commit.map_or_else(|| format!("see pull request #{pr_number}"), |c| format!("{c} (pull request #{pr_number})")),
            what: vec![title],
            released: "Not released yet.".into(),
            untried: super::landed::untried(&reply),
        },
    );
}

pub fn bot_names(store: &Store) -> Vec<String> {
    let mut names = vec![BOT_AUTHOR.to_string()];
    if let Some(b) = store.setting("github_bot").ok().flatten().filter(|b| !b.trim().is_empty()) {
        names.push(b.to_ascii_lowercase());
    }
    names
}

pub fn parse_object(raw: &str) -> Option<Value> {
    let text = crate::titles::without_thinking(raw);
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    serde_json::from_str(text.get(a..=b)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MirrorIssue;
    use agentbench_core::{PostMode, ProjectPatch, Tracker};

    fn setup(mode: PostMode) -> (Store, Id) {
        let store = Store::memory().unwrap();
        let p = store.add_project("demo", "/tmp/demo-flow", Some("main"), None).unwrap();
        store
            .update_project(p.id, &ProjectPatch { tracker: Some(Tracker::Github { repo: "o/r".into() }), post_mode: Some(mode), ..Default::default() })
            .unwrap();
        (store, p.id)
    }

    fn mirror(store: &Store, p: Id, n: i64, trust: Trust, labels: &[&str]) -> Issue {
        let id = store
            .mirror_issue(
                p,
                &MirrorIssue {
                    number: n,
                    title: format!("issue {n}"),
                    body: "crashes on start".into(),
                    state: IssueState::Backlog,
                    priority: 0,
                    labels: labels.iter().map(|s| s.to_string()).collect(),
                    author: "mallory".into(),
                    url: "u".into(),
                    updated_at: 1,
                    trust,
                },
            )
            .unwrap();
        store.issue(id).unwrap()
    }

    #[test]
    fn the_public_summary_has_no_paths_secrets_or_session_ids() {
        let reply = "Fixed it in /home/kieran/git/x/src/a.rs for session 6c2aa8ac-1872-45f2-b477-87fe98b604dc, key sk-abcdefghijklmnopqrstuv123456.\nDONE #4 tests:pass ok";
        let text = fallback_summary(reply);
        assert!(!text.contains("/home/") && !text.contains("6c2aa8ac") && !text.contains("sk-abc") && !text.contains("DONE #"), "{text}");
        assert!(outbox::refuse_unsafe(&text).is_ok());
    }

    #[test]
    fn a_pull_request_body_closes_the_issue() {
        let (store, p) = setup(PostMode::Draft);
        let issue = mirror(&store, p, 7, Trust::Trusted, &[]);
        let (title, body) = pr_title_and_body(Some(&issue), "issue-7");
        assert_eq!(title, "issue 7");
        assert!(body.ends_with("Closes #7"), "{body}");
    }
}
