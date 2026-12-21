use super::*;

pub(super) async fn get_autopilot(State(api): State<Api>) -> Reply<agentbench_core::AutopilotState> {
    Ok(Json(crate::autopilot::state_for(&api.runner)))
}

pub(super) async fn patch_autopilot(
    State(api): State<Api>,
    Json(patch): Json<agentbench_core::AutopilotPatch>,
) -> Reply<agentbench_core::AutopilotState> {
    crate::autopilot::apply(api.runner.store(), &patch)?;
    let state = crate::autopilot::state_for(&api.runner);
    changed(&api);
    Ok(Json(state))
}

pub(super) async fn accept_proposal(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<agentbench_core::Proposal> {
    let store = api.runner.store();
    let proposal = store.proposal(id)?;
    if proposal.state != agentbench_core::ProposalState::Pending {
        return Err(bad("that proposal was already decided"));
    }
    if crate::add_project::request_of(&proposal).is_some() {
        return Ok(Json(decide_add_project(&api, id, true).await?));
    }
    for change in &proposal.changes {
        match change {
            agentbench_core::Change::Update { issue_id, patch } => {
                let before = store.issue(*issue_id)?;
                let mut issue = store.update_issue(*issue_id, patch)?;
                if issue.state != before.state {
                    issue = moved(&api, issue).await?;
                }
                let _ = issue;
            }
            agentbench_core::Change::Comment { issue_id, body } => {
                store.add_comment(
                    *issue_id,
                    &NewComment { author: Some("triage".into()), body: body.clone() },
                )?;
            }
            agentbench_core::Change::Create { issue } => {
                store.add_issue(issue)?;
            }
            agentbench_core::Change::AddProject { .. } => {}
            agentbench_core::Change::GlobalNote { topic, note } => {
                store.set_global_note(topic, note)?;
                crate::compact::after_write(&api.runner, crate::memory::Scope::Global);
            }
        }
    }
    let decided = store.decide_proposal(id, agentbench_core::ProposalState::Accepted)?;
    changed(&api);
    Ok(Json(decided))
}

pub(super) async fn reject_proposal(
    State(api): State<Api>,
    Path(id): Path<Id>,
) -> Reply<agentbench_core::Proposal> {
    if crate::add_project::request_of(&api.runner.store().proposal(id)?).is_some() {
        return Ok(Json(decide_add_project(&api, id, false).await?));
    }
    let decided =
        api.runner.store().decide_proposal(id, agentbench_core::ProposalState::Rejected)?;
    changed(&api);
    Ok(Json(decided))
}

pub(super) async fn decide_add_project(
    api: &Api,
    id: Id,
    accept: bool,
) -> Result<agentbench_core::Proposal, Failure> {
    let store = api.runner.store();
    let request = crate::add_project::request_of(&store.proposal(id)?).cloned();
    let home = dirs::home_dir().unwrap_or_default();
    let outcome = {
        let (store, home) = (store.clone(), home.clone());
        tokio::task::spawn_blocking(move || crate::add_project::decide(&store, &home, id, accept))
            .await
            .map_err(|e| bad(e.to_string()))?
    }
    .map_err(bad)?;
    if let Some(session) = request.and_then(|r| r.requester).and_then(|s| store.session(s).ok()) {
        let note = crate::add_project::requester_message(&outcome);
        let _ = api.runner.tell(&session, &note, crate::runner::Origin::new("add_project", None));
    }
    changed(api);
    Ok(store.proposal(id)?)
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/autopilot", get(get_autopilot).patch(patch_autopilot))
        .route("/api/triage/{id}/accept", post(accept_proposal))
        .route("/api/triage/{id}/reject", post(reject_proposal))
}
