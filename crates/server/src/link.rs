use agentbench_core::nodes::{Capacity, Wire, MISSED_READINGS, version_refusal};
use agentbench_core::{Id, PressureReadings};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

pub type Link<S> = WebSocketStream<S>;

pub use agentbench_core::nodes::MAX_FRAME;

type Updates = Arc<Mutex<HashMap<Id, tokio::sync::oneshot::Sender<(bool, String)>>>>;

pub fn socket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME))
}

pub use agentbench_core::nodes::{Frame, decode, encode};

pub async fn send<S>(ws: &mut Link<S>, head: &Wire, tail: &[u8]) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ws.send(Message::Binary(encode(head, tail).into())).await.map_err(|e| e.to_string())
}

pub async fn recv<S>(ws: &mut Link<S>) -> Option<Result<Frame, String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match ws.next().await? {
            Ok(Message::Binary(b)) => return Some(decode(&b)),
            Ok(Message::Close(_)) => return None,
            Ok(_) => continue,
            Err(e) => return Some(Err(e.to_string())),
        }
    }
}

struct Live {
    conn: u64,
    online: bool,
    lost: bool,
    readings: Option<PressureReadings>,
    monitor: crate::pressure::Monitor,
    cap: u32,
    sessions: u32,
    commands: tokio::sync::mpsc::UnboundedSender<Frame>,
    inbound: tokio::sync::mpsc::UnboundedSender<Frame>,
    remote: Arc<agent_native::remote::RemoteHost>,
    gpus: Vec<String>,
    held: std::collections::BTreeMap<String, String>,
    os: String,
    disk_free: u64,
    disks: Vec<agentbench_core::nodes::DiskRow>,
    version: String,
    build: String,
    caps: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Sources {
    pub skills: Option<std::path::PathBuf>,
    pub bin: Option<std::path::PathBuf>,
}

impl Sources {
    pub fn home() -> Sources {
        Sources { skills: agent_core::mirror::source("skills"), bin: agent_core::mirror::source("bin") }
    }

    fn of(&self, kind: &str) -> Option<std::path::PathBuf> {
        match kind {
            "skills" => self.skills.clone(),
            "bin" => self.bin.clone(),
            _ => None,
        }
    }
}

pub const MIRROR_EVERY: Duration = Duration::from_secs(30);
pub const LIVE_EVERY: Duration = Duration::from_secs(3600);
pub const EXCLUDED_SETTING: &str = "node_exclude";

pub fn excluded(store: &crate::store::Store, name: &str) -> bool {
    let list = store.setting(EXCLUDED_SETTING).ok().flatten().unwrap_or_default();
    list.split([',', '\n']).map(str::trim).any(|n| !n.is_empty() && n.eq_ignore_ascii_case(name.trim()))
}

pub async fn mirror_once(remote: &agent_native::remote::RemoteHost, sources: &Sources, held: &std::collections::BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut sent = Vec::new();
    for kind in agent_core::mirror::KINDS {
        let Some(dir) = sources.of(kind) else { continue };
        let packed = tokio::task::spawn_blocking(move || agent_core::mirror::pack(&dir)).await;
        let Ok(packed) = packed else { continue };
        if !packed.skipped.is_empty() {
            tracing::info!("mirror of {kind} skipped {} secret paths: {:?}", packed.skipped.len(), packed.skipped);
        }
        if held.get(kind) == Some(&packed.version) {
            continue;
        }
        match remote.sync(kind, &packed.version, packed.bytes).await {
            Ok(()) => sent.push((kind.to_string(), packed.version)),
            Err(e) => tracing::warn!("mirror of {kind} failed: {e}"),
        }
    }
    sent
}

#[derive(Clone)]
pub struct Links {
    pub every: Duration,
    pub sources: Sources,
    pub mirror_every: Duration,
    pub notify: Arc<tokio::sync::Notify>,
    inner: Arc<Mutex<(u64, HashMap<Id, Live>)>>,
    updates: Updates,
    tried: Arc<Mutex<HashMap<Id, (String, bool)>>>,
}

impl Default for Links {
    fn default() -> Self {
        let mut links = Links::every(crate::pressure::SAMPLE_EVERY);
        links.sources = Sources::home();
        links
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub online: bool,
    pub lost: bool,
    pub readings: Option<PressureReadings>,
    pub sessions: u32,
    pub gpus: Vec<String>,
    pub held: std::collections::BTreeMap<String, String>,
    pub pressure: agentbench_core::PressureState,
    pub reason: String,
    pub largest_worker: Option<u64>,
    pub cap: u32,
    pub os: String,
    pub disk_free: u64,
    pub disks: Vec<agentbench_core::nodes::DiskRow>,
    pub version: String,
    pub build: String,
    pub caps: Vec<String>,
}

impl Links {
    pub fn every(every: Duration) -> Links {
        Links { every, sources: Sources::default(), mirror_every: MIRROR_EVERY, notify: Default::default(), inner: Default::default(), updates: Default::default(), tried: Default::default() }
    }

