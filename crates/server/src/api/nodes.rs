use super::*;

pub(super) async fn list_nodes(State(api): State<Api>) -> Reply<Vec<agentbench_core::nodes::Node>> {
    Ok(Json(crate::placing::node_list(&api.runner)))
}

pub(super) async fn make_node_link(
    State(api): State<Api>,
    body: Option<Json<agentbench_core::nodes::NewNodeLink>>,
) -> Reply<agentbench_core::nodes::NodeLinkMade> {
    let ask = body.map(|b| b.0).unwrap_or_default();
    let public = api.runner.store().setting("node_link_url").ok().flatten();
    let base = api.runner.base.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let chosen = crate::nodes::choose_url(ask.url.as_deref(), public.as_deref(), base.listen, base.tls, crate::connect::route_address).map_err(bad)?;
    let name = ask.name.unwrap_or_default();
    let mut made = crate::nodes::make_link(api.runner.store(), &chosen.url, name.trim())?;
    made.source = chosen.source;
    Ok(Json(made))
}

pub(super) async fn revoke_node(State(api): State<Api>, Path(id): Path<Id>) -> Result<StatusCode, Failure> {
    api.runner.store().revoke_node(id)?;
    api.runner.links.command(id, agentbench_core::nodes::Wire::Bye { reason: "revoked".into() });
    api.runner.remove_node(id).await?;
    changed(&api);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::Node> {
    let store = api.runner.store();
    let node = store.node(id)?;
    if node.revoked {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is revoked", node.name)));
    }
    let live = api.runner.links.state(id);
    if !live.online {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is offline", node.name)));
    }
    let busy = store.sessions()?.into_iter().any(|s| api.runner.is_running(s.id) && store.worktree(s.worktree_id).is_ok_and(|t| t.node == id));
    if busy || live.sessions > 0 {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} has a live session; wait for it to finish or drain the node first", node.name)));
    }
    if !live.caps.iter().any(|c| c == agentbench_core::nodes::CAP_UPDATE) {
        return Err(Failure(StatusCode::CONFLICT, agentbench_core::nodes::outdated_line(&node.name, &live.version, &live.caps)));
    }
    if node.os != std::env::consts::OS || node.arch != std::env::consts::ARCH {
        return Err(Failure(StatusCode::CONFLICT, format!("node {} is {} {} and the primary is {} {}, so its binary does not run there", node.name, node.os, node.arch, std::env::consts::OS, std::env::consts::ARCH)));
    }
    let path = store.setting("node_update_binary").ok().flatten().filter(|p| !p.trim().is_empty()).map(std::path::PathBuf::from).unwrap_or_else(crate::restart::program);
    let bytes = tokio::fs::read(&path).await.map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", path.display())))?;
    let head = agentbench_core::nodes::Wire::Update { sha256: crate::worker::sha256_hex(&bytes), version: crate::link::primary_version().to_string(), os: node.os.clone(), arch: node.arch.clone() };
    api.runner.links.push_update(id, head, bytes, std::time::Duration::from_secs(120)).await.map_err(|e| Failure(StatusCode::BAD_GATEWAY, e))?;
    changed(&api);
    Ok(Json(store.node(id)?))
}

pub(super) async fn forget_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::NodeForgotten> {
    let done = api.runner.forget_node(id)?;
    changed(&api);
    Ok(Json(done))
}

pub(super) async fn drain_node(State(api): State<Api>, Path(id): Path<Id>) -> Reply<agentbench_core::nodes::Node> {
    api.runner.store().drain_node(id)?;
    api.runner.links.command(id, agentbench_core::nodes::Wire::Drain {});
    changed(&api);
    Ok(Json(api.runner.store().node(id)?))
}

pub(super) async fn node_link(State(api): State<Api>, mut req: Request) -> Response {
    use hyper_util::rt::TokioIo;
    let key = match req.headers().get(header::SEC_WEBSOCKET_KEY).and_then(|v| v.to_str().ok()) {
        Some(k) if req.headers().get(header::UPGRADE).is_some_and(|u| u.as_bytes().eq_ignore_ascii_case(b"websocket")) => k.to_string(),
        _ => return Failure(StatusCode::BAD_REQUEST, "this endpoint upgrades to a websocket".into()).into_response(),
    };
    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
    let upgrade = hyper::upgrade::on(&mut req);
    let (store, links) = (api.runner.store().clone(), api.runner.links.clone());
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            TokioIo::new(io),
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            Some(crate::link::socket_config()),
        )
        .await;
        crate::link::serve(ws, store, links).await;
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(axum::body::Body::empty())
        .unwrap_or_default()
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route("/api/nodes", get(list_nodes))
        .route("/api/nodes/link", post(make_node_link))
        .route("/api/nodes/{id}", delete(revoke_node))
        .route("/api/nodes/{id}/forget", post(forget_node))
        .route("/api/nodes/{id}/drain", post(drain_node))
        .route("/api/nodes/{id}/update", post(update_node))
}
