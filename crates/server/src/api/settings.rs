use super::*;

pub(super) fn level_masked(l: &crate::agent::native::Level) -> agentbench_core::LevelSettings {
    agentbench_core::LevelSettings {
        url: l.url.clone(),
        model: l.model.clone(),
        key: String::new(),
        has_key: !l.key.trim().is_empty(),
        effort: l.effort.clone(),
    }
}

pub(super) fn masked(m: &crate::agent::native::Model) -> agentbench_core::ModelSettings {
    agentbench_core::ModelSettings {
        url: m.url.clone(),
        model: m.model.clone(),
        key: String::new(),
        has_key: !m.key.trim().is_empty(),
        steps: m.steps,
        compact_at: m.compact_at,
        fold_idle_secs: m.fold_idle_secs,
        fold_at: m.fold_at,
        fold_keep: m.fold_keep,
        context_warn_share: m.context_warn_share,
        context_stop_share: m.context_stop_share,
        degenerate_completions: m.degenerate_completions,
        low: level_masked(&m.low),
        medium: level_masked(&m.medium),
        high: level_masked(&m.high),
        effort: m.effort.clone(),
        max_tokens: m.max_tokens,
        slow_secs: m.slow_secs,
        cycle_share_pct: m.cycle_share_pct,
    }
}

/// Apply what the window sent for one level. A blank key keeps the saved one
/// unless the window says none is kept, and a level with no server of its own
/// has no key to keep.
pub(super) fn level_merged(
    old: &crate::agent::native::Level,
    new: &agentbench_core::LevelSettings,
) -> crate::agent::native::Level {
    let url = new.url.trim().to_string();
    let key = if url.is_empty() {
        String::new()
    } else if !new.key.trim().is_empty() {
        new.key.trim().to_string()
    } else if new.has_key {
        old.key.clone()
    } else {
        String::new()
    };
    crate::agent::native::Level {
        url,
        model: new.model.trim().to_string(),
        key,
        effort: clean_effort(&new.effort),
    }
}

pub(super) fn clean_effort(effort: &str) -> String {
    let effort = effort.trim().to_lowercase();
    if agentbench_core::EFFORTS.contains(&effort.as_str()) { effort } else { String::new() }
}

pub(super) async fn get_model(State(api): State<Api>) -> Reply<agentbench_core::ModelSettings> {
    let shared = api.runner.native_model().ok_or_else(|| bad("this server has no native agent"))?;
    Ok(Json(masked(&shared.get())))
}

pub(super) async fn put_model(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::ModelSettings>,
) -> Reply<agentbench_core::ModelSettings> {
    let shared = api.runner.native_model().ok_or_else(|| bad("this server has no native agent"))?;
    let mut m = shared.get();
    m.url = new.url.trim().to_string();
    m.model = new.model.trim().to_string();
    if !new.key.trim().is_empty() {
        m.key = new.key.trim().to_string();
    } else if !new.has_key {
        m.key.clear();
    }
    if new.steps > 0 {
        m.steps = new.steps.min(100_000);
    }
    m.compact_at = new.compact_at.min(100);
    m.fold_idle_secs = new.fold_idle_secs.min(3600);
    m.fold_at = new.fold_at.min(100);
    m.fold_keep = new.fold_keep.clamp(10, 90);
    m.context_warn_share = new.context_warn_share.min(100);
    m.context_stop_share = new.context_stop_share.min(100);
    m.degenerate_completions = new.degenerate_completions.clamp(1, 100);
    m.effort = clean_effort(&new.effort);
    m.max_tokens = new.max_tokens.min(10_000_000);
    m.slow_secs = new.slow_secs.clamp(1, 86_400);
    m.cycle_share_pct = new.cycle_share_pct.clamp(1, 100);
    m.low = level_merged(&m.low, &new.low);
    m.medium = level_merged(&m.medium, &new.medium);
    m.high = level_merged(&m.high, &new.high);
    if m.url.is_empty() {
        return Err(bad("the server address is empty"));
    }
    let text = serde_json::to_string(&m).map_err(|e| bad(e.to_string()))?;
    api.runner.store().set_setting("model", &text)?;
    shared.set(m.clone());
    changed(&api);
    Ok(Json(masked(&m)))
}

