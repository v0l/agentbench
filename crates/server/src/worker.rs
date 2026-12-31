use crate::link::{self, Frame};
use crate::nodes::Saved;
use agentbench_core::nodes::Wire;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);

pub fn next_backoff(last: Duration) -> Duration {
    (last * 2).min(BACKOFF_MAX)
}

fn file(home: &Path) -> PathBuf {
    home.join("worker.json")
}

pub fn load(home: &Path) -> Option<Saved> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(file(home)).ok()?).ok()?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    Some(Saved { url: text("url"), fp: text("fp"), node_id: v.get("node_id").and_then(|x| x.as_i64()).unwrap_or_default(), secret: text("secret") })
}

pub fn save(home: &Path, s: &Saved) -> Result<(), String> {
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let body = serde_json::json!({ "url": s.url, "fp": s.fp, "node_id": s.node_id, "secret": s.secret });
    let path = file(home);
    std::fs::write(&path, body.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub struct Worker {
    pub home: PathBuf,
    pub saved: Saved,
    pub token: String,
    pub name: String,
    pub version: String,
    pub every: Duration,
    pub node: std::sync::OnceLock<std::sync::Arc<agent_native::remote::Node>>,
    pub replace: Option<PathBuf>,
    pub caps: fn() -> Vec<String>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn install_binary(target: &Path, sha256: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("the update carried no binary".into());
    }
    let got = sha256_hex(bytes);
    if !got.eq_ignore_ascii_case(sha256.trim()) {
        return Err(format!("the binary hashes to {got}, not the {sha256} the primary announced; nothing was replaced"));
    }
    let staged = target.with_extension("update");
    std::fs::write(&staged, bytes).map_err(|e| format!("{}: {e}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&staged, target).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        format!("{}: {e}", target.display())
    })
}

impl Worker {
    pub fn node(&self) -> &std::sync::Arc<agent_native::remote::Node> {
        self.node.get_or_init(|| {
            let node = agent_native::remote::Node::mirrored(self.home.join("agents")).listing(PathBuf::from(agent_native::remote::node_home()));
            std::sync::Arc::new(node)
        })
    }

    pub fn from_link(home: &Path, link: &str, name: Option<String>) -> Result<Worker, String> {
        if let Some(saved) = load(home).filter(|s| s.node_id != 0 && !s.secret.is_empty()) {
            return Ok(Worker { home: home.to_path_buf(), saved, token: String::new(), name: name.unwrap_or_default(), version: link::primary_version().into(), every: crate::pressure::SAMPLE_EVERY, node: Default::default(), replace: None, caps: crate::probe::system_caps });
        }
        let p = agentbench_core::pairing::Pairing::parse(link).ok_or("that is not an agentbench pairing link")?;
        if p.fp.trim().is_empty() {
            return Err("the pairing link has no certificate fingerprint (fp); make it with `agentbench-server worker-link` on a primary with TLS on".into());
        }
        let name = name.filter(|n| !n.trim().is_empty()).unwrap_or(p.name);
        Ok(Worker {
            home: home.to_path_buf(),
            saved: Saved { url: p.url, fp: p.fp, node_id: 0, secret: String::new() },
            token: p.token,
            name,
            version: link::primary_version().into(),
            every: crate::pressure::SAMPLE_EVERY,
            node: Default::default(),
            replace: None,
            caps: crate::probe::system_caps,
        })
    }

    pub async fn session_once(&mut self) -> Result<(), String> {
        let (agents, probe) = (self.home.join("agents"), self.caps);
        let gathered = tokio::task::spawn_blocking(move || {
            let capacity = agentbench_core::nodes::Capacity { held: agent_native::remote::Node::held(&agents), ..link::capacity() };
            (capacity, std::panic::catch_unwind(probe).unwrap_or_default())
        });
        let (capacity, probed) = gathered.await.map_err(|e| format!("reading this machine failed: {e}"))?;
        let credential = if self.saved.node_id == 0 { self.token.clone() } else { self.saved.secret.clone() };
        let mut hello = link::hello_with(self.saved.node_id, &credential, &self.name, &self.version, capacity);
        if let Wire::Hello { caps, .. } = &mut hello {
            caps.extend(probed);
        }
        let mut ws = link::dial(&self.saved.url, &self.saved.fp).await?;
        let welcome = link::greet(&mut ws, hello).await?;
        if self.saved.node_id == 0 {
            self.saved.node_id = welcome.node_id;
            self.saved.secret = welcome.secret;
            save(&self.home, &self.saved)?;
        }
        tracing::info!("linked to the primary {} as node {}", welcome.primary_version, welcome.node_id);
        if welcome.drain_secs > 0 {
            self.node().set_hold(Duration::from_secs(welcome.drain_secs));
        }
        self.beat(&mut ws).await
    }

    pub(crate) async fn beat<S>(&self, ws: &mut link::Link<S>) -> Result<(), String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut reader = crate::host::Reader::system();
        let area_home = PathBuf::from(agent_native::remote::node_home());
        let devices = crate::host::default_devices();
        reader.sample(&devices);
        let mut tick = tokio::time::interval(self.every);
        let latest_caps: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let mut probing: Option<tokio::task::JoinHandle<()>> = None;
        let (mine, theirs) = agent_native::remote::loopback();
        let agent_native::remote::Way { tx: to_node, rx: mut from_node } = mine;
        let node = self.node().clone();
        let serving = tokio::spawn(async move { node.link(theirs).await });
        let result: Result<(), String> = async {
            loop {
                tokio::select! {
                    out = from_node.recv() => match out {
                        Some(frame) => link::send(ws, &frame.head, &frame.tail).await?,
                        None => return Err("the node service ended".to_string()),
                    },
                    _ = tick.tick() => {
                        let readings = reader.sample(&devices);
                        let disks = agent_native::node_area::disks(&area_home);
                        if probing.as_ref().is_none_or(|p| p.is_finished()) {
                            let (probe, into) = (self.caps, latest_caps.clone());
                            probing = Some(tokio::spawn(async move {
                                let found = tokio::task::spawn_blocking(probe).await.unwrap_or_default();
                                *into.lock().unwrap_or_else(|e| e.into_inner()) = found;
                            }));
                        }
                        let caps = latest_caps.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let sessions = self.node().jobs().busy_owners() as u32;
                        link::send(ws, &Wire::Readings { readings, sessions, disks, caps }, &[]).await?;
                    }
                    got = link::recv(ws) => match got {
                        None => return Err("the primary closed the link".into()),
                        Some(Err(e)) => return Err(e),
                        Some(Ok(Frame { head: Wire::Bye { reason }, .. })) => return Err(format!("the primary ended the link: {reason}")),
                        Some(Ok(Frame { head: Wire::Ping { id }, .. })) => link::send(ws, &Wire::Pong { id }, &[]).await?,
                        Some(Ok(frame @ Frame { head: Wire::Call { .. } | Wire::Live { .. } | Wire::Cancel { .. } | Wire::Sync { .. } | Wire::Git { .. } | Wire::Reattach { .. }, .. })) => {
                            let _ = to_node.send(frame);
                        }
                        Some(Ok(Frame { head: Wire::Update { sha256, .. }, tail })) => {
                            let target = self.replace.clone().unwrap_or_else(crate::restart::program);
                            let outcome = install_binary(&target, &sha256, &tail);
                            let reply = Wire::Updated { ok: outcome.is_ok(), reason: outcome.clone().err().unwrap_or_default() };
                            link::send(ws, &reply, &[]).await?;
                            if outcome.is_ok() && self.replace.is_none() {
                                tracing::info!("binary replaced, exiting so systemd starts the new one");
                                std::process::exit(crate::restart::SYSTEMD_RESTART);
                            }
                        }
                        Some(Ok(_)) => {}
                    },
                }
            }
        }
        .await;
        drop(to_node);
        let _ = serving.await;
        result
    }

    pub async fn run(mut self, stop: impl std::future::Future<Output = ()>) {
        tokio::pin!(stop);
        let mut wait = BACKOFF_FIRST;
        loop {
            let started = std::time::Instant::now();
            let outcome = tokio::select! {
                _ = &mut stop => return,
                r = self.session_once() => r,
            };
            if started.elapsed() > BACKOFF_MAX {
                wait = BACKOFF_FIRST;
            }
            match outcome {
                Ok(()) => {}
                Err(e) => tracing::warn!("node link down: {e}; trying again in {}s", wait.as_secs()),
            }
            tokio::select! {
                _ = &mut stop => return,
                _ = tokio::time::sleep(wait) => {}
            }
            wait = next_backoff(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_to_a_ceiling() {
        let mut w = BACKOFF_FIRST;
        for _ in 0..10 {
            w = next_backoff(w);
        }
        assert_eq!(w, BACKOFF_MAX);
        assert_eq!(next_backoff(BACKOFF_FIRST), Duration::from_secs(2));
    }

    #[test]
    fn a_link_without_a_fingerprint_is_refused_before_any_connect() {
        let dir = tempfile::tempdir().unwrap();
        let link = agentbench_core::pairing::Pairing { url: "https://x:1".into(), token: "t".into(), ..Default::default() }.link();
        assert!(Worker::from_link(dir.path(), &link, None).err().unwrap().contains("fingerprint"));
    }
}