    pub(crate) fn update_done(&self, id: Id, build: &str) -> bool {
        self.tried.lock().unwrap_or_else(|e| e.into_inner()).get(&id).is_some_and(|(b, done)| *done && b == build)
    }

    pub(crate) fn claim_update(&self, id: Id, build: &str) -> bool {
        let mut g = self.tried.lock().unwrap_or_else(|e| e.into_inner());
        if g.get(&id).is_some_and(|(b, _)| b == build) {
            return false;
        }
        g.insert(id, (build.to_string(), false));
        true
    }

    pub(crate) fn finish_update(&self, id: Id) {
        if let Some(t) = self.tried.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) {
            t.1 = true;
        }
    }

    pub(crate) fn note_build(&self, id: Id, conn: u64, version: &str, build: &str, caps: Vec<String>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.version = version.to_string();
            l.build = build.to_string();
            l.caps = caps;
        }
    }

    pub(crate) fn note_host_caps(&self, id: Id, conn: u64, host: Vec<String>) {
        if host.is_empty() {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.caps.retain(|c| !crate::probe::is_host_cap(c));
            let nvidia_only = !l.caps.iter().any(|c| c == agentbench_core::nodes::CAP_GPU_KINDS) && host.iter().any(|c| c == crate::gpu::ANY);
            l.caps.extend(host);
            if nvidia_only {
                l.caps.extend(crate::gpu::Vendor::Nvidia.cap().map(str::to_string));
            }
        }
    }

    fn updated(&self, id: Id, ok: bool, reason: String) {
        let waiting = self.updates.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        if let Some(tx) = waiting {
            let _ = tx.send((ok, reason));
        }
    }

    pub async fn push_update(&self, id: Id, head: Wire, binary: Vec<u8>, wait: Duration) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.updates.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let sent = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.1.get(&id).is_some_and(|l| l.online && l.commands.send(Frame::with_tail(head, binary)).is_ok())
        };
        if !sent {
            self.updates.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err("the node is offline".into());
        }
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok((true, _))) => Ok(()),
            Ok(Ok((false, why))) => Err(why),
            Ok(Err(_)) => Err("the link closed before the node answered".into()),
            Err(_) => {
                self.updates.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err("the node did not answer in time".into())
            }
        }
    }

    pub fn ids(&self) -> Vec<Id> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.keys().copied().collect()
    }

    pub fn host(&self, id: Id) -> Option<Arc<agent_native::remote::RemoteHost>> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.get(&id).map(|l| l.remote.clone())
    }

    pub(crate) fn begin(&self, id: Id, name: &str, os: &str, gpus: Vec<String>, held: std::collections::BTreeMap<String, String>, disk_free: u64) -> (u64, tokio::sync::mpsc::UnboundedReceiver<Frame>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (inbound, from_node) = tokio::sync::mpsc::unbounded_channel();
        let way = agent_native::remote::Way { tx: tx.clone(), rx: from_node };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.0 += 1;
        let conn = g.0;
        let remote = match g.1.get(&id) {
            Some(old) => {
                old.remote.link_down();
                old.remote.attach(way);
                old.remote.clone()
            }
            None => Arc::new(agent_native::remote::RemoteHost::new(name, way)),
        };
        let live = Live { conn, online: true, lost: false, readings: None, monitor: Default::default(), cap: 0, sessions: 0, commands: tx, inbound, remote, gpus, held, os: os.to_string(), disk_free, disks: Vec::new(), version: String::new(), build: String::new(), caps: Vec::new() };
        if let Some(old) = g.1.insert(id, live) {
            let _ = old.commands.send(Frame::new(Wire::Bye { reason: "replaced by a newer connection".into() }));
        }
        drop(g);
        self.notify.notify_one();
        (conn, rx)
    }
    pub(crate) fn note_disks(&self, id: Id, conn: u64, disks: Vec<agentbench_core::nodes::DiskRow>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.disks = disks;
        }
    }

    fn mirrored(&self, id: Id, conn: u64, sent: Vec<(String, String)>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.held.extend(sent);
        }
    }

    fn held(&self, id: Id) -> std::collections::BTreeMap<String, String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.get(&id).map(|l| l.held.clone()).unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note(&self, id: Id, conn: u64, readings: PressureReadings, sessions: u32, limits: &crate::pressure::Limits, configured: u32, now: i64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.monitor.observe(readings.clone(), limits, configured, now);
            l.cap = l.monitor.cap(configured, limits);
            l.readings = Some(readings);
            l.sessions = sessions;
            l.lost = false;
        }
    }

    pub(crate) fn end(&self, id: Id, conn: u64, lost: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get_mut(&id).filter(|l| l.conn == conn) {
            l.online = false;
            l.lost = lost;
            l.remote.link_down();
        }
        drop(g);
        self.notify.notify_one();
    }

    pub fn forget(&self, id: Id) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = g.1.remove(&id) {
            let _ = old.commands.send(Frame::new(Wire::Bye { reason: "forgotten".into() }));
            old.remote.link_down();
        }
        drop(g);
        self.notify.notify_one();
    }

    pub fn command(&self, id: Id, frame: Wire) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.get(&id).is_some_and(|l| l.online && l.commands.send(Frame::new(frame)).is_ok())
    }

    pub fn remote(&self, id: Id) -> Option<Arc<agent_native::remote::RemoteHost>> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.get(&id).filter(|l| l.online).map(|l| l.remote.clone())
    }

    pub(crate) fn deliver(&self, id: Id, conn: u64, frame: Frame) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = g.1.get(&id).filter(|l| l.conn == conn) {
            let _ = l.inbound.send(frame);
        }
    }

    pub fn pause_notice(&self, id: Id, host: &str, limits: &crate::pressure::Limits) -> Option<String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let l = g.1.get(&id).filter(|l| l.online && !l.lost)?;
        l.monitor.pause_notice(host, limits)
    }

    pub fn state(&self, id: Id) -> State {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.1.get(&id)
            .map(|l| State {
                online: l.online,
                lost: l.lost,
                readings: l.readings.clone(),
                sessions: l.sessions,
                gpus: l.gpus.clone(),
                held: l.held.clone(),
                pressure: l.monitor.state(),
                reason: l.monitor.reason().to_string(),
                largest_worker: l.monitor.largest_worker(),
                cap: l.cap,
                os: l.os.clone(),
                disk_free: l.disk_free,
                disks: l.disks.clone(),
                version: l.version.clone(),
                build: l.build.clone(),
                caps: l.caps.clone(),
            })
            .unwrap_or_default()
    }
}