pub(super) fn title_masked(t: &crate::titles::TitleModel) -> agentbench_core::TitleSettings {
    agentbench_core::TitleSettings {
        enabled: t.enabled,
        url: t.url.clone(),
        model: t.model.clone(),
        key: String::new(),
        has_key: !t.key.trim().is_empty(),
    }
}

pub(super) fn titles_of(api: &Api) -> Result<&crate::titles::Titles, Failure> {
    api.runner.titles().ok_or_else(|| bad("this server has no title model"))
}

/// Which projects agents may start sessions in without asking.
pub(super) async fn get_cross(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let any = store.setting("start_session_any_project")?.as_deref() == Some("1");
    let ids: Vec<Id> = store
        .setting("start_session_projects")?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(Json(json!({ "any": any, "projects": ids })))
}

/// Take back every "always allow" and ask again.
pub(super) async fn clear_cross(State(api): State<Api>) -> Result<StatusCode, Failure> {
    let store = api.runner.store();
    store.delete_setting("start_session_any_project")?;
    store.delete_setting("start_session_projects")?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn get_supervisor_model(State(api): State<Api>) -> Reply<serde_json::Value> {
    let model = api
        .runner
        .store()
        .setting(crate::providers::SUPERVISOR_SETTING)?
        .unwrap_or_default();
    Ok(Json(json!({ "model": model, "default": crate::providers::SUPERVISOR_DEFAULT })))
}

pub(super) async fn put_supervisor_model(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let model = body["model"].as_str().unwrap_or_default().trim();
    let store = api.runner.store();
    if model.is_empty() {
        store.delete_setting(crate::providers::SUPERVISOR_SETTING)?;
    } else {
        store.set_setting(crate::providers::SUPERVISOR_SETTING, model)?;
    }
    changed(&api);
    get_supervisor_model(State(api)).await
}

pub(super) async fn get_title(State(api): State<Api>) -> Reply<agentbench_core::TitleSettings> {
    Ok(Json(title_masked(&titles_of(&api)?.config())))
}

pub(super) async fn put_title(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::TitleSettings>,
) -> Reply<agentbench_core::TitleSettings> {
    let titles = titles_of(&api)?;
    let mut t = titles.config();
    t.enabled = new.enabled;
    t.url = new.url.trim().to_string();
    t.model = new.model.trim().to_string();
    if !new.key.trim().is_empty() {
        t.key = new.key.trim().to_string();
    } else if !new.has_key || t.url.is_empty() {
        t.key.clear();
    }
    let text = serde_json::to_string(&t).map_err(|e| bad(e.to_string()))?;
    api.runner.store().set_setting("title_model", &text)?;
    titles.set_config(t.clone());
    changed(&api);
    Ok(Json(title_masked(&t)))
}

pub(super) async fn list_title_models(
    State(api): State<Api>,
    Json(probe): Json<agentbench_core::TitleSettings>,
) -> Reply<Vec<String>> {
    let titles = titles_of(&api)?;
    let saved = titles.config();
    let key = if probe.key.trim().is_empty() && probe.has_key { saved.key } else { probe.key };
    // Ask whichever server the title model would use: its own, else the native agent's.
    let ask = crate::titles::TitleModel { enabled: true, url: probe.url, model: "-".into(), key };
    let target = ask.resolve(&titles.main()).ok_or_else(|| bad("no server to ask"))?;
    let url = target.url.trim().trim_end_matches('/').to_string();
    let list = crate::agent::native::models(&url, &target.key).await.map_err(bad)?;
    Ok(Json(list))
}

pub(super) async fn agent_models(State(api): State<Api>, Path(name): Path<String>) -> Reply<Vec<String>> {
    let agent = api.runner.agent(&name).ok_or_else(|| bad(format!("no agent {name}")))?;
    Ok(Json(agent.models().await.map_err(bad)?))
}

pub(super) async fn list_models(
    State(api): State<Api>,
    Json(probe): Json<agentbench_core::ModelSettings>,
) -> Reply<Vec<String>> {
    let saved = api.runner.model();
    let key = if probe.key.trim().is_empty() && probe.has_key { saved.key } else { probe.key };
    let url = probe.url.trim().trim_end_matches('/').to_string();
    let list = crate::agent::native::models(&url, &key).await.map_err(bad)?;
    Ok(Json(list))
}

pub(super) async fn compact_memory(
    State(api): State<Api>,
    Json(req): Json<agentbench_core::MemoryCompactRequest>,
) -> Reply<agentbench_core::MemoryCompaction> {
    let store = api.runner.store();
    let (project, global) = match req.scope.trim().to_lowercase().as_str() {
        "" | "project" => (Some(req.project.ok_or_else(|| bad("name the project"))?), false),
        "global" => (None, true),
        "all" => (None, true),
        other => return Err(bad(format!("{other} is not a scope: project, global or all"))),
    };
    let mut scopes = crate::compact::scopes(store, project, global);
    if req.scope.trim().eq_ignore_ascii_case("global") {
        scopes.retain(|(s, _)| *s == crate::memory::Scope::Global);
    }
    let target = crate::compact::target(&api.runner).map_err(bad)?;
    let done = crate::compact::run(store, &target, scopes, true).await;
    changed(&api);
    Ok(Json(done))
}

#[derive(serde::Deserialize)]
pub(super) struct RestoreMemory {
    #[serde(default)]
    project: Option<Id>,
    version: String,
}

pub(super) async fn restore_memory(State(api): State<Api>, Json(req): Json<RestoreMemory>) -> Reply<()> {
    let scope = match req.project {
        Some(id) => crate::memory::Scope::Project(id),
        None => crate::memory::Scope::Global,
    };
    api.runner.store().memory_store().restore(scope, &req.version).map_err(bad)?;
    changed(&api);
    Ok(Json(()))
}

pub(super) async fn get_memory_settings(State(api): State<Api>) -> Reply<agentbench_core::MemorySettings> {
    Ok(Json(crate::compact::settings(api.runner.store())))
}

pub(super) async fn put_memory_settings(
    State(api): State<Api>,
    Json(new): Json<agentbench_core::MemorySettings>,
) -> Reply<agentbench_core::MemorySettings> {
    Ok(Json(crate::compact::save_settings(api.runner.store(), new).map_err(bad)?))
}

pub(super) async fn model_table(
    State(api): State<Api>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Reply<agentbench_core::ModelTable> {
    let store = api.runner.store();
    let projects = store.projects().map_err(Failure::from)?;
    let project = match q.get("project").map(String::as_str).filter(|n| !n.is_empty()) {
        Some(name) => projects
            .iter()
            .find(|p| p.name == *name || p.id.to_string() == *name)
            .map(|p| p.id)
            .ok_or_else(|| crate::api::bad(format!("no project named {name}")))?,
        None => projects.first().map(|p| p.id).ok_or_else(|| crate::api::bad("there are no projects"))?,
    };
    Ok(Json(crate::models::table(&api.runner, "native", project)))
}

pub(super) const AUTORUN_AGENT: &str = "native";

pub(super) async fn get_global_notes(State(api): State<Api>) -> Reply<serde_json::Value> {
    let notes = api.runner.store().global_notes()?;
    let notes: Vec<_> = notes.into_iter().map(|(t, n)| json!({ "topic": t, "note": n })).collect();
    Ok(Json(json!(notes)))
}

pub(super) async fn put_global_note(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let topic = body["topic"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let topic = topic.ok_or_else(|| bad("missing `topic`"))?;
    let note = body["note"].as_str().unwrap_or_default();
    api.runner.store().set_global_note(topic, note)?;
    crate::compact::after_write(&api.runner, crate::memory::Scope::Global);
    changed(&api);
    get_global_notes(State(api)).await
}

pub(super) async fn get_web_search() -> Reply<agentbench_core::WebSearchStatus> {
    Ok(Json(crate::web_search::status()))
}

pub(super) async fn test_web_search(
    body: Option<Json<agentbench_core::WebSearchTest>>,
) -> Reply<agentbench_core::WebSearchTestResult> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(crate::web_search::test(ask.queries).await))
}

pub(super) async fn get_shell(State(api): State<Api>) -> Reply<agentbench_core::ShellSettings> {
    Ok(Json(crate::shell_setting::settings(api.runner.store())))
}

pub(super) async fn put_shell(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::ShellSettings>,
) -> Reply<agentbench_core::ShellSettings> {
    crate::shell_setting::save(api.runner.store(), &body).map(Json).map_err(bad)
}

pub(super) async fn get_restart(State(api): State<Api>) -> Reply<agentbench_core::RestartSettings> {
    Ok(Json(crate::restart::settings(api.runner.store())))
}

pub(super) async fn get_tool_media(State(api): State<Api>) -> Reply<agentbench_core::ToolMediaSettings> {
    Ok(Json(api.runner.store().tool_media_settings()))
}

pub(super) async fn put_tool_media(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::ToolMediaSettings>,
) -> Reply<agentbench_core::ToolMediaSettings> {
    api.runner.store().set_tool_media_settings(&body).map(Json).map_err(|e| bad(e.0))
}

pub(super) async fn put_restart(
    State(api): State<Api>,
    Json(body): Json<agentbench_core::RestartSettings>,
) -> Reply<agentbench_core::RestartSettings> {
    crate::restart::save(api.runner.store(), &body).map(Json).map_err(bad)
}

pub(super) async fn restart_server(
    State(api): State<Api>,
    body: Option<Json<agentbench_core::RestartRequest>>,
) -> Reply<agentbench_core::Restarted> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    Ok(Json(crate::restart::restart(&api.runner, ask.drain_secs, ask.session).await))
}

