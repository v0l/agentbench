use crate::runner::Runner;
use crate::store::Store;
use agentbench_core::Id;
use agentbench_core::nodes::{BUILD, CAP_UPDATE, Node, Wire, stale_build};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ANSWER_WAIT: Duration = Duration::from_secs(120);

pub fn same_platform(n: &Node) -> bool {
    n.os == std::env::consts::OS && n.arch == std::env::consts::ARCH
}

pub fn chosen_binary(store: &Store) -> Option<PathBuf> {
    store.setting("node_update_binary").ok().flatten().filter(|p| !p.trim().is_empty()).map(PathBuf::from)
}

fn auto_binary(store: &Store) -> Option<PathBuf> {
    chosen_binary(store).or_else(|| {
        let program = crate::restart::program();
        program.file_stem().is_some_and(|s| s == "agentbench-server").then_some(program)
    })
}

pub fn busy(runner: &Runner, id: Id, live: &crate::link::State) -> bool {
    let store = runner.store();
    live.sessions > 0
        || store.sessions().is_ok_and(|all| all.into_iter().any(|s| runner.is_running(s.id) && store.worktree(s.worktree_id).is_ok_and(|t| t.node == id)))
}

pub fn queued(runner: &Runner, n: &Node, live: &crate::link::State) -> bool {
    live.online
        && !n.revoked
        && same_platform(n)
        && live.caps.iter().any(|c| c == CAP_UPDATE)
        && stale_build(&live.build, BUILD)
        && !runner.links.update_done(n.id, &live.build)
        && auto_binary(runner.store()).is_some()
}

pub async fn push(runner: &Runner, node: &Node, binary: &Path) -> Result<(), String> {
    let bytes = tokio::fs::read(binary).await.map_err(|e| format!("{}: {e}", binary.display()))?;
    let head = Wire::Update { sha256: crate::worker::sha256_hex(&bytes), version: crate::link::primary_version().to_string(), os: node.os.clone(), arch: node.arch.clone() };
    runner.links.push_update(node.id, head, bytes, ANSWER_WAIT).await
}

pub fn update_stale(runner: &Runner) {
    for node in runner.store().nodes().unwrap_or_default() {
        let live = runner.links.state(node.id);
        if live.lost || live.readings.is_none() || !queued(runner, &node, &live) || busy(runner, node.id, &live) || !runner.links.claim_update(node.id, &live.build) {
            continue;
        }
        let Some(binary) = auto_binary(runner.store()) else { continue };
        let runner = runner.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            tracing::info!("updating node {} from build {:?} to {BUILD} with {}", node.name, live.build, binary.display());
            match push(&runner, &node, &binary).await {
                Ok(()) => tracing::info!("node {} took the update in {:?}", node.name, started.elapsed()),
                Err(e) => tracing::warn!("node {} was not updated after {:?}: {e}", node.name, started.elapsed()),
            }
            runner.links.finish_update(node.id);
        });
    }
}
