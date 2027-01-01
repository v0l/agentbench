use super::*;

pub(super) async fn get_spawns() -> Json<serde_json::Value> {
    let mut by_name: std::collections::BTreeMap<String, u64> = Default::default();
    for (call, n) in crate::git::spawn_counts() {
        let name = call.split(' ').next().unwrap_or_default().to_string();
        *by_name.entry(name).or_default() += n;
    }
    let by_call: Vec<serde_json::Value> =
        by_name.into_iter().map(|(k, n)| json!({ "call": k, "count": n })).collect();
    Json(json!({ "total": crate::git::spawn_total(), "by_call": by_call }))
}

pub(super) async fn get_connection(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let db = store.db_path().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    let available = crate::host::mem_available();
    let settings = crate::store::connection_settings(db, available);
    let pragmas: Vec<serde_json::Value> = crate::store::pragmas(&settings)
        .into_iter()
        .map(|(name, value, why)| json!({ "name": name, "value": value, "reason": why }))
        .collect();
    let plans = [
        (
            "overview",
            format!("SELECT {} FROM issues WHERE state != 'done' ORDER BY priority DESC, updated_at DESC", crate::store::ISSUE_LIST_PROBE),
        ),
        ("sessions", crate::store::SESSION_PROBE.to_string()),
        ("autopilot", "SELECT id, kind, ref_id, created_at FROM changes WHERE id > 0 ORDER BY id LIMIT 1000".to_string()),
        ("changes", "SELECT id, kind, ref_id FROM changes WHERE id > 0 ORDER BY id LIMIT 1000".to_string()),
    ];
    let mut plan_rows = Vec::new();
    for (name, sql) in plans {
        let plan = store.query_plan(&sql).unwrap_or_else(|e| format!("cannot plan: {e}"));
        plan_rows.push(json!({ "read": name, "sql": sql, "plan": plan }));
    }
    Ok(Json(json!({
        "database_bytes": db,
        "memory_available": available,
        "cache_kib": settings.cache_kib,
        "mmap_bytes": settings.mmap_bytes,
        "reason": settings.reason,
        "pragmas": pragmas,
        "plans": plan_rows,
    })))
}

pub(super) async fn get_disk(State(api): State<Api>) -> Reply<agentbench_core::disk::DiskReport> {
    let store = api.runner.store().clone();
    let sizer = crate::disk::shared_sizer();
    let report = tokio::task::spawn_blocking(move || crate::disk::report(&store, &crate::target_dirs::Ctx::system(&store), &sizer))
        .await
        .map_err(|e| StoreError(e.to_string()))?;
    Ok(Json(report))
}

pub(super) async fn post_disk_sweep(State(api): State<Api>, body: Option<Json<agentbench_core::disk::DiskSweepRequest>>) -> Reply<agentbench_core::disk::DiskSweep> {
    let req = body.map(|b| b.0).unwrap_or(agentbench_core::disk::DiskSweepRequest { dry_run: true, pressure: false });
    let store = api.runner.store().clone();
    let out = tokio::task::spawn_blocking(move || {
        let ctx = crate::target_dirs::Ctx::system(&store);
        let cfg = crate::disk::config(&store);
        let root = ctx.root.clone();
        let mode = if req.pressure { crate::disk::Mode::Pressure } else { crate::disk::Mode::Policy };
        let out = crate::disk::sweep(&store, &ctx, &cfg, &|| crate::target_dirs::free_space(&root), mode, req.dry_run, true);
        if !req.dry_run {
            for r in &out.removed {
                let _ = store.log_autopilot(None, None, &crate::disk::log_line(r));
            }
        }
        out
    })
    .await
    .map_err(|e| StoreError(e.to_string()))?;
    changed(&api);
    Ok(Json(out))
}

pub(super) async fn get_branches(State(api): State<Api>) -> Json<agentbench_core::branches::BranchReport> {
    Json(crate::branches::report(api.runner.store()))
}

pub(super) async fn drop_branch(State(api): State<Api>, Json(req): Json<agentbench_core::branches::DropBranch>) -> Reply<agentbench_core::branches::BranchRow> {
    let store = api.runner.store().clone();
    let row = tokio::task::spawn_blocking(move || {
        let project = if req.project_id != 0 { req.project_id } else { crate::branches::project_named(&store, &req.project)? };
        crate::branches::drop_branch(&store, project, &req.name, &req.reason, "the user")
    })
        .await
        .map_err(|e| bad(e.to_string()))?
        .map_err(bad)?;
    changed(&api);
    Ok(Json(row))
}

