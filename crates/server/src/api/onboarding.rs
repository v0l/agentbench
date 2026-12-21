use super::*;

pub(super) fn saved_with_keys(api: &Api, mut p: agentbench_core::Provider) -> agentbench_core::Provider {
    if p.key.trim().is_empty() && p.has_key {
        let old = crate::providers::saved(api.runner.store());
        p.key = old.iter().find(|o| o.kind == p.kind).map(|o| o.key.clone()).unwrap_or_default();
    }
    p
}

pub(super) async fn get_onboarding(State(api): State<Api>) -> Reply<agentbench_core::Onboarding> {
    let store = api.runner.store().clone();
    let model_set = api.model.as_ref().is_some_and(|m| !m.get().model.trim().is_empty());
    let (claude, codex) = tokio::task::spawn_blocking(|| {
        (crate::providers::detect_claude(), crate::providers::detect_codex())
    })
    .await
    .map_err(|e| bad(e.to_string()))?;
    Ok(Json(crate::providers::onboarding(&store, model_set, claude, codex)))
}

pub(super) async fn patch_onboarding(
    State(api): State<Api>,
    Json(patch): Json<agentbench_core::OnboardingPatch>,
) -> Result<StatusCode, Failure> {
    let store = api.runner.store();
    let status = patch.status.unwrap_or_else(|| crate::providers::status(store));
    crate::providers::set_status(store, &status, patch.step.as_deref())?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn get_providers(State(api): State<Api>) -> Reply<Vec<agentbench_core::Provider>> {
    Ok(Json(crate::providers::masked(&crate::providers::saved(api.runner.store()))))
}

pub(super) async fn put_providers(
    State(api): State<Api>,
    Json(new): Json<Vec<agentbench_core::Provider>>,
) -> Reply<Vec<agentbench_core::Provider>> {
    let store = api.runner.store();
    let old = crate::providers::saved(store);
    let list = crate::providers::merged(&old, new);
    crate::providers::save(store, &list)?;
    crate::providers::apply(store, api.model.as_ref())?;
    changed(&api);
    Ok(Json(crate::providers::masked(&list)))
}

pub(super) async fn test_provider(
    State(api): State<Api>,
    Json(p): Json<agentbench_core::Provider>,
) -> Reply<agentbench_core::ProviderCheck> {
    let p = saved_with_keys(&api, p);
    Ok(Json(crate::providers::test(&p).await))
}

pub(super) async fn provider_models(
    State(api): State<Api>,
    Json(p): Json<agentbench_core::Provider>,
) -> Reply<Vec<String>> {
    let p = saved_with_keys(&api, p);
    Ok(Json(crate::providers::models(&p).await.map_err(bad)?))
}

pub(super) async fn provider_health(State(api): State<Api>) -> Reply<Vec<agentbench_core::ProviderHealth>> {
    let list = crate::providers::saved(api.runner.store());
    let got = crate::providers::health(list).await;
    Ok(Json(
        got.into_iter()
            .map(|(kind, c)| agentbench_core::ProviderHealth { kind, ok: c.ok, message: c.message })
            .collect(),
    ))
}

pub(super) const LOGIN_TERMINAL: SessionId = SessionId(uuid::Uuid::from_u128(0x1844_0000_0000_4000_8000_0000_0000_0184));

pub(super) async fn start_login(
    State(api): State<Api>,
    Json(start): Json<agentbench_core::LoginStart>,
) -> Result<StatusCode, Failure> {
    let (program, args) = crate::providers::login_command(&start.cli).ok_or_else(|| {
        bad(format!("{} is not installed on this machine", start.cli))
    })?;
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    api.runner.terminals.close(LOGIN_TERMINAL);
    api.runner
        .terminals
        .open_command(LOGIN_TERMINAL, &home, Some(&program.display().to_string()), &args)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn login_screen(State(api): State<Api>) -> Reply<agentbench_core::Screen> {
    api.runner
        .terminals
        .screen(LOGIN_TERMINAL)
        .map(Json)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "no login is running".into()))
}

pub(super) async fn login_input(
    State(api): State<Api>,
    Json(input): Json<agentbench_core::TerminalInput>,
) -> Result<StatusCode, Failure> {
    let t = &api.runner.terminals;
    if input.rows > 0 && input.cols > 0 {
        t.resize(LOGIN_TERMINAL, input.rows, input.cols).map_err(bad)?;
    }
    if !input.data.is_empty() {
        t.write(LOGIN_TERMINAL, input.data.as_bytes()).map_err(bad)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn login_close(State(api): State<Api>) -> Result<StatusCode, Failure> {
    api.runner.terminals.close(LOGIN_TERMINAL);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/onboarding", get(get_onboarding).patch(patch_onboarding))
        .route("/api/onboarding/providers", get(get_providers).put(put_providers))
        .route("/api/onboarding/test", post(test_provider))
        .route("/api/onboarding/models", post(provider_models))
        .route("/api/onboarding/health", get(provider_health))
        .route("/api/onboarding/login", post(start_login))
        .route("/api/onboarding/login/screen", get(login_screen).post(login_input).delete(login_close))
}
