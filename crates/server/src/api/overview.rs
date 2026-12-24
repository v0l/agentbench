use super::*;
use serde::Serialize;
use std::sync::Arc;

pub(super) fn usage_report(api: &Api) -> Result<agentbench_core::UsageReport, StoreError> {
    let now = crate::quota::now();
    Ok(agentbench_core::UsageReport {
        spend: api.runner.store().spend(now)?,
        quotas: api.runner.quotas.all().into_iter().filter(|q| !q.expired(now)).collect(),
    })
}

pub(super) async fn usage(State(api): State<Api>) -> Reply<agentbench_core::UsageReport> {
    Ok(Json(usage_report(&api)?))
}

pub(super) fn pending_cards(store: &crate::store::Store) -> agentbench_core::CardState {
    let proposals = store
        .proposals(agentbench_core::ProposalState::Pending)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            matches!(
                p.kind,
                agentbench_core::ProposalKind::AddProject | agentbench_core::ProposalKind::GlobalNote
            )
        })
        .collect();
    let outside = crate::github::outside::rows(store, None).unwrap_or_default().into_iter().filter(|r| r.waiting).collect();
    agentbench_core::CardState { proposals, outside, ..Default::default() }
}

#[derive(Deserialize, Default)]
pub(super) struct OverviewQuery {
    #[serde(default)]
    issues: Option<String>,
    #[serde(default)]
    list: Option<String>,
    #[serde(default)]
    bodies: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OverviewKey {
    listing: bool,
    open_only: bool,
    bodies: bool,
    cursor: Id,
}

#[cfg(test)]
thread_local! {
    pub static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn overview_cached(key: &OverviewKey, held: Option<&CachedOverview>) -> bool {
    match held {
        Some(cached) => &cached.key == key,
        None => false,
    }
}

pub struct CachedOverview {
    key: OverviewKey,
    body: Arc<serde_json::Value>,
}

pub struct SharedBody(Arc<serde_json::Value>);

impl Serialize for SharedBody {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

type Building = Arc<tokio::sync::OnceCell<Arc<serde_json::Value>>>;

#[derive(Default)]
pub struct OverviewCache {
    cached: Option<CachedOverview>,
    building: std::collections::HashMap<OverviewKey, Building>,
    #[cfg(test)]
    pub(super) hold_full_build: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

pub(super) async fn overview(
    State(api): State<Api>,
    headers: header::HeaderMap,
    Query(q): Query<OverviewQuery>,
) -> Result<Response, Failure> {
    let store = api.runner.store();
    let live = api.runner.agents_disabled().is_none();
    let key = overview_key(&q, store.cursor()?);
    let etag = strong_etag(&[&"o", &agentbench_core::API_VERSION, &key.cursor, &(key.listing as u8), &(key.open_only as u8), &(key.bodies as u8), &(live as u8)]);
    if let Some(res) = not_modified(&headers, &etag) {
        return Ok(res);
    }
    let body = overview_body(api.clone(), q, key.cursor).await?;
    Ok(tagged(Json(body).into_response(), &etag))
}

fn overview_key(q: &OverviewQuery, cursor: Id) -> OverviewKey {
    let listing = q.list.as_deref() == Some("1") || q.list.as_deref() == Some("true");
    let open_only = q.issues.as_deref() == Some("open");
    OverviewKey { listing, open_only, bodies: q.bodies.as_deref() == Some("1"), cursor }
}

async fn overview_body(api: Api, q: OverviewQuery, cursor: Id) -> Result<SharedBody, Failure> {
    let store = api.runner.store();
    let live = api.runner.agents_disabled().is_none();
    let key = overview_key(&q, cursor);
    let slot = {
        let mut held = api.overview.lock().await;
        let hit = held.cached.as_ref().filter(|cached| overview_cached(&key, Some(cached))).filter(|_| live).map(|cached| cached.body.clone());
        if let Some(body) = hit {
            return Ok(SharedBody(body));
        }
        held.building.entry(key.clone()).or_default().clone()
    };
    let built = slot
        .get_or_try_init(|| async {
            let started = std::time::Instant::now();
            tracing::debug!(?key, "overview build start");
            #[cfg(test)]
            BUILDS.with(|b| b.set(b.get() + 1));
            #[cfg(test)]
            {
                let hold = api.overview.lock().await.hold_full_build.clone();
                if let Some((entered, release)) = hold.filter(|_| key.bodies) {
                    entered.notify_one();
                    release.notified().await;
                }
            }
            let body = build_overview(&api, store, &key)?;
            let value = Arc::new(serde_json::to_value(&body).map_err(|e| StoreError(e.to_string()))?);
            tracing::debug!(?key, ms = started.elapsed().as_millis() as u64, "overview build end");
            let mut held = api.overview.lock().await;
            held.building.remove(&key);
            if live {
                held.cached = Some(CachedOverview { key: key.clone(), body: value.clone() });
            }
            Ok::<_, StoreError>(value)
        })
        .await;
    if built.is_err() {
        api.overview.lock().await.building.remove(&key);
    }
    Ok(SharedBody(built?.clone()))
}

pub(super) fn build_overview(api: &Api, store: &crate::store::Store, key: &OverviewKey) -> Result<Overview, StoreError> {
    let hidden = store.supervisor_project()?.map(|p| p.id);
    let (issues, list_issues) = if key.listing {
        (Vec::new(), store.open_issue_list_rows()?)
    } else {
        let issues = if key.open_only { store.open_issue_summaries()? } else { store.issues()? };
        let rows: Vec<agentbench_core::IssueList> = issues.iter().map(agentbench_core::IssueList::from).collect();
        (issues, rows)
    };
    let mut issues = issues;
    if key.bodies {
        for i in issues.iter_mut() {
            i.body = store.issue(i.id).map(|full| full.body).unwrap_or_default();
        }
    }
    let issue_tally = if key.open_only || key.listing { store.issue_tally()? } else { Vec::new() };
    Ok(Overview {
        version: env!("CARGO_PKG_VERSION").to_string(),
        api_version: agentbench_core::API_VERSION,
        min_client_api: agentbench_core::MIN_CLIENT_API,
        agents: api.runner.agents().iter().map(|a| a.info()).collect(),
        projects: store.projects()?.into_iter().filter(|p| !p.supervisor).collect(),
        worktrees: store
            .worktrees(None)?
            .into_iter()
            .filter(|w| Some(w.project_id) != hidden)
            .collect(),
        issues,
        list_issues,
        sessions: api.runner.with_queued(store.sessions()?),
        supervisor: api.runner.supervisor_session().map(|s| s.id),
        autopilot: Some(crate::autopilot::state_for(&api.runner)),
        cards: Some(pending_cards(store)),
        visions: store.visions()?,
        usage: Some(usage_report(api)?),
        host: Some(crate::host::sample()).map(|mut h| {
            h.nodes = crate::placing::node_hosts(&api.runner);
            h
        }),
        cursor: key.cursor,
        agents_disabled: api.runner.agents_disabled(),
        leases: store.leases()?,
        issue_tally,
    })
}

#[derive(Deserialize)]
pub(super) struct Since {
    #[serde(default)]
    since: Id,
    #[serde(default)]
    wait: Option<u64>,
    #[serde(default)]
    kinds: Option<String>,
    #[serde(default)]
    epoch: Option<u64>,
}

pub(super) const ATTENTION_SETTLE: Duration = Duration::from_millis(400);

pub(super) const CHANGE_GROUP_LIMIT: usize = 1000;

pub(super) async fn attention_feed(api: &Api, q: &Since) -> Result<serde_json::Value, StoreError> {
    let store = api.runner.store();
    let wait = Duration::from_secs(q.wait.unwrap_or(0)).min(LONG_POLL);
    let deadline = tokio::time::Instant::now() + wait;
    let since = q.since.max(0) as u64;
    loop {
        let notified = api.runner.changed.notified();
        api.runner.attention.refresh(store.attention_rows()?);
        let feed = api.runner.attention.feed(since, q.epoch);
        if feed.wakes() || tokio::time::Instant::now() >= deadline {
            return Ok(feed.json());
        }
        if tokio::time::timeout_at(deadline, notified).await.is_ok() {
            tokio::time::sleep(ATTENTION_SETTLE.min(deadline - tokio::time::Instant::now())).await;
        }
    }
}

pub(super) async fn changes(State(api): State<Api>, Query(q): Query<Since>) -> Reply<serde_json::Value> {
    if q.kinds.as_deref().map(|k| k.split(',').any(|k| k.trim() == "attention")).unwrap_or(false) {
        return Ok(Json(attention_feed(&api, &q).await?));
    }

    let store = api.runner.store();
    let wait = Duration::from_secs(q.wait.unwrap_or(0)).min(LONG_POLL);
    if !wait.is_zero() && store.cursor()? <= q.since {
        let notified = api.runner.changed.notified();
        if store.cursor()? <= q.since {
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }
    let grouped = agentbench_core::server_has(agentbench_core::API_VERSION, agentbench_core::API_CHANGE_FEED_GROUPED);
    if grouped {
        let (cursor, entries) = store.changes_grouped(q.since, CHANGE_GROUP_LIMIT)?;
        return Ok(Json(json!({
            "cursor": cursor,
            "changes": [],
            "entries": entries
                .into_iter()
                .map(|e| json!({ "kind": e.kind, "ref": e.r#ref, "last_id": e.last_id, "rows": e.rows }))
                .collect::<Vec<_>>(),
        })));
    }
    let changes = store.changes_since(q.since)?;
    let cursor = changes.last().map(|c| c.0).unwrap_or(q.since);
    let changes: Vec<_> = changes
        .into_iter()
        .map(|(id, kind, ref_id)| json!({ "id": id, "kind": kind, "ref": ref_id }))
        .collect();
    Ok(Json(json!({ "cursor": cursor, "changes": changes })))
}

pub(super) async fn agents(State(api): State<Api>) -> Reply<Vec<agentbench_core::AgentInfo>> {
    Ok(Json(api.runner.agents().iter().map(|a| a.info()).collect()))
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/overview", get(overview))
        .route("/api/usage", get(usage))
        .route("/api/changes", get(changes))
        .route("/api/agents", get(agents))
}
