use std::time::{Duration, Instant};

mod common;
use common::*;

fn live() -> Option<(String, String, agentbench_core::Id, agentbench_core::Id)> {
    let url = std::env::var("AGENTBENCH_WALK_URL").ok()?;
    let token = std::env::var("AGENTBENCH_WALK_TOKEN").ok()?;
    let project = std::env::var("AGENTBENCH_WALK_PROJECT").ok()?.parse().ok()?;
    let issue = std::env::var("AGENTBENCH_WALK_ISSUE").ok()?.parse().ok()?;
    Some((url, token, project, issue))
}

#[test]
#[ignore = "walks a running server on a store copy: set AGENTBENCH_WALK_URL, _TOKEN, _PROJECT, _ISSUE"]
fn walk_the_board_on_a_real_store_copy() {
    let Some((url, token, project, issue)) = live() else { return };
    for (name, size) in [("desktop", [1280.0, 800.0]), ("phone", [390.0, 844.0]), ("phone-wide", [412.0, 900.0])] {
        let started = Instant::now();
        let mut h = harness_cfg(vec![("url".into(), url.clone()), ("token".into(), token.clone())], Cfg { size, ..Cfg::default() });
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        let loaded = started.elapsed();
        let o = h.state().overview().unwrap();
        let listed = h.state().issues_tagged();
        let open = listed.iter().filter(|i| i.project_id == project).count();
        let counts = o.issue_counts(project, None);
        eprintln!("{name}: first load {loaded:?}, {} issues listed, project {project} counts {counts:?}", listed.len());
        assert!(listed.iter().all(|i| i.state.is_open() && i.body.is_empty()));
        h.state_mut().open_project_view(project);
        h.state_mut().show_all_issues();
        let wanted = open + counts[4].min(agentbench_core::DONE_PAGE);
        until(&mut h, "the first done page", |h| {
            h.state().issues_tagged().iter().filter(|i| i.project_id == project).count() >= wanted
        });
        for _ in 0..10 {
            h.step();
        }
        shot(&mut h, &format!("walk-{name}-board-all"));
        h.state_mut().open_issue_pane(issue);
        until(&mut h, "the issue body", |h| {
            h.state().issues_tagged().iter().any(|i| i.id == issue && !i.body.is_empty())
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            h.step();
        }
        shot(&mut h, &format!("walk-{name}-issue"));
        eprintln!("{name}: board and issue body in {:?}", started.elapsed());
    }
}