pub fn primary_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

async fn refuse<S>(ws: &mut Link<S>, reason: &str)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tracing::warn!("node refused: {reason}");
    let _ = send(ws, &Wire::Refused { reason: reason.to_string() }, &[]).await;
    let _ = ws.close(None).await;
}

pub async fn serve<S>(mut ws: Link<S>, store: crate::store::Store, links: Links)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let first = tokio::time::timeout(Duration::from_secs(10), recv(&mut ws)).await;
    let Ok(Some(Ok(Frame { head: Wire::Hello { node_id, token, name, version, api_version, os, arch, capacity, caps, build }, .. }))) = first else {
        refuse(&mut ws, "the first frame must be a hello").await;
        return;
    };
    if version != primary_version() {
        refuse(&mut ws, &version_refusal(&version, primary_version())).await;
        return;
    }
    let seen = crate::nodes::Seen { version, api_version, os, arch };
    let (id, secret) = if node_id == 0 {
        match store.pair_node(&token, &name, &seen) {
            Ok(crate::nodes::Pair::Paired { id, secret }) => (id, secret),
            Ok(crate::nodes::Pair::Refused(why)) => return refuse(&mut ws, &why).await,
            Err(e) => return refuse(&mut ws, &e.0).await,
        }
    } else {
        match store.node_login(node_id, &token, &seen) {
            Ok(Ok(n)) => (n.id, String::new()),
            Ok(Err(why)) => return refuse(&mut ws, &why).await,
            Err(e) => return refuse(&mut ws, &e.0).await,
        }
    };
    let welcome = Wire::Welcome { node_id: id, secret, primary_version: primary_version().to_string(), drain_secs: crate::restart::drain_limit(&store, None).as_secs() };
    if send(&mut ws, &welcome, &[]).await.is_err() {
        return;
    }
    tracing::info!("node {id} linked with gpus {:?} and caps {caps:?}", capacity.gpus);
    let node_version = seen.version.clone();
    let (conn, mut commands) = links.begin(id, &name, &seen.os, capacity.gpus, capacity.held, capacity.disk_free);
    links.note_build(id, conn, &node_version, &build, caps.iter().filter(|c| !crate::probe::is_host_cap(c)).cloned().collect());
    links.note_host_caps(id, conn, caps.into_iter().filter(|c| crate::probe::is_host_cap(c)).collect());
    let barred = excluded(&store, &name);
    let mut mirror = tokio::time::interval(links.mirror_every);
    let mut live = tokio::time::interval(LIVE_EVERY);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<(String, String)>>();
    let mut mirroring = false;
    if store.node(id).is_ok_and(|n| n.drained) {
        let _ = send(&mut ws, &Wire::Drain {}, &[]).await;
    }
    let deadline = links.every * MISSED_READINGS;
    let mut lost = false;
    loop {
        tokio::select! {
            _ = mirror.tick(), if !mirroring && !barred => {
                if let Some(remote) = links.remote(id) {
                    mirroring = true;
                    let (sources, held, done) = (links.sources.clone(), links.held(id), done_tx.clone());
                    tokio::spawn(async move {
                        let _ = done.send(mirror_once(&remote, &sources, &held).await);
                    });
                }
            }
            _ = live.tick() => {
                let sessions = store.sessions().unwrap_or_default().into_iter().map(|s| s.id.to_string()).collect();
                if send(&mut ws, &Wire::Live { sessions }, &[]).await.is_err() {
                    break;
                }
            }
            Some(sent) = done_rx.recv() => {
                mirroring = false;
                links.mirrored(id, conn, sent);
            }
            got = tokio::time::timeout(deadline, recv(&mut ws)) => match got {
                Err(_) => {
                    tracing::warn!("node {id} missed {MISSED_READINGS} readings, lost");
                    lost = true;
                    break;
                }
                Ok(None) | Ok(Some(Err(_))) => break,
                Ok(Some(Ok(frame))) => match frame.head {
                    Wire::Inventory { .. } => {
                        note_heads(&store, &frame);
                        links.deliver(id, conn, frame);
                    }
                    Wire::Chunk { .. } | Wire::Done { .. } | Wire::Synced { .. } | Wire::Pong { .. } | Wire::JobEvent { .. } => links.deliver(id, conn, frame),
                    Wire::Readings { readings, sessions, disks, caps } => {
                        links.note_host_caps(id, conn, caps);
                        links.note_disks(id, conn, disks);
                        let limits = crate::pressure::limits(&store);
                        let configured = crate::placing::node_cap(&store);
                        links.note(id, conn, readings, sessions, &limits, configured, crate::store::now());
                        let _ = store.touch_node(id);
                    }
                    Wire::Ping { id: n } => {
                        if send(&mut ws, &Wire::Pong { id: n }, &[]).await.is_err() {
                            break;
                        }
                    }
                    Wire::Updated { ok, reason } => links.updated(id, ok, reason),
                    Wire::Bye { .. } => break,
                    _ => {}
                },
            },
            cmd = commands.recv() => match cmd {
                Some(frame) => {
                    let closing = matches!(frame.head, Wire::Bye { .. });
                    let _ = send(&mut ws, &frame.head, &frame.tail).await;
                    if closing {
                        let _ = ws.close(None).await;
                        break;
                    }
                }
                None => break,
            },
        }
    }
    links.end(id, conn, lost);
    tracing::info!("node {id} link closed");
}