pub(super) async fn get_approvals(State(api): State<Api>) -> Json<Vec<agentbench_core::OpenApproval>> {
    Json(api.runner.open_approvals())
}

pub(super) async fn decide_approval(
    State(api): State<Api>,
    Path(id): Path<String>,
    Json(d): Json<agentbench_core::Decide>,
) -> Result<StatusCode, Failure> {
    let open = api
        .runner
        .open_approvals()
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "that approval is no longer open".into()))?;
    if let Ok(session) = open.session_id.parse::<SessionId>().map_err(|_| ()).and_then(|s| api.runner.store().session(s).map_err(|_| ())) {
        crate::autopilot::mark_human(api.runner.store(), &session);
    }
    api.runner.decide_approval(&id, d.choice, &d.reason).map_err(|e| Failure(StatusCode::CONFLICT, e.0))?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(serde::Deserialize)]
pub(super) struct DeviceBody {
    action: String,
    session: SessionId,
    #[serde(default)]
    reason: String,
}

pub(super) async fn get_devices(State(api): State<Api>) -> Reply<Vec<agentbench_core::DeviceLease>> {
    Ok(Json(api.runner.store().leases()?))
}

pub(super) async fn get_device(State(api): State<Api>, Path(name): Path<String>) -> Reply<serde_json::Value> {
    let held = api.runner.store().lease(&name)?;
    Ok(Json(match held {
        Some((lease, live)) => json!({ "device": name, "lease": lease, "stale": !live }),
        None => json!({ "device": name, "lease": null, "stale": false }),
    }))
}

pub(super) async fn post_device(State(api): State<Api>, Path(name): Path<String>, Json(body): Json<DeviceBody>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let me = store.session(body.session)?;
    let listed = store.project(me.project_id)?.devices.iter().any(|d| d.name == name);
    if !listed {
        return Err(bad(format!("no shared device named {name} in this project; list them with agentbench projects set-devices")));
    }
    let out = match body.action.as_str() {
        "acquire" | "steal" => {
            if body.reason.trim().is_empty() {
                return Err(bad("a reason is needed"));
            }
            match store.acquire_device(&name, me.id, body.reason.trim())? {
                crate::devices::Taken::Acquired(lease) => json!({ "message": format!("acquired by {}", me.id), "lease": lease }),
                crate::devices::Taken::Refused(lease) => return Err(Failure(StatusCode::CONFLICT, crate::devices::refused_text(&name, &lease))),
            }
        }
        "release" => match store.lease(&name)? {
            Some((lease, _)) if lease.session != Some(me.id) => {
                return Err(Failure(StatusCode::CONFLICT, format!("not yours: held by {}", crate::devices::holder_text(&lease))));
            }
            Some(_) => {
                store.release_device(&name, me.id)?;
                json!({ "message": "released" })
            }
            None => json!({ "message": "already free" }),
        },
        other => return Err(bad(format!("unknown device action {other}"))),
    };
    changed(&api);
    Ok(Json(out))
}

pub(super) async fn get_caps() -> Json<Vec<agent_core::cap::Usage>> {
    Json(agent_core::cap::usage())
}

pub fn watch_worktrees(api: Api, every: Duration) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let store = api.runner.store().clone();
            if let Ok(Ok(true)) =
                tokio::task::spawn_blocking(move || crate::jobs::timed("worktree sync", || projects::sync_all(&store))).await
            {
                changed(&api);
            }
        }
    });
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/disk", get(get_disk))
        .route("/api/branches", get(get_branches))
        .route("/api/branches/drop", post(drop_branch))
        .route("/api/debug/connection", get(get_connection))
        .route("/api/debug/spawns", get(get_spawns))
        .route("/api/disk/sweep", post(post_disk_sweep))
        .route("/api/devices", get(get_devices))
        .route("/api/devices/{name}", get(get_device).post(post_device))
        .route("/api/caps", get(get_caps))
        .route("/api/approvals", get(get_approvals))
        .route("/api/approvals/{id}", post(decide_approval))
}