pub(super) async fn get_autorun(State(api): State<Api>) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let enabled = store.setting("autorun")?.as_deref() == Some("1");
    let agent = store.setting("autorun_agent")?.unwrap_or_else(|| AUTORUN_AGENT.into());
    Ok(Json(json!({ "enabled": enabled, "agent": agent })))
}

pub(super) async fn put_autorun(
    State(api): State<Api>,
    Json(body): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    let store = api.runner.store();
    let enabled = body["enabled"].as_bool().unwrap_or(false);
    store.set_setting("autorun", if enabled { "1" } else { "0" })?;
    if let Some(agent) = body["agent"].as_str().filter(|a| !a.trim().is_empty()) {
        store.set_setting("autorun_agent", agent.trim())?;
    }
    get_autorun(State(api)).await
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/settings/model", get(get_model).put(put_model))
        .route("/api/settings/models", post(list_models))
        .route("/api/model-table", get(model_table))
        .route("/api/settings/cross-project", get(get_cross).delete(clear_cross))
        .route("/api/settings/autorun", get(get_autorun).put(put_autorun))
        .route("/api/settings/restart", get(get_restart).put(put_restart))
        .route("/api/settings/tool-media", get(get_tool_media).put(put_tool_media))
        .route("/api/settings/shell", get(get_shell).put(put_shell))
        .route("/api/web-search", get(get_web_search))
        .route("/api/web-search/test", post(test_web_search))
        .route("/api/server/restart", post(restart_server))
        .route("/api/global-notes", get(get_global_notes).put(put_global_note))
        .route("/api/settings/title", get(get_title).put(put_title))
        .route("/api/settings/supervisor-model", get(get_supervisor_model).put(put_supervisor_model))
        .route("/api/settings/title/models", post(list_title_models))
        .route("/api/agents/{name}/models", get(agent_models))
        .route("/api/memory/compact", post(compact_memory))
        .route("/api/memory/restore", post(restore_memory))
        .route("/api/settings/memory", get(get_memory_settings).put(put_memory_settings))
}