fn note_heads(store: &crate::store::Store, frame: &Frame) {
    if let Wire::Inventory { worktrees, .. } = &frame.head {
        for t in worktrees {
            let _ = store.note_head(&t.path, &t.head);
        }
    }
}

pub fn capacity() -> Capacity {
    let h = crate::host::sample();
    Capacity { cores: h.cores, mem_total: h.mem_total, disk_free: h.disk_free, sessions: 0, gpus: gpus(), held: Default::default() }
}

pub fn gpus() -> Vec<String> {
    crate::gpu::names(&crate::gpu::system())
}

pub fn hello(node_id: Id, token: &str, name: &str, version: &str) -> Wire {
    hello_with(node_id, token, name, version, capacity())
}

pub fn hello_with(node_id: Id, token: &str, name: &str, version: &str, capacity: Capacity) -> Wire {
    Wire::Hello {
        node_id,
        token: token.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        api_version: agentbench_core::API_VERSION,
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        capacity,
        caps: agentbench_core::nodes::caps(),
        build: agentbench_core::nodes::BUILD.to_string(),
    }
}

pub type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

pub async fn dial(url: &str, fp: &str) -> Result<Link<Tls>, String> {
    let rest = url.trim().strip_prefix("https://").ok_or_else(|| format!("{url} is not an https address; a node needs the primary's pinned TLS"))?;
    let authority = rest.split('/').next().unwrap_or_default().to_string();
    let host = authority.rsplit_once(':').map_or(authority.as_str(), |(h, _)| h).trim_matches(['[', ']']).to_string();
    let addr = if authority.contains(':') { authority.clone() } else { format!("{authority}:443") };
    let tcp = tokio::net::TcpStream::connect(&addr).await.map_err(|e| format!("{addr}: {e}"))?;
    tcp.set_nodelay(true).map_err(|e| e.to_string())?;
    let config = agentbench_core::pin::client_config(Some(fp));
    let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| format!("{host}: {e}"))?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(|e| describe_tls(&e.to_string()))?;
    let request = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("wss://{authority}{}", agentbench_core::nodes::LINK_PATH))
        .map_err(|e| e.to_string())?;
    let (ws, _) = tokio_tungstenite::client_async_with_config(request, tls, Some(socket_config())).await.map_err(|e| e.to_string())?;
    Ok(ws)
}

pub fn describe_tls(error: &str) -> String {
    match agentbench_core::pin::mismatch(error) {
        Some((pinned, got)) => format!("certificate mismatch: the link pins {pinned} but the primary presented {got}"),
        None => error.to_string(),
    }
}

#[derive(Debug, PartialEq)]
pub struct Welcomed {
    pub node_id: Id,
    pub secret: String,
    pub primary_version: String,
    pub drain_secs: u64,
}

pub async fn greet<S>(ws: &mut Link<S>, hello: Wire) -> Result<Welcomed, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    send(ws, &hello, &[]).await?;
    match recv(ws).await {
        Some(Ok(Frame { head: Wire::Welcome { node_id, secret, primary_version, drain_secs }, .. })) => Ok(Welcomed { node_id, secret, primary_version, drain_secs }),
        Some(Ok(Frame { head: Wire::Refused { reason }, .. })) => Err(reason),
        Some(Ok(_)) => Err("the primary answered with something other than a welcome".into()),
        Some(Err(e)) => Err(e),
        None => Err("the primary closed the link".into()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn a_node_that_predates_gpu_kinds_counts_its_gpu_as_nvidia() {
        for (first, want) in [(vec![], vec!["gpu", "gpu:nvidia"]), (agentbench_core::nodes::caps(), vec!["gpu"])] {
            let links = Links::default();
            let (conn, _rx) = links.begin(1, "box", "linux", Vec::new(), Default::default(), 0);
            links.note_build(1, conn, "v", "b", first);
            for _ in 0..2 {
                links.note_host_caps(1, conn, vec!["gpu".into()]);
            }
            let caps: Vec<String> = links.state(1).caps.into_iter().filter(|c| crate::probe::is_host_cap(c)).collect();
            assert_eq!(caps, want);
        }
    }
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn shell() -> agent_core::shell::Shell {
        if cfg!(windows) { agent_core::shell::Shell::GitBash } else { agent_core::shell::Shell::Posix }
    }

    pub(crate) async fn pair() -> (Link<tokio::net::TcpStream>, Link<tokio::net::TcpStream>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        client.set_nodelay(true).unwrap();
        server.set_nodelay(true).unwrap();
        (
            WebSocketStream::from_raw_socket(client, Role::Client, Some(socket_config())).await,
            WebSocketStream::from_raw_socket(server, Role::Server, Some(socket_config())).await,
        )
    }

    pub(crate) fn no_caps() -> Vec<String> {
        Vec::new()
    }

    pub(crate) fn test_worker(home: &std::path::Path, secret: &str, node_id: Id) -> Arc<crate::worker::Worker> {
        test_worker_probing(home, secret, node_id, no_caps)
    }

    pub(crate) fn test_worker_probing(home: &std::path::Path, secret: &str, node_id: Id, caps: fn() -> Vec<String>) -> Arc<crate::worker::Worker> {
        Arc::new(crate::worker::Worker {
            home: home.to_path_buf(),
            saved: crate::nodes::Saved { node_id, secret: secret.to_string(), ..Default::default() },
            token: String::new(),
            name: "box".into(),
            version: primary_version().into(),
            every: Duration::from_millis(100),
            node: Default::default(),
            replace: None,
            caps,
        })
    }

    pub(crate) async fn until<F: FnMut() -> bool>(mut f: F) -> bool {
        for _ in agent_core::testing::polls() {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        false
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_mirror_sized_frame_crosses_the_link() {
        let (mut client, mut server) = pair().await;
        let tail = vec![7u8; 40 * 1024 * 1024];
        let sender = tokio::spawn(async move {
            send(&mut client, &Wire::Ping { id: 1 }, &tail).await.unwrap();
            client
        });
        let got = recv(&mut server).await.unwrap().unwrap();
        assert_eq!(got.tail.len(), 40 * 1024 * 1024);
        let _ = sender.await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_cut_off_by_a_dead_link_parks_and_replays_after_the_node_is_back() {
        use agent_native::ToolHost;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_secs(2));
        let (mut client, server) = pair().await;
        let first = tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(dir.path(), &w.secret, w.node_id);
        let beating = tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let remote = links.remote(w.node_id).unwrap();
        let seen = Arc::new(Mutex::new(String::new()));
        let build = tokio::spawn({
            let (remote, seen, root) = (remote.clone(), seen.clone(), dir.path().to_path_buf());
            async move {
                let at = agent_native::Place { session: Default::default(), root, env: Vec::new() };
                remote
                    .bash(
                        &at,
                        "echo one; sleep 1; echo two",
                        Duration::from_secs(30),
                        Default::default(),
                        shell(),
                        &move |c| {
                            if let agent_native::Chunk::Out(s) = c {
                                seen.lock().unwrap().push_str(&s);
                            }
                        },
                        &agent_native::CancellationToken::new(),
                    )
                    .await
            }
        });
        assert!(until(|| seen.lock().unwrap().contains("one")).await);
        beating.abort();
        let _ = beating.await;
        let _ = first.await;
        let lost = build.await.unwrap().unwrap_err();
        assert!(lost.contains("lost"), "{lost}");
        assert!(until(|| !links.state(w.node_id).online).await);
        assert!(links.remote(w.node_id).is_none(), "nothing is placed on a lost node");

        let (mut client2, server2) = pair().await;
        tokio::spawn(serve(server2, store.clone(), links.clone()));
        greet(&mut client2, hello(w.node_id, &w.secret, "box", primary_version())).await.unwrap();
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client2).await }
        });
        let host = links.host(w.node_id).unwrap();
        let mut recovered = Vec::new();
        for _ in agent_core::testing::polls() {
            recovered.extend(host.take_recovered());
            if !recovered.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(recovered.len(), 1, "{recovered:?}");
        assert!(recovered[0].ok && recovered[0].text.contains("one\ntwo"), "{:?}", recovered[0]);
        assert!(links.state(w.node_id).online);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_survives_a_primary_restart_within_the_drain_limit_and_still_reads() {
        use agent_native::ToolHost;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_secs(2));
        let (mut client, server) = pair().await;
        let first = tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        assert_eq!(w.drain_secs, 600);
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(dir.path(), &w.secret, w.node_id);
        let beating = tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let at = agent_native::Place { session: Default::default(), root: dir.path().to_path_buf(), env: Vec::new() };
        let remote = links.remote(w.node_id).unwrap();
        let handle = remote.job_start(&at, "echo started; sleep 600", Default::default(), shell()).await.unwrap();

        first.abort();
        let ended = tokio::time::timeout(Duration::from_secs(5), beating).await.expect("the node noticed").unwrap();
        assert!(ended.is_err());

        let restarted = Links::every(Duration::from_secs(2));
        let (mut client2, server2) = pair().await;
        tokio::spawn(serve(server2, store.clone(), restarted.clone()));
        greet(&mut client2, hello(w.node_id, &w.secret, "box", primary_version())).await.unwrap();
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client2).await }
        });
        assert!(until(|| restarted.remote(w.node_id).is_some()).await);
        let remote = restarted.remote(w.node_id).unwrap();
        assert!(
            until(|| futures_util::FutureExt::now_or_never(remote.jobs(Default::default())).is_some_and(|_| true)).await
        );
        let mut text = String::new();
        for _ in agent_core::testing::polls() {
            text = remote
                .job_output(&at, Some(&handle), Duration::from_millis(200), None, &agent_native::CancellationToken::new())
                .await
                .unwrap_or_default();
            if text.contains("started") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(text.contains("started"), "{text}");
        let jobs = remote.jobs(Default::default()).await;
        assert!(jobs.iter().any(|j| j.handle == handle && j.running), "{jobs:?}");
        remote.job_kill(&at, &handle).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_the_node_killed_after_the_drain_limit_is_reported_lost() {
        use agent_native::ToolHost;
        let store = crate::store::Store::memory().unwrap();
        store.set_setting(crate::restart::DRAIN_SETTING, "1").unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_secs(2));
        let (mut client, server) = pair().await;
        let first = tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        assert_eq!(w.drain_secs, 1);
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(dir.path(), &w.secret, w.node_id);
        worker.node().set_hold(Duration::from_secs(w.drain_secs));
        let beating = tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        assert!(until(|| links.remote(w.node_id).is_some()).await);
        let at = agent_native::Place { session: "00000000-0000-4000-8000-0000000000cc".parse().unwrap(), root: dir.path().to_path_buf(), env: Vec::new() };
        let remote = links.remote(w.node_id).unwrap();
        let handle = remote.job_start(&at, "sleep 600", Default::default(), shell()).await.unwrap();
        assert!(until(|| futures_util::FutureExt::now_or_never(remote.jobs(at.session)).is_some_and(|j| j.iter().any(|j| j.running))).await);
        first.abort();
        let _ = tokio::time::timeout(Duration::from_secs(5), beating).await;
        tokio::time::sleep(Duration::from_millis(1600)).await;

        let restarted = Links::every(Duration::from_secs(2));
        let (mut client2, server2) = pair().await;
        tokio::spawn(serve(server2, store.clone(), restarted.clone()));
        greet(&mut client2, hello(w.node_id, &w.secret, "box", primary_version())).await.unwrap();
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client2).await }
        });
        assert!(until(|| restarted.remote(w.node_id).is_some()).await);
        let fresh = restarted.remote(w.node_id).unwrap();
        let r = fresh.job_output(&at, Some(&handle), Duration::ZERO, None, &agent_native::CancellationToken::new()).await;
        assert!(r.is_err() || r.is_ok_and(|t| !t.contains("running")), "the job is gone");
    }

    #[tokio::test]
    async fn a_nodes_readings_drive_its_own_monitor_from_ok_to_pressure_and_back() {
        use crate::pressure::tests::{busy, calm, heavy};
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_secs(10));
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let id = w.node_id;
        let conn = 1;
        let limits = crate::pressure::Limits::default();
        let feed = |r: PressureReadings, from: i64, to: i64| {
            let mut t = from;
            while t <= to {
                links.note(id, conn, r.clone(), 0, &limits, 4, t);
                t += 10_000;
            }
        };
        feed(calm(), 0, 20_000);
        assert_eq!(links.state(id).pressure, agentbench_core::PressureState::Ok);
        feed(busy(), 30_000, 100_000);
        let s = links.state(id);
        assert_eq!((s.pressure, s.cap), (agentbench_core::PressureState::Pressure, 3), "{s:?}");
        assert!(s.reason.contains("disk nvme1n1"), "{}", s.reason);
        feed(calm(), 110_000, 420_000);
        assert_eq!(links.state(id).pressure, agentbench_core::PressureState::Ok);
        feed(heavy(), 430_000, 500_000);
        let s = links.state(id);
        assert_eq!(s.pressure, agentbench_core::PressureState::Critical, "{s:?}");
        assert_eq!(s.largest_worker, Some(6 << 30));
        assert_eq!(s.cap, 0);
    }

    #[tokio::test]
    async fn a_node_with_no_worker_resident_size_has_no_largest_worker_yet() {
        use crate::pressure::tests::calm;
        let links = Links::every(Duration::from_secs(10));
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        tokio::spawn(serve(server, store, links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        links.note(w.node_id, 1, calm(), 0, &crate::pressure::Limits::default(), 4, 0);
        assert_eq!(links.state(w.node_id).largest_worker, None);
        let measured = PressureReadings { worker_resident: Some(6 << 30), ..calm() };
        links.note(w.node_id, 1, measured, 0, &crate::pressure::Limits::default(), 4, 10_000);
        assert_eq!(links.state(w.node_id).largest_worker, Some(6 << 30));
    }

    #[tokio::test]
    async fn a_silent_node_is_lost_after_three_missed_readings() {
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_millis(100));
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let at = std::time::Instant::now();
        for _ in agent_core::testing::polls() {
            if links.state(w.node_id).lost {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let s = links.state(w.node_id);
        assert!(s.lost && !s.online, "{s:?}");
        assert!(at.elapsed() >= Duration::from_millis(250), "{:?}", at.elapsed());
    }

    #[tokio::test]
    async fn a_node_on_another_version_is_refused_with_the_line() {
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        tokio::spawn(serve(server, store, Links::default()));
        let e = greet(&mut client, hello(0, &token, "box", "0.0.1-other")).await.unwrap_err();
        assert_eq!(e, version_refusal("0.0.1-other", primary_version()));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn the_primary_runs_bash_on_a_linked_node_and_streams_its_output() {
        use agent_native::ToolHost;
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_millis(500));
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let worker = crate::worker::Worker {
            home: dir.path().to_path_buf(),
            saved: crate::nodes::Saved::default(),
            token: String::new(),
            name: "box".into(),
            version: primary_version().into(),
            every: Duration::from_millis(500),
            node: Default::default(),
            replace: None,
            caps: no_caps,
        };
        tokio::spawn(async move { worker.beat(&mut client).await });
        let mut remote = None;
        for _ in agent_core::testing::polls() {
            remote = links.remote(w.node_id);
            if remote.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let remote = remote.expect("the node is linked");
        assert_eq!(remote.node(), Some("box"));
        let seen = std::sync::Mutex::new(String::new());
        let place = agent_native::Place { session: Default::default(), root: dir.path().to_path_buf(), env: Vec::new() };
        let out = remote
            .bash(
                &place,
                "echo one; sleep 0.2; echo two",
                Duration::from_secs(20),
                Default::default(),
                agent_core::shell::Shell::Posix,
                &|c| {
                    if let agent_native::Chunk::Out(s) = c {
                        seen.lock().unwrap().push_str(&s);
                    }
                },
                &agent_native::CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(out.contains("one\ntwo") && out.contains("[exit 0 in"), "{out}");
        assert_eq!(seen.lock().unwrap().as_str(), "one\ntwo\n");
        let wrote = remote.file(&place, "write_file", &serde_json::json!({"path": "a.txt", "content": "hi"})).await;
        assert!(wrote.is_ok(), "{wrote:?}");
        assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "hi");
    }

    #[tokio::test]
    async fn the_primary_mirrors_skills_and_bin_to_a_node_and_never_secrets() {
        let src = tempfile::tempdir().unwrap();
        let (skills, bin) = (src.path().join("skills"), src.path().join("bin"));
        std::fs::create_dir_all(skills.join("demo")).unwrap();
        std::fs::create_dir_all(skills.join("secrets")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(skills.join("demo/SKILL.md"), "one").unwrap();
        std::fs::write(skills.join("secrets/token"), "hunter2").unwrap();
        std::fs::write(bin.join("hsway"), "#!/bin/sh\n").unwrap();
        let (mut client, server) = pair().await;
        let store = crate::store::Store::memory().unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let mut links = Links::every(Duration::from_millis(500));
        links.mirror_every = Duration::from_millis(100);
        links.sources = Sources { skills: Some(skills.clone()), bin: Some(bin.clone()) };
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let home = tempfile::tempdir().unwrap();
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let worker = crate::worker::Worker {
            home: home.path().to_path_buf(),
            saved: crate::nodes::Saved::default(),
            token: String::new(),
            name: "box".into(),
            version: primary_version().into(),
            every: Duration::from_millis(500),
            node: Default::default(),
            replace: None,
            caps: no_caps,
        };
        tokio::spawn(async move { worker.beat(&mut client).await });
        let want = agent_core::mirror::pack(&skills).version;
        let mut held = Default::default();
        for _ in agent_core::testing::polls() {
            held = links.state(w.node_id).held;
            if held.get("skills") == Some(&want) && held.contains_key("bin") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(held.get("skills"), Some(&want), "{held:?}");
        let agents = home.path().join("agents");
        assert_eq!(agent_core::mirror::held(&agents.join("skills")).as_deref(), Some(want.as_str()));
        assert_eq!(std::fs::read_to_string(agents.join("skills/demo/SKILL.md")).unwrap(), "one");
        assert!(agents.join("bin/hsway").exists());
        assert!(!agents.join("skills/secrets").exists());
        #[cfg(unix)]
        {
            use agent_native::ToolHost;
            use std::os::unix::fs::PermissionsExt;
            let own = home.path().join("own-bin");
            std::fs::create_dir_all(&own).unwrap();
            for name in ["gh", "ssh", "scp", "kubectl", "docker", "helm", "virsh"] {
                std::fs::write(own.join(name), "#!/bin/sh\necho \"the node's own ${0##*/} $*\"\n").unwrap();
                std::fs::set_permissions(own.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
                let place = agent_native::Place { session: Default::default(), root: home.path().to_path_buf(), env: Vec::new() };
                let command = format!("PATH=\"${{PATH%%:*}}:{}:/usr/bin:/bin\" {name} one two", own.display());
                let out = links
                    .remote(w.node_id)
                    .unwrap()
                    .bash(&place, &command, Duration::from_secs(20), Default::default(), agent_core::shell::Shell::Posix, &|_| {}, &agent_native::CancellationToken::new())
                    .await
                    .unwrap();
                assert!(out.contains(&format!("the node's own {name} one two")), "{name} runs on the node: {out}");
            }
        }
        std::fs::write(skills.join("demo/SKILL.md"), "two").unwrap();
        let next = agent_core::mirror::pack(&skills).version;
        for _ in agent_core::testing::polls() {
            if links.state(w.node_id).held.get("skills") == Some(&next) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(std::fs::read_to_string(agents.join("skills/demo/SKILL.md")).unwrap(), "two");
        let mut again = agent_core::mirror::pack(&skills);
        again.bytes.clear();
        let remote = links.remote(w.node_id).unwrap();
        let sent = mirror_once(&remote, &links.sources, &links.state(w.node_id).held).await;
        assert!(sent.is_empty(), "a node with the current version gets nothing: {sent:?}");
        let _ = std::fs::remove_dir_all(&agents);
    }

    #[test]
    fn the_exclusion_list_names_nodes_that_get_no_mirror() {
        let store = crate::store::Store::memory().unwrap();
        assert!(!excluded(&store, "spark"));
        store.set_setting(EXCLUDED_SETTING, "Spark, other\nthird").unwrap();
        assert!(excluded(&store, "spark") && excluded(&store, "third") && !excluded(&store, "box"));
    }

    #[test]
    fn a_node_with_no_gpu_reports_none() {
        let c = Capacity::default();
        assert!(c.gpus.is_empty());
        let h = hello_with(0, "t", "n", "v", Capacity { gpus: vec![], ..Default::default() });
        assert!(matches!(h, Wire::Hello { capacity, .. } if capacity.gpus.is_empty()));
    }

    #[test]
    fn a_worktree_belongs_to_the_node_it_is_placed_on() {
        let store = crate::store::Store::memory().unwrap();
        assert_eq!(store.node_of_path("/w/a").unwrap(), None);
        store.place_worktree("/w/a", Some(3)).unwrap();
        assert_eq!(store.node_of_path("/w/a").unwrap(), Some(3));
        store.place_worktree("/w/a", None).unwrap();
        assert_eq!(store.node_of_path("/w/a").unwrap(), None);
    }

    #[test]
    fn a_frame_is_a_header_and_a_byte_tail() {
        let bytes = encode(&Wire::Ping { id: 7 }, b"tail");
        let f = decode(&bytes).unwrap();
        assert_eq!(f.head, Wire::Ping { id: 7 });
        assert_eq!(f.tail, b"tail");
        assert!(decode(&bytes[..2]).is_err());
        assert!(decode(&[0, 0, 1, 0, 1]).is_err());
    }

    #[tokio::test]
    async fn every_frame_of_a_loopback_run_comes_back_whole() {
        let (mut client, mut server) = pair().await;
        tokio::spawn(async move {
            while let Some(Ok(f)) = recv(&mut server).await {
                if let Wire::Ping { id } = f.head {
                    send(&mut server, &Wire::Pong { id }, &f.tail).await.unwrap();
                }
            }
        });
        let body = vec![7u8; 1024];
        for i in 0..200 {
            send(&mut client, &Wire::Ping { id: i }, &body).await.unwrap();
            let f = recv(&mut client).await.unwrap().unwrap();
            assert_eq!(f.head, Wire::Pong { id: i });
            assert_eq!(f.tail.len(), 1024);
        }
    }
}
